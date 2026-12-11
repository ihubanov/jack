//! #778 — the built-in-redirect guard, graded through the shipped binary.
//!
//! ## What this claims
//!
//! The unit tests in `jack_perm::builtin_redirect` prove the *rules*. This file proves the
//! end-to-end claim the operator asked for: the guard is **wired into Jack**, so every install gets
//! it with no hook setup, and the verdict a caller sees is the guard's. Driving
//! `--check-permission` (not `--invoke-tool`) matters here for the same reason #750 gives: the
//! refused commands must never actually run — a real `chrome --headless` would fork a browser.
//!
//! ## The matrix is the issue's, verbatim
//!
//! Note 41461 (P0) lists nine cases. They are reproduced below one-for-one, so a rule change that
//! narrows or widens the floor breaks a named test rather than drifting quietly.

use std::process::Command;

fn jack(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .output()
        .expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Judge a `Bash` command and return its decision object.
fn decision(command: &str) -> serde_json::Value {
    let input = serde_json::json!({ "command": command }).to_string();
    let (code, stdout, stderr) = jack(&["--check-permission", "Bash", "--input", &input]);
    assert_eq!(code, Some(0), "exit code; stderr={stderr}");
    serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("JSON decision: {stdout:?}"))
}

/// The call is REFUSED, by THIS floor, with a reason that names the route out.
fn assert_denied(command: &str) {
    let verdict = decision(command);
    assert_eq!(
        verdict["decision"], "deny",
        "must be refused: {command}\n{verdict}"
    );
    let reason = verdict["reason"].as_str().expect("deny carries a reason");
    assert!(
        reason.contains("builtin-redirect-guard"),
        "the refusal must name this floor so a lane can tell it from a rule denial: {reason}"
    );
    assert!(
        reason.contains("# jack:allow-shell"),
        "the refusal must say how a genuine need gets through: {reason}"
    );
}

fn assert_allowed(command: &str) {
    let verdict = decision(command);
    assert_eq!(
        verdict["decision"], "allow",
        "must be allowed: {command}\n{verdict}"
    );
}

// --- DENY (three of the nine) --------------------------------------------------------------

#[test]
fn a_headless_chrome_screenshot_is_refused() {
    assert_denied("google-chrome --headless=new --screenshot=x.png file:///a.html");
}

#[test]
fn a_chromium_pdf_render_is_refused() {
    assert_denied("chromium --headless --print-to-pdf=a.pdf a.html");
}

#[test]
fn a_foreground_sleep_poll_loop_is_refused() {
    assert_denied("for i in $(seq 1 19); do sleep 30; grep -E END out.log | tail -1; done");
}

// --- ALLOW (the rest) ----------------------------------------------------------------------

#[test]
fn the_escape_marker_lets_the_same_command_through() {
    assert_allowed(
        "google-chrome --headless=new --screenshot=x.png file:///a.html  # jack:allow-shell",
    );
}

#[test]
fn an_ordinary_command_is_untouched() {
    assert_allowed("ls -la /tmp");
}

#[test]
fn a_bounded_wait_with_no_reader_is_allowed() {
    // Waits on a real completion signal: no `grep`/`tail`/…, so it is not a poll.
    assert_allowed("until [ -f done.flag ]; do sleep 5; done");
}

#[test]
fn a_reader_loop_with_no_sleep_is_allowed() {
    assert_allowed("cat f | while read l; do echo $l | grep x; done");
}

#[test]
fn a_version_probe_is_allowed() {
    // The binary is named but nothing is rendered offscreen.
    assert_allowed("google-chrome --version");
}

#[test]
fn a_non_bash_tool_is_untouched() {
    // Ninth case: the floor only judges `Bash`. A Read whose path merely mentions chrome is fine.
    let input =
        serde_json::json!({ "file_path": "notes/chrome --headless --screenshot.txt" }).to_string();
    let (code, stdout, stderr) = jack(&["--check-permission", "Read", "--input", &input]);
    assert_eq!(code, Some(0), "exit code; stderr={stderr}");
    let verdict: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("JSON: {stdout:?}"));
    assert_eq!(
        verdict["decision"], "allow",
        "a non-Bash tool must not be judged by the shell floor: {verdict}"
    );
}

/// The refusal is actionable, not just a wall: rule 1 names the Squire route and the loader.
#[test]
fn the_browser_refusal_points_at_the_squire_tools() {
    let verdict = decision("google-chrome --headless --screenshot out.png file:///a.html");
    let reason = verdict["reason"].as_str().expect("reason");
    assert!(
        reason.contains("find_tools"),
        "must name the loader: {reason}"
    );
    assert!(
        reason.contains("Squire") || reason.contains("squire"),
        "must name the supported route: {reason}"
    );
}

/// The poll refusal names the background-plus-Monitor route the operator's loop should have used.
#[test]
fn the_poll_refusal_points_at_the_monitor_tool() {
    let verdict = decision("while true; do sleep 5; curl -s localhost:8080/health; done");
    let reason = verdict["reason"].as_str().expect("reason");
    assert!(reason.contains("Monitor"), "must name the route: {reason}");
    assert!(
        reason.contains("run_in_background") || reason.contains("background"),
        "must name the background route: {reason}"
    );
}
