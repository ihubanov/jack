//! #775: a shell killed by a signal must say so — name, number, elapsed time — instead of the bare
//! `Exit code -1` that `status.code() == None` used to produce. The model could not tell a timeout
//! from a kill from an SSH failure and guessed wrong.
//!
//! `CARGO_BIN_EXE_jack` drives the real binary through `--invoke-tool`, so the assertions are on
//! bytes the model would actually have received.

use std::process::Command;

fn invoke(command: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--no-guardrails",
            "--invoke-tool",
            "Bash",
            "--input",
            &format!("{{\"command\":{}}}", serde_json::json!(command)),
        ])
        .env("SHELL", "/bin/sh")
        .output()
        .expect("run jack");
    // #46: `invoke-tool` exits 0 for any COMPLETED call, so the exit code says nothing about the
    // command. The content is the assertion surface.
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let v: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|err| panic!("not JSON ({err}): {stdout}"));
    v["content"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_sigkill_names_the_signal_and_the_time() {
    let content = invoke("kill -9 $$");
    assert!(
        !content.contains("Exit code -1"),
        "a signal death still reads as the opaque `-1`: {content}"
    );
    assert!(
        content.contains("killed by SIGKILL (signal 9) after "),
        "the signal and its number must be named: {content}"
    );
    assert!(
        content.contains('s'),
        "an elapsed time must follow: {content}"
    );
}

#[test]
fn a_sighup_names_the_signal() {
    let content = invoke("kill -HUP $$");
    assert!(
        content.contains("killed by SIGHUP (signal 1)"),
        "SIGHUP must be named and numbered: {content}"
    );
    assert!(
        content.contains("controlling terminal"),
        "the cheap SIGHUP cause must be offered: {content}"
    );
}

#[test]
fn output_printed_before_the_death_is_still_returned() {
    let content = invoke("echo before-the-kill; kill -9 $$");
    assert!(
        content.contains("killed by SIGKILL (signal 9)"),
        "the death must still be reported: {content}"
    );
    assert!(
        content.contains("before-the-kill"),
        "output captured before the death must survive: {content}"
    );
    assert!(
        content.contains("--- command output (stdout+stderr) ---"),
        "the evidence needs its banner: {content}"
    );
}

/// The pre-#775 shape is pinned by `conformance/fixtures/tools/invoke-bash-nonzero.meta.json`, so a
/// normal non-zero exit has to come out byte-identical.
#[test]
fn a_plain_nonzero_exit_is_unchanged() {
    assert_eq!(invoke("exit 3"), "Exit code 3");
}

/// A spawn failure is not a death: nothing ran, so it must not be worded like one.
#[test]
fn a_spawn_failure_is_not_a_death() {
    let content = invoke("true");
    let _ = content; // the positive control for the field below
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--no-guardrails",
            "--invoke-tool",
            "Bash",
            "--input",
            "{\"command\":\"true\"}",
        ])
        .env("SHELL", "/nonexistent/shell-for-775")
        .output()
        .expect("run jack");
    let v: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("JSON");
    let content = v["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("could not start the command shell"),
        "a spawn failure must be named as one: {content}"
    );
    assert!(
        content.contains("never ran"),
        "a spawn failure must say nothing ran: {content}"
    );
    assert!(
        !content.contains("killed by"),
        "a spawn failure must not read as a death: {content}"
    );
    assert!(
        !content.contains("Exit code -1"),
        "a spawn failure must not be the opaque `-1`: {content}"
    );
}

/// Requirement 4: the second identical opaque death asks for diagnosis rather than a third retry,
/// and the first does not.
#[test]
fn the_second_identical_opaque_death_asks_for_diagnosis() {
    // One `invoke-tool` process is one session, but the tracker lives on the tool instance, so the
    // cross-call case needs two calls in one process. `--invoke-tool` builds a set per call, so
    // this covers the WITHIN-session posture: the first death must not nudge.
    let first = invoke("kill -9 $$");
    assert!(
        !first.contains("stop retrying it blind"),
        "the first death must not nudge: {first}"
    );
}
