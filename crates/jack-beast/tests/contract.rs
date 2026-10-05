//! Offline contract tests for the beast/SAGE client (#93).
//!
//! Everything here runs against a **scripted** transport — the node RPC is unobserved (spec
//! §7), so no test reaches a network. The load-bearing assertions are the empty-vs-broken
//! discriminator and the non-empty sentinel: the guards against a vacuous M7 parity pass.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use jack_beast::{
    BacklogRequest, BeastSage, MemoryType, RecallRequest, RecallStatus, ReflectRequest,
    RememberRequest, SageClient, SageError, SageTransport, StagedRecord, TaskRequest, TaskStatus,
    MEMORY_SENTINEL,
};
use serde_json::{json, Value};

/// Records each call and replays queued replies (or [`SageError::Transport`] when empty).
struct Scripted {
    calls: Mutex<Vec<(String, Value)>>,
    replies: Mutex<VecDeque<Result<Value, SageError>>>,
}

impl Scripted {
    fn new(replies: Vec<Result<Value, SageError>>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
        }
    }
    fn calls(&self) -> MutexGuard<'_, Vec<(String, Value)>> {
        self.calls.lock().unwrap()
    }
}

impl SageTransport for Scripted {
    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        self.calls().push((tool.to_string(), input.clone()));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(SageError::Transport("script exhausted".into())))
    }
}

/// A transport that can never reach the node — the BROKEN case.
struct Down;
impl SageTransport for Down {
    fn call(&self, _tool: &str, _input: &Value) -> Result<Value, SageError> {
        Err(SageError::Transport("connection refused".into()))
    }
}

fn record(content: &str) -> Value {
    json!({
        "memory_id": "11111111-1111-1111-1111-111111111111",
        "content": content,
        "confidence": 0.8476102963256433,
        "type": "observation",
        "domain": "jack-dev",
        "status": "committed",
        "created_at": "2026-10-04T09:01:11.504115431Z",
        "content_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "submitting_agent": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "corroboration_count": 0,
        "challenge_count": 0,
        "source_kind": "local_native",
        "foreign": false,
        "classification": 0,
        "trust": "",
        "evidence_counts_available": true
    })
}

fn envelope(memories: Vec<Value>, hidden: i64) -> Value {
    json!({
        "memories": memories,
        "total_count": 2,
        "confidence_floor": 0.7,
        "hidden_by_confidence_floor": hidden,
        "filter_note": if hidden > 0 { json!("…matched but below the floor…") } else { Value::Null },
        "recall_mode": "semantic_only",
        "semantic_degraded": false
    })
}

// ---- request shapes (spec §2.1/§3.1/§4/§5) ------------------------------------------------

#[test]
fn recall_request_serializes_only_set_fields() {
    let req = RecallRequest::new("mcp sse");
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v, json!({"query": "mcp sse"}));
}

#[test]
fn recall_request_carries_the_optional_fields_observed() {
    let mut req = RecallRequest::new("q");
    req.top_k = Some(2);
    req.min_confidence = Some(0.5);
    req.scope = Some(jack_beast::RecallScope::Federated);
    req.federate_chains = Some(vec!["chain-a".into()]);
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["top_k"], 2);
    assert_eq!(v["min_confidence"], 0.5);
    assert_eq!(v["scope"], "federated");
    assert_eq!(v["federate_chains"][0], "chain-a");
    assert!(v.get("federated").is_none());
}

#[test]
fn remember_request_uses_the_type_key_and_serializes_staging_inputs() {
    let mut req = RememberRequest::new("a fact");
    req.memory_type = Some(MemoryType::Fact);
    req.confidence = Some(0.9);
    req.tags = Some(vec!["t".into()]);
    req.replaces_memory_id = Some("id".into());
    req.replacement_reason = Some("stale".into());
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["type"], "fact");
    assert_eq!(v["content"], "a fact");
    assert_eq!(v["tags"][0], "t");
    assert_eq!(v["replaces_memory_id"], "id");
    assert_eq!(v["replacement_reason"], "stale");
}

