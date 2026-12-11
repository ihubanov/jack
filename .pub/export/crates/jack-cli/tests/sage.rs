//! Tests for the SAGE surface in `jack-cli` (#103): the observed `remember_fact` record
//! tool and the recall surface.
//!
//! The load-bearing assertion is the **empty-vs-broken** discriminator: a recall whose node could
//! not be asked must be an error (exit 1), while a node that answered "nothing" must be a distinct
//! success (exit 0, no sentinel). These are never collapsed.

use std::process::Command;

fn jack(args: &[&str]) -> (Option<i32>, String, String) {
    // These tests exercise the OFFLINE surface (staging + the empty-vs-broken seam). Since the
    // CLI now selects the live `HttpSageTransport` whenever Jack's own `JACK_SAGE_URL` is
    // configured (#207), scrub the node/embed/key env so a developer (or CI) with a live node
    // exported cannot make an "unasked recall" silently reach the shared store. `SAGE_API_URL` is
    // scrubbed too, but Jack now IGNORES it whether present or not — the removal is documentation.
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .env_remove("JACK_SAGE_URL")
        .env_remove("SAGE_API_URL")
        .env_remove("JACK_EMBED_URL")
        .env_remove("SAGE_AGENT_KEY")
        .output()
        .expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

const SENTINEL: &str = "[[SAGE:MEMORY]]";

fn record(content: &str) -> String {
    format!(
        r#"{{"memory_id":"11111111-1111-1111-1111-111111111111","content":{content:?},
        "confidence":0.9,"type":"fact","domain":"jack-dev","status":"committed",
        "created_at":"2026-10-05T00:00:00Z","content_hash":"aa","submitting_agent":"bb",
        "corroboration_count":0,"challenge_count":0,"source_kind":"local_native",
        "foreign":false,"classification":0,"trust":"","evidence_counts_available":true}}"#
    )
}

fn envelope(memories: &str, hidden: i64) -> String {
    let note = if hidden > 0 {
        r#","filter_note":"matched but withheld below the floor""#
    } else {
        ""
    };
    format!(
        r#"{{"memories":[{memories}],"total_count":0,"confidence_floor":0.7,
        "hidden_by_confidence_floor":{hidden},"recall_mode":"semantic_only",
        "semantic_degraded":false{note}}}"#
    )
}

// ---- record (the M7 gate's record step) ----------------------------------------------------

#[test]
fn remember_fact_stages_with_the_observed_shape() {
    let (code, stdout, _) = jack(&[
        "--invoke-tool",
        "remember_fact",
        "--input",
        r#"{"fact":"jack m7 probe fact"}"#,
    ]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "ok");
    // The model-facing content is the observed staging note (fixture remember-fact.json).
    assert!(v["content"]
        .as_str()
        .unwrap()
        .contains("Staged (grounding: none). It is committed at the end of this turn"));
    // The record-level `toolUseResult` is `{staged:true, grounding:"none", note:…}`.
    assert_eq!(v["data"]["staged"], true);
    assert_eq!(v["data"]["grounding"], "none");
    assert!(v["data"]["note"]
        .as_str()
        .unwrap()
        .contains("WITHOUT corroboration"));
}

#[test]
fn remember_fact_without_a_fact_is_a_tool_error() {
    let (code, stdout, _) = jack(&["--invoke-tool", "remember_fact", "--input", "{}"]);
    // A tool-level error is a *result*, not a harness failure → exit 0.
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "error");
    assert!(v["content"]
        .as_str()
        .unwrap()
        .contains("missing required parameter `fact`"));
}

// ---- recall — empty vs broken (the gate-vacuity guard) -------------------------------------

#[test]
fn recall_without_a_node_is_broken_not_empty() {
    let (code, stdout, stderr) = jack(&["--sage-recall", "probe"]);
    assert_eq!(code, Some(1), "an unasked recall must exit non-zero");
    assert!(
        stderr.contains("BROKEN"),
        "stderr must name the broken signal: {stderr}"
    );
    assert!(!stdout.contains(SENTINEL));
    assert!(!stdout.contains("no memories matched"));
}

#[test]
fn recall_empty_store_is_a_distinct_success_without_the_sentinel() {
    let env = envelope("", 0);
    let (code, stdout, stderr) = jack(&["--sage-recall", "probe", "--sage-response", &env]);
    assert_eq!(code, Some(0), "an empty store is not an error: {stderr}");
    assert!(stderr.is_empty());
    assert!(stdout.contains("no memories matched this query"));
    assert!(
        !stdout.contains(SENTINEL),
        "empty must not emit the sentinel"
    );
}

#[test]
fn recall_records_carry_the_sentinel_and_content() {
    let env = envelope(&record("jack m7 probe fact"), 0);
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--sage-response", &env]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(SENTINEL));
    assert!(stdout.contains("jack m7 probe fact"));
}

#[test]
fn recall_withheld_is_data_not_empty() {
    // Matched but withheld below the floor: data EXISTS, so the sentinel is present.
    let env = envelope("", 1853);
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--sage-response", &env]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains(SENTINEL));
    assert!(stdout.contains("withheld"));
    assert!(!stdout.contains("no memories matched"));
}

#[test]
fn recall_json_reports_broken_and_empty_distinctly() {
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--json"]);
    assert_eq!(code, Some(1));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "broken");
    assert_eq!(v["broken"], true);

    let env = envelope("", 0);
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--json", "--sage-response", &env]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "empty");
    assert!(v["sentinel"].is_null());
}

/// #226: the JSON surface must carry the mode the envelope REPORTS, so an installed binary can
/// prove which mode recall actually ran in (semantic vs keyword-only) instead of leaving it
/// internal to `jack-sage`.
#[test]
fn recall_json_reports_the_mode_the_envelope_carries() {
    let degraded = r#"{"memories":[],"total_count":0,"confidence_floor":0.7,
        "hidden_by_confidence_floor":0,"recall_mode":"keyword_only","semantic_degraded":true}"#;
    let (code, stdout, _) = jack(&[
        "--sage-recall",
        "probe",
        "--json",
        "--sage-response",
        degraded,
    ]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["recall_mode"], "keyword_only");
    assert_eq!(v["semantic_degraded"], true);

    let env = envelope("", 0);
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--json", "--sage-response", &env]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["recall_mode"], "semantic_only");
    assert_eq!(v["semantic_degraded"], false);
}

/// The negative half of the same rule (#217 defect class): an envelope that carries NO mode must
/// report none. A defaulted `semantic_only` here would assert a mode nothing measured.
#[test]
fn recall_json_omits_the_mode_when_the_envelope_does_not_carry_one() {
    let bare = r#"{"memories":[],"total_count":0,"confidence_floor":0.7,
        "hidden_by_confidence_floor":0}"#;
    let (code, stdout, _) = jack(&["--sage-recall", "probe", "--json", "--sage-response", bare]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "empty");
    assert!(v.get("recall_mode").is_none(), "no mode, no claim: {v}");
    assert!(
        v.get("semantic_degraded").is_none(),
        "no mode, no claim: {v}"
    );
}

#[test]
fn sage_response_must_be_valid_json() {
    let (code, _, stderr) = jack(&["--sage-recall", "probe", "--sage-response", "not json"]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("not valid JSON"));
}
