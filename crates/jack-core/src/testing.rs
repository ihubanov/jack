//! Test doubles for driving the agent loop without a real wire adapter.
//!
//! Contract-first means the loop is developed and tested against the [`Provider`] and
//! [`ToolRunner`] seams, not a live model. [`StubProvider`] replays scripted event frames
//! turn by turn; [`StubToolRunner`] returns a canned tool result. Both are `pub` so other
//! crates' tests can reuse them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jack_provider::{
    CallOptions, Event, EventStream, Message, Provider, ProviderError, Quirks, Request,
};
use serde_json::Value;

use crate::agent::{ToolOutput, ToolRunner};
use crate::MutexExt;

/// A [`Provider`] that replays scripted turns, one [`Provider::stream`] call per script.
#[derive(Debug, Default)]
pub struct StubProvider {
    name: String,
    quirks: Quirks,
    /// Whether this stub reports that its wire accepts a per-call effort hint (#661). Default
    /// `false`, the trait's own default, so every existing test keeps the wire it always had.
    accepts_effort: bool,
    scripts: Mutex<VecDeque<Vec<Result<Event, ProviderError>>>>,
    requests: Mutex<Vec<Request>>,
    /// The per-call knobs each call stated (#680 Lever B), in call order — the same index as
    /// `requests`, so a test can ask "what did round N actually send?" without opening a socket.
    call_options: Mutex<Vec<CallOptions>>,
}

impl StubProvider {
    /// A stub reporting `quirks`.
    pub fn new(quirks: Quirks) -> Self {
        Self {
            name: "stub".into(),
            quirks,
            accepts_effort: false,
            scripts: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            call_options: Mutex::new(Vec::new()),
        }
    }

    /// A stub that reports its wire **accepts** a per-call effort hint (#661).
    ///
    /// The trait default is `false`, so a stub is a wire that can honour nothing until a test says
    /// otherwise — which is exactly what makes the two arms of [`Provider::accepts_effort`]
    /// assertable without a socket.
    #[must_use]
    pub fn with_accepts_effort(mut self) -> Self {
        self.accepts_effort = true;
        self
    }

    /// Queue one turn from a list of events (each delivered as `Ok`).
    pub fn with_script(mut self, events: Vec<Event>) -> Self {
        self.push_frames(events.into_iter().map(Ok).collect());
        self
    }

    /// Queue one turn of raw stream frames, including any `Err` items.
    pub fn with_frames(mut self, frames: Vec<Result<Event, ProviderError>>) -> Self {
        self.push_frames(frames);
        self
    }

    /// The requests received so far, in order — e.g. to assert a retry set `stream = false`.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock_ok().clone()
    }

    /// The per-call knobs each call stated, in call order (#680 Lever B) — index-aligned with
    /// [`Self::requests`]. A round that states nothing reports [`CallOptions::NONE`].
    pub fn call_options(&self) -> Vec<CallOptions> {
        self.call_options.lock_ok().clone()
    }

    fn push_frames(&mut self, frames: Vec<Result<Event, ProviderError>>) {
        self.scripts.lock_ok().push_back(frames);
    }
}

impl Provider for StubProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn quirks(&self) -> Quirks {
        self.quirks
    }

    /// #661: the stub's wire accepts a per-call effort when a test asked it to. Default `false`,
    /// the trait's own answer, so no existing test changes shape.
    fn accepts_effort(&self) -> bool {
        self.accepts_effort
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        self.call_options.lock_ok().push(CallOptions::NONE);
        self.requests.lock_ok().push(request);
        let frames = self.scripts.lock_ok().pop_front().unwrap_or_default();
        Ok(Box::pin(futures_util::stream::iter(frames)))
    }

    /// #680 Lever B: record the knobs a round stated. The trait default would forward to
    /// `stream_attempt` → `stream` and DROP the options, so a test could not tell an
    /// adaptive-OFF round from a default one; recording here is what makes the policy observable.
    fn stream_attempt_with(
        &self,
        request: Request,
        _attempt: u32,
        options: CallOptions,
    ) -> Result<EventStream, ProviderError> {
        // Push BOTH records in one lock scope so `requests` and `call_options` stay
        // index-aligned: the pair describes one call.
        let frames = {
            self.call_options.lock_ok().push(options);
            self.requests.lock_ok().push(request);
            self.scripts.lock_ok().pop_front().unwrap_or_default()
        };
        Ok(Box::pin(futures_util::stream::iter(frames)))
    }
}

