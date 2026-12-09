//! Worktree lifecycle under the one managed root (#880).
//!
//! The root itself and the `git worktree add` guard live in `jack_config::worktree` — that crate is
//! a leaf both sides already depend on, so the tool seam and the product agree on one path instead
//! of two. This module is the part that needs `git`: remembering what THIS session created, and at
//! session end removing the clean, merged ones while naming the rest **once**.
//!
//! ## Why a sweep at all when a child already cleans up after itself
//!
//! `Worktree`'s `Drop` removes a checkout whose work exists nowhere else and keeps the rest — but a
//! child that is stopped, and any checkout grown by a model-issued `git worktree add`, outlives the
//! process that made it. The 328-worktree repo the issue measured is exactly those leftovers. So
//! the registry is the backstop: what a session created, this session's end re-examines.
//!
//! ## Kept is the default, and the report is one line
//!
//! A checkout is removed only when BOTH checks prove it disposable — a clean tree AND a branch that
//! is merged into main. Either check failing, or failing to run, keeps it: reading "the check did
//! not run" as "nothing is there" is the same defect `worktree_gc` names (its I5). Everything kept
//! is reported as ONE line naming each path and its reason, because a kept checkout nobody is told
//! about is indistinguishable from litter.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::ExitCode;

/// The registry directory name under the per-repository root; one file per session.
const REGISTRY_DIR: &str = ".sessions";

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Note that this session created `path`, so the sweep can find it at session end.
///
/// Best-effort by construction: a registry write that fails must never fail the spawn that wanted
/// the checkout. The file is append-only and keyed by pid, so concurrent sessions never collide.
// Its only caller is `subagents` (a child's spawn), which compiles with the turn it serves — so
// in a default build this is reachable but unlinked, and the allowance names that one feature
// rather than hiding dead code generally.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub(crate) fn register(repo: &Path, root: &Path, path: &Path, branch: &str) {
    let dir = root.join(REGISTRY_DIR);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{}.list", std::process::id())))
    else {
        return;
    };
    let _ = writeln!(file, "{}\t{}\t{}", path.display(), branch, repo.display());
}

/// The main-branch ref to test "merged" against, or `None` when the repository has neither.
fn main_ref(repo: &Path) -> Option<&'static str> {
    ["origin/main", "main"]
        .into_iter()
        .find(|candidate| git(repo, &["rev-parse", "--verify", "--quiet", candidate]).is_ok())
}

/// Why a checkout is being kept, or `None` when it is provably disposable.
///
/// **Done** is answered three ways, because the fleet's squash merge leaves no ancestry to test:
/// the branch may be an ancestor of main, its merge may reproduce main's tree, or its merge request
/// may have been closed without merging at all. Every check lives under one rule: an unanswerable
/// check keeps the checkout (`worktree_gc`'s I5), never removes it.
fn keep_reason(repo: &Path, path: &Path, branch: &str) -> Option<String> {
    keep_reason_with(repo, path, branch, || merge_request_state(branch))
}

/// [`keep_reason`] with the MR lookup injected, so a test can pin a CLOSED merge request without
/// `glab`, a network or an authenticated host (#880 C).
fn keep_reason_with(
    repo: &Path,
    path: &Path,
    branch: &str,
    mr_state: impl FnOnce() -> Option<MrState>,
) -> Option<String> {
    match git(path, &["status", "--porcelain"]) {
        Ok(out) if !out.trim().is_empty() => return Some("uncommitted changes".into()),
        Ok(_) => {}
        Err(err) => return Some(format!("status failed: {err}")),
    }
    let Some(reference) = main_ref(repo) else {
        return Some("no main branch to test against".into());
    };
    if git(repo, &["rev-parse", "--verify", "--quiet", branch]).is_err() {
        return Some("branch is gone".into());
    }
    // #880 B: the sweep DELETES this branch, so whether anything else holds its commits outranks
    // every "the work is done" test below — those only say the change landed somewhere, not that
    // the commits survive. A branch abandoned with a CLOSED merge request and local-only commits is
    // therefore kept exactly like one with no MR at all.
    match unpushed(repo, branch, reference) {
        Ok(true) => return Some("commits neither main nor a remote has".into()),
        Ok(false) => {}
        Err(err) => return Some(format!("could not tell whether it is pushed: {err}")),
    }
    if git(repo, &["merge-base", "--is-ancestor", branch, reference]).is_ok() {
        return None;
    }
    match squash_merged(repo, branch, reference) {
        Ok(true) => None,
        // Not in main's history by either route. That is still disposable if the MR was CLOSED
        // without merging — the branch was abandoned, not pending. A branch abandoned without an
        // MR at all cannot be told apart from one still being worked, so it is kept.
        Ok(false) => match mr_state() {
            Some(MrState::Closed) => None,
            Some(MrState::Open) => Some("its merge request is still open".into()),
            None => Some(format!("not merged into {reference}")),
        },
        Err(err) => Some(format!("merge check failed: {err}")),
    }
}

