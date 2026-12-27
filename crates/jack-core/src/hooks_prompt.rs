//! The **live** [`PromptTransport`] (#572 §5) — the real model request behind a `prompt` hook.
//!
//! The kind's *contract* — request text, the `ok` gate, the block wording — lives in
//! [`jack_hooks::prompt`], next to its `command`/`http` siblings. This module holds only the one
//! thing that needs a provider: asking the session's model and returning the reply's text.
//!
//! ## Threading, not `block_on` here
//!
//! `jack_provider::Provider::stream` **spawns its own thread and `block_on`s there**
//! ([`jack_provider::ReqwestTransport`] owns one `Arc<Runtime>` for its whole life, #325; a runtime
//! that dies with its request leaves the pool holding sockets whose dispatch task is gone). So this
//! type holds **no runtime and no `block_on`**: it calls `stream` and drives the returned stream with
//! a no-op waker, the same synchronous drive `jack_provider::replay_turn` uses. Nesting a runtime
//! inside the caller's would panic on the fleet's multi-thread runtime (#392).
//!
//! ## The deadline belongs to the caller
//!
//! [`PromptTransport::judge`] takes the timeout as an **argument**, not a field, and this impl
//! deliberately does not enforce it: [`jack_hooks::prompt::run_prompt_hook`] owns the wait. A tokio
//! timer cannot fire on a runtime whose core is not being polled (#566), so the caller bounds the
//! wait rather than trusting a timer to interrupt a blocked thread.

use std::sync::Arc;

use jack_hooks::prompt::PromptTransport;
use jack_provider::{ContentBlock, Message, Origin, Provider, Request, Role};

/// The `max_tokens` the observed request carried (spec §2 / fixture `model_request.max_tokens`).
/// Declared from the capture, not measured as a constraint the model needs.
const HOOK_MAX_TOKENS: u32 = 32_000;

/// A transport that cannot ask anyone: **fail-open** and says so.
///
/// Used when a caller has no session provider (`open_session_seam(..., None)`). A prompt hook then
/// cannot produce a verdict; per the brief it must NOT be run against some other model, so the
/// request fails with a reason and [`jack_hooks::prompt::run_prompt_hook`] reports
/// [`jack_hooks::HookOutcome::Failed`] — visible, never a silent allow and never a block.
pub struct NoPromptTransport;

impl PromptTransport for NoPromptTransport {
    fn judge(
        &self,
        _system_text: &str,
        _user_text: &str,
        _timeout: std::time::Duration,
    ) -> Result<String, String> {
        Err("no session provider is armed, so a prompt hook has no model to ask".to_string())
    }
}

/// The real transport: one model request through the session's provider, **no tools**.
pub struct LivePromptTransport {
    provider: Arc<dyn Provider>,
    model: String,
}

impl LivePromptTransport {
    /// A transport driven by `provider`, naming `model` on the request.
    ///
    /// `model` is the session's **own** resolved model (`crate::resolve_model`), not a second
    /// setting: no separate model config exists for hooks, and the captured request named the
    /// session's model rather than a hook-specific one.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }
}

impl PromptTransport for LivePromptTransport {
    fn judge(
        &self,
        system_text: &str,
        user_text: &str,
        _timeout: std::time::Duration,
    ) -> Result<String, String> {
        let request = Request {
            model: self.model.clone(),
            system: Some(system_text.to_string()),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: user_text.to_string(),
                }],
                is_meta: false,
                origin: Origin::HarnessContinuation,
            }],
            // §2: NO tools. A tool-using sub-run is the `agent` kind — a different mechanism.
            tools: Vec::new(),
            max_tokens: HOOK_MAX_TOKENS,
            // Streaming is the same transport either way here, and a streamed reply assembles to
            // the same blocks; keeping it on exercises the path the turn itself uses.
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            // §2 / fixture `output_config_verbatim`: the verdict's shape is pinned by the caller
            // that needs it, and the adapter emits it verbatim.
            output_format: Some(jack_hooks::prompt::output_format()),
        };
        let mut stream = self
            .provider
            .stream(request)
            .map_err(|err| err.to_string())?;
        // Both decoders are synchronous (`Poll::Ready` from an open reader), so the stream is
        // driven with a no-op waker — the same offline drive `replay_turn` uses. A `Pending` never
        // happens for them; stop rather than spin if it somehow does.
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut assembler = jack_provider::TurnAssembler::new();
        loop {
            // Fully qualified: `EventStream` is `Pin<Box<dyn Stream + Send>>`, so this is a trait
            // method. Naming the trait at the call site keeps it correct without relying on an
            // import rustc flagged as redundant.
            match futures_util::Stream::poll_next(stream.as_mut(), &mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                std::task::Poll::Ready(Some(Err(err))) => return Err(err.to_string()),
                std::task::Poll::Ready(None) => break,
                std::task::Poll::Pending => break,
            }
        }
        let turn = assembler.finish();
        // The verdict is the reply's TEXT. A turn with no text is a missing verdict, not a block:
        // `interpret_prompt_verdict` then fails open (§6).
        Ok(turn
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>())
    }
}
