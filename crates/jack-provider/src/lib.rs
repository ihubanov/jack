//! # jack-provider — the model-provider seam
//!
//! Jack talks to models through one trait, [`Provider`], and never sees a
//! provider-specific wire shape. Each adapter (`anthropic-wire`, `openai-compat`, …)
//! owns the translation between its wire format and the wire-neutral types in
//! [`event`], and publishes a [`Quirks`] descriptor describing how it deviates from
//! the vanilla behavior. The core reads the quirks and compensates (plan §5).
//!
//! This crate is the **seam**, not an implementation: at M1 it gains the
//! `anthropic-wire` adapter that speaks to the local gateway via `JACK_BASE_URL` (the legacy
//! `ANTHROPIC_BASE_URL` fallback was removed, #153 class 2).
//!
//! ## Clean-room note
//!
//! Everything here is Jack's own design (§5 names `Provider`, `Event`, and `Quirks` as
//! seams). No type reproduces a specific reference behavior, so nothing here carries a
//! fixture — see `docs/provenance.md`. The *behaviors* an adapter must match are
//! captured later, per request/response, against the running reference CLI.

#![deny(missing_docs)]

mod egress;
mod event;
#[cfg(feature = "live-transport")]
mod live;
mod quirks;
mod turn;
mod wire;

pub use egress::{check_inference, preconnect_notice};
pub use event::{ContentBlock, Event, Message, Request, Role, StopReason, ToolDefinition};
#[cfg(feature = "live-transport")]
pub use live::{RequestTimeouts, ReqwestTransport, DEFAULT_MODEL_TIMEOUT_SECS, MODEL_TIMEOUT_KEYS};
pub use quirks::{Quirks, StreamPlan};
pub use turn::{assemble, AssistantTurn, TurnAssembler, Usage};
pub use wire::{
    base_url_from_env, encode_request, AnthropicWire, SseDecoder, SseStream, Transport, WireRequest,
};

use futures_core::Stream;
use std::pin::Pin;

/// A boxed stream of streamed-turn frames.
///
/// Setup failures surface from [`Provider::stream`] itself; anything that goes wrong
/// mid-stream surfaces as an `Err` item on this stream, so a caller drains it to learn
/// how the turn really ended.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event, ProviderError>> + Send>>;

/// The seam every wire format is normalized behind (plan §5).
///
/// Object-safe: the core holds an `Arc<dyn Provider>` / `Box<dyn Provider>` and calls
/// it without knowing which adapter is in play.
pub trait Provider: Send + Sync {
    /// Stable adapter name, e.g. `"anthropic-wire"` or `"openai-compat"`.
    fn name(&self) -> &str;

    /// This adapter's behavioral deviations. A vanilla Claude-wire adapter reports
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
}
