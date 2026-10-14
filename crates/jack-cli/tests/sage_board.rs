//! #185: the board must not lie. Run the shipped `--sage-board` probe — which drives the **same**
//! registered tool surface the live turn advertises — with no node reachable, and assert every
//! kanban step is a **loud error**, never `ok` with an empty payload.
//!
//! The defect this catches: the old `is_kanban_tool` bypass answered `sage_backlog` from a
//! process-local store with `is_error:false` and an empty board while **no node existed**. A green
//! suite is not evidence here — the defect lived through a fully green pipeline — so the assertion
//! is specifically "no kanban tool returned `ok`".

use std::process::Command;

/// Run the shipped `--sage-board` probe pinned to the OFFLINE path: no configured node, no bundled
/// node binary, an empty config home. Returns (exit code, steps, stderr).
fn run_board() -> (Option<i32>, Vec<serde_json::Value>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--sage-board")
        // Jack's own name (#207); `SAGE_API_URL` is ignored now, removed only for documentation.
        .env_remove("JACK_SAGE_URL")
        .env_remove("SAGE_API_URL")
        .env_remove("JACK_EMBED_URL")
        .env_remove("SAGE_AGENT_KEY")
        // Force `ensure()` to fail deterministically (no node can be started), so the probe takes
        // the Broken path rather than a developer's live node.
        .env("JACK_SAGE_BIN", "/nonexistent-sage-gui")
        .env(
            "JACK_CONFIG_DIR",
            std::env::temp_dir().join("jack-185-probe-empty"),
        )
        .output()
        .expect("run jack --sage-board");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let steps = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("a step record is valid JSON"))
        .collect();
    (
        out.status.code(),
        steps,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn board_probe_reports_no_silent_empty_board_without_a_node() {
    let (code, steps, stderr) = run_board();

    // Every kanban tool is a loud error — the board did not lie.
    assert_eq!(code, Some(0), "the board stayed honest: {stderr}");
    assert_eq!(steps.len(), 4, "backlog, task, reflect, turn");
    for step in &steps {
        assert_ne!(
            step["status"], "ok",
            "a kanban tool returned `ok` with no node — the #185 lie: {step}"
        );
        assert_eq!(step["status"], "error", "{step}");
        let content = step["content"].as_str().unwrap_or("");
        assert!(
            content.contains("failed") || content.contains("node") || content.contains("wire"),
            "the error must name the failure in the model-visible content: {step}"
        );
    }

    // The absent brain is announced at STARTUP, not only at call time (#147/#185).
    assert!(
        stderr.contains("SAGE node unavailable") || stderr.contains("SAGE configuration error"),
        "startup must say the node is absent: {stderr}"
    );
}
