//! # jack-provider — the model-provider seam
//!
//! Jack talks to models through one trait, [`Provider`], and never sees a
//! provider-specific wire shape. Each adapter (one per wire format, e.g. `openai-compat`)
//! owns the translation between its wire format and the wire-neutral types in
//! [`event`], and publishes a [`Quirks`] descriptor describing how it deviates from
//! the vanilla behavior. The core reads the quirks and compensates (plan §5).
//!
//! This crate is the **seam**, not an implementation: at M1 it gains the
//! Messages-wire adapter that speaks to the local gateway via `JACK_BASE_URL` (the legacy
//! vendor-prefixed fallback was removed, #153 class 2).
//!
//! ## Clean-room note
//!
//! Everything here is Jack's own design (§5 names `Provider`, `Event`, and `Quirks` as
//! seams). No type reproduces behaviour of another implementation, so nothing here carries a
//! fixture — see `docs/provenance.md`. The *behaviors* an adapter must match are
//! captured later, per request/response, against the shipped CLI.

#![deny(missing_docs)]

pub mod cancel;
pub mod debug;
mod egress;
mod event;
#[cfg(feature = "live-transport")]
mod live;
mod markup;
mod openai;
mod quirks;
mod turn;
mod wire;

pub use cancel::CancelSignal;
pub use egress::{check_inference, preconnect_notice};
pub use event::{
    ContentBlock, Event, LogprobEntry, Message, Request, Role, StopReason, ToolDefinition,
    TopLogprob, TranscriptEvent,
};
#[cfg(feature = "live-transport")]
pub use live::{
    list_models, parse_model_ids, RequestTimeouts, ReqwestTransport, DEFAULT_MODEL_TIMEOUT_SECS,
    MODEL_LIST_TIMEOUT_SECS, MODEL_TIMEOUT_KEYS,
};
// The `openai` module is NOT feature-gated (`mod openai;` above), and `build_provider` — which is
// also ungated — constructs `OpenAiCompat`, so this re-export must be ungated too. Gating it is
// exactly what produced `E0433: cannot find type OpenAiCompat` on the default build (#206 MR2).
pub use openai::{
    finish_reason, OpenAiCompat, OpenAiDecoder, CHAT_COMPLETIONS_PATH, TOKEN_CEILING_FIELD,
};
pub use quirks::{Quirks, StreamPlan};
pub use turn::{assemble, AssistantTurn, TurnAssembler, Usage};
pub use wire::{
    base_url_from_env, encode_request, resolve_run_thinking, AnthropicWire, ReplayTransport,
    SseDecoder, SseStream, Transport, WireRequest, THINKING_KEYS,
};

/// The stable adapter name for the Messages wire (the default).
pub const ADAPTER_ANTHROPIC: &str = "anthropic-wire";
/// The stable adapter name for the OpenAI Chat Completions wire (#206 MR2).
pub const ADAPTER_OPENAI: &str = "openai-compat";
/// Every adapter name a caller may select, in the order they are tried/reported.
pub const ADAPTER_NAMES: &[&str] = &[ADAPTER_ANTHROPIC, ADAPTER_OPENAI];

/// Build the adapter named `name` for `base_url`, sending through `transport`.
///
/// Selection is **explicit** — a name, never sniffed from the URL. An unknown name is refused
/// loudly, listing the valid ones.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] for an unknown adapter name.
pub fn build_provider(
    name: &str,
    base_url: impl Into<String>,
    transport: Box<dyn Transport>,
) -> Result<Box<dyn Provider>, ProviderError> {
    build_provider_with_thinking(name, base_url, transport, None)
}

/// [`build_provider`] with this **run's** thinking mode pinned (#640 stage 3).
///
/// `thinking` is the mode the caller resolved for the run (`None` = not configured, so the adapter
/// falls back to `JACK_THINKING` exactly as [`build_provider`] does). It has already been through
/// [`wire::resolve_thinking`], so it is one of the known modes. Both adapters carry it, because the
/// mode is a property of the run and not of one wire: on the Messages wire it becomes
/// `thinking: {"type": …}`, on the OpenAI-compatible wire the measured
/// `chat_template_kwargs: {"enable_thinking": …}`, and a run that names no mode keeps the process
/// default on both.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] for an unknown adapter name.
pub fn build_provider_with_thinking(
    name: &str,
    base_url: impl Into<String>,
    transport: Box<dyn Transport>,
    thinking: Option<&'static str>,
) -> Result<Box<dyn Provider>, ProviderError> {
    let base_url = base_url.into();
    match name {
        ADAPTER_ANTHROPIC => Ok(Box::new(
            AnthropicWire::with_transport(base_url, transport).with_thinking(thinking),
        )),
        ADAPTER_OPENAI => Ok(Box::new(
            OpenAiCompat::with_transport(base_url, transport).with_thinking(thinking),
        )),
        other => Err(ProviderError::Unsupported(format!(
            "unknown provider `{other}`; expected one of {ADAPTER_NAMES:?}"
        ))),
    }
}

