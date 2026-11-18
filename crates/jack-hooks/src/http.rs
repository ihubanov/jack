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

/// The HTTP seam a caller supplies: POST `body` to `url` with `headers`, bounded by `timeout`.
///
/// Implementations must be `Send + Sync` because a hook emitter is shared across the turn and its
/// sub-agents. `Err` means "the request did not produce a response" (connect failure, DNS, timeout)
/// and is treated as fail-open by [`run_http_hooks`] — a missing verdict is **allow**, never deny
/// (§6).
pub trait HttpTransport: Send + Sync {
    /// POST `body` to `url`, merging `headers` verbatim, and return the status and body text.
    ///
    /// # Errors
    ///
    /// A human-readable reason the request produced no response. Never a verdict.
    fn post(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
        timeout: Duration,
    ) -> Result<HttpReply, String>;
}

/// The built-in transport: a blocking `HTTP/1.1` POST over `std::net`.
///
/// Sends `Connection: close` so the response is delimited by EOF and can be read without a chunked
/// parser, and bounds connect/read/write individually by the same timeout. It supports `http://`
/// only — `https://` needs TLS, which this dependency-light crate does not carry; such a URL
/// fails **open** with a message naming that, rather than silently not firing.
#[derive(Debug, Clone, Copy, Default)]
pub struct StdHttpTransport;

impl StdHttpTransport {
    /// A transport. Stateless, so constructing one per event is free.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl HttpTransport for StdHttpTransport {
    fn post(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
        timeout: Duration,
    ) -> Result<HttpReply, String> {
        let rest = match url.strip_prefix("http://") {
            Some(rest) => rest,
            None if url.starts_with("https://") => {
                return Err(
                    "https:// is not supported by the built-in transport (jack-hooks carries no \
                     TLS); supply an HttpTransport that does"
                        .to_string(),
                )
            }
            None => return Err(format!("not an absolute http URL: {url}")),
        };
        // The configured URL is used AS-IS (§4: no path appended, no query string added). This
        // split only separates the authority from the request target; nothing is rewritten.
        let (authority, target) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let addr = if authority.contains(':') {
            authority.to_string()
        } else {
            format!("{authority}:80")
        };
        let addrs: Vec<_> = addr
            .to_socket_addrs()
            .map_err(|e| format!("could not resolve {authority}: {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!("could not resolve {authority}: no addresses"));
        }

        let mut stream = None;
        let mut last_err = String::new();
        for candidate in &addrs {
            match TcpStream::connect_timeout(candidate, timeout) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = format!("connect to {candidate} failed: {e}"),
            }
        }
        let Some(mut stream) = stream else {
            return Err(last_err);
        };
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| format!("set read timeout: {e}"))?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| format!("set write timeout: {e}"))?;

        // `Content-Type: application/json`, then the configured map VERBATIM (§4) — a configured
        // `Authorization` value must arrive intact, so nothing is filtered or normalised here.
        let mut request = format!(
            "POST {target} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(body);

        stream
            .write_all(request.as_bytes())
            .map_err(|e| format!("write failed: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("read failed: {e}"))?;
        parse_response(&raw)
    }
}

/// Split a raw HTTP/1.x response into `(status, body)`.
///
/// Tolerant on purpose: the status line is all that is required, and a response with no body is a
/// legitimate `(status, "")` rather than an error. A completely unparseable response is an error,
/// which [`run_http_hooks`] turns into a fail-open `Failed`.
fn parse_response(raw: &[u8]) -> Result<HttpReply, String> {
    let raw_text = String::from_utf8_lossy(raw);
    let text: &str = &raw_text;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "malformed HTTP response: no status line".to_string())?;
    Ok(HttpReply {
        status,
        body: body.to_string(),
    })
}

/// Validate an entry's `url` (§4): **required** and **absolute**.
///
/// Both failures discard the entry and let the turn proceed, with the reference's wording:
/// `Invalid input: expected string, received undefined` for a missing url, `Invalid URL` for a
/// relative one. A relative path is **rejected, not resolved** against anything.
///
/// # Errors
///
/// The reference's reason text, for [`invalid_http_entry`] to wrap.
pub fn validate_http_url(url: Option<&str>) -> Result<&str, String> {
    let Some(url) = url else {
        return Err("Invalid input: expected string, received undefined".to_string());
    };
    let absolute = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'));
    if absolute {
        Ok(url)
    } else {
        Err("Invalid URL".to_string())
    }
}

/// The operator-facing line for an entry that will never run, in the reference's form:
/// `Invalid http hook (<field>: <reason>); entry ignored.`
#[must_use]
pub fn invalid_http_entry(field: &str, reason: &str) -> String {
    format!("Invalid http hook ({field}: {reason}); entry ignored.")
}