/// Whether `branch` carries commits that are held by `reference` **or** some remote ref — the
/// sweep's data-loss check (#880 B). Answers `true` only for commits that exist on the branch and
/// nowhere else, and a `true` keeps it.
///
/// Both are surviving copies: main holds a commit it can reach, and a remote holds one it carries.
/// So a branch whose commits main already contains is still disposable in a repository with **no
/// remote at all** — while one holding a commit main lacks is kept. Operator rule: never delete
/// local-only commits.
fn unpushed(repo: &Path, branch: &str, reference: &str) -> Result<bool, String> {
    let out = git(repo, &["rev-list", branch, "--not", reference, "--remotes"])?;
    Ok(!out.trim().is_empty())
}

/// What the fleet's own GitLab says about an `by-jack`-ish branch, as far as the sweep cares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MrState {
    Open,
    Closed,
}

/// The MR state for `branch`, or `None` when it cannot be learned (no `glab`, no auth, no network).
///
/// Best-effort and deliberately ignorable: `keep_reason` turns `None` into a keep, so an
/// unreachable GitLab costs the sweep a removal it could have made, never data.
fn merge_request_state(branch: &str) -> Option<MrState> {
    let out = Command::new("glab")
        .args([
            "api",
            &format!("projects/:fullpath/merge_requests?source_branch={branch}"),
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_mr_state(&String::from_utf8_lossy(&out.stdout), branch)
}

/// Decide the state for `branch` from GitLab's list JSON — split out so it is testable without a
/// network. GitLab returns every MR that ever existed for a branch, so an OPEN one wins outright;
/// only when the branch's MRs are all closed is the branch abandoned. A malformed body is `None`.
fn parse_mr_state(body: &str, branch: &str) -> Option<MrState> {
    let rows: serde_json::Value = serde_json::from_str(body).ok()?;
    let rows = rows.as_array()?;
    let mut saw_closed = false;
    for row in rows {
        if row.get("source_branch").and_then(serde_json::Value::as_str) != Some(branch) {
            continue;
        }
        match row.get("state").and_then(serde_json::Value::as_str) {
            Some("opened") => return Some(MrState::Open),
            Some("closed") => saw_closed = true,
            _ => {}
        }
    }
    if saw_closed {
        Some(MrState::Closed)
    } else {
        None
    }
}

/// Whether merging `branch` into `reference` yields exactly `reference`'s tree — the positive
/// answer for a squash merge, which leaves no ancestry to test.
fn squash_merged(repo: &Path, branch: &str, reference: &str) -> Result<bool, String> {
    let main_tree = git(repo, &["rev-parse", &format!("{reference}^{{tree}}")])?;
    // Both tree-printing forms are probed rather than assumed: `--write-tree` is git 2.38+ and
    // `--merge-base` is new too — the fleet's ARM boxes run 2.34 and reject BOTH. The legacy
    // three-argument form is the last resort: with `reference` as the base it prints nothing when
    // the branch is already contained, and the merge's own output (or a rc-1 conflict) when it is
    // not, which is the same answer in the only direction that matters here.
    if let Ok(out) = git(repo, &["merge-tree", "--write-tree", reference, branch]) {
        let tree = out.lines().next().unwrap_or("").trim();
        return if tree.is_empty() {
            Err("merge-tree printed no tree".into())
        } else {
            Ok(tree == main_tree.trim())
        };
    }
    if let Ok(out) = git(repo, &["merge-tree", "--merge-base", reference, branch]) {
        let tree = out.lines().next().unwrap_or("").trim();
        return if tree.is_empty() {
            Err("merge-tree printed no tree".into())
        } else {
            Ok(tree == main_tree.trim())
        };
    }
    legacy_squash_merged(repo, branch, reference)
}

/// The git-2.34 answer: the legacy `merge-tree <base> <b1> <b2>` writes the merge result *as a
/// diff against the base*, so silence means the branch adds nothing the base does not already have.
/// A conflict exits non-zero and is read — via its output — as "not merged", the safe direction.
fn legacy_squash_merged(repo: &Path, branch: &str, reference: &str) -> Result<bool, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-tree", reference, reference, branch])
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let body = text.trim();
    // A conflict names it in the output ("changed in both"); anything printed means the branch is
    // not already in `reference`.
    Ok(body.is_empty() && !text.contains("changed in both"))
}

/// Sweep what this session created: remove the clean, merged checkouts, and report every one kept.
///
/// Called on the session's exit paths. Returns the kept lines so the caller can emit them once;
/// fail-soft throughout, like every other end-of-session housekeeping step.
// Its only caller is the interactive host's exit path, which is `tui`-gated.
#[cfg_attr(not(feature = "tui"), allow(dead_code))]
pub(crate) fn sweep_at_session_end(repo: &Path, root: &Path) -> Vec<String> {
    let file = root
        .join(REGISTRY_DIR)
        .join(format!("{}.list", std::process::id()));
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(path), Some(branch)) = (parts.next(), parts.next()) else {
            continue;
        };
        let path = Path::new(path);
        if let Some(reason) = keep_reason(repo, path, branch) {
            kept.push(format!("{} ({reason})", path.display()));
            continue;
        }
        let _ = git(
            repo,
            &["worktree", "remove", "--force", &path.display().to_string()],
        );
        // #880 B: `keep_reason` has already proven the branch's commits exist somewhere else, so
        // this is a plain `-d` and not a forced `-D`. The fallback still covers the one thing the
        // check cannot see: a squash-merged branch, whose commits are in the remote history but not
        // as this branch's own ancestry — `-d` refuses that, and refusing it would leave the branch
        // behind forever while its checkout is already gone.
        if git(repo, &["branch", "-d", branch]).is_err() {
            let _ = git(repo, &["branch", "-D", branch]);
        }
    }
    let _ = std::fs::remove_file(&file);
    kept
}

