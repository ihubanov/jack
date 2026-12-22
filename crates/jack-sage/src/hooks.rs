//! Hook wiring (spec `docs/spec/sage/sage-client.md` §6): the lifecycle points at which SAGE is
//! driven, expressed in the `jack-hooks` event names.
//!
//! Observed wiring (§6):
//!
//! - **`SessionStart`** — prefetch committed memories; the session-start context carries
//!   [`RECENT_MEMORIES_HEADER`] followed by the memories, so a session **starts warm**.
//! - **per-turn** — `sage_turn` is the mid-turn recall+store cycle (adaptive mid-turn recall).
//! - **`Stop`** — submit the fitness reflection (`sage_reflect`) and reconcile the board
//!   (the curator pass).
//!
//! [`HookedSage::dispatch`] maps a hook event name + payload onto these calls, using the
//! [`jack_hooks`] event constants. The *prefetch query*, the *curator's decision
//! logic*, and the *commit trigger* ("what the turn verifying means") are **OPEN** (§6/§7);

use serde_json::Value;

use jack_hooks::{SESSION_START, STOP, USER_PROMPT_SUBMIT};

use crate::client::{SageClient, SageError, SageTransport};
use crate::request::{BacklogRequest, RecallRequest, ReflectRequest, TurnRequest};
use crate::response::{BacklogResponse, RecallOutcome};

/// The exact header the observed SessionStart context carried before the memory list (§6).
pub const RECENT_MEMORIES_HEADER: &str =
    "SAGE: recent committed memories (direct-write SessionStart hook)";

/// The line emitted when the session-start recall finds **no** committed memory (a distinct,
/// non-error outcome — no sentinel).
pub const RECENT_MEMORIES_NONE: &str =
    "SAGE: no committed memories to prefetch (the store returned none)";

/// The machine-stable token a **degraded** recall carries, so a checker can never confuse "the
/// store is empty" with "the node could not answer" (#603).
pub const RECENT_MEMORIES_DEGRADED: &str = "SAGE: DEGRADED —";

/// The warm-context line for a recall that came back **degraded**: it is NOT an empty store, and
/// it must not be rendered as one.
///
/// #603: [`RECENT_MEMORIES_NONE`] asserts "the store returned none" — a claim a degraded answer
/// cannot support, because the query never ran against the index. Rendering the two identically is
/// the #217 "a report that cannot say no" defect, so the reason travels with the warning.
fn degraded_warm_line(reason: &str) -> String {
    format!(
        "{RECENT_MEMORIES_DEGRADED} recall did not answer semantically, so this session's memory \
         prefetch is INCOMPLETE (this is not an empty store). Reason: {reason}"
    )
}

/// What a `Stop` hook pass submitted.
#[derive(Debug, Clone, PartialEq)]
pub struct StopReport {
    /// The raw `sage_reflect` response (shape OPEN).
    pub reflection: Value,
    /// The number of open tasks the curator pass saw (spec §5: the calling agent's own).
    pub open_tasks: usize,
}

/// The SAGE client as driven from the hook lifecycle.
#[derive(Debug, Clone)]
pub struct HookedSage<T> {
    client: SageClient<T>,
    /// The session's role/domain, applied to requests that leave it unset (spec §6).
    domain: Option<String>,
}

impl<T: SageTransport> HookedSage<T> {
    /// Wrap a transport.
    pub fn new(transport: T) -> Self {
        Self {
            client: SageClient::new(transport),
            domain: None,
        }
    }

    /// Set the session role/domain applied to outgoing requests.
    #[must_use]
    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    /// The underlying client (for direct recall/record/fitness/curator use).
    pub fn client(&self) -> &SageClient<T> {
        &self.client
    }

    /// The **SessionStart** prefetch: recall committed memories and render the warm context
    /// (spec §6). Returns `Err` only if SAGE is **broken**; an empty store renders
    /// [`RECENT_MEMORIES_NONE`] and **no** sentinel.
    ///
    /// **OPEN:** the prefetch *query* is not observed — the caller supplies it.
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable/malformed.
    pub fn session_start(&self, query: &str) -> Result<String, SageError> {
        // #764: same shared constructor as `mid_turn_recall` — the prefetch recall never ships an
        // empty `domain_tag` either.
        let outcome = self.recall_request(&crate::recall_request(query))?;
        Ok(self.render_warm(&outcome))
    }

    fn render_warm(&self, outcome: &RecallOutcome) -> String {
        let mut out = String::from(RECENT_MEMORIES_HEADER);
        out.push('\n');
        match outcome {
            // #603: an EMPTY outcome is only "the store has nothing" when the answer was not
            // degraded. A dead node also lands here (the degraded envelope carries no rows), so
            // the reason is consulted FIRST — before this, a dead node's session-start context was
            // byte-identical to a healthy empty store's.
            RecallOutcome::Empty { .. } => match outcome.degradation_note() {
                Some(reason) => out.push_str(&degraded_warm_line(reason)),
                None => out.push_str(RECENT_MEMORIES_NONE),
            },
            _ => out.push_str(&outcome.render()),
        }
        out
    }

