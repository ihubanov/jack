//! #744 acceptance, driven through the shipped binary.
//!
//! Two properties the issue asks for that are observable without a model:
//!
//! 1. **The roster-first rule reaches the real prompt.** `--dump-system-prompt` carries the rule
//!    and names both surfaces it is about (the skills catalog and the agent types). This FAILS if
//!    the section is dropped from the assembler, which is exactly how a rule becomes dead code.
//! 2. **A `Skill` call naming an agent is redirected to the Agent tool.** The observed incident was
//!    a bare `no skill named X` followed by a blind retry, so the error must name the OTHER TOOL.
//!    Driven through `--invoke-tool Skill`, the same tool a live launch registers, so this cannot
//!    pass against a harness copy that drifted from the shipped one.
//!
//! The mirror case (the `Agent` tool given a skill name) has no `--invoke-tool` surface — the
//! `Agent` tool is not in the `--invoke-tool` registry — so it is graded in `subagents.rs` unit
//! tests instead, where `ChildFactory::type_refusal` can be called directly.
//!
//! A scratch `JACK_CONFIG_DIR`/`HOME` and cwd keep the machine's own skills out of both runs, so the
//! assertions can only be satisfied by what this test sets up. The catalog comes from the scratch
//! home's own user layer, which needs no plugin root.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A scratch home this test owns.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-744-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A **user-layer** skill at `<home>/skills/probe-skill/SKILL.md`, so the session has a non-empty
/// catalog of its own — a layer root needs no manifest, only the `SKILL.md` (a directory without one
/// is simply not a skill).
///
/// Deliberately the user layer and not a plugin root: the plugin layout's manifest-directory name is
/// a vendor string the publish voice gate denies in publishable source, and the skill catalog has
/// nothing to do with plugins here. Building the fixture from the layer the session reads anyway
/// keeps this file free of that string instead of needing an allowlist entry for it.
fn a_user_skill(home: &Path) -> PathBuf {
    let skill = home.join("skills").join("probe-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: probe-skill\ndescription: A probe skill for issue 744.\n---\n\nDo the probe.\n",
    )
    .unwrap();
    skill
}

fn jack(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home);
    cmd
}

#[test]
fn the_prompt_carries_the_roster_first_rule() {
    let home = scratch("prompt");
    a_user_skill(&home);
    let out = jack(&home)
        .args(["--model", "jack-test", "--dump-system-prompt"])
        .output()
        .expect("run jack --dump-system-prompt");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prompt = String::from_utf8_lossy(&out.stdout);

    // The rule itself, and both surfaces it tells the model to scan.
    assert!(
        prompt.contains("Use the roster first"),
        "the assembled prompt must carry the #744 rule: {prompt}"
    );
    assert!(
        prompt.contains("## Skills"),
        "the rule must point at the skills catalog: {prompt}"
    );
    assert!(
        prompt.contains("agent types"),
        "the rule must point at the agent types: {prompt}"
    );
    assert!(
        prompt.contains("project skill"),
        "the rule must prefer a project skill over improvising: {prompt}"
    );
    // Ordering: the rule is the instruction to LOOK, so it must not invert the read-only fence the
    // prompt also states — both halves are present and neither contradicts the other.
    assert!(
        prompt.contains("cannot edit, write or"),
        "the rule states the read-only distinction: {prompt}"
    );
    // Item 1's acceptance says "exactly once". Counting the HEADING is the precise check: the
    // registry is a static list, so a second registration — or the rule also riding a dynamic
    // overlay — shows up as a second heading, and below the cache boundary it would also cost the
    // prompt cache every turn (P-02).
    assert_eq!(
        prompt.matches("# Use the roster first").count(),
        1,
        "the #744 rule must appear exactly once in the assembled prompt: {prompt}"
    );
}

#[test]
fn a_skill_call_naming_an_agent_points_at_the_agent_tool() {
    let home = scratch("redirect");
    a_user_skill(&home);
    let out = jack(&home)
        .args([
            "--model",
            "jack-test",
            // `Explore` is a built-in agent type, always on this session's roster — no plugin agent
            // is needed, which is what makes this the reproducible half of the incident.
            "--invoke-tool",
            "Skill",
            "--input",
            "{\"name\":\"Explore\"}",
        ])
        .output()
        .expect("run jack --invoke-tool Skill");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let result: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("not JSON: {err}\n{stdout}"));
    assert_eq!(result["status"], "error", "{stdout}");
    let content = result["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("is an agent, not a skill"),
        "the error must name the mistake: {content}"
    );
    assert!(
        content.contains("Agent tool"),
        "the error must name the tool that works: {content}"
    );
    assert!(
        content.contains("subagent_type=\"Explore\""),
        "the error must show the exact call to re-issue: {content}"
    );
    // The old wording must be gone: "no skill named X" is what caused the blind retry.
    assert!(
        !content.contains("no skill named"),
        "the pre-#744 wording must not survive for a roster name: {content}"
    );
}

#[test]
fn a_name_that_is_neither_skill_nor_agent_keeps_the_plain_error() {
    // The control: the redirect must not swallow ordinary typos, or a bad name would be reported as
    // a wrong-tool mistake and send the caller to the wrong tool.
    let home = scratch("typo");
    a_user_skill(&home);
    let out = jack(&home)
        .args([
            "--model",
            "jack-test",
            "--invoke-tool",
            "Skill",
            "--input",
            "{\"name\":\"no-such-skill-or-agent\"}",
        ])
        .output()
        .expect("run jack --invoke-tool Skill");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let result: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("not JSON: {err}\n{stdout}"));
    assert_eq!(result["status"], "error", "{stdout}");
    let content = result["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("no skill named"),
        "an unknown name keeps the plain error: {content}"
    );
    assert!(
        !content.contains("is an agent, not a skill"),
        "an unknown name must not be redirected: {content}"
    );
}
