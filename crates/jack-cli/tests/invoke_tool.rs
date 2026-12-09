//! Tests for `jack --invoke-tool` (#46) — Jack's single-tool test surface.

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

/// A scratch file this test owns, removed when the test ends — on the panic path too, so a
/// failing or killed test leaves nothing behind (#644: nothing of ours accumulates on the root
/// disk). `Deref` keeps the call sites reading as a plain path, and `AsRef<Path>` covers the ones
/// that pass `&path` to `std::fs` (deref coercion does not satisfy a generic `AsRef` bound).
struct ScratchFile(std::path::PathBuf);

impl std::ops::Deref for ScratchFile {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::path::Path> for ScratchFile {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn tmp(name: &str) -> ScratchFile {
    ScratchFile(std::env::temp_dir().join(format!("jack-inv-{}-{name}", std::process::id())))
}

#[test]
fn read_reports_numbered_content_and_raw_data() {
    let path = tmp("read.txt");
    std::fs::write(&path, "alpha\nbravo\n").unwrap();
    let dir = std::env::temp_dir();
    let dir = dir.to_str().unwrap();
    let input = format!("{{\"file_path\":\"{}\"}}", path.display());

    // WITHOUT `--add-dir`: the temp dir is OUTSIDE the process cwd, so the cross-tree read
    // scope (#142) refuses it — the fail-first half. A permission bypass does not widen scope,
    // so `--no-guardrails` does not change this.
    let (_code, denied, _) = jack(&[
        "--no-guardrails",
        "--invoke-tool",
        "Read",
        "--input",
        &input,
    ]);
    let v: serde_json::Value = serde_json::from_str(&denied).unwrap();
    assert_eq!(
        v["status"], "error",
        "an out-of-scope read must be refused, not silently allowed: {denied}"
    );

    // WITH `--add-dir`: the same read succeeds — the positive control for the flag.
    let (code, stdout, _) = jack(&["--invoke-tool", "Read", "--add-dir", dir, "--input", &input]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["content"], "1\talpha\n2\tbravo\n3\t"); // model-facing, numbered
    assert_eq!(v["data"]["file"]["content"], "alpha\nbravo\n"); // record, raw
}

#[test]
fn edit_without_a_prior_read_is_error_but_exit_zero() {
    let path = tmp("edit.txt");
    std::fs::write(&path, "present\n").unwrap();
    let (code, stdout, _) = jack(&[
        "--invoke-tool",
        "Edit",
        "--input",
        &format!(
            "{{\"file_path\":\"{}\",\"old_string\":\"present\",\"new_string\":\"x\"}}",
            path.display()
        ),
    ]);
    // A tool-level error is a *result*, not a harness failure → exit 0.
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "error");
    // #895: a temp file outside the session's readable scope gets the scope-naming variant of
    // the not-read refusal; either variant must still be the not-read refusal.
    let content = v["content"].as_str().unwrap_or_default();
    assert!(
        content.starts_with("<tool_use_error>File has not been read yet")
            && content.ends_with("</tool_use_error>"),
        "{content}"
    );
    let data = v["data"].as_str().unwrap_or_default();
    assert!(
        data.starts_with("Error: File has not been read yet"),
        "{data}"
    );
}

#[test]
fn unknown_tool_is_a_harness_error_exit_two() {
    let (code, stdout, _) = jack(&["--invoke-tool", "Nope"]);
    assert_eq!(code, Some(2));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "error");
}

#[test]
fn bad_input_json_is_a_harness_error_exit_two() {
    let (code, _, _) = jack(&["--invoke-tool", "Read", "--input", "not json"]);
    assert_eq!(code, Some(2));
}

// #364: `--invoke-tool-commit` modifies the single-tool surface; alone it is a harness error,
// never a silently ignored flag (a caller that asked for a commit must not exit 0 having run
// nothing).
#[test]
fn invoke_tool_commit_without_invoke_tool_is_refused() {
    let (code, stdout, stderr) = jack(&["--invoke-tool-commit"]);
    assert_eq!(code, Some(2));
    assert!(
        stdout.is_empty(),
        "a refused flag must print no tool object"
    );
    assert!(
        stderr.contains("--invoke-tool-commit only applies to --invoke-tool"),
        "the refusal must name the flag it needs: {stderr}"
    );
}
