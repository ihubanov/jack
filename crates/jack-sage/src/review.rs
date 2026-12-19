//! The **operator review surface** for memories the SAGE memory gate holds (#436 S2).
//!
//! # Where the routes come from
//!
//! Confirmed against the node source at `l33tdawg/sage@96c29752` (v11.23.23, the pin when these
//! routes were wired; the bundle now ships v11.25.4), not invented: the node registers these three
//! routes in its dashboard router
//! next to the dashboard's other memory reads —
//!
//! * `GET  /v1/dashboard/memory/review-queue?limit=N[&cursor=…]` — held rows, each with the
//!   memory's content and the verdict that held it (`reason`, `p_yes`, `held_at`);
//! * `GET  /v1/dashboard/memory/{id}/judgements` — the gate's stored verdicts for one memory;
//! * `POST /v1/dashboard/memory/{id}/review` — `{"decision":"accept"|"reject","note":"…"}`; the
//!   node applies the decision, with fresh built-in checks, on its next voter tick.
//!
//! # Why the request looks like a browser
//!
//! The routes are **operator-only**. On an unencrypted personal node the node's operator surface
//! is, by its own contract, the *same-machine, same-origin loopback browser*: `authMiddleware`
//! admits a local request when the dashboard is unencrypted, and `isCEREBRUMOperatorRequest` /
//! `isLoopbackCEREBRUMBrowserRequest` require the browser shape (`Origin` matching the request
//! `Host`, plus `Sec-Fetch-Site`) — an unsigned CLI-shaped request is deliberately NOT an
//! operator. Jack runs the node itself on loopback, so it presents exactly that locally: the same
//! headers the dashboard SPA sends, no cookie and no agent identity. This is the node's own
//! operator route, used as its own dashboard uses it — not a side channel.
//!
//! An **encrypted** node needs a dashboard session cookie instead, and Jack has none. That is
//! reported loudly as an HTTP 401 rather than folded into an empty queue: a held memory must
//! never look like no memory (#436's own rule).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::SageError;
use crate::http;

/// The review-queue read route (`GET`).
pub const REVIEW_QUEUE_PATH: &str = "/v1/dashboard/memory/review-queue";
/// The per-memory decision route (`POST /v1/dashboard/memory/{id}/review`).
pub const REVIEW_ROUTE: &str = "/v1/dashboard/memory";
/// The path segment appended to [`REVIEW_ROUTE`] for a decision.
pub const REVIEW_SEGMENT: &str = "review";
/// The node's own clamp on one queue page (`reviewQueueMaxVisible`).
pub const REVIEW_MAX_VISIBLE: usize = 200;
/// The default page size Jack asks for (the node defaults to 50; we ask explicitly).
pub const REVIEW_DEFAULT_LIMIT: usize = 50;
/// The deadline one review round-trip gets. Typed into a live TUI, a wedged node must not hold
/// the composer for the recall path's 60 s.
pub const REVIEW_TIMEOUT: Duration = Duration::from_secs(3);

/// The reason the node stores for a memory its local judge could **not judge at all** (#503): the
/// judge model was still loading (or unavailable), so the gate recorded an abstaining hold with
/// this exact reason instead of a verdict. Unlike a scored hold (`held for review: … (p=0.66)`),
/// this row was never judged, and the node does not re-ask the judge for it.
pub const UNJUDGED_HOLD_REASON: &str = "held for review: judge unavailable";

/// Whether a held row's reason means the judge never ran (#503).
///
/// Two spellings reach the receipt: the node's stored reason ([`UNJUDGED_HOLD_REASON`]) and the
/// startup probe's synthetic `judge unavailable: HTTP …`. A scored abstain carries a different
/// reason (`… lasting-memory uncertain (p=…)`), so the two kinds of hold stay distinguishable.
#[must_use]
pub fn is_unjudged_hold(reason: &str) -> bool {
    let reason = reason.trim();
    reason.starts_with(UNJUDGED_HOLD_REASON) || reason.starts_with("judge unavailable")
}

