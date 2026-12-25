//! The live session's added roots — `/add-dir` and `/add-write-dir` (#860).
//!
//! Relaunching was the only way to widen a session's scope, so a folder noticed mid-task meant
//! losing the turn. These two commands add one instead, mirroring `--add-dir` (readable only) and
//! `--add-write-dir` (the write grant) exactly, with both kept separate for the reason the flags
//! are separate.
//!
//! # Why only an operator's slash line may mutate this
//!
//! A slash command is recognised and dispatched at the PROMPT, before any turn exists: the input
//! never reaches the model, so the model cannot paraphrase, invent or forget the add. Nothing here
//! is reachable from a tool call either — there is no `AddDir` tool — so a peer message, a recalled
//! block or a model that merely *says* it added a folder writes no root. That is the whole safety
//! argument for letting a mutation of the permission scope ride such a thin path: the principal
//! that types it is the principal the scope belongs to.
//!
//! # Why shared cells, not a list rebuilt per turn
//!
//! The readers already exist and all capture their roots once, at session start: the read scope
//! (`ToolContext::allowed_roots`), the `#419` latch (`ToolRuntime::workspace_roots`) and the
//! `#381` write gate (`WriteScopeEngine::extra_roots`). They are cells so `EnterWorktree` can widen
//! them mid-session already. An add pushes into THOSE cells rather than a third store, so the very
//! next call sees the root with no turn boundary, no rebuild, and no chance of a reader holding a
//! copy that disagrees.
//!
//! An added READ root also joins the LATCH: the latch is what decides whether a path named by an
//! unverified source may be touched, and a directory the operator just authorised by hand is
//! authorised for exactly that — it is their grant, not the peer's word.
//!
//! A write grant (either launch flag or `/add-write-dir`) additionally joins the READ scope
//! because a tree the operator authorised writing is one they authorised reading: `Edit` needs a
//! `Read` first, so without it a write-granted tree could be written but its files never fetched.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The three shared root cells one session widens.
///
/// All three are `Arc<Mutex<_>>` handles the runtime, the gate and the read scope already hold.
/// [`Self::add_read`] and [`Self::add_write`] are the only mutators.
pub struct AddedDirs {
    /// The read scope (`ToolContext::allowed_roots`): read dirs and write grants both land here.
    read: Arc<Mutex<Vec<PathBuf>>>,
    /// The `#419` latch's workspace definition (`ToolRuntime::workspace_roots`).
    latch: Arc<Mutex<Vec<PathBuf>>>,
    /// The `#381` write gate's grants (`WriteScopeEngine::extra_roots`).
    write: Arc<Mutex<Vec<PathBuf>>>,
    /// The roots in the order the operator added them, for `/status`. Display only, so it holds
    /// the canonical path as text — and only roots added THIS session, not the launch flags, which
    /// `/status` already shows elsewhere.
    shown: Arc<Mutex<Vec<String>>>,
}

