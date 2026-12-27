//! Tests for `jack --invoke-tool` (#46) — Jack's single-tool test surface.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

mod common;

/// How long a `jack --invoke-tool` child may run before its whole group is killed (#900).
///
/// These are single-tool runs: the shipped surface answers in a second or two. The bound exists
/// because an unbounded `output()` hangs the suite for as long as a surviving grandchild holds the
/// stdout pipe open.
const DEADLINE: Duration = Duration::from_secs(120);

/// A scratch file this test owns, removed when the test ends — on the panic path too, so a
/// failing or killed test leaves nothing behind (#644: nothing of ours accumulates on the root
/// disk). `Deref` keeps the call sites reading as a plain path, and `AsRef<Path>` covers the ones
/// that pass `&path` to `std::fs` (deref coercion does not satisfy a generic `AsRef` bound).
///
/// The directory the file lives in is a [`common::ScratchDir`], so the whole per-test directory
/// goes with the file rather than only the one name (#900).
struct ScratchFile {
    /// Kept only for its `Drop`: it removes the directory the file sits in.
    _dir: common::ScratchDir,
    path: PathBuf,
}

impl std::ops::Deref for ScratchFile {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn tmp(name: &str) -> ScratchFile {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = common::ScratchDir::new(
        std::env::temp_dir().join(format!("jack-inv-{}-{seq}", std::process::id())),
    );
    let path = dir.path().join(name);
    ScratchFile { _dir: dir, path }
}

/// Run `jack` with `args` under the [`DEADLINE`] bound.
///
/// The group/reaping machinery lives in [`common::run_bounded`], because the TMPDIR gate
/// (`tui_pty`) needs the same bounded, group-killing runner to prove the leak is gone (#900).
fn jack(args: &[&str]) -> (Option<i32>, String, String) {
    common::run_bounded(args, DEADLINE)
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
    // #574 (M3): `--invoke-tool` now runs the call through the same permission chain a live
    // session uses, and the write-scope gate asks before any write that lands outside the
    // workspace (#381) — the scratch dir is outside the process cwd, so an Edit there would be
    // refused as `denied` BEFORE the read-before-edit check this test is about ever runs. Name
    // the dir on both widenings so the call reaches the tool: `--add-write-dir` clears the
    // write-scope gate, and `--add-dir` puts the file in the session's readable scope too so the
    // refusal is the byte-pinned NOT_READ rather than the #895 out-of-scope variant (an
    // `--add-dir` root is read-only, hence both).
    let dir = path.parent().unwrap().to_str().unwrap();
    let (code, stdout, _) = jack(&[
        "--invoke-tool",
        "Edit",
        "--add-dir",
        dir,
        "--add-write-dir",
        dir,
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
    // The byte-pinned NOT_READ refusal (docs/spec/tools/edit-write.md §4): the file is in scope
    // both ways, so the only thing standing in the way is that nothing read it this session.
    // #976/#978: the refusal now carries the place underneath it, so the sentence is a PREFIX of
    // the result rather than the whole of it.
    let content = v["content"].as_str().unwrap();
    assert!(
        content.starts_with(
            "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
        ),
        "{content}"
    );
    assert!(
        content.contains("send the same edit again and it will apply"),
        "the refused call must be re-sendable as it stands: {content}"
    );
    let data = v["data"].as_str().unwrap();
    assert!(
        data.starts_with(
            "Error: <tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
        ),
        "{data}"
    );
    assert!(
        data.contains("send the same edit again and it will apply"),
        "the refused call must be re-sendable as it stands: {data}"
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
