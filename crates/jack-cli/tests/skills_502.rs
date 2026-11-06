//! #502 acceptance: skills are advertised by name + description only, and the `Skill` tool applies
//! a body on demand.
//!
//! Two observable properties, driven through the shipped binary:
//!
//! 1. `--dump-system-prompt` lists a skill by **name and description** and does **not** carry its
//!    body. This FAILS if a body leaks back into the prompt (the defect the issue closes).
//! 2. `--invoke-tool Skill --input {"name": …}` returns the body as the tool result, and the
//!    `--debug-file` log carries a line naming the invoked skill. This FAILS if invocation does
//!    not apply the body.
//!
//! A scratch `JACK_CONFIG_DIR`/`HOME` and cwd keep the machine's own skills out of both runs.

use std::path::{Path, PathBuf};
use std::process::Command;

const BODY_SENTINEL: &str = "SKILL-BODY-SENTINEL-502";
const DESCRIPTION: &str = "A probe skill for issue 502.";

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-502-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `<root>/.claude-plugin/plugin.json` + `<root>/skills/probe-skill/SKILL.md`.
fn plugin_with_skill(root: &Path) -> PathBuf {
    let manifest = root.join(".claude-plugin");
    std::fs::create_dir_all(&manifest).unwrap();
    std::fs::write(
        manifest.join("plugin.json"),
        "{\"name\":\"probeplug\",\"version\":\"0.0.1\"}",
    )
    .unwrap();
    let skill = root.join("skills").join("probe-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!(
            "---\nname: probe-skill\ndescription: {DESCRIPTION}\n---\n\n{BODY_SENTINEL}: do the thing.\n"
        ),
    )
    .unwrap();
    root.to_path_buf()
}

fn jack(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home);
    cmd
}

#[test]
fn the_prompt_lists_a_skill_without_its_body() {
    let home = scratch("prompt");
    let root = plugin_with_skill(&home.join("plug"));
    let out = jack(&home)
        .args([
            "--plugin-dir",
            root.to_str().expect("utf-8 plugin root"),
            "--model",
            "jack-test",
            "--dump-system-prompt",
        ])
        .output()
        .expect("run jack --dump-system-prompt");
    let prompt = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(
        prompt.contains("probeplug:probe-skill"),
        "the prompt must name the skill: {prompt}"
    );
    assert!(
        prompt.contains(DESCRIPTION),
        "the prompt must carry the skill's description: {prompt}"
    );
    assert!(
        prompt.contains("`Skill` tool"),
        "the catalog must tell the model how to load a body: {prompt}"
    );
    assert!(
        !prompt.contains(BODY_SENTINEL),
        "the skill BODY leaked into the prompt; bodies must load on demand only: {prompt}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn invoking_a_skill_applies_its_body_and_writes_a_debug_line() {
    let home = scratch("invoke");
    let root = plugin_with_skill(&home.join("plug"));
    let debug_path = home.join("debug.txt");
    let out = jack(&home)
        .args([
            "--plugin-dir",
            root.to_str().expect("utf-8 plugin root"),
            "--invoke-tool",
            "Skill",
            "--input",
            "{\"name\":\"probeplug:probe-skill\"}",
            "--debug-file",
            debug_path.to_str().expect("utf-8 debug path"),
        ])
        .output()
        .expect("run jack --invoke-tool Skill");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("invoke-tool prints one JSON object");
    assert_eq!(value["status"], "ok", "result: {value}");
    let content = value["content"].as_str().unwrap_or_default();
    assert!(
        content.contains(BODY_SENTINEL),
        "invocation must apply the skill body, got: {content:?}"
    );

    let log = std::fs::read_to_string(&debug_path).expect("--debug-file was written");
    let line = log
        .lines()
        .find(|line| line.contains("skill-invoked"))
        .unwrap_or_else(|| panic!("no skill invocation line in the debug log:\n{log}"));
    assert!(
        line.contains("name=probeplug:probe-skill"),
        "the debug line must name the invoked skill: {line}"
    );
    // The measured witness for the issue's `--debug` requirement.
    eprintln!("WITNESS #502: {line}");

    let _ = std::fs::remove_dir_all(&home);
}
