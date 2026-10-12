//! End-to-end SAGE kanban round trip (#140): run the shipped `jack --sage-board` surface and
//! assert the raw output shows a task created `planned`, read back through `sage_backlog`, then
//! advanced `planned → in_progress → done`. This runs the **binary** (the same tool surface the
//! live turn advertises), not a unit stub, so it proves the kanban tools are wired end to end.

use std::process::Command;

/// The `--sage-board` step records as JSON values, in order.
fn run_board() -> Vec<serde_json::Value> {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--sage-board")
        .output()
        .expect("run jack --sage-board");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "jack --sage-board exited {:?}: {stderr}\n{stdout}",
        out.status
    );
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("a step record is valid JSON"))
        .collect()
}

#[test]
fn sage_board_shows_planned_to_in_progress_to_done() {
    let steps = run_board();
    assert_eq!(
        steps.len(),
        5,
        "create, backlog, in_progress, done, backlog"
    );

    // Step 0 — create: `planned`.
    assert_eq!(steps[0]["tool"], "sage_task");
    assert_eq!(steps[0]["status"], "ok");
    assert_eq!(steps[0]["data"]["task_status"], "planned");
    let id = steps[0]["data"]["memory_id"].as_str().expect("memory_id");

    // Step 1 — backlog shows the task as `planned`.
    assert_eq!(steps[1]["tool"], "sage_backlog");
    let board = steps[1]["data"].as_array().expect("backlog array");
    assert!(
        board
            .iter()
            .any(|t| t["memory_id"] == id && t["task_status"] == "planned"),
        "the created task must be readable through sage_backlog: {board:?}"
    );

    // Steps 2/3 — the transition.
    assert_eq!(steps[2]["data"]["task_status"], "in_progress");
    assert_eq!(steps[3]["data"]["task_status"], "done");

    // Step 4 — the final board shows `done`.
    let final_board = steps[4]["data"].as_array().expect("final backlog array");
    assert!(
        final_board
            .iter()
            .any(|t| t["memory_id"] == id && t["task_status"] == "done"),
        "the task must end `done` on the board: {final_board:?}"
    );
}