/// Encode the neutral `request` in `name`'s wire shape — the encode-side twin of
/// [`build_provider`], used by `--dump-provider` to show the exact path/auth/body a shipped
/// adapter produces without opening a socket.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] for an unknown name, or for a neutral field that adapter cannot
/// map (e.g. `logprobs` on the Messages-wire adapter).
pub fn encode_for(
    name: &str,
    base_url: &str,
    request: &Request,
) -> Result<WireRequest, ProviderError> {
    match name {
        ADAPTER_ANTHROPIC => {
            // Mirror the adapter's `stream` refusal so the dump surface agrees with the send path.
            if request.logprobs || request.top_logprobs.is_some() {
                return Err(ProviderError::Unsupported(
                    "`logprobs`/`top_logprobs` are not supported by the native wire: it has no \
                     counterpart field. Select the openai-compat adapter \
                     (--provider openai-compat)."
                        .into(),
                ));
            }
            Ok(encode_request(base_url, request))
        }
        ADAPTER_OPENAI => openai::encode_request(base_url, request),
        other => Err(ProviderError::Unsupported(format!(
            "unknown provider `{other}`; expected one of {ADAPTER_NAMES:?}"
        ))),
    }
}

/// The wire-format label for each entry of [`ADAPTER_NAMES`], **at the same index**.
///
/// A label names the request/response shape (`messages`, `chat-completions`), never a vendor. A
/// generated publish surface emits these positionally against [`ADAPTER_NAMES`], so the two slices
/// must stay index-aligned; [`adapter_wire_format`] pairs them by position rather than by a second
/// match arm.
pub const WIRE_FORMATS: &[&str] = &["messages", "chat-completions"];

// Compile-time ratchet: adding a name to `ADAPTER_NAMES` without its label (or editing one slice
// alone) fails the build here instead of silently shifting a published array.
const _: () = assert!(WIRE_FORMATS.len() == ADAPTER_NAMES.len());

/// The wire-format label paired with adapter `name`, or `None` when `name` is not in
/// [`ADAPTER_NAMES`].
///
/// Pairs by position by construction: `name` is located in [`ADAPTER_NAMES`] and that index is used
/// to read [`WIRE_FORMATS`], so there is no second list of names to keep in sync.
#[must_use]
pub fn adapter_wire_format(name: &str) -> Option<&'static str> {
    ADAPTER_NAMES
        .iter()
        .position(|known| *known == name)
        .map(|index| WIRE_FORMATS[index])
}

/// Drive a captured response `body` through `name`'s adapter and assemble the neutral turn.
///
/// The body is replayed through the adapter's real transport seam ([`ReplayTransport`]) — no
/// socket is opened — so this exercises the shipped `stream()` → decoder → [`Event`] path for the
/// named adapter. Used by the `--replay-provider` test surface and the #206 gate.
///
/// # Errors
///
/// [`ProviderError`] for an unknown adapter name, an egress refusal, or any mid-stream error.
pub fn replay_turn(
    name: &str,
    base_url: &str,
    body: Vec<u8>,
) -> Result<AssistantTurn, ProviderError> {
    let provider = build_provider(name, base_url, Box::new(ReplayTransport(body)))?;
    // The replay request is a throwaway: the decoder chooses SSE vs single-JSON from the BODY, so
    // its fields do not affect the decode. It is here only to satisfy `Provider::stream`.
    let request = Request {
        model: "local-model".into(),
        system: None,
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 16,
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    };
    let mut stream = provider.stream(request)?;
    let mut assembler = TurnAssembler::new();
    // Both decoders are synchronous (they return `Poll::Ready` from an open reader), so the stream
    // is driven to completion with a no-op waker and no async runtime.
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    loop {
        match stream.as_mut().poll_next(&mut cx) {
            std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
            std::task::Poll::Ready(Some(Err(err))) => return Err(err),
            std::task::Poll::Ready(None) => break,
            // Never happens for the synchronous decoders; stop rather than spin.
            std::task::Poll::Pending => break,
        }
    }
    Ok(assembler.finish())
}

