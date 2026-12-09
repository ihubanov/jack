//! #750 — the process-environment guard and secret-assignment redaction, graded through the
//! shipped binary.
//!
//! ## Why these drive `--check-permission` instead of `--invoke-tool`
//!
//! `--invoke-tool` constructs the tool and calls it without any permission engine, so a denial
//! test written that way would *perform* the read it is meant to forbid — `cat /proc/self/environ`
//! would dump the live environment into the test's stdout, which is precisely the leak #750 is
//! about. `--check-permission` runs the same `CredentialStoreEngine` the session wraps, prints the
//! verdict, and never builds or calls the tool.
//!
//! The denial itself is unit-tested in `jack_perm` (`credentials.rs`); this file's job is the
//! end-to-end claim: the guard is wired into the binary, and its verdict is what a caller sees.

use std::io::Write as _;
use std::process::{Command, Stdio};

fn jack(args: &[&str], stdin: Option<&str>) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn jack");
    if let Some(text) = stdin {
        let mut sink = child.stdin.take().expect("stdin is piped");
        sink.write_all(text.as_bytes()).expect("write stdin");
    }
    let out = child.wait_with_output().expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The decision is JSON with a `"decision":"deny"` and a reason naming rule and cause.
fn assert_denied(tool: &str, input: &str) {
    let (code, stdout, stderr) = jack(&["--check-permission", tool, "--input", input], None);
    assert_eq!(code, Some(0), "exit code; stderr={stderr}");
    let verdict: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("JSON decision: {stdout:?}"));
    assert_eq!(
        verdict["decision"], "deny",
        "{tool} {input} must be denied: {stdout:?}"
    );
    let reason = verdict["reason"].as_str().expect("deny carries a reason");
    assert!(reason.contains("credential-store-guard"), "{reason}");
    assert!(
        reason.contains("process environment"),
        "names the cause: {reason}"
    );
}

fn assert_allowed(tool: &str, input: &str) {
    let (code, stdout, stderr) = jack(&["--check-permission", tool, "--input", input], None);
    assert_eq!(code, Some(0), "exit code; stderr={stderr}");
    let verdict: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("JSON decision: {stdout:?}"));
    assert_eq!(
        verdict["decision"], "allow",
        "{tool} {input} must be allowed: {stdout:?}"
    );
}

#[test]
fn read_of_proc_environ_is_denied_by_the_binary() {
    assert_denied("Read", r#"{"file_path":"/proc/self/environ"}"#);
    assert_denied("Read", r#"{"file_path":"/proc/1/environ"}"#);
    assert_denied("Read", r#"{"file_path":"/proc/thread-self/environ"}"#);
}

#[test]
fn bash_commands_reading_the_environment_are_denied_by_the_binary() {
    assert_denied("Bash", r#"{"command":"cat /proc/self/environ"}"#);
    // The reported incident's shape: the blob passed through `tr`. The JSON must carry `\\0`
    // and `\\n`: a raw string leaves these literal, and `\0` is not a legal JSON escape, so
    // `\"\\0\"` would be rejected by the `--input` parser before the guard ever saw it.
    assert_denied("Bash", r#"{"command":"tr '\\0' '\\n' < /proc/1/environ"}"#);
    // No path named at all — the `ps e` route.
    assert_denied("Bash", r#"{"command":"ps e"}"#);
    assert_denied("Bash", r#"{"command":"ps auxe"}"#);
}

/// The false positive that would have been worst: `ps -ef` is POSIX "select every process" and
/// prints NO environment, so refusing it would break the most common `ps` call there is.
#[test]
fn ordinary_process_inspection_is_still_allowed() {
    assert_allowed("Bash", r#"{"command":"ps -ef"}"#);
    assert_allowed("Bash", r#"{"command":"ps aux"}"#);
    assert_allowed("Read", r#"{"file_path":"/proc/self/status"}"#);
    assert_allowed("Bash", r#"{"command":"cargo test --workspace"}"#);
}

/// The tool-output half: the shipped redaction pass must mask an env-name secret before the text
/// reaches the model. Graded through `--redact-stdin`, because the tool-output redaction runs only
/// inside the agent loop and is otherwise unreachable from a binary test.
#[test]
fn secret_assignments_are_masked_in_output() {
    let raw = "GITLAB_TOKEN=glpat-live-value\nDEEPSEEK_API_KEY=sk-live-value\nPATH=/usr/bin";
    let (code, stdout, stderr) = jack(&["--redact-stdin"], Some(raw));
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert!(
        !stdout.contains("glpat-live-value"),
        "token leaked: {stdout}"
    );
    assert!(
        !stdout.contains("sk-live-value"),
        "api key leaked: {stdout}"
    );
    assert!(stdout.contains("[REDACTED]"), "mask applied: {stdout}");
    // Non-secret neighbours survive so the output stays diagnosable.
    assert!(stdout.contains("PATH=/usr/bin"), "{stdout}");
}