/// Turn one HTTP response into a [`HookOutcome`] — **status first, body second** (§6).
///
/// A non-2xx is [`HookOutcome::Failed`] naming the status and the URL, and the body is **not**
/// looked at: a `{"decision":"block"}` delivered with a `404`/`500` does **not** block. On a 2xx
/// the body is interpreted by [`crate::interpret_control`] (the `command` vocabulary), with the
/// capital [`HTTP_BLOCK_FALLBACK`] substituted for a block that carried no reason. Anything
/// unparseable or unrecognised is [`HookOutcome::Ok`] — fail-open.
#[must_use]
pub fn verdict_from_response(url: &str, reply: &HttpReply) -> HookOutcome {
    if !(200..300).contains(&reply.status) {
        return HookOutcome::Failed {
            reason: format!(
                "HTTP {} from {url} (fail-open: the body is not interpreted)",
                reply.status
            ),
        };
    }
    match crate::interpret_control(&reply.body) {
        // §4: a bare `{"decision":"block"}` still blocks, and the model-visible text is the literal
        // `Blocked by hook`. `interpret_control` has already collapsed "no reason" into the command
        // kind's lowercase default, so that exact value is what gets replaced — the command path's
        // text itself is untouched.
        Some(HookOutcome::Blocked { reason }) if reason == COMMAND_BLOCK_FALLBACK => {
            HookOutcome::Blocked {
                reason: HTTP_BLOCK_FALLBACK.to_string(),
            }
        }
        Some(outcome) => outcome,
        // A 2xx with no verdict (including `{"ok":false}`, which this kind does NOT understand —
        // §4) leaves the action alone.
        None => HookOutcome::Ok {
            stdout: reply.body.clone(),
        },
    }
}

/// Run a single http entry, applying the configured `timeout`.
///
/// Public because the event walk in [`crate::HooksConfig::emit_with`] dispatches **per hook**, in
/// configured order, so a kind's own runner must be reachable on its own. [`run_http_hooks`] is the
/// batch form, for callers that only want the http entries of one event.
///
/// The timeout is an optional override so a test can drive the deadline without waiting on a
/// production-length one — the same parameterisation the command path uses.
#[must_use]
pub fn run_http_hook(
    hook: &Hook,
    payload: &Value,
    transport: &dyn HttpTransport,
    timeout_override: Option<Duration>,
) -> HookOutcome {
    let url = match validate_http_url(hook.url.as_deref()) {
        Ok(url) => url,
        Err(reason) => {
            return HookOutcome::Skipped {
                reason: invalid_http_entry("url", &reason),
            }
        }
    };
    // §4: the body is the SAME event object a command hook receives on stdin. `serde_json` cannot
    // fail on an in-memory `Value`, but the command path already falls back to `{}` rather than
    // unwrapping, so this keeps the same posture.
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let headers = hook.headers.clone().unwrap_or_default();
    let secs = hook.timeout.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let timeout = timeout_override.unwrap_or_else(|| Duration::from_secs(secs));
    let reply = transport.post(url, &headers, &body, timeout);
    match reply {
        Ok(reply) => verdict_from_response(url, &reply),
        // §6: a network failure is fail-open. The reason names the URL, never a header value.
        Err(reason) => HookOutcome::Failed {
            reason: format!("HTTP request to {url} failed: {reason} (fail-open: continuing)"),
        },
    }
}

/// Run the **http** hooks of an event: POST `payload` to each matching entry's `url`, fail-open.
///
/// The matcher container is the **same, kind-independent outer filter** as the command path (§5),
/// so this shares [`matcher_matches`] verbatim rather than re-deriving it: an absent matcher and
/// `"*"` match every tool, an exact `|`-separated tool name matches that tool.
///
/// Only an explicit negative verdict blocks. An entry whose `url` is missing or relative is
/// [`HookOutcome::Skipped`] and is also named once at config load by
/// [`crate::HooksConfig::inert_hooks`] (§5); a transport error, a non-2xx status and a timeout are
/// [`HookOutcome::Failed`] (§6).
#[must_use]
pub fn run_http_hooks(
    matchers: &[HookMatcher],
    payload: &Value,
    transport: &dyn HttpTransport,
    timeout_override: Option<Duration>,
) -> Vec<HookOutcome> {
    let mut out = Vec::new();
    let tool = payload.get("tool_name").and_then(Value::as_str);
    for matcher in matchers {
        if !matcher_matches(matcher.matcher.as_deref(), tool) {
            continue;
        }
        for hook in &matcher.hooks {
            if hook.kind != KIND {
                continue;
            }
            out.push(run_http_hook(hook, payload, transport, timeout_override));
        }
    }
    out
}