/// A [`StubProvider`] shared behind an `Arc`, so a test can keep a handle to inspect the
/// requests received after the provider has been handed to an [`crate::Agent`].
#[derive(Clone, Debug)]
pub struct SharedStub(Arc<StubProvider>);

impl SharedStub {
    /// Wrap a stub for shared access.
    pub fn new(provider: StubProvider) -> Self {
        Self(Arc::new(provider))
    }

    /// The requests received so far, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.0.requests()
    }

    /// The per-call knobs each call stated, in call order (#680 Lever B), index-aligned with
    /// [`Self::requests`].
    pub fn call_options(&self) -> Vec<CallOptions> {
        self.0.call_options()
    }
}

impl Provider for SharedStub {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn quirks(&self) -> Quirks {
        self.0.quirks()
    }

    /// #661: forwarded, like the two below — a wrapper that answered the trait default would make
    /// the effort arm read as "wire cannot honour it" on every test holding a `SharedStub`.
    fn accepts_effort(&self) -> bool {
        self.0.accepts_effort()
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        self.0.stream(request)
    }

    /// Forward the attempt tag and the per-call knobs (#680 Lever B). Without these two the
    /// wrapper's trait defaults would fall back to `stream` and silently DISCARD the options, so a
    /// test holding a `SharedStub` would read `CallOptions::NONE` for a round that sent a mode.
    fn stream_attempt(&self, request: Request, attempt: u32) -> Result<EventStream, ProviderError> {
        self.0.stream_attempt(request, attempt)
    }

    fn stream_attempt_with(
        &self,
        request: Request,
        attempt: u32,
        options: CallOptions,
    ) -> Result<EventStream, ProviderError> {
        self.0.stream_attempt_with(request, attempt, options)
    }
}

/// A [`ToolRunner`] that returns the same result for every call.
#[derive(Debug)]
pub struct StubToolRunner {
    output: ToolOutput,
}

impl StubToolRunner {
    /// A runner that reports `content` as a successful result for any tool.
    pub fn returning(content: impl Into<String>) -> Self {
        Self {
            output: ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: content.into(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            },
        }
    }

    /// A runner that reports a **failed** result for any tool — the `is_error` arm of the #680
    /// Lever B classifier, which must keep reasoning ON so the failure can be diagnosed.
    pub fn failing(content: impl Into<String>) -> Self {
        Self {
            output: ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: content.into(),
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
            },
        }
    }

    /// A runner that reports a successful result whose content is the given block **array**
    /// (e.g. a Read image block), with `content` kept as the human-readable fallback (#94).
    pub fn returning_blocks(content: impl Into<String>, blocks: serde_json::Value) -> Self {
        Self {
            output: ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: content.into(),
                blocks: Some(blocks),
                transcript: None,
                is_error: false,
                outcome: None,
            },
        }
    }

    /// A runner whose result keeps `content` on the wire but carries `transcript` only in the
    /// returned transcript (the document-Read pdf seam, #107).
    pub fn returning_transcript(content: impl Into<String>, transcript: serde_json::Value) -> Self {
        Self {
            output: ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: content.into(),
                blocks: None,
                transcript: Some(transcript),
                is_error: false,
                outcome: None,
            },
        }
    }

    /// A runner that reports a successful result carrying a **structured outcome** (#577).
    ///
    /// This is the shape `turn::tool_output` produces for `Outcome::Ok { data }`: the tool's own
    /// object rides in `ToolOutput::outcome`, beside a human-readable `content`. It exists so a
    /// test can prove a value reaches the loop's typed path rather than only its prose.
    pub fn returning_outcome(content: impl Into<String>, outcome: serde_json::Value) -> Self {
        Self {
            output: ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: content.into(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: Some(outcome),
            },
        }
    }
}

#[async_trait]
impl ToolRunner for StubToolRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &Value) -> ToolOutput {
        self.output.clone()
    }
}

/// #702 row 1: the REAL bounded-history write path, exposed so an integration test builds its
/// fixture from what production writes instead of a hand-made block.
///
/// `bound_monitor_windows` is the only writer of a monitor digest, and it now writes the digest as
/// its own block followed by a typed `TranscriptEvent::MonitorDigest` record. A fixture that
/// hand-wrote `[monitor-digest "…"]` into a text block would pin a shape production no longer
/// produces (and no typed boundary at all), so `stale_goals_804` calls this instead.
pub fn bound_monitor_windows(messages: &mut [Message]) {
    crate::agent::bound_monitor_windows(messages);
}
