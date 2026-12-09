//! #875 acceptance, driven through the shipped binary.
//!
//! The issue is about behaviour under a model, so the portable half is the INSTRUCTION: the three
//! sizes the operator ruled on must reach the real prompt, each still stated, and the rule must sit
//! in the **static** half so it is on from the first turn rather than earned per session.
//!
//! This fails on the tree before the fix twice over: `--dump-system-prompt` carries no such rule at
//! all (no section exists), and no `proportional_answers` row is in the registry. Both are asserted
//! through the shipped binary rather than the assembler's own unit tests, so a rule that exists as a
//! constant but was never registered cannot pass.
//!
//! A scratch `HOME`/`JACK_CONFIG_DIR` and cwd keep the machine's own skills and memory files out of
//! the run, so the assertions can only be satisfied by what the binary assembles itself.

use std::path::PathBuf;
use std::process::Command;

/// A scratch home this test owns.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-875-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The assembled prompt for a scratch home.
fn prompt(home: &PathBuf) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .args(["--model", "jack-test", "--dump-system-prompt"])
        .output()
        .expect("run jack --dump-system-prompt");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The rule reaches the prompt, in the operator's own three sizes.
#[test]
fn the_prompt_carries_the_proportion_rule() {
    let home = scratch("rule");
    let prompt = prompt(&home);

    assert!(
        prompt.contains("Match the effort to the ask"),
        "the assembled prompt must carry the #875 rule: {prompt}"
    );
    // The three sizes, each named: quick answer, report-then-ask, background hand-off.
    for clause in ["quick question", "then ask", "in the background"] {
        assert!(
            prompt.contains(clause),
            "the rule must still state {clause:?}: {prompt}"
        );
    }
    // The restraint that the measured incident was missing, and the question that hands the
    // decision back to the user instead of a session fixing on its own initiative.
    assert!(
        prompt.contains("not fixed on your own initiative"),
        "the rule must forbid fixing unasked: {prompt}"
    );
    assert!(
        prompt.contains("want me to fix it?"),
        "the rule must name the follow-up question: {prompt}"
    );
    // Approval ends the asking: the question above is the ONE hand-back.
    assert!(
        prompt.contains("do not ask again"),
        "the rule must say an approved job is carried through, not re-confirmed: {prompt}"
    );
    // And the sentence that keeps a background launch from looking like a stopped session.
    assert!(
        prompt.contains("I'll report when done"),
        "the rule must name the background notice: {prompt}"
    );
}

/// The exemption half, through the shipped binary: a deliverable the user asked for is NOT capped by
/// the few-lines budget, and bullet 4 keeps it in the turn. Without this the rule compresses a
/// requested report, diff or plan — and banishes to a background task exactly the output the user
/// asked to read now.
#[test]
fn the_prompt_exempts_a_deliverable_the_user_asked_for() {
    let home = scratch("deliverable");
    let prompt = prompt(&home);

    assert!(
        prompt.contains("as long as it needs to be"),
        "a requested deliverable must be exempt from the few-lines budget: {prompt}"
    );
    for shape in ["report", "diff", "plan"] {
        assert!(
            prompt.contains(shape),
            "the exemption must name a {shape}: {prompt}"
        );
    }
    assert!(
        prompt.contains("budget is for quick answers"),
        "the few-lines budget must stay scoped to quick answers: {prompt}"
    );
    assert!(
        prompt.contains("did not ask to see inline"),
        "background work must be scoped to output the user did not ask to see: {prompt}"
    );
    assert!(
        prompt.contains("produce it in the turn"),
        "a requested deliverable must stay in the turn: {prompt}"
    );
}

/// The rule is **static**: it holds for every session, so it must be identical whether or not any
/// per-session fact is present. A rule that only appeared once a session had context would not
/// constrain the first turn — which is the turn the incident was lost to.
#[test]
fn the_rule_is_present_with_no_session_context() {
    let bare = scratch("bare");
    let oneshot = prompt(&bare);
    let section = "# Match the effort to the ask";
    let first = oneshot.find(section).expect("the rule is present");
    // Present exactly once: a duplicate would mean it is rendered on both sides of the boundary.
    assert_eq!(
        oneshot.matches(section).count(),
        1,
        "the rule must be assembled exactly once: {oneshot}"
    );
    // Above the per-session half, which opens at the guidance section.
    let guidance = oneshot
        .find("# Session-specific guidance")
        .expect("the session half is present");
    assert!(
        first < guidance,
        "the rule must sit in the static half, above the session-specific guidance"
    );
}