/// What the node reports about the gate itself (`gate` on the queue response).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GateStatus {
    /// Whether the memory gate is on for this node.
    #[serde(default)]
    pub enabled: bool,
    /// The verdict-cache namespace the node is judging under.
    #[serde(default)]
    pub judge_version: String,
    /// How many *lasting* judges are wired. Zero while `enabled` would mean every write is held.
    #[serde(default)]
    pub judges: usize,
    /// How many evidence judges are wired (every one must agree).
    #[serde(default)]
    pub evidence_judges: usize,
    /// Domain prefixes the gate judges; empty means every domain.
    #[serde(default)]
    pub include_domains: Vec<String>,
    /// Domain prefixes the gate never judges.
    #[serde(default)]
    pub exempt_domains: Vec<String>,
}

/// One memory waiting for the operator's decision (`items[]` on the queue response).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeldItem {
    /// The memory id the decision is addressed to.
    #[serde(default)]
    pub memory_id: String,
    /// The record's domain.
    #[serde(default)]
    pub domain_tag: String,
    /// The memory tier (`fact`|`observation`|`inference`|`task`), as a string — the node's enum
    /// may grow.
    #[serde(default)]
    pub memory_type: String,
    /// The payload the operator is being asked to accept or reject.
    #[serde(default)]
    pub content: String,
    /// The payload cannot be produced in plaintext on this node (locked or undecryptable); the
    /// node refuses a decision on it until it can be read.
    #[serde(default)]
    pub content_unavailable: bool,
    /// Evidence submitted with the memory, when the store keeps it.
    #[serde(default)]
    pub evidence: String,
    /// The evidence expired (nothing left to read; the decision is made from the memory alone).
    #[serde(default)]
    pub evidence_expired: bool,
    /// The judge's stated reason for holding the memory.
    #[serde(default)]
    pub reason: String,
    /// The judge's probability the memory is yes (`lasting`), when the node recorded one.
    #[serde(default)]
    pub p_yes: f64,
    /// When the memory was held (RFC 3339, as the node serialises `time.Time`).
    #[serde(default)]
    pub held_at: String,
}

/// The review-queue response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewQueue {
    /// What the node says about the gate itself.
    #[serde(default)]
    pub gate: GateStatus,
    /// The visible held rows on this page.
    #[serde(default)]
    pub items: Vec<HeldItem>,
    /// The node's own count of visible rows on this page.
    #[serde(default)]
    pub count: usize,
    /// A continuation cursor; present only when more visible rows remain.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Rows the node skipped as internal/quarantined while it filled the page.
    #[serde(default)]
    pub hidden: Option<usize>,
}

impl ReviewQueue {
    /// Whether the node says it has at least one visible held row.
    #[must_use]
    pub fn holds_any(&self) -> bool {
        self.count > 0 || !self.items.is_empty()
    }

    /// Whether more visible rows remain beyond this page.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.next_cursor.as_deref().is_some_and(|c| !c.is_empty())
    }
}

/// The two decisions the node accepts (`{"decision": …}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    /// Commit the memory (the node still re-runs its built-in checks).
    Accept,
    /// Discard it.
    Reject,
}

impl ReviewDecision {
    /// The wire word (`accept`|`reject`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
        }
    }
}

/// The node's answer to a decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionReceipt {
    /// The memory the decision was about.
    #[serde(default)]
    pub memory_id: String,
    /// The decision the node recorded (`accept`|`reject`).
    #[serde(default)]
    pub decision: String,
    /// The node's note: the decision is applied on its next voter tick.
    #[serde(default)]
    pub note: String,
}

/// A blocking client for the node's review routes.
///
/// Deliberately separate from [`HttpSageTransport`](crate::HttpSageTransport): those calls are
/// signed agent requests, these are **operator** requests and must carry no agent identity (the
/// node treats a signed agent as a non-operator on these routes).
#[derive(Debug, Clone)]
pub struct ReviewClient {
    endpoint: String,
    timeout: Duration,
}