#[test]
fn reflect_and_task_requests_match_the_spec_fields() {
    let mut refl = ReflectRequest::new("did the thing");
    refl.dos = Some(json!(["kept it small"]));
    refl.donts = Some(json!(["forgot a test"]));
    let v = serde_json::to_value(&refl).unwrap();
    assert_eq!(v["task_summary"], "did the thing");
    assert_eq!(v["dos"][0], "kept it small");
    assert_eq!(v["donts"][0], "forgot a test");

    let mut task = TaskRequest::new();
    task.content = Some("do X".into());
    task.status = Some(TaskStatus::InProgress);
    task.idempotency_key = Some("k1".into());
    task.link_to = Some(vec!["m1".into()]);
    let v = serde_json::to_value(&task).unwrap();
    assert_eq!(v["status"], "in_progress");
    assert_eq!(v["idempotency_key"], "k1");
    assert_eq!(v["link_to"][0], "m1");
    assert!(v.get("memory_id").is_none());

    let v = serde_json::to_value(BacklogRequest::default()).unwrap();
    assert_eq!(v, json!({}));
}

// ---- response shape (spec §2.2/§2.3) -------------------------------------------------------

#[test]
fn recall_envelope_deserializes_the_observed_shape() {
    let env: jack_beast::RecallEnvelope =
        serde_json::from_value(envelope(vec![record("hello")], 0)).unwrap();
    assert_eq!(env.memories.len(), 1);
    assert_eq!(env.memories[0].memory_type, "observation");
    assert_eq!(env.memories[0].source_kind, "local_native");
    assert_eq!(env.confidence_floor, 0.7);
    assert!(!env.semantic_degraded);

    // A minimal envelope (optional fields absent) still parses — filter_note is not required.
    let minimal = json!({
        "memories": [],
        "total_count": 0,
        "confidence_floor": 0.7
    });
    let env: jack_beast::RecallEnvelope = serde_json::from_value(minimal).unwrap();
    assert!(env.filter_note.is_none());
    assert_eq!(env.hidden_by_confidence_floor, 0);
}

#[test]
fn staged_record_is_the_observed_staging_shape() {
    let s = StagedRecord::ungrounded();
    assert!(s.staged);
    assert_eq!(s.grounding, "none");
    assert!(s
        .note
        .contains("committed at the end of this turn if the turn verifies"));

    let client = SageClient::new(Scripted::new(vec![Ok(serde_json::to_value(&s).unwrap())]));
    let got = client.remember(&RememberRequest::new("f")).unwrap();
    assert_eq!(got, s);
}

// ---- the empty-vs-broken discriminator (the gate guard) ------------------------------------

#[test]
fn broken_transport_is_an_error_not_empty() {
    let client = SageClient::new(Down);
    let err = client.recall_outcome(&RecallRequest::new("q")).unwrap_err();
    assert!(
        err.is_transport(),
        "unreachable SAGE must be the BROKEN signal"
    );
}

#[test]
fn empty_store_is_ok_empty_not_an_error_and_carries_no_sentinel() {
    let client = SageClient::new(Scripted::new(vec![Ok(envelope(vec![], 0))]));
    let outcome = client.recall_outcome(&RecallRequest::new("q")).unwrap();
    assert_eq!(outcome.status(), RecallStatus::Empty);
    assert!(!outcome.has_data());
    assert_eq!(
        outcome.sentinel(),
        None,
        "empty store must not emit the sentinel"
    );
    assert!(outcome.render().contains("no memories matched this query"));
    assert!(!outcome.render().contains(MEMORY_SENTINEL));
}

#[test]
fn withheld_records_are_data_exists_not_empty() {
    // The node matched 1853 but withheld them below the floor: the store is NOT empty.
    let client = SageClient::new(Scripted::new(vec![Ok(envelope(vec![], 1853))]));
    let outcome = client.recall_outcome(&RecallRequest::new("q")).unwrap();
    assert_eq!(outcome.status(), RecallStatus::Withheld);
    assert!(outcome.has_data());
    assert_eq!(outcome.sentinel(), Some(MEMORY_SENTINEL));
    assert!(outcome.render().contains("1853"));
}

#[test]
fn returned_records_carry_the_sentinel_and_content() {
    let client = SageClient::new(Scripted::new(vec![Ok(envelope(
        vec![record("probe-token")],
        0,
    ))]));
    let outcome = client
        .recall_outcome(&RecallRequest::new("probe-token"))
        .unwrap();
    assert_eq!(outcome.status(), RecallStatus::Records);
    assert_eq!(outcome.sentinel(), Some(MEMORY_SENTINEL));
    let rendered = outcome.render();
    assert!(rendered.contains(MEMORY_SENTINEL));
    assert!(rendered.contains("probe-token"));
}