/// One worktree under the root, as `jack worktrees list` prints it.
struct Entry {
    path: PathBuf,
    branch: String,
    repo: PathBuf,
}

/// Every checkout registered under `root`, newest first, annotated with what holds it.
///
/// Reads repositories' own registry files rather than walking `git worktree list`, so the list is
/// exactly what Jack created and never a checkout a person made by hand.
pub(crate) fn list(root: &Path) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(root.join(REGISTRY_DIR)) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = Vec::new();
    for file in dir.flatten() {
        let Ok(text) = std::fs::read_to_string(file.path()) else {
            continue;
        };
        for line in text.lines() {
            let mut parts = line.split('\t');
            if let (Some(path), Some(branch), Some(repo)) =
                (parts.next(), parts.next(), parts.next())
            {
                entries.push(Entry {
                    path: PathBuf::from(path),
                    branch: branch.to_string(),
                    repo: PathBuf::from(repo),
                });
            }
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
        .into_iter()
        .map(|entry| {
            let reason = keep_reason(&entry.repo, &entry.path, &entry.branch);
            match reason {
                None => format!("{}\t{} (clean, merged)", entry.path.display(), entry.branch),
                Some(reason) => format!(
                    "{}\t{} (kept: {reason})",
                    entry.path.display(),
                    entry.branch
                ),
            }
        })
        .collect()
}

/// `jack worktrees <leaf>` (#880).
#[derive(Debug, clap::Args)]
pub(crate) struct WorktreesArgs {
    /// Only `list` so far.
    #[command(subcommand)]
    pub leaf: Leaf,
}

/// The leaves. `list` is read-only; it is what shows the root is being used and what, if anything,
/// is still held there.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum Leaf {
    /// List the worktrees under the managed root, with what holds each one
    List,
}