use futures_core::Stream;
use std::pin::Pin;

/// A boxed stream of streamed-turn frames.
///
/// Setup failures surface from [`Provider::stream`] itself; anything that goes wrong
/// mid-stream surfaces as an `Err` item on this stream, so a caller drains it to learn
/// how the turn really ended.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, ProviderError>> + Send>>;

/// Per-call wire knobs a **side call** states for itself, which a normal turn must not inherit
/// (#640, the reasoning agent's call half).
///
/// The agent's directive and decision calls run **thinking off** at a fixed temperature (spec
/// `dynmem/reasoning-agent.md` §9.1/§9.2), while the session's own turn carries whatever
/// `JACK_THINKING` resolved to. Neither knob lives on [`Request`]: `thinking` was deliberately kept
/// off the neutral model (#597 — it is a gateway knob resolved at encode time), and a temperature
/// field would rewrite every request literal in the tree for a value almost no caller sets.
///
/// So they travel **beside** the request. [`Self::NONE`] is byte-for-byte the old behaviour, and
/// [`Provider::stream_with`] defaults to ignoring the options entirely, which is what keeps every
/// existing caller unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallOptions {
    /// The `thinking` mode for THIS call (`disabled` / `adaptive` / `enabled`), or `None` to omit
    /// the field. Deliberately not the session's setting: a side call states its own.
    pub thinking: Option<&'static str>,
    /// The sampling temperature in **tenths** (`3` = `0.3`), or `None` to omit the field. Tenths
    /// rather than `f32` for the same reason the agent's constants are held that way: comparable,
    /// hashable and assertable without a float-equality lint.
    pub temperature_tenths: Option<u32>,
    /// The per-call **reasoning-effort hint** (`low` / `medium` / `high` / `max`), or `None` to
    /// state none. This is the same vocabulary `--effort` uses ([`crate::Request::effort`]), stated
    /// for one call instead of for the session.
    ///
    /// It is **not** a universal knob: only a wire that accepts it may emit it, and
    /// [`Provider::accepts_effort`] is how an adapter says which it is. A wire that does not accept
    /// it must ignore this field rather than invent a field of its own — on the OpenAI-compatible
    /// wire `reasoning_effort` was measured to *raise* output tokens (#597, #640).
    pub effort: Option<&'static str>,
}

impl CallOptions {
    /// No overrides — the wire is exactly what it would have been without this type.
    pub const NONE: Self = Self {
        thinking: None,
        temperature_tenths: None,
        effort: None,
    };

    /// A side call that runs at `temperature_tenths` with `thinking` set explicitly, and no
    /// per-call effort hint.
    #[must_use]
    pub const fn side(thinking: &'static str, temperature_tenths: u32) -> Self {
        Self {
            thinking: Some(thinking),
            temperature_tenths: Some(temperature_tenths),
            effort: None,
        }
    }

    /// [`Self::side`] plus a per-call `effort` hint, for a wire that accepts one.
    ///
    /// Kept a separate constructor rather than a wider one so every existing `side` call site keeps
    /// its exact meaning: those callers state thinking and temperature, and state **nothing** about
    /// effort.
    #[must_use]
    pub const fn side_with_effort(
        thinking: &'static str,
        temperature_tenths: u32,
        effort: &'static str,
    ) -> Self {
        Self {
            thinking: Some(thinking),
            temperature_tenths: Some(temperature_tenths),
            effort: Some(effort),
        }
    }

    /// The temperature as the decimal a wire writes, or `None`.
    #[must_use]
    pub fn temperature(self) -> Option<f64> {
        self.temperature_tenths
            .map(|tenths| f64::from(tenths) / 10.0)
    }
}

/// The seam every wire format is normalized behind (plan §5).
///
/// Object-safe: the core holds an `Arc<dyn Provider>` / `Box<dyn Provider>` and calls
/// it without knowing which adapter is in play.
pub trait Provider: Send + Sync {
    /// Stable adapter name (one of [`ADAPTER_NAMES`]).
    fn name(&self) -> &str;

    /// This adapter's behavioral deviations. A vanilla wire adapter reports
    /// [`Quirks::VANILLA`].
    fn quirks(&self) -> Quirks;

    /// Start one turn against the provider.
    ///
    /// Returns a stream of [`Event`] frames on success. The non-streaming path
    /// (`request.stream == false`) is still returned as a stream of the same shape —
    /// typically a single burst of frames — so the caller has one code path regardless
    /// of transport.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError`] if the request cannot be started (bad config, missing
    /// credentials, transport down). Per-frame failures appear as `Err` items later.
    fn stream(&self, request: Request) -> Result<EventStream, ProviderError>;

