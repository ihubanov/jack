//! #915 acceptance, driven through the shipped binary.
//!
//! Point (1) of the issue: "Status? are we there yet?" must be answered first, in a few lines, and
//! the turn must then end — a status question is not a work order. The portable half is the
//! INSTRUCTION, so this asserts the rule reached the real assembled prompt through
//! `--dump-system-prompt`, and that it did so in the **static** half where it holds from the first
//! turn rather than being earned per session.
//!
//! It fails on the tree before the fix: the shipped static prompt carries no such rule, so a model
//! asked "status?" is free to treat it as an invitation to work.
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
    let dir = std::env::temp_dir().join(format!("jack-915-{name}-{}-{nanos}", std::process::id()));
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

/// The rule reaches the prompt, with its bound and its ending.
#[test]
fn the_prompt_says_a_status_question_is_answered_then_ends() {
    let home = scratch("rule");
    let prompt = prompt(&home);

    assert!(
        prompt.contains("status question is not a work order"),
        "the assembled prompt must carry the #915 status rule: {prompt}"
    );
    assert!(
        prompt.contains("are we there yet?"),
        "the rule must name the question the issue names: {prompt}"
    );
    // The rule is hand-wrapped, so a clause can straddle a line break; match a flattened copy,
    // because the break is presentation and the wording is the rule.
    let flat = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    // The shape of the answer: first, bounded, and carrying the four facts a status answer owes.
    for clause in [
        "answered FIRST",
        "where the work has got to",
        "what is left",
        "ETA",
    ] {
        assert!(
            flat.contains(clause),
            "the status answer must state {clause:?}: {prompt}"
        );
    }
    // Anything past the answer is a proposal, and the turn ends on it.
    assert!(
        flat.contains("proposed") && flat.contains("not begun"),
        "work past the answer must be proposed rather than started: {prompt}"
    );
    assert!(
        flat.contains("the turn then ENDS"),
        "the rule must say the turn ends: {prompt}"
    );
}

/// The rule is **static**: it sits in the always-on half, above the session-specific guidance, so
/// it constrains the first turn — the turn a status question usually arrives on.
#[test]
fn the_status_rule_is_present_with_no_session_context() {
    let home = scratch("static");
    let prompt = prompt(&home);

    let section = "# Match the effort to the ask";
    let first = prompt
        .find(section)
        .expect("the work-proportion rule is present");
    let guidance = prompt
        .find("# Session-specific guidance")
        .expect("the session half is present");
    assert!(
        first < guidance,
        "the rule must sit in the static half of the prompt"
    );
    // And the status rule rides inside that section, not somewhere else in the prompt.
    let status = prompt
        .find("status question is not a work order")
        .expect("the status rule is present");
    assert!(
        status > first,
        "the status rule must belong to the proportion section"
    );
}