impl AddedDirs {
    /// Wrap the three cells. The caller seeds them from the launch flags.
    pub fn new(
        read: Arc<Mutex<Vec<PathBuf>>>,
        latch: Arc<Mutex<Vec<PathBuf>>>,
        write: Arc<Mutex<Vec<PathBuf>>>,
    ) -> Self {
        Self {
            read,
            latch,
            write,
            shown: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Add an existing directory to the readable scope.
    ///
    /// The path is canonicalised first: every reader matches on the resolved form, so a symlink or
    /// a `..` in what the operator typed would otherwise be a root nothing ever compares against.
    /// A missing path is refused rather than created — the operator asked to reach a folder, not to
    /// invent one.
    pub fn add_read(&self, path: &Path) -> Result<String, String> {
        let real = resolve(path)?;
        // Both cells are pushed INDEPENDENTLY, before either membership answer is used (#895 M1).
        // The read scope is seeded with the `worktree_family` siblings the latch is NOT seeded with
        // (`interactive.rs`), so a sibling checkout is in `read` alone on arrival: an early return
        // off `read.contains` would leave the latch un-widened on exactly the roots this command is
        // reached for, and answer "already readable" while an untrusted-named path under it was
        // still refused. The latch is a narrower workspace definition than the read scope (#502),
        // and an operator add is precisely the authorisation it is missing.
        let had_read = push_unique(&self.read, &real);
        let had_latch = push_unique(&self.latch, &real);
        // "Already" is reserved for the case where EVERY cell had it, so the notice never claims
        // there was nothing to do while a cell was still widened — and a row is recorded only for a
        // widen, since `shown` is "the roots ADDED this session".
        if had_read && had_latch {
            return Ok(format!("`{}` is already readable", real.display()));
        }
        push_shown(&self.shown, &real);
        Ok(format!(
            "added `{}` to this session's readable scope",
            real.display()
        ))
    }

    /// Grant writes into an existing directory.
    ///
    /// Grants the READ scope too, on the same reasoning the launch seam folds a write flag in: a
    /// write needs a `Read` first in this session, so a write-only root is unusable.
    pub fn add_write(&self, path: &Path) -> Result<String, String> {
        let real = resolve(path)?;
        // Same independent-push rule as [`Self::add_read`] (#895 M1): the sibling cells are folded
        // in BEFORE the membership answer, so `/add-write-dir <cwd>` cannot report "already
        // write-granted" while leaving `read` and the latch untouched.
        let had_write = push_unique(&self.write, &real);
        let had_read = push_unique(&self.read, &real);
        let had_latch = push_unique(&self.latch, &real);
        if had_write && had_read && had_latch {
            return Ok(format!("`{}` is already write-granted", real.display()));
        }
        push_shown(&self.shown, &real);
        Ok(format!(
            "granted writes into `{}` for this session",
            real.display()
        ))
    }

    /// The roots added this session, in order, for `/status` and the resume record.
    ///
    /// `shown` is a `Vec<String>`, so this locks it directly rather than through [`lock`], which is
    /// typed for the three `Vec<PathBuf>` cells.
    pub fn added(&self) -> Vec<String> {
        self.shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Canonicalise an operator-typed path, refusing a missing one with the path and the rule named.
///
/// `fs::canonicalize` already fails on a missing path, which is the check and the resolution in one
/// call — the separate `exists` arm only exists to say WHICH rule was broken.
fn resolve(path: &Path) -> Result<PathBuf, String> {
    match std::fs::canonicalize(path) {
        Ok(real) if real.is_dir() => Ok(real),
        Ok(real) => Err(format!(
            "cannot add `{}`: it is not a directory. `/add-dir` takes an existing DIRECTORY.",
            real.display()
        )),
        Err(_) => Err(format!(
            "cannot add `{}`: no such directory. `/add-dir` takes a path that already exists, so it \
             can be canonicalised — create it first.",
            path.display()
        )),
    }
}

fn lock(cell: &Arc<Mutex<Vec<PathBuf>>>) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
    cell.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Insert `path` unless it is already there, answering whether it was already present.
fn push_unique(cell: &Arc<Mutex<Vec<PathBuf>>>, path: &Path) -> bool {
    let mut roots = lock(cell);
    if roots.iter().any(|r| r == path) {
        return true;
    }
    roots.push(path.to_path_buf());
    false
}

fn push_shown(cell: &Arc<Mutex<Vec<String>>>, path: &Path) {
    let mut shown = cell
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let text = path.display().to_string();
    if !shown.contains(&text) {
        shown.push(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-860-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch dir");
        dir
    }

    /// A throwaway git repository — the primary checkout of the sibling pair below.
    fn git_repo(name: &str) -> PathBuf {
        let repo = std::env::temp_dir().join(format!("jack-895-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).expect("repo dir");
        git(&["init", "--quiet"], &repo);
        std::fs::write(repo.join("base.txt"), "base\n").expect("seed file");
        git(&["add", "base.txt"], &repo);
        git(&["commit", "--quiet", "-m", "seed"], &repo);
        repo
    }

    fn git(args: &[&str], cwd: &Path) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "-c",
                "user.email=jack@example.invalid",
                "-c",
                "user.name=jack",
            ])
            .args(args)
            .output()
            .expect("git binary on PATH");
        assert!(
            out.status.success(),
            "git {args:?} failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn store() -> (AddedDirs, Arc<Mutex<Vec<PathBuf>>>) {
        let read = Arc::new(Mutex::new(Vec::new()));
        let latch = Arc::new(Mutex::new(Vec::new()));
        let write = Arc::new(Mutex::new(Vec::new()));
        (
            AddedDirs::new(read, latch, write),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    /// #860: an added read dir reaches the read scope AND the latch, canonicalised.
    #[test]
    fn add_read_widens_the_scope_and_the_latch_to_the_resolved_path() {
        let dir = scratch("read");
        let read = Arc::new(Mutex::new(Vec::new()));
        let latch = Arc::new(Mutex::new(Vec::new()));
        let added = AddedDirs::new(
            read.clone(),
            latch.clone(),
            Arc::new(Mutex::new(Vec::new())),
        );

        let notice = added.add_read(&dir).expect("an existing dir is addable");
        let real = std::fs::canonicalize(&dir).expect("the resolved dir");

        assert!(notice.contains(&real.display().to_string()), "{notice}");
        assert!(lock(&read).contains(&real), "the read scope did not widen");
        assert!(
            lock(&latch).contains(&real),
            "the #419 latch did not take the operator's add"
        );
        assert_eq!(added.added(), vec![real.display().to_string()]);
    }

    /// #860: a write grant lands in the write gate's cell and in the read scope, but a read add
    /// does NOT make the tree writable — the two stay separate, exactly as the flags are.
    #[test]
    fn a_write_grant_widens_writes_and_reads_but_a_read_add_does_not_widen_writes() {
        let read_only = scratch("readonly");
        let granted = scratch("granted");
        let read = Arc::new(Mutex::new(Vec::new()));
        let write = Arc::new(Mutex::new(Vec::new()));
        let added = AddedDirs::new(
            read.clone(),
            Arc::new(Mutex::new(Vec::new())),
            write.clone(),
        );

        added.add_read(&read_only).expect("addable");
        assert!(
            lock(&write).is_empty(),
            "a `/add-dir` root must not become a write grant"
        );

        added.add_write(&granted).expect("addable");
        let real = std::fs::canonicalize(&granted).expect("the resolved dir");
        assert!(lock(&write).contains(&real), "the write gate did not widen");
        assert!(
            lock(&read).contains(&real),
            "a write grant must also read, or Edit cannot fetch the file it edits"
        );
    }

    /// #860: a missing path is refused, and the sentence names the path and the rule.
    #[test]
    fn a_missing_path_is_refused_by_name() {
        let (added, _) = store();
        let missing = scratch("gone").join("nope");
        let err = added
            .add_read(&missing)
            .expect_err("a missing dir is not addable");
        assert!(err.contains(&missing.display().to_string()), "{err}");
        assert!(err.contains("no such directory"), "{err}");
        assert!(added.added().is_empty(), "a refusal must add nothing");
    }

    /// #895 M1 (RED) — a root already in the READ cell but NOT the latch is still the operator's
    /// add, and the latch must take it.
    ///
    /// This is the worktree-sibling shape the live seeds produce: `interactive.rs` seeds the read
    /// cell with `worktree_family(&cwd)` on top of `authorised_roots(...)`, and the latch with
    /// `authorised_roots(...)` only — so a sibling checkout sits in `read` alone. Before the fix
    /// `add_read` returned off `read.contains` at `:78` and the latch push was never reached: the
    /// operator was told "already readable" while the `#419` guard still refused every
    /// untrusted-named path under it, which is the whole reason they typed the command.
    ///
    /// The sibling is real, not simulated: `git worktree add` beside a repo, then seeded into
    /// `read` on its own exactly as the host seeds it.
    #[test]
    fn an_add_read_for_a_root_only_in_the_read_cell_still_reaches_the_latch() {
        // `git_repo` builds `<temp>/jack-895-<name>-<pid>`, so the sibling must NOT be named
        // `sibling` too: it would be the same path, and its `remove_dir_all` would take the repo.
        let repo = git_repo("sibling-repo");
        let sibling = std::env::temp_dir().join(format!("jack-895-sibling-{}", std::process::id()));
        // A leftover from an earlier run would make `worktree add` refuse a non-empty dir.
        let _ = std::fs::remove_dir_all(&sibling);
        git(
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "895-sibling-b",
                sibling.to_str().expect("utf-8 temp path"),
            ],
            &repo,
        );
        let real = std::fs::canonicalize(&sibling).expect("the resolved sibling");

        let read = Arc::new(Mutex::new(vec![real.clone()]));
        let latch = Arc::new(Mutex::new(Vec::new()));
        let added = AddedDirs::new(
            read.clone(),
            latch.clone(),
            Arc::new(Mutex::new(Vec::new())),
        );

        let notice = added
            .add_read(&sibling)
            .expect("an existing dir is addable");
        assert!(
            lock(&latch).contains(&real),
            "the #419 latch did not take the sibling the read scope already carried: {notice}"
        );
        // And the notice must not claim the operator had nothing to do — a cell WAS widened.
        assert!(
            notice.contains("readable scope") && !notice.contains("already"),
            "an add that widened the latch must not report it as already done: {notice}"
        );
    }

    /// #895 M1, the mirror on the write command: `/add-write-dir <cwd>` used to answer "already
    /// write-granted" off the write cell alone and fold in nothing. Seeded as the live host seeds
    /// `cwd` (in `write` and `read`, absent from the latch), the latch must still take it.
    #[test]
    fn an_add_write_for_a_root_only_in_the_write_and_read_cells_still_reaches_the_latch() {
        // Tag NOT `already-write`: the notice is asserted to lack the word "already", and a scratch
        // name carrying it would match through the path rather than through the branch.
        let dir = scratch("grant");
        let real = std::fs::canonicalize(&dir).expect("the resolved dir");
        let read = Arc::new(Mutex::new(vec![real.clone()]));
        let latch = Arc::new(Mutex::new(Vec::new()));
        let write = Arc::new(Mutex::new(vec![real.clone()]));
        let added = AddedDirs::new(read.clone(), latch.clone(), write.clone());

        let notice = added.add_write(&dir).expect("an existing dir is grantable");
        assert!(
            lock(&latch).contains(&real),
            "the #419 latch did not take the write grant's root: {notice}"
        );
        assert!(
            notice.contains("granted writes") && !notice.contains("already"),
            "a grant that widened the latch must not report it as already done: {notice}"
        );
    }

    /// The complement: with the root in ALL the cells an add has nothing left to do, so "already"
    /// is the right answer and no extra row is recorded. This is the behaviour the fix must keep.
    #[test]
    fn an_add_for_a_root_in_every_cell_reports_already_and_adds_no_row() {
        let dir = scratch("every-cell");
        let real = std::fs::canonicalize(&dir).expect("the resolved dir");
        let added = AddedDirs::new(
            Arc::new(Mutex::new(vec![real.clone()])),
            Arc::new(Mutex::new(vec![real.clone()])),
            Arc::new(Mutex::new(vec![real.clone()])),
        );

        let notice = added.add_read(&dir).expect("addable");
        assert!(notice.contains("already readable"), "{notice}");
        assert!(
            added.added().is_empty(),
            "nothing was widened, so no /status row: {:?}",
            added.added()
        );
    }

    /// A file is not a directory, and says so rather than being added.
    #[test]
    fn a_file_is_refused_as_not_a_directory() {
        let file = scratch("file").join("f.txt");
        std::fs::write(&file, "x").expect("the file");
        let (added, _) = store();
        let err = added.add_write(&file).expect_err("a file is not a dir");
        assert!(err.contains("not a directory"), "{err}");
    }

    /// #860: the same directory twice is one root.
    #[test]
    fn adding_the_same_directory_twice_keeps_one_root() {
        let dir = scratch("twice");
        let (added, _) = store();
        added.add_read(&dir).expect("addable");
        let notice = added.add_read(&dir).expect("addable again");
        assert!(notice.contains("already readable"), "{notice}");
        assert_eq!(added.added().len(), 1);
    }
}
