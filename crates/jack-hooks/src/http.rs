//! The **`http` hook kind** (#572 §5) — spec `docs/spec/hooks/hook-kinds.md` §4/§6.
//!
//! A `type: "http"` entry has no child process: the CLI **POSTs the event payload** to a configured
//! absolute `url` and reads a JSON verdict from the response **body**. Everything here is written
//! from the observed contract (`conformance/fixtures/hooks/hook-kinds-http.json`), and the three
//! properties that are easy to get backwards each have their own test:
//!
//! 1. **Status is checked BEFORE the body.** A `{"decision":"block"}` delivered with a `404` or
//!    `500` must **not** block — the action proceeds (§6). So a non-2xx reply is
//!    [`HookOutcome::Failed`], and the body is never interpreted.
//! 2. **The verdict vocabulary is `command`'s, not `prompt`'s.** `decision` / nested
//!    `permissionDecision` / `additionalContext`, via the existing [`crate::interpret_control`]. A
//!    body of `{"ok":false}` is **ignored** — the action proceeds (§4). This module deliberately
//!    does not parse `ok`.
//! 3. **The block fallback is `Blocked by hook`** (capital `B`), which is *not* the string
//!    [`crate::interpret_control`] substitutes for the command kind (`blocked by hook`, lowercase).
//!    The command kind's spelling is not this lane's to move, so the substitution happens here, for
//!    http only.
//!
//! Everything else is fail-open (§6): a missing/relative `url`, a transport error, a non-2xx
//! status, a non-JSON body and a timeout all let the action proceed. Only an explicit negative
//! verdict blocks.
//!
//! ## The transport seam
//!
//! [`HttpTransport`] is the one thing a caller supplies — `(url, headers, body, timeout) ->
//! status + body`. The kind's validation and verdict logic live here and are tested against a fake
//! transport, which is how status-before-body, case-sensitivity and the fallback reason stay
//! deterministic without a live server. [`StdHttpTransport`] is the built-in implementation: a
//! plain `HTTP/1.1` POST over `std::net`, so this crate keeps its dependency-light promise (no
//! `reqwest`, no `hyper`) while the hook genuinely runs.
//!
//! **Sync/async — the genuinely hard point, resolved explicitly.** Hooks fire on the turn's
//! synchronous path (`run_command_hooks` takes a `&Path`, it is not `async`), so
//! [`HttpTransport`] is a **synchronous** trait. `jack-provider` already faces this exact problem
//! and answers it the same way: its `Transport` trait (`crates/jack-provider/src/wire.rs:610`) is
//! a sync `send`, and `ReqwestTransport` (`crates/jack-provider/src/live.rs`) — which wraps the
//! **async** `reqwest` — makes it sync by owning **one** tokio runtime and `block_on`-ing inside
//! that runtime (#325: one runtime for the transport's life, because hyper drives a pooled
//! connection from the task that dispatched it). That is the pattern reused here: a sync trait
//! plus an implementation that hides the asyncness, never an `async fn` in a sync path and never a
//! second runtime spun up per request.
//!
//! Two consequences, both deliberate:
//!
//! - **[`StdHttpTransport`] needs no async runtime at all.** It is a blocking `TcpStream` POST
//!   bounded by the configured timeout, so `jack-hooks` keeps its "serde only" dependency promise
//!   (this crate has no `reqwest`, no `hyper`, no `tokio`, and cannot gain them for a hook).
//! - **A reqwest-backed hook transport is additive, not a third abstraction.** A caller that wants
//!   one implements this one-method trait and `block_on`s exactly as `ReqwestTransport` does — so
//!   there is no new client to learn and no second way to do HTTP in the tree.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

use crate::{matcher_matches, Hook, HookMatcher, HookOutcome};

/// The `type` string this module implements. Named once so `lib.rs` compares against it rather
/// than repeating a literal in the validation arm.
pub const KIND: &str = "http";

/// The fallback denial text the observed http kind substitutes when a block carries no `reason`
/// (§4). Capital `B` — deliberately **not** [`crate::interpret_control`]'s lowercase command
/// default.
pub const HTTP_BLOCK_FALLBACK: &str = "Blocked by hook";

/// The `reason` [`crate::interpret_control`] substitutes for a bare `{"decision":"block"}` on the
/// command path. Named here so the http substitution is a comparison against a value, not a magic
/// string that could silently drift with the command kind's text.
const COMMAND_BLOCK_FALLBACK: &str = "blocked by hook";

/// The default per-hook deadline. The fixture records only an explicit `timeout: 2`, so this
/// mirrors the command kind's default rather than inventing a number: a **declared** choice, not a
/// measurement.
const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// One HTTP response, reduced to the two things the verdict depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    /// The response status code. Checked **before** [`Self::body`] is interpreted (§6).
    pub status: u16,
    /// The response body, read as text. Only meaningful on a 2xx.
    pub body: String,
}
