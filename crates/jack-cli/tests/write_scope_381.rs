//! #381 — the write-scope gate, graded through the shipped binary.
//!
//! ## What this claims
//!
//! The unit tests in `jack_perm::write_scope` prove the *predicate*. This file proves the
//! end-to-end claim the issue makes: the gate is **wired into Jack**, so every entry path gets it
//! with no hook setup, and the verdict a caller sees is the gate's.
//!
//! Driving `--check-permission` (not `--invoke-tool`) is deliberate: the question here is what the
//! policy ANSWERS for a write outside the workspace, and the answer must be `ask` — never a silent
//! `allow` (the reported bug) and never a `deny` (which would refuse an ordinary operator task).
//!
//! `--check-permission` builds its `PermissionContext` from the process's current directory, so
//! each test runs the binary with `current_dir` set to a temp workspace and names an absolute path
//! in a DIFFERENT temp directory as the target.

use std::path::{Path, PathBuf};
use std::process::Command;

fn jack_in(cwd: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A scratch workspace plus a sibling directory that is outside it.
fn roots(tag: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("jack-381-{tag}-{}", std::process::id()));
    let ws = base.join("workspace");
    let outside = base.join("elsewhere");
    std::fs::create_dir_all(&ws).expect("workspace dir");
    std::fs::create_dir_all(&outside).expect("outside dir");
    (ws, outside)
}

/// Judge a `Write`/`Edit` call and return its decision object.
fn decision(ws: &Path, extra: &[&str], tool: &str, path: &Path) -> serde_json::Value {
    let input = serde_json::json!({ "file_path": path.display().to_string() }).to_string();
    let mut args = vec!["--check-permission", tool, "--input", &input];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = jack_in(ws, &args);
    assert_eq!(code, Some(0), "exit code; stderr={stderr}");
    serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("JSON decision: {stdout:?}"))
}

// --- ASK: a write outside the workspace and outside any --add-write-dir root ----------------

#[test]
fn a_write_outside_the_workspace_asks_instead_of_allowing() {
    let (ws, outside) = roots("write-ask");
    let verdict = decision(&ws, &[], "Write", &outside.join("note.md"));
    assert_eq!(
        verdict["decision"], "ask",
        "an out-of-root Write must ASK, never silently allow: {verdict}"
    );
    let reason = verdict["reason"].as_str().expect("ask carries a reason");
    assert!(
        reason.contains("write-scope"),
        "the ask must name this gate so a lane can tell it from a mode prompt: {reason}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

#[test]
fn an_edit_outside_the_workspace_asks_too() {
    let (ws, outside) = roots("edit-ask");
    let verdict = decision(&ws, &[], "Edit", &outside.join("lib.rs"));
    assert_eq!(
        verdict["decision"], "ask",
        "the gate covers Edit as well as Write: {verdict}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

// --- ALLOW: inside the workspace, and under an --add-write-dir root -------------------------

#[test]
fn a_write_inside_the_workspace_is_untouched() {
    let (ws, _outside) = roots("inside");
    let verdict = decision(&ws, &[], "Write", &ws.join("src").join("lib.rs"));
    assert_eq!(
        verdict["decision"], "allow",
        "a write in the session's own tree needs no boundary question: {verdict}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

#[test]
fn add_write_dir_pre_approves_the_write() {
    let (ws, outside) = roots("write-dir");
    let root = outside.display().to_string();
    let verdict = decision(
        &ws,
        &["--add-write-dir", &root],
        "Write",
        &outside.join("note.md"),
    );
    assert_eq!(
        verdict["decision"], "allow",
        "--add-write-dir is the explicit write pre-approval: {verdict}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

#[test]
fn add_dir_alone_stays_read_only_for_writes() {
    let (ws, outside) = roots("read-dir");
    let root = outside.display().to_string();
    // `--add-dir` widens READING only. The write side must still ask.
    let verdict = decision(
        &ws,
        &["--add-dir", &root],
        "Write",
        &outside.join("note.md"),
    );
    assert_eq!(
        verdict["decision"], "ask",
        "an --add-dir root is read-only for writes and must not pre-approve one: {verdict}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

// --- The non-write tools are not this gate's business ---------------------------------------

#[test]
fn a_read_outside_the_workspace_is_not_this_gate() {
    let (ws, outside) = roots("read-tool");
    let verdict = decision(&ws, &[], "Read", &outside.join("note.md"));
    assert!(
        verdict["decision"] != "ask",
        "the read scope answers for reads, not the write gate: {verdict}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

// --- M3 (#574 review): `--invoke-tool` EXECUTES the call, so it must be on the same gate ------
//
// `--check-permission` above proves what the policy ANSWERS without running anything.
// `--invoke-tool` is the other half: it builds the tool set and calls `tool.call`. Before this,
// that path built NO permission engine at all — `add_write_dir` was not even a parameter — so
// `jack --invoke-tool Write --input '{"file_path":"/elsewhere/x","content":"y"}'` wrote outside
// the workspace with nothing asked. These arms assert the FILESYSTEM, not the engine's report: a
// denied arm must leave its target absent.

/// Run one `--invoke-tool` call with `ws` as the process cwd; return the exit code and the
/// printed outcome object.
fn invoke(
    ws: &Path,
    extra: &[&str],
    tool: &str,
    input: &serde_json::Value,
) -> (Option<i32>, serde_json::Value) {
    let raw = input.to_string();
    let mut args = vec!["--invoke-tool", tool, "--input", raw.as_str()];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = jack_in(ws, &args);
    let parsed = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("outcome JSON ({err}): stdout={stdout:?} stderr={stderr:?}"));
    (code, parsed)
}

#[test]
fn invoke_tool_write_outside_the_workspace_is_denied_and_writes_nothing() {
    let (ws, outside) = roots("invoke-denied");
    let target = outside.join("note.md");
    let input = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "y",
    });
    let (code, out) = invoke(&ws, &[], "Write", &input);
    assert_eq!(
        code,
        Some(0),
        "a denied call is still a completed call: {out}"
    );
    assert_eq!(
        out["status"], "denied",
        "an out-of-root --invoke-tool Write must be refused by the gate: {out}"
    );
    let reason = out["content"].as_str().unwrap_or_default();
    assert!(
        reason.contains("write-scope"),
        "the refusal must name this gate so a lane can tell it from any other: {reason}"
    );
    assert!(
        !target.exists(),
        "--invoke-tool wrote outside the workspace: {out}"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

#[test]
fn invoke_tool_write_inside_the_workspace_still_writes() {
    // The positive control: wiring the gate must not turn the single-tool surface read-only.
    let (ws, _outside) = roots("invoke-inside");
    let target = ws.join("note.md");
    let input = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "inside",
    });
    let (code, out) = invoke(&ws, &[], "Write", &input);
    assert_eq!(code, Some(0), "harness error on an ordinary call: {out}");
    assert_eq!(
        out["status"], "ok",
        "an in-workspace write needs no boundary question: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("the file was written"),
        "inside"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}

#[test]
fn invoke_tool_write_is_pre_approved_by_add_write_dir() {
    let (ws, outside) = roots("invoke-add-write-dir");
    let target = outside.join("note.md");
    let root = outside.display().to_string();
    let input = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "granted",
    });
    let (code, out) = invoke(&ws, &["--add-write-dir", &root], "Write", &input);
    assert_eq!(code, Some(0), "harness error on an ordinary call: {out}");
    assert_eq!(
        out["status"], "ok",
        "--add-write-dir is the explicit write pre-approval: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("the file was written"),
        "granted"
    );
    let _ = std::fs::remove_dir_all(ws.parent().unwrap());
}
