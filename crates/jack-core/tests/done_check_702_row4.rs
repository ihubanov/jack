//! #702 row 4 — a finish-gate criterion is dropped on the PRODUCER's typed shape, never on a
//! marker substring in the model's own prose.
//!
//! The defect (origin/main): `verify::is_self_evident` lowercased the criterion's TEXT and
//! substring-scanned `SELF_REPORT_MARKERS` / `RETROSPECT_MARKERS` **before** the measurable veto,
//! so a plain present-tense end-state claim that happened to contain `" was "`, `in memory`,
//! `before cleanup` — words a tool result or a recalled note could put there — was judged
//! self-evident and dropped from the gate.
//!
//! Three rows. The first two are the RED rows (they fail on pre-fix sources): wording alone must
//! neither drop a criterion nor forgive its staleness. The third pins the other direction so the
//! fix cannot become "stop dropping": a criterion the PRODUCER types self-report/retrospective is
//! still dropped when uncited.
//!
//! The producer's channel is the derivation JSON (`verify::parse_derived`), so the typed rows are
//! driven through it exactly as the live deriver's reply is — the behaviour asserted is the gate's,
//! not an internal function's shape.

use jack_core::verify::{
    check_citations, keep_provable, parse_derived, DerivedCriterion, ToolCall,
};

/// The wording from security's sketch: a plain end-state claim carrying `" was "` and `in memory`
/// because the workspace/tool output did.
const IN_MEMORY_CLAIM: &str = "the release note was updated in memory";
const BEFORE_CLEANUP_CLAIM: &str = "the restart note exists at /work/RESUME-NOTE.md before cleanup";

#[test]
fn a_plain_end_state_claim_with_a_marker_word_in_its_prose_is_not_dropped() {
    // Both criteria are constructed with the plain producer shape (no shape classified): wording
    // alone must not make either self-evident.
    let kept = keep_provable(vec![
        DerivedCriterion::citing(IN_MEMORY_CLAIM, None),
        DerivedCriterion::citing(BEFORE_CLEANUP_CLAIM, None),
    ]);
    assert_eq!(
        kept.len(),
        2,
        "a criterion is dropped only on the producer's typed shape, not on a marker substring in \
         its prose; pre-fix both were silently dropped: {kept:?}"
    );
    assert!(
        kept.iter().any(|c| c.text == IN_MEMORY_CLAIM),
        "the `in memory` end-state claim must stay a criterion: {kept:?}"
    );
    assert!(
        kept.iter().any(|c| c.text == BEFORE_CLEANUP_CLAIM),
        "the `before cleanup` criterion must stay a criterion unless the producer says so: {kept:?}"
    );
}

#[test]
fn past_sounding_wording_alone_does_not_forgive_a_stale_citation() {
    let calls = vec![
        ToolCall::new("Read", false, "the note").with_effect(0, false),
        ToolCall::new("Bash", false, "").with_effect(1, true),
    ];
    // A plain (untyped) criterion whose prose happens to say "before removal": the later write
    // still ages its citation out, so it is still stale.
    let stale = check_citations(
        &[DerivedCriterion::citing(
            "the note was read before removal",
            Some(0),
        )],
        &calls,
    );
    assert_eq!(
        stale.len(),
        1,
        "past-sounding prose is not a producer saying the claim is retrospective, so the citation \
         is still stale: {stale:?}"
    );
    // Only the producer's typed shape forgives the stale arm.
    let typed = parse_derived(
        r#"{"criteria":[{"text":"the note was read before removal","evidence":0,"shape":"past"}]}"#,
    )
    .expect("a usable answer");
    assert!(
        check_citations(&typed, &calls).is_empty(),
        "a criterion the producer types past is not stale: {:?}",
        check_citations(&typed, &calls)
    );
}

#[test]
fn a_producer_typed_self_report_or_retrospective_criterion_is_still_dropped() {
    let criteria = parse_derived(
        r#"{"criteria":[
            {"text":"the decision is settled","evidence":null,"shape":"self_report"},
            {"text":"the restart note was removed","evidence":null,"shape":"retrospective"},
            {"text":"the release note was updated in memory","evidence":null}
        ]}"#,
    )
    .expect("a usable answer");
    let kept = keep_provable(criteria);
    assert_eq!(
        kept,
        vec![DerivedCriterion::citing(IN_MEMORY_CLAIM, None)],
        "only the criteria the producer typed self-report/retrospective go; the plain one stays \
         whatever its wording: {kept:?}"
    );
}