    /// Start one turn, tagging the debug log with the model call's **attempt number** (#292).
    ///
    /// The agent loop retries a transient gateway failure up to three times; the status line needs
    /// to say which attempt it was. The default forwards to [`Self::stream`], so an adapter that
    /// does not thread the tag (or a stub) keeps its existing behaviour; the live adapters override
    /// it to carry the number into the transport.
    ///
    /// # Errors
    ///
    /// As [`Self::stream`].
    fn stream_attempt(
        &self,
        request: Request,
        _attempt: u32,
    ) -> Result<EventStream, ProviderError> {
        self.stream(request)
    }

    /// Start one turn with **per-call** wire knobs ([`CallOptions`], #640).
    ///
    /// The reasoning agent's side calls state their own thinking mode and temperature, which must
    /// not be the session's. The default ignores `_options` and forwards to [`Self::stream`], so
    /// every existing adapter and stub is unchanged; the live adapters override it to carry the
    /// knobs into their encoder.
    ///
    /// # Errors
    ///
    /// As [`Self::stream`].
    fn stream_with(
        &self,
        request: Request,
        _options: CallOptions,
    ) -> Result<EventStream, ProviderError> {
        self.stream(request)
    }

    /// Start one turn carrying **both** the retry attempt tag and per-call wire knobs (#680 B).
    ///
    /// The agent loop's own rounds need this pair: they retry, so the debug line must name the
    /// attempt (#292), *and* they may state a per-round thinking mode, so the knobs must ride
    /// (#640/#680). Each existing seam carries only one half — [`Self::stream_attempt`] the tag,
    /// [`Self::stream_with`] the knobs — and they cannot be combined, so a round that states a
    /// per-call mode would otherwise have to give up its attempt tag.
    ///
    /// The default forwards to [`Self::stream_attempt`] and **drops the options**: an adapter not
    /// taught otherwise keeps its exact behaviour, and `CallOptions::NONE` remains precisely the
    /// old call. The live adapters override it to pass both through to their encoder.
    ///
    /// # Errors
    ///
    /// As [`Self::stream`].
    fn stream_attempt_with(
        &self,
        request: Request,
        attempt: u32,
        _options: CallOptions,
    ) -> Result<EventStream, ProviderError> {
        self.stream_attempt(request, attempt)
    }

    /// Whether THIS wire accepts a per-call reasoning-**effort** hint (#640).
    ///
    /// Both wires accept one, but through **different fields**, and the difference is measured
    /// rather than assumed. The Messages wire carries effort as `output_config: {"effort": <level>}`
    /// (#167). The OpenAI-compatible wire carries it as the NUMERIC chat-template hint,
    /// `chat_template_kwargs: {"reasoning_effort": 25}` — `low` is `25`. What it must NOT use is
    /// that wire's TOP-LEVEL `reasoning_effort`, which was measured to *raise* output tokens (548
    /// against 372 median, #597) and is therefore never emitted.
    ///
    /// A caller that must not change behaviour on a wire that cannot honour a knob asks this
    /// **before** choosing its request shape — the rewrite ladder does exactly that — so the
    /// fallback stays an explicit decision at the call site rather than a silent no-op on the wire.
    /// The trait default is `false`: an adapter that has not measured its wire must not be assumed
    /// to honour an unmeasured field.
    fn accepts_effort(&self) -> bool {
        false
    }
}

/// Errors raised by the provider seam.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The transport failed (connection, TLS, timeout).
    #[error("provider transport error: {0}")]
    Transport(String),

    /// The provider sent something the adapter could not interpret.
    #[error("provider protocol error: {0}")]
    Protocol(String),

    /// The requested capability is not supported by this adapter or model.
    #[error("unsupported by provider: {0}")]
    Unsupported(String),

    /// The model call exceeded Jack's **request deadline** and was abandoned (#206). Carries
    /// Jack's own sentence naming exactly what happened — the never-started case (the gateway
    /// accepted the connection and never answered) or the mid-stream stall (bytes arrived, then
    /// the stream went silent). It is a *loud terminal failure*, deliberately distinct from
    /// [`ProviderError::Transport`]: an upstream that accepts and never answers must never freeze
    /// a session (the #193 family — a silent path that reads as an ordinary end-of-turn).
    #[error("{0}")]
    Timeout(String),

    /// The client-level egress guard refused the request (issue #102). Carries the **byte-exact**
    /// observed refusal sentence, so it is surfaced verbatim rather than wrapped.
    #[error("{0}")]
    Egress(String),

    /// A transient gateway failure that Jack retried with bounded backoff and gave up on (#290).
    /// Carries Jack's own terminal sentence naming the status (or `transport reset`), the number of
    /// attempts, and that retries happened — e.g.
    /// `model call failed: HTTP 504 after 10 attempts`. Distinct from
    /// [`ProviderError::Transport`] so the UI does not prefix it with a second transport-error
    /// frame: the sentence is the whole story the user needs.
    #[error("{0}")]
    RetriesExhausted(String),
}

