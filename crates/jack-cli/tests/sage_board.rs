//! #185 + #436: the board must not lie. Run the shipped `--sage-board` probe — which drives the
//! **same** registered tool surface the live turn advertises — with no node reachable.
//!
//! #436: the task board and its writes are Jack's LOCAL store, so `sage_backlog`/`sage_task` are
//! honestly `ok` without a node (the #185 "silent empty board" concern no longer applies: the board
//! really is local). The two node-dependent tools (`sage_reflect`/`sage_turn`) must still be loud
//! errors. A green suite is not evidence here — the #185 defect lived through a fully green
//! pipeline — so the assertions name each tool's contract explicitly.

use std::process::Command;

/// Run the shipped `--sage-board` probe pinned to the OFFLINE path: no configured node, no bundled
/// node binary, an empty config home. Returns (exit code, steps, stderr).
fn run_board() -> (Option<i32>, Vec<serde_json::Value>, String) {
    // #436: a UNIQUE config home per run — the create step now writes a durable local store there,
    // so a fixed scratch dir would leak rows into the next run.
    let home = std::env::temp_dir().join(format!(
        "jack-436-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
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
        .env("JACK_CONFIG_DIR", &home)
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
fn board_probe_serves_the_local_board_and_fails_node_tools_without_a_node() {
    let (code, steps, stderr) = run_board();

    assert_eq!(code, Some(0), "the board stayed honest: {stderr}");
    assert_eq!(steps.len(), 4, "backlog, task, reflect, turn");

    // #436: the board READ is local and honest with no node.
    assert_eq!(steps[0]["tool"], "sage_backlog");
    assert_eq!(steps[0]["status"], "ok", "{}", steps[0]);
    let board = steps[0]["content"].as_str().unwrap_or("");
    assert!(
        board.contains("Task board (local)"),
        "the board must be the local one: {}",
        steps[0]
    );
    assert_eq!(steps[0]["data"], serde_json::json!([]));

    // #436: the CREATE is local too — never a loud "no node" error.
    assert_eq!(steps[1]["tool"], "sage_task");
    assert_eq!(steps[1]["status"], "ok", "{}", steps[1]);

    // The two node-dependent kanban tools must still be loud errors — the #185 contract.
    for step in &steps[2..] {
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
