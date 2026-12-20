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
pub mod diag;
pub mod effort;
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
    base_url_from_env, encode_request, encode_request_knobs_pinned, resolve_run_thinking,
    AnthropicWire, ReplayTransport, SseDecoder, SseStream, Transport, WireRequest, THINKING_KEYS,
};

/// Escape the three characters that let text forge or close a frame tag (`#662` item 5, the
/// `#665` rule).
///
/// One pass, `&` first so an already-escaped entity cannot decode back into a delimiter. A
/// body that quotes `<tool_output>` or its closing tag stays visible text instead of ending
/// the frame early; ordinary text passes through byte-identical.
///
/// Lives in this crate rather than in `jack-core` so that `jack-tools` — which `jack-core`
/// depends on, and which cannot name `jack_core` without a cycle — can reach the SAME
/// function at `jack_core::hooks::escape_frame_tags` (re-exported there, #662 item 5).
#[must_use]
pub fn escape_frame_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Escape a value interpolated into a **quoted attribute** (`skill="…"`, `agent="…"`,
/// `identity="…"`) — `#662` item 5 (c3) and the `#378` LOW residual.
///
/// [`escape_frame_tags`] alone is not enough here: a `"` closes the attribute and a newline
/// starts a new line the model reads as prose, so an ordinary name could still break out of
/// the tag. This adds the two quote forms and the line breaks to the same one-pass escape.
/// A plain name (`helper`, `Explore`) contains none of them and comes back byte-identical.
#[must_use]
pub fn escape_frame_attribute(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            other => out.push(other),
        }
    }
    out
}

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
    build_provider_with_knobs(name, base_url, transport, thinking, None)
}

