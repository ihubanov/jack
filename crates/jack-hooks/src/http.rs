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
        let rest =
            match url.strip_prefix("http://") {
                Some(rest) => rest,
                None if url.starts_with("https://") => return Err(
                    "https:// is not supported by the built-in transport (jack-hooks carries no \
                     TLS); supply an HttpTransport that does"
                        .to_string(),
                ),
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
/// Both failures discard the entry and let the turn proceed, in the spec's wording:
/// `Invalid input: expected string, received undefined` for a missing url, `Invalid URL` for a
/// relative one. A relative path is **rejected, not resolved** against anything.
///
/// # Errors
///
/// The spec's reason text, for [`invalid_http_entry`] to wrap.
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

/// The operator-facing line for an entry that will never run, in the spec's form:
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
        Some(HookOutcome::Blocked { reason, hook }) if reason == COMMAND_BLOCK_FALLBACK => {
            HookOutcome::Blocked {
                reason: HTTP_BLOCK_FALLBACK.to_string(),
                hook,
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

#[cfg(test)]
mod tests {
    //! The observed contract points, each pinned without a live server where possible.
    //!
    //! `FakeTransport` records what the runner sent and replays a canned response, which is what
    //! makes status-before-body, case-sensitivity and the fallback reason deterministic. One test
    //! (`std_transport_round_trips_over_a_real_socket`) drives [`StdHttpTransport`] against a
    //! `TcpListener`, so the real client is exercised rather than only the seam.

    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// What the runner sent: `(url, headers, body)`.
    type Sent = (String, BTreeMap<String, String>, String);

    struct FakeTransport {
        reply: Result<HttpReply, String>,
        sent: Mutex<Vec<Sent>>,
    }

    impl FakeTransport {
        fn ok(status: u16, body: &str) -> Self {
            Self {
                reply: Ok(HttpReply {
                    status,
                    body: body.to_string(),
                }),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn err(reason: &str) -> Self {
            Self {
                reply: Err(reason.to_string()),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn last_sent(&self) -> Sent {
            let sent = self.sent.lock().expect("not poisoned");
            sent.last().cloned().expect("the transport was called")
        }
    }

    impl HttpTransport for FakeTransport {
        fn post(
            &self,
            url: &str,
            headers: &BTreeMap<String, String>,
            body: &str,
            _timeout: Duration,
        ) -> Result<HttpReply, String> {
            let entry = (url.to_string(), headers.clone(), body.to_string());
            self.sent.lock().expect("not poisoned").push(entry);
            self.reply.clone()
        }
    }

    fn http_hook(url: Option<&str>, headers: Option<BTreeMap<String, String>>) -> Hook {
        Hook {
            kind: KIND.into(),
            command: None,
            url: url.map(str::to_owned),
            headers,
            prompt: None,
            timeout: Some(10),
            probe_paths: Vec::new(),
            plugin: None,
        }
    }

    fn one(hook: Hook) -> Vec<HookMatcher> {
        vec![HookMatcher {
            matcher: None,
            hooks: vec![hook],
        }]
    }

    fn run(hook: Hook, transport: &FakeTransport) -> Vec<HookOutcome> {
        run_http_hooks(&one(hook), &json!({"tool_name": "Bash"}), transport, None)
    }

    /// §4: `url` is required and must be absolute; both failures DROP the entry and let the turn
    /// proceed, in the spec's wording.
    #[test]
    fn url_is_required_and_must_be_absolute() {
        assert_eq!(
            validate_http_url(None),
            Err("Invalid input: expected string, received undefined".to_string())
        );
        // A relative path is rejected, NOT resolved against anything.
        assert_eq!(
            validate_http_url(Some("/hook")),
            Err("Invalid URL".to_string())
        );
        assert_eq!(
            validate_http_url(Some("not a url")),
            Err("Invalid URL".to_string())
        );
        assert_eq!(
            validate_http_url(Some("http://127.0.0.1:8799/hook")),
            Ok("http://127.0.0.1:8799/hook")
        );

        // A missing/relative url is a SKIP, never a block — even though the canned reply below
        // would have blocked.
        let transport = FakeTransport::ok(200, r#"{"decision":"block"}"#);
        match &run(http_hook(None, None), &transport)[0] {
            HookOutcome::Skipped { reason } => {
                assert!(reason.starts_with("Invalid http hook (url:"), "{reason:?}");
                assert!(reason.ends_with("entry ignored."), "{reason:?}");
            }
            other => panic!("a missing url must be Skipped, got {other:?}"),
        }
        let relative = run(http_hook(Some("/hook"), None), &transport);
        assert_eq!(
            relative[0],
            HookOutcome::Skipped {
                reason: "Invalid http hook (url: Invalid URL); entry ignored.".to_string()
            }
        );
        let sent = transport.sent.lock().expect("not poisoned").len();
        assert_eq!(sent, 0, "an invalid entry must not reach the network");
    }

    /// The exact operator-facing wording the fixture records, character for character.
    #[test]
    fn invalid_entry_messages_match_the_reference_wording() {
        let missing = validate_http_url(None).expect_err("url is required");
        assert_eq!(
            invalid_http_entry("url", &missing),
            concat!(
                "Invalid http hook (url: Invalid input: expected string, received undefined); ",
                "entry ignored."
            )
        );
        let relative = validate_http_url(Some("/hook")).expect_err("relative is rejected");
        assert_eq!(
            invalid_http_entry("url", &relative),
            "Invalid http hook (url: Invalid URL); entry ignored."
        );
    }

    /// §4: the URL is used as-is, `headers` merge verbatim, and the body is the same event object
    /// a command hook receives.
    #[test]
    fn posts_the_event_to_the_url_verbatim_with_configured_headers() {
        let transport = FakeTransport::ok(200, r#"{"decision":"approve"}"#);
        let mut headers = BTreeMap::new();
        headers.insert("X-Jack-Probe".to_string(), "hdr-572".to_string());
        headers.insert("Authorization".to_string(), "Bearer token-573".to_string());
        let url = "http://127.0.0.1:8799/hook?already=1";
        let payload = json!({"session_id": "s", "hook_event_name": "PreToolUse"});
        let outcomes = run_http_hooks(
            &one(http_hook(Some(url), Some(headers))),
            &payload,
            &transport,
            None,
        );
        assert_eq!(outcomes[0], HookOutcome::Approved);

        let (sent_url, sent_headers, sent_body) = transport.last_sent();
        assert_eq!(sent_url, url, "no path appended, no query string added");
        assert_eq!(sent_headers["X-Jack-Probe"], "hdr-572");
        assert_eq!(
            sent_headers["Authorization"], "Bearer token-573",
            "a configured Authorization value arrives intact"
        );
        let back: Value = serde_json::from_str(&sent_body).expect("body is the event JSON");
        assert_eq!(back["hook_event_name"], "PreToolUse");
        assert_eq!(back["session_id"], "s");
    }

    /// §4: the verdict vocabulary is `decision`/`permissionDecision`, NOT `ok`. `{"ok":false}` is
    /// IGNORED and the action proceeds.
    #[test]
    fn ok_is_not_honoured_by_the_http_path() {
        let body = r#"{"ok":false,"reason":"deny me"}"#;
        let transport = FakeTransport::ok(200, body);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &transport)[0],
            HookOutcome::Ok {
                stdout: body.to_string()
            }
        );
        // ... while the same JSON via `decision` does block, proving the arm is reached.
        let blocking = FakeTransport::ok(200, r#"{"decision":"block","reason":"deny me"}"#);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &blocking)[0],
            HookOutcome::Blocked {
                reason: "deny me".into(),
                hook: None,
            }
        );
    }

    /// §4: a block with no reason substitutes the literal `Blocked by hook` — capital `B`, which
    /// is NOT the command kind's lowercase default.
    #[test]
    fn block_without_a_reason_uses_the_capital_fallback() {
        let transport = FakeTransport::ok(200, r#"{"decision":"block"}"#);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &transport)[0],
            HookOutcome::Blocked {
                reason: "Blocked by hook".to_string(),
                hook: None,
            }
        );
        assert_ne!(
            HTTP_BLOCK_FALLBACK, COMMAND_BLOCK_FALLBACK,
            "the two fallbacks are deliberately different strings"
        );
        // An explicit reason passes through untouched, whatever its case.
        let explicit = FakeTransport::ok(200, r#"{"decision":"block","reason":"nope"}"#);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &explicit)[0],
            HookOutcome::Blocked {
                reason: "nope".into(),
                hook: None,
            }
        );
    }

    /// §4: the `decision` enum is CASE-SENSITIVE — `{"decision":"BLOCK"}` is an invalid enum
    /// value, so the action proceeds.
    #[test]
    fn decision_values_are_case_sensitive() {
        for body in [r#"{"decision":"BLOCK"}"#, r#"{"decision":"Approve"}"#] {
            let transport = FakeTransport::ok(200, body);
            assert_eq!(
                run(http_hook(Some("http://x/hook"), None), &transport)[0],
                HookOutcome::Ok {
                    stdout: body.to_string()
                },
                "{body} must not be honoured"
            );
        }
    }

    /// §6: the STATUS is checked before the body. A `{"decision":"block"}` delivered with a 404 or
    /// 500 must NOT block. This inverts the natural implementation order, which is why it has its
    /// own test.
    #[test]
    fn status_is_checked_before_the_body() {
        for status in [404, 500, 302] {
            let transport = FakeTransport::ok(status, r#"{"decision":"block","reason":"X"}"#);
            let outcomes = run(http_hook(Some("http://x/hook"), None), &transport);
            match &outcomes[0] {
                HookOutcome::Failed { reason } => {
                    assert!(reason.contains(&format!("HTTP {status}")), "{reason:?}");
                    assert!(reason.contains("body is not interpreted"), "{reason:?}");
                }
                other => panic!("a {status} must not block, got {other:?}"),
            }
        }
    }

    /// §4: `additionalContext` on a 2xx reaches the model as `ContextAdded`.
    #[test]
    fn additional_context_on_a_2xx_reaches_the_model() {
        let body = r#"{"hookSpecificOutput":{"additionalContext":"Z"}}"#;
        let transport = FakeTransport::ok(200, body);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &transport)[0],
            HookOutcome::ContextAdded { text: "Z".into() }
        );
    }

    /// §4: the nested `permissionDecision: "deny"` form refuses a `PreToolUse` call too, and its
    /// `permissionDecisionReason` is the reason the caller formats into `PreToolUse:Bash hook
    /// error: Y`.
    #[test]
    fn nested_permission_decision_deny_refuses_the_call() {
        let body = concat!(
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","#,
            r#""permissionDecision":"deny","permissionDecisionReason":"Y"}}"#
        );
        let transport = FakeTransport::ok(200, body);
        assert_eq!(
            run(http_hook(Some("http://x/hook"), None), &transport)[0],
            HookOutcome::Blocked {
                reason: "Y".into(),
                hook: None,
            }
        );
    }

    /// §6: a timeout and a transport error are both fail-open, and both name the URL rather than
    /// any header value.
    #[test]
    fn transport_failures_and_timeouts_fail_open() {
        for why in ["operation timed out after 2s", "connection refused"] {
            let transport = FakeTransport::err(why);
            let outcomes = run(
                http_hook(Some("http://127.0.0.1:8799/hook"), None),
                &transport,
            );
            match &outcomes[0] {
                HookOutcome::Failed { reason } => {
                    assert!(reason.contains("fail-open"), "{reason:?}");
                    assert!(reason.contains(why), "{reason:?}");
                }
                other => panic!("a transport error must be Failed (fail-open), got {other:?}"),
            }
        }
    }

    /// §5: the matcher is a kind-independent outer filter, shared verbatim with the command path.
    #[test]
    fn the_matcher_filters_http_hooks_the_same_way() {
        let transport = FakeTransport::ok(200, r#"{"decision":"block"}"#);
        let matchers = vec![HookMatcher {
            matcher: Some("Read".into()),
            hooks: vec![http_hook(Some("http://x/hook"), None)],
        }];
        let bash = run_http_hooks(&matchers, &json!({"tool_name": "Bash"}), &transport, None);
        assert!(bash.is_empty(), "matcher Read must not fire for Bash");
        let read = run_http_hooks(&matchers, &json!({"tool_name": "Read"}), &transport, None);
        assert_eq!(read.len(), 1);
        let sent = transport.sent.lock().expect("not poisoned").len();
        assert_eq!(sent, 1, "the non-matching container must send nothing");
    }

    /// A non-http entry in the same container is left to the command runner, not run here.
    #[test]
    fn non_http_entries_are_not_run_by_the_http_path() {
        let transport = FakeTransport::ok(200, r#"{"decision":"block"}"#);
        let matchers = vec![HookMatcher {
            matcher: None,
            hooks: vec![Hook {
                kind: "command".into(),
                command: Some("exit 0".into()),
                url: None,
                headers: None,
                prompt: None,
                timeout: None,
                probe_paths: Vec::new(),
                plugin: None,
            }],
        }];
        assert!(run_http_hooks(&matchers, &json!({}), &transport, None).is_empty());
    }

    /// The REAL transport, against a loopback listener: proves the client speaks HTTP and that the
    /// verdict holds over a socket, not just in the verdict function.
    #[test]
    fn std_transport_round_trips_over_a_real_socket() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            // A timeout turns a broken client into a failed test, not a hung one.
            sock.set_read_timeout(Some(Duration::from_secs(10)))
                .expect("set read timeout");
            let mut raw = Vec::new();
            let mut buf = [0_u8; 1024];
            loop {
                let n = sock.read(&mut buf).expect("read a request");
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("Content-Length: ")
                            .and_then(|v| v.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break;
                }
            }
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\n\
                  Connection: close\r\n\r\n{\"decision\":\"block\"}",
            )
            .expect("write the canned reply");
        });

        let url = format!("http://{addr}/hook");
        let mut headers = BTreeMap::new();
        headers.insert("X-Jack-Probe".to_string(), "hdr-572".to_string());
        let body = "{\"hook_event_name\":\"PreToolUse\"}";
        let reply = StdHttpTransport::new()
            .post(&url, &headers, body, Duration::from_secs(10))
            .expect("the loopback listener answered");
        handle.join().expect("the listener thread finished");

        assert_eq!(reply.status, 200);
        // End to end: a real POST produced a block, with the capital fallback.
        assert_eq!(
            verdict_from_response(&url, &reply),
            HookOutcome::Blocked {
                reason: "Blocked by hook".to_string(),
                hook: None,
            }
        );
    }

    /// An `https://` URL fails OPEN with a message naming that, instead of silently not firing.
    #[test]
    fn an_https_url_fails_open_instead_of_silently_not_firing() {
        let url = "https://example.invalid/hook";
        let empty = BTreeMap::new();
        let err = StdHttpTransport::new()
            .post(url, &empty, "{}", Duration::from_secs(1))
            .expect_err("no TLS in this crate");
        assert!(err.contains("https://"), "{err:?}");
        let transport = FakeTransport::err(&err);
        assert!(matches!(
            run(http_hook(Some(url), None), &transport)[0],
            HookOutcome::Failed { .. }
        ));
    }

    /// `parse_response` is tolerant: status line only, empty body legal, garbage an error.
    #[test]
    fn parse_response_reads_the_status_and_body_and_rejects_garbage() {
        assert_eq!(
            parse_response(b"HTTP/1.1 204 No Content\r\n\r\n").expect("parsed"),
            HttpReply {
                status: 204,
                body: String::new()
            }
        );
        assert_eq!(
            parse_response(b"HTTP/1.1 200 OK\r\n\r\nhello").expect("parsed"),
            HttpReply {
                status: 200,
                body: "hello".to_string()
            }
        );
        assert!(parse_response(b"not http at all").is_err());
    }

    /// The **fire path** (`HooksConfig::emit`/`emit_with`) dispatches each hook to *its own* kind's
    /// runner in **configured order**, so a mixed `command`+`http` event runs exactly once per hook.
    ///
    /// This pins the two failure modes the split runner invites, both of which are silent:
    ///
    /// 1. **Out-of-order firing.** Running every command then every http would reorder the user's
    ///    hooks, and a guard that depends on running before another would fire after it.
    /// 2. **Double reporting.** `emit` used to be `run_command_hooks`, which reported an `http` hook
    ///    as `Skipped { "not implemented" }` — so asking for both kinds would attach a *false*
    ///    "not implemented" outcome next to the real verdict: two outcomes for one hook.
    ///
    /// The configured order is `command → http → command`, and the three outcomes are distinct, so
    /// the assertion reads the order directly rather than inferring it from a count.
    #[test]
    fn emit_interleaves_command_and_http_in_configured_order() {
        let cfg: crate::HooksConfig = serde_json::from_value(json!({
            "PreToolUse": [{ "matcher": "Bash", "hooks": [
                { "type": "command", "command": "echo first", "timeout": 10 },
                { "type": "http", "url": "http://127.0.0.1:8799/hook", "timeout": 10 },
                { "type": "command", "command": "echo third", "timeout": 10 }
            ]}]
        }))
        .expect("config parses");

        // The http hook approves, so its outcome cannot be confused with either command's `Ok`.
        let transport = FakeTransport::ok(200, r#"{"decision":"approve"}"#);
        let outcomes = cfg.emit_with(
            crate::PRE_TOOL_USE,
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            &std::env::temp_dir(),
            &transport,
        );

        assert!(
            matches!(&outcomes[0], HookOutcome::Ok { stdout } if stdout.trim() == "first"),
            "the first command hook must run first, got {:?}",
            outcomes[0]
        );
        assert_eq!(
            outcomes[1],
            HookOutcome::Approved,
            "the http hook must run second, between the two commands"
        );
        assert!(
            matches!(&outcomes[2], HookOutcome::Ok { stdout } if stdout.trim() == "third"),
            "the last command hook must run last, got {:?}",
            outcomes[2]
        );
        assert_eq!(
            outcomes.len(),
            3,
            "one outcome per configured hook — an http hook must not also collect a \
             'not implemented' skip: {outcomes:?}"
        );
        assert!(
            !outcomes
                .iter()
                .any(|o| matches!(o, HookOutcome::Skipped { .. })),
            "http now runs; no outcome here may be Skipped: {outcomes:?}"
        );
        assert_eq!(
            transport.sent.lock().expect("not poisoned").len(),
            1,
            "the http hook must be POSTed exactly once"
        );
    }
}