    /// The per-turn recall: classify what the node holds for `query` (spec §6, adaptive
    /// mid-turn recall). Empty-vs-broken is preserved in the return type — except a **failed
    /// query**, which degrades to an empty outcome whose envelope carries `semantic_degraded`
    /// and the node's reason (#345).
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable or the embedding step fails.
    pub fn mid_turn_recall(&self, query: &str) -> Result<RecallOutcome, SageError> {
        // #764: the real recall body is built by the SAME public constructor `jack vitals`'s
        // canary calls (`jack_sage::recall_request`), so the probe and the real path cannot drift
        // apart again — #643 was exactly that (the canary scoped itself by hand while the real
        // path sent `domain_tag: ""`, and the node refused it with HTTP 422 for two days).
        let mut request = crate::recall_request(query);
        // #537: a session role (`with_domain`) is an explicit request-domain FILTER and still wins
        // over the default home domain the constructor names.
        if let Some(role) = &self.domain {
            request.domain = Some(role.clone());
        }
        self.recall_request(&request)
    }

    /// Recall for an explicit [`RecallRequest`] (the model-facing `sage_recall` tool, #322).
    /// The session role/domain is applied when the request leaves `domain` unset, exactly as the
    /// per-turn and prefetch paths do. A failed query degrades to an empty `semantic_degraded`
    /// envelope (#345); see [`Self::mid_turn_recall`].
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable or the embedding step fails.
    pub fn recall_request(&self, request: &RecallRequest) -> Result<RecallOutcome, SageError> {
        let mut req = request.clone();
        if req.domain.is_none() {
            req.domain.clone_from(&self.domain);
        }
        self.client.recall_outcome(&req)
    }

    /// The mid-turn recall+store cycle (`sage_turn`).
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable.
    pub fn turn(
        &self,
        topic: impl Into<String>,
        observation: Option<String>,
    ) -> Result<Value, SageError> {
        let mut req = TurnRequest::new(topic);
        req.observation = observation;
        if req.domain.is_none() {
            req.domain.clone_from(&self.domain);
        }
        self.client.turn(&req)
    }

    /// One curator pass: fetch the calling agent's open tasks (`sage_backlog`).
    ///
    /// **OPEN:** the curator sub-agent hands reconcile decisions to `sage_task`; that *decision
    /// logic* is banner-described, not observed (§5), so it is not invented here — only the board
    /// fetch is reproduced. Since #436 the transport serves the board and its writes from Jack's
    /// local task store, so a caller follows up through the `sage_task` tool surface.
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable.
    pub fn curate(&self) -> Result<BacklogResponse, SageError> {
        let mut req = BacklogRequest::default();
        if req.domain.is_none() {
            req.domain.clone_from(&self.domain);
        }
        self.client.backlog(&req)
    }

    /// The **Stop** pass (spec §6): submit the fitness reflection, then run a curator pass.
    /// `dos`/`donts` are `Value` (their type is OPEN, spec §4).
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable.
    pub fn stop(
        &self,
        task_summary: impl Into<String>,
        dos: Option<Value>,
        donts: Option<Value>,
    ) -> Result<StopReport, SageError> {
        let mut req = ReflectRequest::new(task_summary);
        req.dos = dos;
        req.donts = donts;
        if req.domain.is_none() {
            req.domain.clone_from(&self.domain);
        }
        let reflection = self.client.reflect(&req)?;
        let open_tasks = self.curate()?.len();
        Ok(StopReport {
            reflection,
            open_tasks,
        })
    }

    /// Dispatch a hook **event name** + payload onto the SAGE client (spec §6).
    ///
    /// Recognized events (the [`jack_hooks`] constants):
    /// `SessionStart` → the warm prefetch context; `UserPromptSubmit` → a mid-turn recall
    /// rendering (or `None` when the store is empty, so no context is injected for a cold
    /// store); `Stop` → the reflection + curator pass. Any other event → `None` (not wired to
    /// SAGE).
    ///
    /// For `SessionStart` the payload may carry `"query"`; **OPEN** — the prefetch
    /// query is not observed, so an absent query falls back to the empty string. For `Stop`
    /// the payload's `"last_assistant_message"` (the observed `Stop` payload field) is used as
    /// the task summary.
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the node is unreachable during a wired call — the caller keeps the
    /// fail-open contract of the hook bus (jack-hooks) if it chooses to swallow it.
    pub fn dispatch(&self, event: &str, payload: &Value) -> Result<Option<String>, SageError> {
        match event {
            SESSION_START => {
                // OPEN: the prefetch query is not observed.
                let query = payload.get("query").and_then(Value::as_str).unwrap_or("");
                Ok(Some(self.session_start(query)?))
            }
            USER_PROMPT_SUBMIT => {
                let query = payload
                    .get("prompt")
                    .or_else(|| payload.get("query"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let outcome = self.mid_turn_recall(query)?;
                // #603: a DEGRADED outcome has no rows, so `has_data()` is false — but the hook is
                // not empty, it is broken, and injecting nothing left the turn with neither context
                // nor a warning. Report it instead: the reason is what tells the reader the store
                // was never asked.
                if let Some(reason) = outcome.degradation_note() {
                    return Ok(Some(format!(
                        "{RECENT_MEMORIES_DEGRADED} the mid-turn recall could not answer, so no \
                         memories were retrieved for this turn (this is not an empty store). \
                         Reason: {reason}"
                    )));
                }
                // A cold store injects nothing (no sentinel, no noise).
                Ok(outcome.has_data().then(|| outcome.render()))
            }
            STOP => {
                let summary = payload
                    .get("last_assistant_message")
                    .or_else(|| payload.get("task_summary"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let report = self.stop(summary, None, None)?;
                Ok(Some(format!(
                    "SAGE: reflection recorded; {} open task(s) on the board",
                    report.open_tasks
                )))
            }
            _ => Ok(None),
        }
    }
}
