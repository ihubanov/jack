//! #780: a successful `Read` licenses the `Edit`/`Write` that follows it — across path
//! SPELLINGS, and in the order the calls actually arrive.
//!
//! The defect: lanes were refused with `File has not been read yet` immediately after `1 read` of
//! the same path, and fell back to heredocs — which bypass the edit safety net entirely. Three
//! distinct keys were suspected (a symlinked directory, a `~` spelling, the session scratch
//! remap) plus the ordering of a read and an edit emitted in one step.
//!
//! These tests drive the real binary. `--invoke-tool-script` runs several calls over ONE tool set,
//! because the ledger lives on the tools and `--invoke-tool` builds a fresh set per process: two
//! invocations could never show whether a read licensed the edit that follows.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run a script of calls over one tool set. Every root in `dirs` is passed as `--add-dir`, so a
/// file under one is in scope and its read is an ordinary one.
fn script(calls: &str, dirs: &[&Path]) -> Vec<serde_json::Value> {
    // A counter, not the call count: two tests in this crate run in parallel and several of their
    // scripts are the same length, so the pid alone would collide.
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("jack-780-script-{}-{seq}.json", std::process::id()));
    std::fs::write(&path, calls).expect("write script");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--invoke-tool-script").arg(&path);
    for dir in dirs {
        cmd.arg("--add-dir").arg(dir);
    }
    let out = cmd.output().expect("run jack");
    let _ = std::fs::remove_file(&path);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("script output is not JSON: {e}\n{stdout}"))
}

/// A directory this test owns, removed on the panic path too.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(tag: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!("jack-780-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    Scratch(dir)
}

/// The edit call for `path`, as script JSON.
fn edit(path: &str) -> String {
    format!(
        r#"{{"name":"Edit","input":{{"file_path":{},"old_string":"present","new_string":"changed"}}}}"#,
        serde_json::to_string(path).unwrap()
    )
}

fn read(path: &str) -> String {
    format!(
        r#"{{"name":"Read","input":{{"file_path":{}}}}}"#,
        serde_json::to_string(path).unwrap()
    )
}

/// The same path, spelled through the absolute, the `~/`-expanded and the symlinked forms, must
/// all license the edit: the ledger key is the file, not the spelling (#780).
#[test]
fn a_read_licenses_an_edit_across_the_path_spellings() {
    let dir = scratch("spellings");
    let file = dir.join("resume.md");
    std::fs::write(&file, "present\n").expect("write");

    // A symlinked directory beside the real one: the test's stand-in for a linked scratch tree.
    let link_parent = scratch("links");
    let link = link_parent.join("via-link");
    std::os::unix::fs::symlink(&*dir, &link).expect("symlink");

    // The `~/` spelling only means this file if the file IS under the home dir, so make a second
    // file there for that arm and skip it when the home dir is not writable.
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let home_file = home
        .as_ref()
        .map(|h| h.join(format!("jack-780-home-{}.md", std::process::id())));
    if let Some(home_file) = home_file.as_ref() {
        std::fs::write(home_file, "present\n").expect("write home file");
    }

    let absolute = file.display().to_string();
    let linked = link.join("resume.md").display().to_string();
    let mut calls: Vec<String> = vec![read(&absolute), edit(&linked)];
    if let Some(home_file) = home_file.as_ref() {
        let tilde = format!("~/{}", home_file.file_name().unwrap().to_string_lossy());
        calls.push(read(&tilde));
        calls.push(edit(&tilde));
    }
    // Home is a second rooted tree: the `~/` arm lives there and must be in scope to be a
    // successful read at all (an out-of-scope read is correctly unrecorded, #680).
    let mut roots: Vec<&Path> = vec![&dir];
    if let Some(home) = home.as_deref() {
        roots.push(home);
    }
    let out = script(&format!("[{}]", calls.join(",")), &roots);

    // The read through the absolute path licenses the edit through the SYMLINKED one.
    assert_eq!(
        out[1]["status"], "ok",
        "the symlinked spelling of a read file must edit: {}",
        out[1]["content"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\n");

    if out.len() > 2 {
        // The record has arm through `~/`: read and edit must agree on one key.
        assert_eq!(
            out[3]["status"], "ok",
            "a `~/` read must license a `~/` edit: {}",
            out[3]["content"]
        );
        assert_eq!(
            std::fs::read_to_string(home_file.as_ref().unwrap()).unwrap(),
            "changed\n"
        );
        let _ = std::fs::remove_file(home_file.as_ref().unwrap());
    }
}

/// The ordering half: a read and an edit of one file in the SAME parallel step run in array order,
/// so the read is recorded before the edit checks it. The reverse order is the control.
#[test]
fn a_read_and_an_edit_in_one_parallel_step_are_ordered() {
    let dir = scratch("order");
    let file = dir.join("step.md");
    std::fs::write(&file, "present\n").expect("write");
    let path = file.display().to_string();

    // Emitted in one step, read first: the observed failure was this pair being refused.
    let out = script(&format!("[{},{}]", read(&path), edit(&path)), &[&dir]);
    assert_eq!(
        out[1]["status"], "ok",
        "a read emitted first in the same step must license the edit: {}",
        out[1]["content"]
    );

    // The control: edit first in the step, and it is correctly refused.
    std::fs::write(&file, "present\n").expect("reset");
    let out = script(&format!("[{},{}]", edit(&path), read(&path)), &[&dir]);
    assert_eq!(
        out[0]["status"], "error",
        "an edit BEFORE the read in the step is still unlicensed"
    );
    assert_eq!(
        out[0]["content"],
        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
    );
}

/// The safety net itself: no prior read, no edit. A tightening that let every edit through would
/// pass the two tests above and still be wrong.
#[test]
fn an_edit_with_no_prior_read_is_still_refused() {
    let dir = scratch("unread");
    let file = dir.join("untouched.md");
    std::fs::write(&file, "present\n").expect("write");

    let out = script(&format!("[{}]", edit(&file.display().to_string())), &[&dir]);
    assert_eq!(out[0]["status"], "error");
    assert_eq!(
        out[0]["content"],
        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "present\n");
}

/// `Write` to an existing file is gated the same way, and is licensed by the same read.
#[test]
fn a_read_also_licenses_a_write_across_spellings() {
    let dir = scratch("write");
    let file = dir.join("rewrite.md");
    std::fs::write(&file, "present\n").expect("write");
    let link_parent = scratch("write-links");
    let link = link_parent.join("via-link");
    std::os::unix::fs::symlink(&*dir, &link).expect("symlink");

    let write = format!(
        r#"{{"name":"Write","input":{{"file_path":{},"content":"new\n"}}}}"#,
        serde_json::to_string(&link.join("rewrite.md").display().to_string()).unwrap()
    );
    let out = script(
        &format!("[{},{}]", read(&file.display().to_string()), write),
        &[&dir],
    );
    assert_eq!(
        out[1]["status"], "ok",
        "a Write through the symlinked spelling must be licensed by the read: {}",
        out[1]["content"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\n");
}