impl ReviewClient {
    /// Point at `endpoint` (a trailing `/` is trimmed).
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        let endpoint = endpoint.into().trim_end_matches('/').to_string();
        Self {
            endpoint,
            timeout: REVIEW_TIMEOUT,
        }
    }

    /// The node base URL this client talks to.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Use `timeout` for each round-trip.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The review client for this process, from Jack's own `JACK_SAGE_URL`. `None` when no node
    /// URL is set — the caller must not silently invent one.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let endpoint = jack_config::env_first_set(jack_config::SAGE_URL_KEYS)?;
        if endpoint.trim().is_empty() {
            return None;
        }
        Some(Self::new(endpoint))
    }

    /// One page of held memories (`GET /v1/dashboard/memory/review-queue`).
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when the node cannot be reached, [`SageError::Rejected`] when it
    /// answers with an error (a 401 is the encrypted-dashboard case), and
    /// [`SageError::Malformed`] when the shape does not parse. An unreadable body is an error,
    /// never an empty queue.
    pub fn queue(&self, limit: usize) -> Result<ReviewQueue, SageError> {
        self.queue_page(limit, None)
    }

    /// One page of held memories, continuing from `cursor` when the node returned one.
    ///
    /// The route's continuation parameter is `cursor` (`?limit=N[&cursor=…]`, module docs above).
    /// The cursor is an opaque node value, so it is percent-encoded rather than trusted in a URL.
    ///
    /// A body that is not the node's queue shape is [`SageError::Malformed`], **never** an empty
    /// queue: every field below is `#[serde(default)]`, so a bare `{}` (a wrong route, a proxy
    /// error page that happens to parse) would otherwise read as "0 held rows" — the exact false
    /// reassurance this surface exists to prevent (#498).
    ///
    /// # Errors
    ///
    /// As [`queue`](Self::queue).
    pub fn queue_page(&self, limit: usize, cursor: Option<&str>) -> Result<ReviewQueue, SageError> {
        let limit = limit.clamp(1, REVIEW_MAX_VISIBLE);
        let mut path = format!("{REVIEW_QUEUE_PATH}?limit={limit}");
        if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
            path.push_str("&cursor=");
            path.push_str(&path_segment(cursor));
        }
        let url = format!("{}{path}", self.endpoint);
        let headers = self.operator_headers(&url)?;
        let sent = http::request_timeout(&url, "GET", &headers, &[], self.timeout);
        let response = sent.map_err(|e| {
            SageError::Transport(format!("SAGE node unreachable at {}: {e}", self.endpoint))
        })?;
        if response.status != 200 {
            return Err(status_error(
                response.status,
                &response.body_text(),
                "sage_review",
            ));
        }
        let mut value: serde_json::Value =
            serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
                tool: "sage_review".into(),
                detail: format!("parse review-queue response: {e}"),
            })?;
        // The node always serialises `items` beside `count`. A nil Go slice serialises as `null`,
        // which is a legitimate empty page; anything else is not this route's answer. Without
        // this check a foreign `{}` parses (all fields default) as "0 held rows".
        match value.get("items") {
            Some(serde_json::Value::Array(_)) => {}
            Some(serde_json::Value::Null) => {
                value["items"] = serde_json::Value::Array(Vec::new());
            }
            Some(_) => {
                return Err(SageError::Malformed {
                    tool: "sage_review".into(),
                    detail: "review-queue response has a non-array `items` field".into(),
                });
            }
            None => {
                return Err(SageError::Malformed {
                    tool: "sage_review".into(),
                    detail: "review-queue response has no `items` field — not the node's queue \
                             shape, so it must not read as an empty queue"
                        .into(),
                });
            }
        }
        serde_json::from_value(value).map_err(|e| SageError::Malformed {
            tool: "sage_review".into(),
            detail: format!("parse review-queue response: {e}"),
        })
    }

    /// Decide one held memory (`POST /v1/dashboard/memory/{id}/review`).
    ///
    /// # Errors
    ///
    /// As [`queue`](Self::queue); a 404 means the id is unknown, a 409 means the node is no
    /// longer awaiting a decision for it (or the gate is off), and a 401 is the encrypted case.
    pub fn decide(
        &self,
        memory_id: &str,
        decision: ReviewDecision,
        note: &str,
    ) -> Result<DecisionReceipt, SageError> {
        let id = path_segment(memory_id);
        let path = format!("{REVIEW_ROUTE}/{id}/{REVIEW_SEGMENT}");
        let url = format!("{}{path}", self.endpoint);
        let headers = self.operator_headers(&url)?;
        let body = serde_json::json!({
            "decision": decision.as_str(),
            "note": note,
        })
        .to_string();
        let sent = http::request_timeout(&url, "POST", &headers, body.as_bytes(), self.timeout);
        let response = sent.map_err(|e| {
            SageError::Transport(format!("SAGE node unreachable at {}: {e}", self.endpoint))
        })?;
        if response.status != 200 {
            return Err(status_error(
                response.status,
                &response.body_text(),
                "sage_review_decision",
            ));
        }
        serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
            tool: "sage_review_decision".into(),
            detail: format!("parse review-decision response: {e}"),
        })
    }

    /// The headers the node's local operator surface expects: the dashboard SPA's own
    /// `Origin` (same scheme+authority as the request `Host`) and `Sec-Fetch-Site`. No agent
    /// identity is sent — a signed agent is deliberately not an operator on these routes.
    fn operator_headers(&self, url: &str) -> Result<Vec<(String, String)>, SageError> {
        let origin = http::origin_of(url).ok_or_else(|| {
            SageError::Config(format!("cannot derive an Origin for `{url}` (no http://)"))
        })?;
        Ok(vec![
            ("Accept".into(), "application/json".into()),
            ("Origin".into(), origin),
            ("Sec-Fetch-Site".into(), "same-origin".into()),
        ])
    }
}