/// [`build_provider_with_thinking`] with the run's **sampling overrides** pinned as well (#808).
///
/// Both adapters receive it, and each writes only what its wire defines, so a caller pins one
/// [`Sampling`] regardless of the adapter it selects.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] for an unknown adapter name.
pub fn build_provider_with_knobs(
    name: &str,
    base_url: impl Into<String>,
    transport: Box<dyn Transport>,
    thinking: Option<&'static str>,
    sampling: Option<Sampling>,
) -> Result<Box<dyn Provider>, ProviderError> {
    let base_url = base_url.into();
    match name {
        ADAPTER_ANTHROPIC => Ok(Box::new(
            AnthropicWire::with_transport(base_url, transport)
                .with_thinking(thinking)
                .with_sampling(sampling),
        )),
        ADAPTER_OPENAI => Ok(Box::new(
            OpenAiCompat::with_transport(base_url, transport)
                .with_thinking(thinking)
                .with_sampling(sampling),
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
    /// #822: send **no** effort hint at all for this call, the run-wide `JACK_REASONING_EFFORT`
    /// override included.
    ///
    /// The one-shot repair after a backend rejected an effort value sets this so its retry carries
    /// no hint rather than the value that just failed. `false` is the old behaviour, so every
    /// existing caller is unchanged.
    pub suppress_effort: bool,
    /// #843: a per-call **request id**, emitted as the `x-request-id` header so a retry of an
    /// otherwise identical request is a DIFFERENT request on the wire.
    ///
    /// It exists for the empty-stream fault. The endpoint answered a stream that ended before a
    /// stop reason carrying no content, and the retry then re-sent a byte-identical request — which
    /// a gateway that keyed anything on the request (dedupe, a cached empty body, a sticky upstream
    /// pod) answers with the same empty stream. A fresh id per retry removes that possibility, and
    /// it is the cheapest change that makes the retried input differ without touching the prompt.
    ///
    /// `None` emits no header, so every caller that does not set it is byte-identical.
    pub request_id: Option<u64>,
}

impl CallOptions {
    /// No overrides — the wire is exactly what it would have been without this type.
    pub const NONE: Self = Self {
        thinking: None,
        temperature_tenths: None,
        effort: None,
        suppress_effort: false,
        request_id: None,
    };

    /// A side call that runs at `temperature_tenths` with `thinking` set explicitly, and no
    /// per-call effort hint.
    #[must_use]
    pub const fn side(thinking: &'static str, temperature_tenths: u32) -> Self {
        Self {
            thinking: Some(thinking),
            temperature_tenths: Some(temperature_tenths),
            effort: None,
            suppress_effort: false,
            request_id: None,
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
            suppress_effort: false,
            request_id: None,
        }
    }

    /// The temperature as the decimal a wire writes, or `None`.
    #[must_use]
    pub fn temperature(self) -> Option<f64> {
        self.temperature_tenths
            .map(|tenths| f64::from(tenths) / 10.0)
    }

    /// #843: the options that decide the request **BODY**, with the header-only `request_id`
    /// stripped.
    ///
    /// The adapters branch on `options == CallOptions::NONE` to pick the unchanged encoder, and
    /// that is exactly what an ordinary turn must keep taking: `None` here leaves it, while the env
    /// thinking path and the sampling pinning stay intact. A retry that only carries a fresh id is
    /// therefore still byte-identical in its body — the id belongs to the header list, not the JSON.
    #[must_use]
    pub const fn body_key(self) -> Self {
        Self {
            request_id: None,
            ..self
        }
    }
}

/// The env names for the **run's** sampling overrides (#808).
///
/// These exist so a benchmark A/B can make Jack's arm send the same numbers as the comparison run.
/// Without them Jack sends none of these fields, so the arms differ in sampling as well as in
/// harness, and any score difference mixes the two.
pub const SAMPLING_KEYS: &[&str] = &[
    "JACK_TEMPERATURE",
    "JACK_TOP_P",
    "JACK_TOP_K",
    "JACK_MIN_P",
    "JACK_PRESENCE_PENALTY",
    "JACK_REASONING_EFFORT",
];

/// The settings key holding the same overrides as one object, under `model.sampling`.
pub const SAMPLING_SETTINGS_KEY: &str = "sampling";

/// **Run-wide sampling overrides** (#808), pinned on an adapter for the whole run.
///
/// Every field is optional and `None` means "send nothing", so a run that sets nothing is
/// byte-identical to the wire before this type existed. That is the acceptance criterion, and the
/// reason this is a separate struct rather than more fields on [`CallOptions`]: `CallOptions` is
/// *per call* and wins for its own call, while this is a property of the run.
///
/// The fields are not all portable, so the type knows which wire gets which:
/// [`Self::openai_fields`] emits all six (a vLLM/OpenAI-compatible gateway accepts them, including
/// the non-standard `top_k` and `min_p`), and [`Self::messages_fields`] emits only the three the
/// Messages API defines. Sending `top_k` to the Messages path is an unknown field there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sampling {
    /// The sampling temperature.
    pub temperature: Option<f64>,
    /// Nucleus sampling mass.
    pub top_p: Option<f64>,
    /// Top-k cutoff (OpenAI-compatible wires only, not a Messages field).
    pub top_k: Option<u32>,
    /// Minimum probability floor (OpenAI-compatible wires only, not a Messages field).
    pub min_p: Option<f64>,
    /// Presence penalty.
    pub presence_penalty: Option<f64>,
    /// The reasoning-effort level name.
    pub reasoning_effort: Option<String>,
}

impl Sampling {
    /// No overrides at all.
    pub const NONE: Self = Self {
        temperature: None,
        top_p: None,
        top_k: None,
        min_p: None,
        presence_penalty: None,
        reasoning_effort: None,
    };

    /// True when no field is set, so the wire must carry nothing.
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    /// Resolve the overrides from a value **lookup** (env or settings), returning the sampling to
    /// use plus the warnings an unparseable value earns.
    ///
    /// The lookup is a closure rather than a read so the resolution is testable without mutating
    /// process state, and so the caller decides the precedence.
    ///
    /// A value that does not parse is **dropped with a warning**, never guessed at: a typo'd
    /// `JACK_TOP_P=0,9` would otherwise be silently absent (an arm that looks configured and is
    /// not) or, worse, parse as a different number than intended.
    #[must_use]
    pub fn resolve(lookup: impl Fn(&str) -> Option<String>) -> (Option<Self>, Vec<String>) {
        let mut warnings = Vec::new();
        let mut sampling = Self::NONE;

        fn number(
            lookup: &impl Fn(&str) -> Option<String>,
            key: &str,
            slot: &mut Option<f64>,
            warnings: &mut Vec<String>,
        ) {
            if let Some(found) = lookup(key) {
                let trimmed = found.trim();
                if !trimmed.is_empty() {
                    match trimmed.parse::<f64>() {
                        Ok(value) => *slot = Some(value),
                        Err(_) => warnings.push(format!(
                            "warning: {key}=`{trimmed}` is not a number; that override is IGNORED \
                             and the field will not be sent."
                        )),
                    }
                }
            }
        }

        number(
            &lookup,
            "JACK_TEMPERATURE",
            &mut sampling.temperature,
            &mut warnings,
        );
        number(&lookup, "JACK_TOP_P", &mut sampling.top_p, &mut warnings);
        number(&lookup, "JACK_MIN_P", &mut sampling.min_p, &mut warnings);
        number(
            &lookup,
            "JACK_PRESENCE_PENALTY",
            &mut sampling.presence_penalty,
            &mut warnings,
        );

        if let Some(found) = lookup("JACK_TOP_K") {
            let trimmed = found.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u32>() {
                    Ok(value) => sampling.top_k = Some(value),
                    Err(_) => warnings.push(
                        "warning: JACK_TOP_K is not a whole number; that override is IGNORED and \
                         the field will not be sent."
                            .to_string(),
                    ),
                }
            }
        }

        if let Some(found) = lookup("JACK_REASONING_EFFORT") {
            let trimmed = found.trim();
            if !trimmed.is_empty() {
                sampling.reasoning_effort = Some(trimmed.to_string());
            }
        }

        ((!sampling.is_none()).then_some(sampling), warnings)
    }

    /// The fields to put in an **OpenAI-compatible** body: all six, so `top_k` and `min_p` ride the
    /// wire's top level where vLLM reads them.
    ///
    /// `reasoning_effort` goes top-level here, not through `chat_template_kwargs`: that object is
    /// the per-call *hint* (#640), and a run-wide override has to name the field the comparison
    /// run's harness sends.
    #[must_use]
    pub fn openai_fields(&self) -> Vec<(&'static str, serde_json::Value)> {
        let mut out = Vec::new();
        if let Some(v) = self.temperature {
            out.push(("temperature", serde_json::json!(v)));
        }
        if let Some(v) = self.top_p {
            out.push(("top_p", serde_json::json!(v)));
        }
        if let Some(v) = self.top_k {
            out.push(("top_k", serde_json::json!(v)));
        }
        if let Some(v) = self.min_p {
            out.push(("min_p", serde_json::json!(v)));
        }
        if let Some(v) = self.presence_penalty {
            out.push(("presence_penalty", serde_json::json!(v)));
        }
        if let Some(v) = &self.reasoning_effort {
            out.push(("reasoning_effort", serde_json::json!(v)));
        }
        out
    }

    /// The fields to put in a **Messages** body: only the three that API defines.
    ///
    /// `top_k` and `min_p` are dropped here by design: they are vLLM/OpenAI-compatible extensions,
    /// and an unknown field on this path is a 400.
    #[must_use]
    pub fn messages_fields(&self) -> Vec<(&'static str, serde_json::Value)> {
        let mut out = Vec::new();
        if let Some(v) = self.temperature {
            out.push(("temperature", serde_json::json!(v)));
        }
        if let Some(v) = self.top_p {
            out.push(("top_p", serde_json::json!(v)));
        }
        if let Some(v) = &self.reasoning_effort {
            out.push(("reasoning_effort", serde_json::json!(v)));
        }
        out
    }

    /// The one-line report `--debug` writes, so a trial can prove what it sent.
    #[must_use]
    pub fn debug_line(&self) -> String {
        fn show<T: std::fmt::Display>(value: &Option<T>) -> String {
            value
                .as_ref()
                .map_or_else(|| "-".into(), ToString::to_string)
        }
        format!(
            "sampling: temperature={} top_p={} top_k={} min_p={} presence_penalty={} \
             reasoning_effort={}",
            show(&self.temperature),
            show(&self.top_p),
            show(&self.top_k),
            show(&self.min_p),
            show(&self.presence_penalty),
            self.reasoning_effort.as_deref().unwrap_or("-"),
        )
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

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        }
    }

    /// #808: nothing configured means NO sampling, which is what keeps the wire unchanged.
    #[test]
    fn sampling_absent_from_both_sources_is_none() {
        let (sampling, warnings) = Sampling::resolve(lookup(&[]));
        assert!(sampling.is_none(), "nothing set -> no overrides");
        assert!(warnings.is_empty());
    }

    /// #808: every value parses into its own slot.
    #[test]
    fn sampling_resolves_every_override() {
        let pairs = [
            ("JACK_TEMPERATURE", "1.0"),
            ("JACK_TOP_P", "0.95"),
            ("JACK_TOP_K", "20"),
            ("JACK_MIN_P", "0.05"),
            ("JACK_PRESENCE_PENALTY", "0.1"),
            ("JACK_REASONING_EFFORT", "high"),
        ];
        let (sampling, warnings) = Sampling::resolve(lookup(&pairs));
        let sampling = sampling.expect("all six resolved");
        assert_eq!(sampling.temperature, Some(1.0));
        assert_eq!(sampling.top_p, Some(0.95));
        assert_eq!(sampling.top_k, Some(20));
        assert_eq!(sampling.min_p, Some(0.05));
        assert_eq!(sampling.presence_penalty, Some(0.1));
        assert_eq!(sampling.reasoning_effort.as_deref(), Some("high"));
        assert!(warnings.is_empty(), "clean values warn about nothing");
    }

    /// #808: a value that does not parse is DROPPED and named, never guessed at — an arm that
    /// silently loses a knob looks configured and is not.
    #[test]
    fn sampling_drops_an_unparseable_value_and_warns() {
        let pairs = [
            ("JACK_TOP_P", "0,9"),
            ("JACK_TOP_K", "twenty"),
            ("JACK_TEMPERATURE", "0.7"),
        ];
        let (sampling, warnings) = Sampling::resolve(lookup(&pairs));
        let sampling = sampling.expect("the one good value still resolves");
        assert_eq!(sampling.temperature, Some(0.7));
        assert_eq!(
            sampling.top_p, None,
            "a comma decimal must not be guessed at"
        );
        assert_eq!(sampling.top_k, None);
        assert_eq!(warnings.len(), 2, "each bad value is named: {warnings:?}");
        assert!(warnings
            .iter()
            .all(|warning| warning.starts_with("warning:")));
    }

    /// #808: whitespace and empty values count as unset, so an `export JACK_TOP_P=` in a harness
    /// does not become a zero.
    #[test]
    fn sampling_ignores_blank_values() {
        let pairs = [("JACK_TEMPERATURE", "   "), ("JACK_TOP_P", "")];
        let (sampling, warnings) = Sampling::resolve(lookup(&pairs));
        assert!(sampling.is_none());
        assert!(warnings.is_empty());
    }

    /// #808: a settings value outranks the env, which is the precedence `run_sampling` composes.
    #[test]
    fn sampling_prefers_the_settings_value_over_the_env() {
        // `run_sampling` feeds settings first and only calls the env on a miss, so the composed
        // lookup is what this pins: the first source wins.
        // `resolve` asks by ENV name; `run_sampling` translates to the settings key. Mirror that.
        let settings = [("temperature", "0.2")];
        let composed = |env_key: &str| {
            let settings_key = match env_key {
                "JACK_TEMPERATURE" => "temperature",
                "JACK_TOP_P" => "top_p",
                _ => return None,
            };
            settings
                .iter()
                .find(|(name, _)| *name == settings_key)
                .map(|(_, value)| (*value).to_string())
                .or_else(|| (settings_key == "top_p").then(|| "0.9".to_string()))
        };
        let (sampling, _) = Sampling::resolve(composed);
        let sampling = sampling.expect("both fields resolve");
        assert_eq!(sampling.temperature, Some(0.2));
        assert_eq!(
            sampling.top_p,
            Some(0.9),
            "the env fills what settings omit"
        );
    }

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
