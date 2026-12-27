//! #780: a successful `Read` licenses the `Edit`/`Write` that follows it — across path
//! SPELLINGS, and in the order the calls actually arrive.
//!
//! The defect: lanes were refused with `File has not been read yet` immediately after `1 read` of
//! the same path, and fell back to heredocs — which bypass the edit safety net entirely. Three
//! distinct keys were suspected (a symlinked directory, a `~` spelling, the session scratch
//! remap) plus the ordering of a read and an edit emitted in one step.
//!
//! These tests drive the real binary. `--invoke-tool-script` runs several calls over ONE tool set,
//! because `--invoke-tool` builds a fresh set per process: two invocations could never show whether
//! a read licensed the edit that follows.
//!
//! ## Note 44197: a ranged read licenses only its own window
//!
//! One 40-line `offset`/`limit` read used to license an edit ANYWHERE in the file — the ledger
//! recorded the path and nothing else. Seen live in a long folded session: an in-range edit was
//! refused while reads and edits of the same path were churning, and the model patched with python
//! instead. A ranged read now records the lines it showed, an edit inside them is licensed, and an
//! edit outside them is refused with the same byte-pinned message (the text it wants to replace is
//! text it has not been shown).
//!
//! The companion property — that the ledger survives a REBUILT set (a spawned child, `/resume`,
//! a re-registration), so a fold or a rebuild cannot lose the record — is
//! `jack_tools::tests::a_read_licenses_an_edit_through_a_rebuilt_set`, in-crate because two sets
//! can only be built inside one process.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run a script of calls over one tool set.
///
/// Every root in `dirs` is named on BOTH widenings, because they are two lists in the CLI and
/// these tests need both halves:
///
/// - `--add-dir` puts it in the session's READABLE scope, so a `Read` of a path under it is an
///   ordinary in-scope read — the ordinary admission `Read` records into the ledger;
/// - `--add-write-dir` is the write pre-approval (#381). Since #574 (M3) `--invoke-tool-script`
///   runs every call through the same permission chain a live session uses, and the write-scope
///   gate asks about any `Edit`/`Write` landing outside the workspace root. That root is the
///   child's cwd — this crate's directory — so a scratch file under `$TMPDIR` is ALWAYS outside
///   it, and this surface has no approver, so the `Ask` is reported as `denied` before the
///   read-before-edit ledger in `crates/jack-tools/src/edit.rs` is ever consulted. Pre-approving
///   the scratch root is the setup that lets these tests reach the ledger; the gate itself is
///   unweakened and is pinned by `tests/write_scope_381.rs`.
fn script(calls: &str, dirs: &[&Path]) -> Vec<serde_json::Value> {
    script_in(calls, dirs, dirs)
}