/// Map a non-200 answer onto the error taxonomy, naming the cases the surface must explain
/// rather than let look like an empty queue.
fn status_error(status: u16, body: &str, tool: &str) -> SageError {
    let detail = match status {
        401 => concat!(
            "HTTP 401: the node's dashboard is encrypted, and this route is operator-only.",
            " Jack has no dashboard session to present;",
            " review these memories in the node's own dashboard"
        )
        .to_string(),
        403 => "HTTP 403: this node did not accept Jack as its local operator surface".to_string(),
        404 => concat!(
            "HTTP 404: this node has no memory-review route",
            " (its bundled build may be older than the pin)"
        )
        .to_string(),
        501 => "HTTP 501: this node's store does not support the memory gate".to_string(),
        _ => format!("HTTP {status}: {body}"),
    };
    SageError::Rejected {
        tool: tool.to_string(),
        detail,
    }
}

/// Percent-encode one path segment, leaving the unreserved set alone. Memory ids are UUIDs today,
/// but the id reaches a path, so it is escaped rather than trusted.
fn path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{is_unjudged_hold, UNJUDGED_HOLD_REASON};

    /// #503: the node's `judge unavailable` abstain is an UNJUDGED hold; a scored abstain is a
    /// judged hold. Only the first may be reported as "not judged".
    #[test]
    fn the_judge_unavailable_reason_is_the_unjudged_hold() {
        assert!(is_unjudged_hold(UNJUDGED_HOLD_REASON));
        // The startup probe's synthetic spelling reaches the same classifier.
        assert!(is_unjudged_hold(
            "judge unavailable: HTTP 404: model 'sage-memory-judge:v17b' not found"
        ));
        assert!(!is_unjudged_hold(
            "held for review: lasting-memory uncertain (p=0.66)"
        ));
        assert!(!is_unjudged_hold(
            "held for review: support by its evidence uncertain (p=0.70)"
        ));
        assert!(!is_unjudged_hold("lasting p=0.95"));
        assert!(!is_unjudged_hold(""));
    }
}