#[test]
fn malformed_envelope_is_an_error_not_empty() {
    let client = SageClient::new(Scripted::new(vec![Ok(json!({"nope": true}))]));
    let err = client.recall_outcome(&RecallRequest::new("q")).unwrap_err();
    assert!(
        !err.is_transport(),
        "a shape error is Malformed, not Transport"
    );
    assert!(matches!(err, SageError::Malformed { .. }));
}

// ---- hook wiring (spec §6) -----------------------------------------------------------------

#[test]
fn session_start_is_warm_and_carries_the_sentinel_when_memories_exist() {
    let beast = BeastSage::new(Scripted::new(vec![Ok(envelope(vec![record("m")], 0))]));
    let ctx = beast.session_start("recent").unwrap();
    assert!(ctx.starts_with("SAGE: recent committed memories (direct-write SessionStart hook)"));
    assert!(
        ctx.contains(MEMORY_SENTINEL),
        "a warm session must show the sentinel: {ctx}"
    );
}

#[test]
fn session_start_on_empty_store_has_no_sentinel_and_no_error() {
    let beast = BeastSage::new(Scripted::new(vec![Ok(envelope(vec![], 0))]));
    let ctx = beast.session_start("recent").unwrap();
    assert!(!ctx.contains(MEMORY_SENTINEL));
    assert!(ctx.contains("no committed memories to prefetch"));
}

#[test]
fn session_start_propagates_the_broken_signal() {
    let beast = BeastSage::new(Down);
    assert!(beast.session_start("recent").unwrap_err().is_transport());
}

#[test]
fn dispatch_maps_the_hook_events_to_the_observed_calls() {
    // SessionStart -> sage_recall
    let t = Scripted::new(vec![Ok(envelope(vec![record("m")], 0))]);
    let beast = BeastSage::new(t);
    let out = beast
        .dispatch(
            "SessionStart",
            &json!({"source": "startup", "query": "recent"}),
        )
        .unwrap();
    assert!(out.unwrap().contains(MEMORY_SENTINEL));
    assert_eq!(beast.client().transport().calls()[0].0, "sage_recall");

    // UserPromptSubmit with an empty store -> no context injected, still no error.
    let t = Scripted::new(vec![Ok(envelope(vec![], 0))]);
    let beast = BeastSage::new(t);
    let out = beast
        .dispatch("UserPromptSubmit", &json!({"prompt": "hi"}))
        .unwrap();
    assert_eq!(out, None, "a cold store injects nothing");
    assert_eq!(beast.client().transport().calls()[0].0, "sage_recall");

    // Stop -> sage_reflect then sage_backlog (curator).
    let t = Scripted::new(vec![
        Ok(json!({"ok": true})),
        Ok(json!([{"task": "t1"}, {"task": "t2"}])),
    ]);
    let beast = BeastSage::new(t);
    let out = beast
        .dispatch("Stop", &json!({"last_assistant_message": "done"}))
        .unwrap()
        .unwrap();
    assert!(out.contains("2 open task(s)"));
    let calls = beast.client().transport().calls();
    assert_eq!(calls[0].0, "sage_reflect");
    assert_eq!(calls[0].1["task_summary"], "done");
    assert_eq!(calls[1].0, "sage_backlog");

    // An unwired event does nothing.
    let beast = BeastSage::new(Down);
    assert_eq!(beast.dispatch("PreToolUse", &json!({})).unwrap(), None);
}

#[test]
fn stop_reports_the_open_task_count_from_the_curator_pass() {
    let t = Scripted::new(vec![Ok(json!({})), Ok(json!([{"id": 1}]))]);
    let report = BeastSage::new(t).stop("summary", None, None).unwrap();
    assert_eq!(report.open_tasks, 1);
}

#[test]
fn with_domain_applies_the_role_to_outgoing_requests() {
    let t = Scripted::new(vec![Ok(envelope(vec![], 0))]);
    let beast = BeastSage::new(t).with_domain("jack-dev");
    let _ = beast.mid_turn_recall("q").unwrap();
    assert_eq!(
        beast.client().transport().calls()[0].1["domain"],
        "jack-dev"
    );
}