/// #297: the marker a decoder puts on a [`ProviderError::Protocol`] that carries a **status-less
/// gateway error page** — an HTML 502/503/504 body the upstream swapped in after a `200` was
/// already committed, so there is no parseable HTTP status. Both the decoders (the producer) and
/// `jack-core`'s retry classifier (the consumer) use this one constant, so the two cannot drift.
pub const STATUS_LESS_GATEWAY_PAGE: &str = "status-less gateway error page:";

/// #372: the stable marker the live transport puts on an **idle-stream abort** — a stream that
/// started, then sent no bytes for the idle deadline. The transport's sentence carries this
/// marker and `jack-core`'s retry classifier reads it, so the producer and consumer cannot drift
/// (the same discipline as [`STATUS_LESS_GATEWAY_PAGE`]). A retry re-asks the same request, so it
/// is safe only while nothing has been rendered yet.
pub const IDLE_STREAM_MARKER: &str = "stopped responding mid-stream";

/// #672: the marker the live transport appends to a non-2xx [`ProviderError::Transport`] when the
/// gateway stated a `Retry-After` (delta-seconds form). `jack-core`'s ladder reads it so the
/// gateway's own cooldown is honoured instead of the exponential floor being guessed past it.
/// Same producer/consumer discipline as [`STATUS_LESS_GATEWAY_PAGE`] and [`IDLE_STREAM_MARKER`].
pub const RETRY_AFTER_MARKER: &str = "retry-after-seconds=";

/// #480: the message the live transport returns when its caller's turn was cancelled **before the
/// response headers arrived**. The transport stops waiting at the cancel point instead of parking
/// until the upstream answers; the cancelled turn ends `Aborted` and the abandoned request stays
/// bounded by its own first-byte deadline. Delivery-only: a caller that sees this message has
/// already observed its cancellation flag, so the sentence is never rendered to a user.
pub const CANCELLED_BEFORE_HEADERS: &str = "model request cancelled before response headers (#480)";

/// #297: whether a response body looks like an HTML document rather than a wire body. The body is
/// trimmed first: a proxy page may open with whitespace or a leading newline.
pub(crate) fn looks_like_html(body: &str) -> bool {
    body.trim_start().starts_with('<')
}

/// #297: a bounded, single-line preview of a body for an error message. Whitespace is collapsed so
/// a multi-line HTML page cannot mangle a log or a TUI line, and the result is capped so a large
/// non-SSE body cannot bloat the error.
pub(crate) fn body_preview(body: &str) -> String {
    const LIMIT: usize = 1024;
    let mut out = String::new();
    for word in body.split_whitespace() {
        if out.len() + word.len() + 1 > LIMIT {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published pairing is positional, so the only safe guarantee is per-name equality plus a
    /// length match. A third adapter without a label fails the `const _` assertion at compile time;
    /// this test additionally pins each name to its own label and pins the published order, which a
    /// length check cannot.
    #[test]
    fn every_adapter_name_has_its_own_wire_format_at_the_same_index() {
        assert_eq!(WIRE_FORMATS.len(), ADAPTER_NAMES.len());
        // The order is the published contract: a generated surface emits this array as-is.
        assert_eq!(WIRE_FORMATS, &["messages", "chat-completions"]);
        for (index, name) in ADAPTER_NAMES.iter().enumerate() {
            assert_eq!(
                adapter_wire_format(name),
                Some(WIRE_FORMATS[index]),
                "adapter `{name}` at index {index} must pair with its own label"
            );
        }
        assert_eq!(adapter_wire_format("not-an-adapter"), None);

        // Distinct, non-empty labels: a duplicate would let one adapter's format stand in for
        // another's while every index still "matched".
        for (index, label) in WIRE_FORMATS.iter().enumerate() {
            assert!(
                !label.is_empty(),
                "adapter {index} has an empty wire-format label"
            );
            assert!(
                !WIRE_FORMATS[..index].contains(label),
                "duplicate wire-format label `{label}` at index {index}"
            );
        }
    }
}