/// [`script`] with the two root lists named separately: `read_dirs` become `--add-dir` (reading
/// only) and `write_dirs` become `--add-write-dir` (writing only).
///
/// The split exists for the #680 arm, whose point is that the session's CREATED-path set — and no
/// root at all — admits the read of a file the session made through `Bash`.
fn script_in(calls: &str, read_dirs: &[&Path], write_dirs: &[&Path]) -> Vec<serde_json::Value> {
    // A counter, not the call count: two tests in this crate run in parallel and several of their
    // scripts are the same length, so the pid alone would collide.
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("jack-780-script-{}-{seq}.json", std::process::id()));
    std::fs::write(&path, calls).expect("write script");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--invoke-tool-script").arg(&path);
    for dir in read_dirs {
        cmd.arg("--add-dir").arg(dir);
    }
    for dir in write_dirs {
        cmd.arg("--add-write-dir").arg(dir);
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
    // #976/#978: the refusal keeps its byte-pinned sentence and now carries the place under it,
    // so the sentence is a PREFIX of the result rather than the whole of it.
    assert!(
        out[0]["content"]
            .as_str()
            .unwrap()
            .starts_with(
                "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
            ),
        "{}",
        out[0]["content"]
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
    // #976/#978: byte-pinned sentence as the PREFIX, the shown place beneath it.
    assert!(
        out[0]["content"]
            .as_str()
            .unwrap()
            .starts_with(
                "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
            ),
        "{}",
        out[0]["content"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "present\n");
}

/// A file this session CREATED through `Bash` is admitted by the created-path set (#680), which is
/// out of every `--add-dir` root by construction. Before the fix the read succeeded — `created` is
/// an admission — and recorded nothing, so the very next `Edit` was refused `File has not been
/// read yet`: readable, never editable, which is what drives the heredoc-that-bypasses-the-gate
/// habit. Seen live as a `Bash` heredoc into a sibling worktree (task`851a-ci-watch`).
#[test]
fn a_read_of_a_file_the_session_created_licenses_an_edit() {
    // NOT passed as a READ root: only the created set can admit this read, which is the whole
    // point. It IS passed as a `--add-write-dir` root, and that cannot weaken the claim: the two
    // widenings are separate lists (`--add-write-dir` feeds the write-scope gate's `extra_roots`
    // and never `ToolContext::allowed_roots`), so the read below is still admitted by the created
    // set alone and the edit still needs the read the ledger recorded. Without the write root the
    // write-scope gate would refuse the edit as `denied` before the ledger check ever ran (#574 M3).
    let dir = scratch("created");
    let file = dir.join("made-by-bash.md");
    let path = file.display().to_string();

    let bash = format!(
        r#"{{"name":"Bash","input":{{"command":{}}}}}"#,
        serde_json::to_string(&format!("printf 'present\\n' > {path}")).unwrap()
    );
    let out = script_in(
        &format!("[{},{},{}]", bash, read(&path), edit(&path)),
        &[],
        &[&dir],
    );

    assert_eq!(out[1]["status"], "ok", "the created file must read back");
    assert_eq!(
        out[2]["status"], "ok",
        "a read of a file the session created must license the edit: {}",
        out[2]["content"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\n");
}

/// A numbered body of `lines` lines, each distinguishable by its number.
fn body(lines: usize) -> String {
    (1..=lines).map(|n| format!("line {n}\n")).collect()
}

/// The edit call replacing `old` for `path`, as script JSON.
fn edit_of(path: &str, old: &str) -> String {
    format!(
        r#"{{"name":"Edit","input":{{"file_path":{},"old_string":{},"new_string":"CHANGED"}}}}"#,
        serde_json::to_string(path).unwrap(),
        serde_json::to_string(old).unwrap()
    )
}

fn read_window(path: &str, offset: usize, limit: usize) -> String {
    format!(
        r#"{{"name":"Read","input":{{"file_path":{},"offset":{offset},"limit":{limit}}}}}"#,
        serde_json::to_string(path).unwrap()
    )
}

/// Note 44197: an edit INSIDE the window a ranged read showed is licensed. Before the fix the
/// ledger held the path alone and the window was irrelevant; this is the arm that must keep
/// working, because it is the one a long folded session actually needs.
#[test]
fn a_ranged_read_licenses_an_edit_inside_its_window() {
    let dir = scratch("in-window");
    let file = dir.join("big.md");
    std::fs::write(&file, body(400)).expect("write");
    let path = file.display().to_string();

    let out = script(
        &format!(
            "[{},{}]",
            read_window(&path, 100, 40),
            edit_of(&path, "line 120\n")
        ),
        &[&dir],
    );

    assert_eq!(
        out[0]["status"], "ok",
        "the window read itself must succeed"
    );
    assert_eq!(
        out[1]["status"], "ok",
        "an edit inside the read window must be licensed: {}",
        out[1]["content"]
    );
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(
        !after.contains("line 120\n"),
        "the in-window line was rewritten"
    );
    assert!(
        after.contains("line 200\n"),
        "the rest of the file is intact"
    );
}

/// The other half: the same window does NOT license an edit 280 lines past it. Without this a
/// narrow read would still license rewriting text the session had never been shown.
#[test]
fn a_ranged_read_refuses_an_edit_outside_its_window() {
    let dir = scratch("out-of-window");
    let file = dir.join("big.md");
    std::fs::write(&file, body(400)).expect("write");
    let path = file.display().to_string();

    let out = script(
        &format!(
            "[{},{}]",
            read_window(&path, 100, 40),
            edit_of(&path, "line 400\n")
        ),
        &[&dir],
    );

    assert_eq!(
        out[0]["status"], "ok",
        "sanity: the read must have succeeded for the refusal to mean anything"
    );
    assert_eq!(
        out[1]["status"], "error",
        "an edit past the window must be refused: {}",
        out[1]["content"]
    );
    // #976/#978: the byte-pinned sentence is the PREFIX; the place is shown underneath.
    assert!(
        out[1]["content"]
            .as_str()
            .unwrap()
            .starts_with(
                "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
            ),
        "{}",
        out[1]["content"]
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        body(400),
        "the file is untouched"
    );
}

/// `Write` replaces the WHOLE file, so any read of it licenses the write — a window included.
/// Without this the range tightening would regress the `Write` lane.
#[test]
fn a_ranged_read_still_licenses_a_whole_file_write() {
    let dir = scratch("window-write");
    let file = dir.join("rewrite.md");
    std::fs::write(&file, body(400)).expect("write");
    let path = file.display().to_string();

    let write = format!(
        r#"{{"name":"Write","input":{{"file_path":{},"content":"new\n"}}}}"#,
        serde_json::to_string(&path).unwrap()
    );
    let out = script(
        &format!("[{},{}]", read_window(&path, 10, 5), write),
        &[&dir],
    );
    assert_eq!(
        out[1]["status"], "ok",
        "a Write replaces the whole file, so any read licenses it: {}",
        out[1]["content"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\n");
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