/// Entry point for the hidden `jack worktrees` subcommand.
pub(crate) fn run(args: &WorktreesArgs) -> ExitCode {
    let root = jack_config::worktree::worktree_root_from_env();
    match args.leaf {
        Leaf::List => {
            let rows = list(&root);
            println!("{}", root.display());
            if rows.is_empty() {
                println!("  (none)");
                return ExitCode::SUCCESS;
            }
            for row in rows {
                let (path, note) = row.split_once('\t').unwrap_or((row.as_str(), ""));
                println!("  {path}\t{note}");
            }
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `git args…` in `cwd`, asserting success and returning trimmed stdout.
    fn git_at(args: &[&str], cwd: &Path) -> String {
        let out = Command::new("git")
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

    /// A throwaway repo on `main` with one commit, and a managed root beside it.
    fn fixture(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("jack-880-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let root = base.join("root");
        std::fs::create_dir_all(&repo).expect("repo dir");
        std::fs::create_dir_all(&root).expect("root dir");
        git_at(&["init", "--quiet", "-b", "main"], &repo);
        std::fs::write(repo.join("base.txt"), "base\n").expect("seed");
        git_at(&["add", "base.txt"], &repo);
        git_at(&["commit", "--quiet", "-m", "seed"], &repo);
        (repo, root)
    }

    /// Grow a checkout under `root` on `branch`, as `try_create` does, and register it.
    fn checkout(repo: &Path, root: &Path, slug: &str, branch: &str) -> PathBuf {
        let path = root.join(slug);
        git_at(
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                branch,
                path.to_str().unwrap(),
            ],
            repo,
        );
        register(repo, root, &path, branch);
        path
    }

    /// #880 item 4, clean-and-merged half: a clean checkout whose branch is an ancestor of main is
    /// removed and its branch deleted.
    #[test]
    fn the_sweep_removes_a_clean_merged_checkout() {
        let (repo, root) = fixture("clean");
        let path = checkout(&repo, &root, "wt-clean", "done-branch");
        std::fs::write(path.join("work.txt"), "work\n").expect("work");
        git_at(&["add", "work.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);
        let tip = git_at(&["rev-parse", "HEAD"], &path);
        // Merged into main: now an ancestor, so the checkout is provably closed.
        git_at(&["merge", "--quiet", "--ff-only", "done-branch"], &repo);

        let kept = sweep_at_session_end(&repo, &root);

        assert!(kept.is_empty(), "nothing should be kept: {kept:?}");
        assert!(!path.exists(), "the merged checkout was not removed");
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "--verify", "--quiet", "done-branch"])
                .output()
                .expect("git")
                .status
                .success()
                .not(),
            "the merged branch survived (tip {tip})"
        );
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 item 4, kept half: a clean checkout whose work is nowhere else is KEPT and reported —
    /// the #671 rule the sweep must not undo.
    /// #880 item 4: a branch whose MR was CLOSED was abandoned, so it is disposable. GitLab
    /// returns every MR a branch ever had, so an open one wins over a closed one.
    #[test]
    fn a_closed_merge_request_makes_the_branch_abandoned() {
        assert_eq!(
            parse_mr_state(r#"[{"source_branch":"b","state":"closed"}]"#, "b"),
            Some(MrState::Closed)
        );
        assert_eq!(
            parse_mr_state(
                r#"[{"source_branch":"b","state":"closed"},{"source_branch":"b","state":"opened"}]"#,
                "b"
            ),
            Some(MrState::Open),
            "an open MR means the branch is still pending, whatever else it had"
        );
    }

    /// The parser must not read another branch's MR as this branch's, and must answer `None`
    /// (which the sweep reads as "keep") for anything it cannot understand.
    #[test]
    fn mr_state_is_none_when_it_cannot_be_told() {
        // A different branch only.
        assert_eq!(
            parse_mr_state(r#"[{"source_branch":"other","state":"closed"}]"#, "b"),
            None
        );
        // No MR at all: a hand-made branch, indistinguishable from one still being worked on.
        assert_eq!(parse_mr_state("[]", "b"), None);
        // A `merged` MR is answered by the ancestry/tree checks, not here.
        assert_eq!(
            parse_mr_state(r#"[{"source_branch":"b","state":"merged"}]"#, "b"),
            None
        );
        // Malformed and non-list bodies.
        assert_eq!(parse_mr_state("not json", "b"), None);
        assert_eq!(parse_mr_state(r#"{"message":"401"}"#, "b"), None);
    }

    #[test]
    fn the_sweep_keeps_unmerged_work_and_reports_it_once() {
        let (repo, root) = fixture("unmerged");
        let path = checkout(&repo, &root, "wt-open", "open-branch");
        std::fs::write(path.join("only.txt"), "only\n").expect("work");
        git_at(&["add", "only.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "unmerged work"], &path);

        let kept = sweep_at_session_end(&repo, &root);

        assert_eq!(kept.len(), 1, "expected exactly one kept line: {kept:?}");
        assert!(kept[0].contains("wt-open"), "the line must name the path");
        assert!(path.exists(), "the unmerged checkout was removed");
        assert!(
            kept[0].contains("commits neither main nor a remote has"),
            "the reason must say why: {kept:?}"
        );
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// A fixture whose repo has a remote holding `main`, so "is it pushed?" is answerable. Commits
    /// made afterwards are unpushed and no remote ref holds them.
    fn fixture_pushed(tag: &str) -> (PathBuf, PathBuf) {
        let (repo, root) = fixture(tag);
        let bare = repo.parent().unwrap().join("origin.git");
        git_at(
            &["init", "--quiet", "--bare", bare.to_str().unwrap()],
            repo.parent().unwrap(),
        );
        git_at(&["remote", "add", "origin", bare.to_str().unwrap()], &repo);
        git_at(&["push", "--quiet", "origin", "main"], &repo);
        (repo, root)
    }

    /// A fixture repo with NO remote, so nothing but main can hold a commit.
    fn fixture_local(tag: &str) -> (PathBuf, PathBuf) {
        fixture(tag)
    }

    /// Operator rule: never delete local-only commits. With no remote at all, a branch holding a
    /// commit main does not have is the ONLY copy of that work, so the sweep must keep it.
    #[test]
    fn a_no_remote_branch_with_a_commit_outside_main_is_kept() {
        let (repo, root) = fixture_local("no-remote-unique");
        let path = checkout(&repo, &root, "wt-local-unique", "local-unique");

        std::fs::write(path.join("w.txt"), "work\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);
        // main does NOT get it, and there is no remote to push to.

        let kept = sweep_at_session_end(&repo, &root);

        assert_eq!(kept.len(), 1, "the only copy of the work: {kept:?}");
        assert!(
            kept[0].contains("commits neither main nor a remote has"),
            "{}",
            kept[0]
        );
        assert!(path.exists(), "a local-only commit must survive");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// The other side of the same rule: with no remote, a branch whose commits main ALREADY
    /// contains is fully copied, so it is still swept — the no-remote case must not keep everything.
    #[test]
    fn a_no_remote_branch_fully_in_main_is_swept() {
        let (repo, root) = fixture_local("no-remote-merged");
        let path = checkout(&repo, &root, "wt-local-merged", "local-merged");

        std::fs::write(path.join("w.txt"), "work\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);
        // main absorbs it, and no remote exists — main is the surviving copy.
        git_at(&["merge", "--quiet", "--ff-only", "local-merged"], &repo);

        let kept = sweep_at_session_end(&repo, &root);

        assert_eq!(kept, Vec::<String>::new(), "fully in main: {kept:?}");
        assert!(!path.exists(), "a branch main contains is disposable");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 B: a branch whose commit is in main is swept even though the remote lacks it — main is a
    /// surviving copy, so "unpushed to the remote" alone is not what keeps a branch.
    ///
    /// This is also the closed-MR case: `unpushed` is asked BEFORE the MR state.
    #[test]
    fn a_branch_merged_into_main_is_swept_even_when_the_remote_lacks_it() {
        let (repo, root) = fixture_pushed("merged-not-pushed");
        let path = checkout(&repo, &root, "wt-merged", "merged-branch");
        std::fs::write(path.join("w.txt"), "work\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);
        // The local `main` absorbs it and the remote never sees the branch.
        git_at(&["merge", "--quiet", "--ff-only", "merged-branch"], &repo);

        // …and the remote's main takes it too (main_ref prefers `origin/main`, so this is the
        // reference that decides "merged"), while no remote ref ever gets the BRANCH itself.
        git_at(&["push", "--quiet", "origin", "main"], &repo);

        let kept = sweep_at_session_end(&repo, &root);
        assert_eq!(kept, Vec::<String>::new(), "main holds it: {kept:?}");
        assert!(!path.exists(), "a branch main contains is disposable");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 C: the ordering B depends on, pinned without `glab` — a CLOSED MR whose commits nothing
    /// else holds is KEPT, and the reason is the unpushed one. If the MR state were consulted first
    /// (as it used to be) this branch would be deleted.
    #[test]
    fn a_closed_merge_request_with_unpushed_commits_is_kept() {
        let (repo, root) = fixture_pushed("closed-unpushed");
        let path = checkout(&repo, &root, "wt-closed", "closed-branch");
        std::fs::write(path.join("w.txt"), "work\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);

        let reason = keep_reason_with(&repo, &path, "closed-branch", || Some(MrState::Closed));

        let reason = reason.expect("a closed-but-unpushed branch must be kept");
        assert!(
            reason.contains("commits neither main nor a remote has"),
            "the unpushed reason must outrank the MR state: {reason}"
        );
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// The other side: a CLOSED MR whose commits a remote DOES hold is disposable, so the guard
    /// does not keep everything with a closed MR.
    #[test]
    fn a_closed_merge_request_with_pushed_commits_is_disposable() {
        let (repo, root) = fixture_pushed("closed-pushed");
        let path = checkout(&repo, &root, "wt-closed-pushed", "closed-pushed-branch");
        std::fs::write(path.join("w.txt"), "work\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "work"], &path);
        git_at(
            &["push", "--quiet", "origin", "closed-pushed-branch"],
            &path,
        );

        let reason = keep_reason_with(&repo, &path, "closed-pushed-branch", || {
            Some(MrState::Closed)
        });

        assert_eq!(
            reason, None,
            "pushed and abandoned is disposable: {reason:?}"
        );
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 item 4: an uncommitted change alone is enough to keep a checkout.
    #[test]
    fn the_sweep_keeps_a_dirty_checkout() {
        let (repo, root) = fixture("dirty");
        let path = checkout(&repo, &root, "wt-dirty", "dirty-branch");
        std::fs::write(path.join("unsaved.txt"), "unsaved\n").expect("dirt");

        let kept = sweep_at_session_end(&repo, &root);

        assert_eq!(kept.len(), 1, "a dirty checkout must be kept: {kept:?}");
        assert!(kept[0].contains("uncommitted"), "the reason must say why");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 item 4: sweeping twice is safe — the registry file goes with the first pass, so the
    /// second finds nothing and never re-examines (or double-removes) what the first already
    /// settled. A branch with no commits is an ancestor of main, so this checkout is removed.
    #[test]
    fn a_second_sweep_finds_nothing() {
        let (repo, root) = fixture("twice");
        let path = checkout(&repo, &root, "wt-a", "open-a");
        assert!(
            sweep_at_session_end(&repo, &root).is_empty(),
            "clean and merged is removed"
        );
        assert!(!path.exists(), "the merged checkout was not removed");
        assert!(sweep_at_session_end(&repo, &root).is_empty());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 item 5: the list shows what the registry holds, annotated with why it is held.
    #[test]
    fn the_list_names_a_kept_checkout_with_its_reason() {
        let (repo, root) = fixture("list");
        let path = checkout(&repo, &root, "wt-listed", "listed-branch");
        std::fs::write(path.join("w.txt"), "w\n").expect("work");
        git_at(&["add", "w.txt"], &path);
        git_at(&["commit", "--quiet", "-m", "w"], &path);

        let rows = list(&root);

        assert_eq!(rows.len(), 1, "expected one row: {rows:?}");
        assert!(rows[0].contains("wt-listed"));
        assert!(rows[0].contains("kept"), "an open checkout reads as kept");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// #880 item 5: an empty root lists nothing rather than failing.
    #[test]
    fn an_empty_root_lists_nothing() {
        let base = std::env::temp_dir().join(format!("jack-880-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("dir");
        assert!(list(&base).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Tiny sugar so the assertions read forwards.
    trait NotExt {
        fn not(self) -> bool;
    }
    impl NotExt for bool {
        fn not(self) -> bool {
            !self
        }
    }
}
