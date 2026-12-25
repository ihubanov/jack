//! `jack gc` — reclaim the two kinds of litter Jack leaves behind itself (#604).
//!
//! Operator ruling (issue #604, note 32356): Jack litters the cwd and `/tmp`. Stages 1 and 2
//! contain that (the session scratch directory, the cwd snapshot); this stage is the reclamation
//! half. Two classes are in scope:
//!
//! 1. **git worktrees** — every lane, every sub-agent checkout, and every fleet sweep creates one,
//!    and nothing removes them. `git worktree list` on this repo runs to hundreds of entries.
//! 2. **session scratch directories** — `<temp root>/jack-<uid>/<project-slug>/<session>/`, the
//!    stage-1 layout ([`jack_core::scratch`]). A session that ends leaves its tree behind, and the
//!    tree is per-session, so it is garbage the moment that session stops running.
//!
//! ## Report first, delete only on an explicit flag
//!
//! The default invocation deletes **nothing**. It prints every candidate with the reason it is
//! considered stale, so the operator can read the list before anything is acted on. Removal
//! requires `--delete`, and even then every guard below is re-asked: the flag authorises acting on
//! the candidates the guards selected, it never widens what a candidate is.
//!
//! ## Spare is the default, and an unprovable check spares
//!
//! This is the shape `jack worktree-gc` (#550, `docs/spec/agents/worktree-gc.md`) established, and
//! it is followed here deliberately rather than reinvented:
//!
//! * a worktree with uncommitted or untracked changes is spared — it may be someone's work in
//!   progress, and a checkout is not a cache;
//! * the main checkout and the current worktree are spared — the first is where the operator is
//!   standing, the second is where this process is standing;
//! * anything a **live** session owns is spared: a process whose cwd is inside the checkout, or a
//!   session id that owns the scratch directory;
//! * when liveness cannot be established at all (`/proc` unreadable, a corrupt registry entry) the
//!   answer is "live" and everything is skipped. Reading "the check did not run" as "nothing owns
//!   this" is the one failure mode that destroys work, so it is made unreachable rather than
//!   unlikely.
//!
//! ## What this module refuses to do
//!
//! * It never runs `rm -rf` on a worktree. Removal goes through `git worktree remove`, which is
//!   also what deregisters the checkout and refuses a dirty tree even if a guard above were wrong.
//!   Nothing here passes `--force`: `gc` has no mode that claims a checkout is junk.
//! * It never removes a branch, a ref or a reflog (I1 in the #550 contract).
//! * It never follows a symlink. A candidate path that is itself a symlink is spared, and a scratch
//!   directory whose chain from the scan root contains a symlink is spared, because a removal that
//!   follows one leaves the tree it points at.
//!
//! ## Liveness is read from state, never assumed
//!
//! Two sources, both of them state the machine already keeps:
//!
//! * `/proc/<pid>/cwd` for every process, which is how a checkout is tied to a process standing in
//!   it (the same probe `worktree_gc` uses);
//! * `<config-home>/sessions/<pid>.json` — the registry every held session writes at bind time and
//!   never deletes, so a stale entry for a dead pid is normal and is filtered by
//!   [`jack_peer::registry::pid_is_running`]. That is also how a scratch directory's
//!   `<session>` segment is tied to a running session.
//!
//! An absent `sessions/` directory is **evidence**: an entry is written before the first turn and
//! never removed, so a config home with no directory has never held a session and an empty set is
//! sound. A directory that exists but holds an entry that will not parse is *not* evidence — that
//! is [`Live::unknown`], and everything is spared.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// The prefix of the per-uid scratch tree under the temp root ([`jack_core::scratch`]).
const UID_ROOT_PREFIX: &str = "jack-";

/// The segment the scratch resolver substitutes when the session id is not a valid uuid. A
/// directory carrying it names no session that can be checked, so it is never a candidate.
const NO_SESSION: &str = "no-session";

/// The segment the scratch resolver substitutes when the uid cannot be determined.
const UNKNOWN_UID: &str = "unknown";

/// `jack gc [--delete] [--verbose] [repo]`.
///
/// Hidden, like `worktree-gc`/`sage`/`herdr`: fleet maintenance is an internal control surface, not
/// part of Jack's user-facing CLI, so it stays out of `--help` and the surface gate's command list
/// is unchanged.
#[derive(Debug, clap::Args)]
pub(crate) struct GcArgs {
    /// Remove the candidates. Without this, `gc` reports and deletes nothing.
    #[arg(long = "delete")]
    pub delete: bool,
    /// Print every entry that was spared, together with the reason.
    #[arg(long = "verbose", short = 'v')]
    pub verbose: bool,
    /// The repository whose worktrees to sweep. Defaults to the current directory.
    pub repo: Option<PathBuf>,
}

/// What the operator asked for, as opposed to what the guards decide.
#[derive(Debug, Clone, Copy)]
struct Plan {
    delete: bool,
    verbose: bool,
    /// Suppress the per-candidate lines, keeping only the summary.
    ///
    /// The start sweep runs inside a session's own startup, before the first turn. On a machine
    /// with an old scratch tree it can reclaim directories there, and those `REMOVED`/`SPARED`
    /// lines would land on **stdout** — interleaved into `--print --output-format json`, whose
    /// consumer parses the whole stream as one JSON document. The sweep's own summary is already
    /// on stderr, so a quiet sweep still tells an operator what it reclaimed.
    quiet: bool,
    /// Leave every candidate younger than this alone (#671).
    ///
    /// The drivers create the session's scratch leaf BEFORE they bind the peer inbox that writes
    /// the registry entry liveness is read from (`turn.rs` starts the session at 2249 and binds at
    /// 1469; `interactive.rs` at 751 and 1854). A leaf that exists while its owner is not yet
    /// registered therefore reads as "dead session". A grace window makes that window
    /// unobservable: a directory this new has an owner that simply has not registered yet, and
    /// the next start sweeps it if the process really did die.
    min_age: Option<std::time::Duration>,
}

/// How long a scratch leaf must have existed before an automatic sweep may call it stale.
///
/// Longer than any plausible gap between creating the leaf and binding the registry entry — that
/// gap is a handful of statements — and short enough that a killed session's tree is gone on the
/// operator's next run rather than the next day.
// #671: its only non-test user is `sweep_stale_scratch`, which the two session drivers call from
// `live-transport` (`turn`) and `tui` (`interactive`, which implies `live-transport`). A build
// with neither feature therefore compiles this and the two fns below without a caller. The allow
// is scoped to exactly that build, so dead code is still caught wherever a driver can run.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
const STALE_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// The two places this sweep reads: the repository, and the temp root the scratch trees live under.
struct Roots {
    repo: PathBuf,
    temp_root: PathBuf,
}

/// Running totals, so `run` can print one summary and pick an exit code.
#[derive(Debug, Default)]
struct Summary {
    candidates: usize,
    removed: usize,
    spared: usize,
    failures: usize,
}

/// Entry point for the hidden `jack gc` subcommand.
pub(crate) fn run(args: &GcArgs) -> ExitCode {
    let repo = match &args.repo {
        Some(path) => path.clone(),
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(err) => {
                eprintln!("jack: could not resolve the current directory: {err}");
                return ExitCode::from(2);
            }
        },
    };
    let plan = Plan {
        delete: args.delete,
        verbose: args.verbose,
        // The explicit command sweeps regardless of age: an operator asking `jack gc --delete`
        // wants the candidates now, and a just-created leaf for a live session is already spared
        // by the liveness check.
        // `jack gc` is an operator command, so its per-candidate lines are the point of it.
        quiet: false,
        min_age: None,
    };
    let roots = Roots::from_process(repo);
    let live = Live::discover(&crate::config_home());
    if live.unknown {
        eprintln!(
            "gc: session liveness could not be established — sparing every candidate \
             (an unprovable check is not a licence to delete)"
        );
    }

    let mut summary = Summary::default();
    if let Err(err) = sweep(&roots, &plan, &live, &mut summary) {
        eprintln!("gc: {err}");
        return ExitCode::from(2);
    }

    if plan.delete {
        eprintln!(
            "gc: acted — {} removed, {} spared, {} failed",
            summary.removed, summary.spared, summary.failures
        );
    } else {
        eprintln!(
            "gc: dry run ({} candidates, {} spared); pass --delete to remove",
            summary.candidates, summary.spared
        );
    }
    // Exit non-zero only on a real failure. "Nothing to do" is a success: a sweep that reports no
    // candidates has still done its job, and reddening a fleet script for it would train people to
    // ignore the exit status.
    if summary.failures > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

impl Roots {
    /// The roots this process's sweep reads.
    fn from_process(repo: PathBuf) -> Self {
        let temp_root = real_temp_root(std::env::temp_dir());
        Self { repo, temp_root }
    }
}

/// The temp root, stepped back out of a scratch tree when this process was repointed into one.
///
/// Stage 1 sets `TMPDIR` to `<temp root>/jack-<uid>/<project-slug>/<session>/`, so inside a live
/// session `std::env::temp_dir()` names a scratch directory rather than the root the sweep must
/// scan. Walking out of that shape is what makes `jack gc` read the same tree whether it is run
/// from a plain shell or from inside a session; without it the sweep would silently scan an empty
/// leaf and report "nothing to do" on a machine full of litter.
fn real_temp_root(temp_dir: PathBuf) -> PathBuf {
    // Shape: `<root>/jack-<uid>/<slug>/<session>`. Each step is checked, and a path that does not
    // match is returned unchanged, so an ordinary temp root is never moved.
    let mut cur = temp_dir;
    loop {
        let session = cur.file_name().and_then(|n| n.to_str());
        let project = cur
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        let uid_root = cur
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        let root = cur.parent().and_then(Path::parent).and_then(Path::parent);
        match (session, project, uid_root, root) {
            (Some(_), Some(_), Some(uid), Some(root)) if is_uid_root(uid) => {
                cur = root.to_path_buf();
            }
            _ => return cur,
        }
    }
}

/// Whether `name` is a `<temp root>` child holding one uid's scratch trees: `jack-<digits>` or the
/// documented `jack-unknown` fallback.
fn is_uid_root(name: &str) -> bool {
    name.strip_prefix(UID_ROOT_PREFIX).is_some_and(|rest| {
        !rest.is_empty() && (rest == UNKNOWN_UID || rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// One registered checkout, as `git worktree list --porcelain` describes it.
#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    detached: bool,
    prunable: Option<String>,
    locked: Option<String>,
}

/// The sweep over both classes. The worktree half is the only one that can fail the whole run: a
/// `repo` that is not a repository is an operator error, not "nothing to do". An unreadable temp
/// root is not — a machine may simply have no scratch tree.
fn sweep(roots: &Roots, plan: &Plan, live: &Live, summary: &mut Summary) -> Result<(), String> {
    worktrees(roots, plan, live, summary)?;
    scratch(roots, plan, live, summary);
    Ok(())
}

// --- class 1: git worktrees ----------------------------------------------------------------

/// Sweep every registered checkout but the primary one.
fn worktrees(roots: &Roots, plan: &Plan, live: &Live, summary: &mut Summary) -> Result<(), String> {
    let text = git(&roots.repo, &["worktree", "list", "--porcelain"])
        .map_err(|err| format!("{}: {err}", roots.repo.display()))?;
    let mut entries = parse_porcelain(&text);
    if entries.is_empty() {
        return Err(format!(
            "{} reported no worktrees — refusing to read an empty answer as an empty fleet",
            roots.repo.display()
        ));
    }
    // The FIRST entry is the primary checkout: git documents it first and it is the one the
    // operator is standing in.
    let primary = entries.remove(0);
    let current = git(&roots.repo, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .map(|p| canonical(&p));
    let here = canonical(&roots.repo);

    for entry in &entries {
        match decide_worktree(
            entry,
            &primary,
            current.as_deref(),
            &here,
            &roots.repo,
            live,
        ) {
            Verdict::Spare(why) => {
                summary.spared += 1;
                if plan.verbose {
                    println!("SPARED {} (spared: {why})", entry.path.display());
                }
            }
            Verdict::Remove(why) => {
                summary.candidates += 1;
                if !plan.delete {
                    println!("DRYRUN would-remove {} ({why})", entry.path.display());
                    continue;
                }
                match remove_worktree(&roots.repo, &entry.path) {
                    Ok(()) => {
                        summary.removed += 1;
                        println!("REMOVED {} ({why})", entry.path.display());
                    }
                    // A removal git refused is not a removal. It is reported as a spare so one
                    // stuck checkout cannot abandon the rest of the sweep, but it also counts as a
                    // failure, because the operator asked for it and it did not happen.
                    Err(err) => {
                        summary.failures += 1;
                        summary.spared += 1;
                        eprintln!("gc: could not remove {}: {err}", entry.path.display());
                        println!(
                            "SPARED {} (spared: removal refused: {err})",
                            entry.path.display()
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// The verdict on one checkout.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Spare(String),
    Remove(String),
}

/// Decide one checkout. Guard order is part of the contract: every protection that could stop a
/// removal is asked before the positive reason, so no candidate reaches a removal past a guard it
/// did not re-check.
fn decide_worktree(
    entry: &Entry,
    primary: &Entry,
    current: Option<&Path>,
    here: &Path,
    repo: &Path,
    live: &Live,
) -> Verdict {
    // The operator standing in the main checkout is why the whole sweep exists to protect it.
    if entry.path == primary.path || canonical(&entry.path) == canonical(&primary.path) {
        return Verdict::Spare("the main checkout".to_string());
    }
    // The checkout this process is standing in, by either route git offers.
    let path = canonical(&entry.path);
    if path == *here || current.is_some_and(|current| path == current) {
        return Verdict::Spare("the current worktree".to_string());
    }
    // Someone marked it on purpose; a heuristic does not get to overrule a human.
    if let Some(reason) = &entry.locked {
        return Verdict::Spare(format!("locked: {reason}"));
    }
    // I5: liveness that could not be established is not "nothing is live".
    if live.unknown {
        return Verdict::Spare("liveness unprovable".to_string());
    }
    // A live session standing in this checkout owns it. Without this the sweep would happily
    // delete the worktree another lane is working in, which is the failure this stage exists to
    // avoid: the checkout is clean *because* its owner has committed, not because it is abandoned.
    if live.owns_cwd(&entry.path) {
        return Verdict::Spare("a live session is standing in it".to_string());
    }
    // A detached checkout may hold commits no ref points at, so no branch check can speak for it.
    if entry.detached {
        return Verdict::Spare("detached HEAD may hold unreferenced commits".to_string());
    }
    // A symlinked candidate is never removed: a removal that follows one edits the tree it points
    // at, and the sweep has no way to know what that tree is.
    if is_symlink(&entry.path) {
        return Verdict::Spare("path is a symlink".to_string());
    }

    // A prunable entry has already lost its checkout directory (git's own record survives). There
    // is nothing left to hold work, so the status and merge tests — which need the directory — are
    // not the right question for it.
    if let Some(reason) = &entry.prunable {
        if !entry.path.exists() {
            return Verdict::Remove(format!("prunable: {reason}"));
        }
    }

    // I2 — git's own refusal, asked here too: a dirty checkout is never a candidate, whatever the
    // branch says, because uncommitted work exists nowhere else.
    let status = match git(&entry.path, &["status", "--porcelain"]) {
        Ok(text) => text,
        Err(err) => return Verdict::Spare(format!("status unprovable: {err}")),
    };
    if !status.trim().is_empty() {
        return Verdict::Spare("uncommitted or untracked changes".to_string());
    }

    // The positive reason. `gc` claims only checkouts whose work is already in main: the merge
    // test is the whole licence to remove, and an unprovable test is not a licence.
    match main_ref(repo) {
        Ok(reference) => match is_ancestor(&entry.head, reference, repo) {
            Ok(true) => Verdict::Remove(format!(
                "branch {} is merged into {reference}",
                entry.branch.as_deref().unwrap_or("HEAD")
            )),
            Ok(false) => Verdict::Spare(format!("not merged into {reference}")),
            Err(err) => Verdict::Spare(format!("merge test unprovable: {err}")),
        },
        Err(err) => Verdict::Spare(format!("no main branch to compare against: {err}")),
    }
}

/// The ref the sweep measures against: `origin/main` where the repository has it, `main` otherwise.
fn main_ref(repo: &Path) -> Result<&'static str, String> {
    for candidate in ["origin/main", "main"] {
        if git(repo, &["rev-parse", "--verify", "--quiet", candidate]).is_ok() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "{} has neither origin/main nor main",
        repo.display()
    ))
}

/// Whether `head` is an ancestor of `reference`. An unprovable answer is an error, never a "no".
fn is_ancestor(head: &str, reference: &str, repo: &Path) -> Result<bool, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", head, reference])
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// The one mutating call for a worktree: `git worktree remove`, run from the repository so git is
/// not asked to remove the checkout it is standing in. Never `--force`, and it touches no ref.
fn remove_worktree(repo: &Path, path: &Path) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "remove"])
        .arg(path)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    Err(if stderr.is_empty() {
        "git worktree remove failed".to_string()
    } else {
        stderr.to_string()
    })
}

/// Parse `git worktree list --porcelain`, in the order git printed it (the primary checkout first).
fn parse_porcelain(text: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut current: Option<Entry> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        // Bare flags carry no value, so they are matched before the `key value` split.
        if line == "detached" {
            if let Some(entry) = current.as_mut() {
                entry.detached = true;
            }
            continue;
        }
        let (key, value) = match line.split_once(' ') {
            Some(pair) => pair,
            None => (line, ""),
        };
        match key {
            "worktree" => {
                if let Some(entry) = current.take() {
                    entries.push(entry);
                }
                current = Some(Entry {
                    path: PathBuf::from(value),
                    head: String::new(),
                    branch: None,
                    detached: false,
                    prunable: None,
                    locked: None,
                });
            }
            "HEAD" => {
                if let Some(entry) = current.as_mut() {
                    entry.head = value.to_string();
                }
            }
            "branch" => {
                if let Some(entry) = current.as_mut() {
                    entry.branch = value
                        .strip_prefix("refs/heads/")
                        .map(str::to_string)
                        .or_else(|| Some(value.to_string()));
                }
            }
            // Both carry free text after the key on newer git a bare flag on older git, so the
            // value is kept whole and an empty one still marks the state.
            "prunable" => {
                if let Some(entry) = current.as_mut() {
                    entry.prunable = Some(if value.is_empty() {
                        "checkout directory is gone".to_string()
                    } else {
                        value.to_string()
                    });
                }
            }
            "locked" => {
                if let Some(entry) = current.as_mut() {
                    entry.locked = Some(if value.is_empty() {
                        "locked by the operator".to_string()
                    } else {
                        value.to_string()
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    entries
}

/// Reclaim scratch leaves left by sessions that are no longer running — called at session START.
///
/// This is the #671 backstop the module docs promise for the cases no in-process code can reach: a
/// `SIGKILL`, the drivers' `std::process::exit` backstops, a power loss. Those skip every
/// destructor, so the `SessionScratchGuard` never runs and the leaf stays on disk.
///
/// It sweeps the SCRATCH class only. Worktrees are not touched here: their removal needs the repo,
/// goes through `git worktree remove`, and is `jack worktree-gc`'s job — a session start must not
/// start deleting checkouts.
///
/// **Every guard the explicit sweep applies still applies**, and two more:
///
/// * this session's own leaf is spared exactly (the resolver just published it);
/// * a leaf younger than [`STALE_GRACE`] is spared, because the leaf is created before the registry
///   entry that proves its owner is alive — so "not registered" can mean "not registered yet".
///
/// Silent when liveness cannot be established, and silent when it removes nothing: a session start
/// is not a place to print housekeeping. A line is printed only when it actually reclaimed
/// something, so an operator can tell where the space came back.
// #671: called only by the two session drivers — `turn` (`live-transport`) and `interactive`
// (`tui`, which implies `live-transport`). Spared when neither is enabled, so the default build
// compiles this module without a caller; the allow is scoped to that build only.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub(crate) fn sweep_stale_scratch() {
    let summary = sweep_stale_scratch_with(
        // #886: the root is no longer `std::env::temp_dir()` verbatim — it is disk-first, and a
        // sweep that scanned the temp dir would miss every tree under the new root.
        real_temp_root(jack_core::scratch::scratch_root_from_process()),
        &crate::config_home(),
        STALE_GRACE,
        &Live::discover(&crate::config_home()),
    );
    if summary.removed > 0 {
        eprintln!(
            "jack: reclaimed {} scratch {} left by sessions that are no longer running",
            summary.removed,
            if summary.removed == 1 {
                "directory"
            } else {
                "directories"
            }
        );
    }
}

/// The sweep [`sweep_stale_scratch`] runs, with every input injected so the guards are testable.
///
/// Liveness is supplied rather than discovered: a test cannot make a peer registry entry for a dead
/// pid without racing the real one, and the guards are exactly what needs asserting.
// #671: reached through `sweep_stale_scratch` (and the tests below), so it inherits that caller's
// gating — spared in a build where neither session driver exists.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
fn sweep_stale_scratch_with(
    temp_root: PathBuf,
    _config_home: &Path,
    min_age: std::time::Duration,
    live: &Live,
) -> Summary {
    let mut summary = Summary::default();
    // The sweep's rule: an unprovable check is not a licence to delete. Silent here — `jack gc` is
    // where an operator asks to be told, and a session start is not.
    if live.unknown {
        return summary;
    }
    let roots = Roots {
        // Unused by the scratch class; named so the type is not widened for one caller.
        repo: PathBuf::new(),
        temp_root,
    };
    let plan = Plan {
        delete: true,
        verbose: false,
        // #671: this sweep runs inside a session's own startup. Its per-candidate lines go to
        // stdout, where `--print --output-format json` expects one JSON document and nothing else
        // — a reclaimed directory would corrupt that stream. `sweep_stale_scratch` reports the
        // count on stderr instead.
        quiet: true,
        min_age: Some(min_age),
    };
    scratch(&roots, &plan, live, &mut summary);
    summary
}

// --- class 2: session scratch directories ----------------------------------------------------

/// Sweep `<temp root>/jack-<uid>/<project-slug>/<session>/` for sessions that no longer run.
///
/// A tree that cannot be read at all is skipped rather than failed: a machine with no scratch tree
/// is a machine with nothing to reclaim, not a broken repository.
fn scratch(roots: &Roots, plan: &Plan, live: &Live, summary: &mut Summary) {
    let Ok(uid_roots) = std::fs::read_dir(&roots.temp_root) else {
        return;
    };
    let own = jack_core::scratch::session_scratch();
    let mut uid_roots: Vec<PathBuf> = uid_roots
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_uid_root)
        })
        .collect();
    uid_roots.sort();

    for uid_root in uid_roots {
        let Ok(projects) = std::fs::read_dir(&uid_root) else {
            if plan.verbose {
                println!(
                    "SPARED {} (spared: scratch tree unreadable)",
                    uid_root.display()
                );
            }
            summary.spared += 1;
            continue;
        };
        let mut projects: Vec<PathBuf> = projects.flatten().map(|e| e.path()).collect();
        projects.sort();
        for project in projects {
            let Ok(sessions) = std::fs::read_dir(&project) else {
                summary.spared += 1;
                if plan.verbose {
                    println!(
                        "SPARED {} (spared: project tree unreadable)",
                        project.display()
                    );
                }
                continue;
            };
            let mut sessions: Vec<PathBuf> = sessions.flatten().map(|e| e.path()).collect();
            sessions.sort();
            for dir in sessions {
                decide_scratch(
                    &dir,
                    &roots.temp_root,
                    own.as_deref(),
                    plan,
                    plan.min_age,
                    live,
                    summary,
                );
            }
        }
    }
}

/// Decide one session scratch directory. The `<session>` segment is the ownership record: it is a
/// uuid, and the registry says whether that session is still running.
fn decide_scratch(
    dir: &Path,
    temp_root: &Path,
    own: Option<&Path>,
    plan: &Plan,
    min_age: Option<std::time::Duration>,
    live: &Live,
    summary: &mut Summary,
) {
    // #777: the leaf is an 8-character hash of (project, session), so the owner is read from the
    // record the resolver wrote. A tree from before #777 has no record and its leaf IS the session
    // id, so the leaf name is the fallback rather than an error — both shapes must be sweepable.
    let session = std::fs::read_to_string(dir.join(jack_core::scratch::OWNER_FILE))
        .ok()
        .map(|owner| owner.trim().to_string())
        .filter(|owner| !owner.is_empty())
        .unwrap_or_else(|| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string()
        });

    let why = if !dir.is_dir() {
        Some("not a directory".to_string())
    } else if own.is_some_and(|own| own == dir) {
        // This process's own scratch tree. Exact, not inferred: the resolver already published it.
        Some("this session's own scratch directory".to_string())
    } else if min_age.is_some_and(|min| younger_than(dir, min)) {
        // #671: the leaf is created BEFORE the registry entry that proves its owner is running
        // (`turn.rs` 2249 vs 1469, `interactive.rs` 751 vs 1854), so "not registered" can mean
        // "not registered yet". Too young to tell apart means spared.
        Some("younger than the grace window".to_string())
    } else if live.unknown {
        Some("liveness unprovable".to_string())
    } else if session == NO_SESSION || !jack_core::session::is_valid_session_id(&session) {
        // No session id to check, so no evidence it is stale. A fallback name is spared.
        Some(format!("unidentifiable session `{session}`"))
    } else if live.sessions.contains(&session) {
        Some(format!("session {session} is live"))
    } else if !no_symlink_between(dir, temp_root) {
        Some("path chain contains a symlink".to_string())
    } else {
        None
    };

    match why {
        Some(reason) => {
            summary.spared += 1;
            if plan.verbose {
                println!("SPARED {} (spared: {reason})", dir.display());
            }
        }
        None => {
            summary.candidates += 1;
            let reason = format!("session {session} is not running");
            if !plan.delete {
                if !plan.quiet {
                    println!("DRYRUN would-remove {} ({reason})", dir.display());
                }
                return;
            }
            match remove_locked_down(dir) {
                Ok(()) => {
                    summary.removed += 1;
                    if !plan.quiet {
                        println!("REMOVED {} ({reason})", dir.display());
                    }
                }
                Err(err) => {
                    // #167: no `eprintln!`. This branch is reached from a session's own startup,
                    // where the operator has not asked gc anything and one line per stuck
                    // directory is noise. The count still reaches them in the run's summary (and as
                    // a non-zero exit for a script), and the path and the OS error go to the debug
                    // log for whoever is diagnosing.
                    summary.failures += 1;
                    summary.spared += 1;
                    jack_provider::debug::log(&format!(
                        "gc: could not remove {}: {err}",
                        dir.display()
                    ));
                    if !plan.quiet {
                        println!("SPARED {} (spared: removal refused: {err})", dir.display());
                    }
                }
            }
        }
    }
}

/// Remove `dir` and its tree, repairing a same-uid directory that lost its `u+rwx` bits (#167).
///
/// The scratch tree is ours (same uid), but a test or tool run INSIDE a session can leave a
/// subdirectory at mode `0o000` — the report was a truncated planted fixture under `ctl/`.
/// `remove_dir_all` cannot traverse such a directory, so the sweep that owns the tree still cannot
/// reclaim it and the litter outlives every session that could have. Every start then printed it.
///
/// The repair CHMODs and never CHOWNs: re-granting `u+rwx` on directories only restores what Jack's
/// own scratch creation sets, and a foreign owner keeps its own files. Unlinking needs the write bit
/// on the PARENT, so only directories are touched. There is exactly one retry, and only when a
/// repair actually changed something — the happy path stays one `remove_dir_all`, and a permission
/// failure on a tree Jack does not own comes back as the original error rather than being retried
/// blindly.
fn remove_locked_down(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(first) => {
            if !regrant_search(dir) {
                return Err(first);
            }
            std::fs::remove_dir_all(dir)
        }
    }
}

/// Give `u+rwx` back to `dir` and every directory under it, reporting whether anything changed.
///
/// A tree that cannot be WALKED is not an error here: the caller owns the verdict on the removal,
/// and a partially repaired tree is still worth the one retry it enables.
#[cfg(unix)]
fn regrant_search(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let mut changed = false;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&next) else {
            continue;
        };
        // A symlink's own bits are irrelevant — the target's are, and a directory symlink was
        // already resolved by the walk that put it here.
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o700 != 0o700
            && std::fs::set_permissions(&next, std::fs::Permissions::from_mode(mode | 0o700))
                .is_ok()
        {
            changed = true;
        }
        // Listing has to come AFTER the chmod above, or a directory repaired on this pass still
        // refuses to enumerate.
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    changed
}

/// Windows has no mode bits to lose, so the retry would only repeat the same failure.
#[cfg(not(unix))]
fn regrant_search(_dir: &Path) -> bool {
    false
}

// --- liveness --------------------------------------------------------------------------------

/// The machine's view of who is alive, or the fact that it could not be established.
#[derive(Debug, Default)]
struct Live {
    /// Every process's working directory, canonicalized.
    cwds: Vec<PathBuf>,
    /// The session ids of registry entries whose pid is running.
    sessions: BTreeSet<String>,
    /// True when a source could not be read. Every decision then spares.
    unknown: bool,
}

impl Live {
    fn unknown() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    /// Read both liveness sources for one config home. Either source refusing to answer makes the
    /// whole answer unknown, because a partial view is the one that deletes live work.
    fn discover(config_home: &Path) -> Self {
        let Some(cwds) = live_cwds() else {
            return Self::unknown();
        };
        let Some(sessions) = live_sessions(config_home) else {
            return Self::unknown();
        };
        Self {
            cwds,
            sessions,
            unknown: false,
        }
    }

    /// Whether any live process is standing inside `path`.
    fn owns_cwd(&self, path: &Path) -> bool {
        let here = canonical(path);
        self.cwds
            .iter()
            .any(|cwd| *cwd == here || cwd.starts_with(&here))
    }
}

/// Every process's cwd from `/proc`, or `None` when the read was blocked.
///
/// An empty set is not "nothing is live": a live machine always has at least one process with a
/// readable cwd, so an empty set means the read was blocked and is reported as unknown.
fn live_cwds() -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut cwds = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) {
            cwds.push(canonical(&cwd));
        }
    }
    if cwds.is_empty() {
        return None;
    }
    Some(cwds)
}

/// The session ids of registry entries whose pid is running.
///
/// `None` — unknown — when the directory exists but cannot be read or one of its entries will not
/// parse. An absent directory is `Some(empty)`: entries are written before the first turn and
/// never removed, so no directory means no session has ever registered here.
fn live_sessions(config_home: &Path) -> Option<BTreeSet<String>> {
    let dir = jack_peer::registry::sessions_dir(config_home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(BTreeSet::new()),
        Err(_) => return None,
    };
    let mut sessions = BTreeSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(record) = jack_peer::registry::read_entry(&path) else {
            return None;
        };
        if jack_peer::registry::pid_is_running(record.pid) {
            sessions.insert(record.session_id);
        }
    }
    Some(sessions)
}

// --- small helpers ----------------------------------------------------------------------------

/// `std::fs::canonicalize`, falling back to the path itself for one that does not resolve.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether `path` was created less than `min` ago — or cannot be dated, which reads as young.
///
/// An undateable directory is spared: the sweep's rule is that an unanswerable check has not
/// answered "safe to delete" (#550 I5).
fn younger_than(path: &Path, min: std::time::Duration) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return true;
    };
    match meta.created().or_else(|_| meta.modified()) {
        Ok(when) => when.elapsed().is_ok_and(|age| age < min),
        Err(_) => true,
    }
}

/// Whether `path` is itself a symlink. A path that does not exist is not a symlink.
fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Whether every component strictly BELOW `stop_at` on the way to `path` is a real directory.
///
/// `stop_at` itself is not inspected: it is the scan root the caller supplied, and a temp root that
/// is a symlink (`/tmp` on some systems) is a property of the machine rather than of the candidate.
/// A component that cannot be inspected is treated as unsafe, and so is a `path` the walk never ties
/// back to `stop_at` — that would mean the candidate is not where the scan believed it was.
fn no_symlink_between(path: &Path, stop_at: &Path) -> bool {
    let mut cur = path.to_path_buf();
    loop {
        if cur == *stop_at {
            return true;
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent.to_path_buf(),
            _ => return false,
        }
    }
}

/// One `git` read. A non-zero exit is an error, never an empty answer: every caller above turns an
/// error into a spare, because an unprovable check spares.
fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        return Err(if stderr.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            stderr.to_string()
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canonical v4 session id, so the scratch-layout assertions are readable.
    const DEAD_SESSION: &str = "11111111-1111-4111-8111-111111111111";
    const LIVE_SESSION: &str = "22222222-2222-4222-8222-222222222222";

    // ---- a disposable repository ----

    /// Run `git args…` rooted at `cwd`, asserting success and returning trimmed stdout.
    fn git_ok(args: &[&str], cwd: &Path) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["-c", "user.email=jack@example.invalid"])
            .args(["-c", "user.name=jack"])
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

    /// A throwaway repository whose branch is `main`, unique to this test process.
    fn repo(tag: &str) -> PathBuf {
        let repo = std::env::temp_dir().join(format!("jack-604-gc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).expect("repo dir");
        git_ok(&["init", "--quiet"], &repo);
        std::fs::write(repo.join("base.txt"), "base\n").expect("seed file");
        git_ok(&["add", "base.txt"], &repo);
        git_ok(&["commit", "--quiet", "-m", "seed"], &repo);
        // The default branch name varies by git version and by the host's init.defaultBranch, and
        // the sweep compares against `origin/main` then `main`. Pin it so the test does not depend
        // on the host's configuration.
        git_ok(&["branch", "-M", "main"], &repo);
        repo
    }

    /// Add a worktree at `<repo>/<name>` on a new branch, and return its path.
    fn add_worktree(repo: &Path, name: &str) -> PathBuf {
        let path = repo.join(name);
        git_ok(
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &format!("wt-{name}"),
                path.to_str().expect("utf-8 path"),
            ],
            repo,
        );
        path
    }

    /// The set of registered worktree paths, as a sorted vector, for a before/after comparison.
    fn worktree_paths(repo: &Path) -> Vec<String> {
        let mut paths: Vec<String> =
            parse_porcelain(&git_ok(&["worktree", "list", "--porcelain"], repo))
                .into_iter()
                .map(|e| e.path.display().to_string())
                .collect();
        paths.sort();
        paths
    }

    /// A `Live` with no live cwds and no live sessions, for tests that do not care about liveness.
    fn nothing_live() -> Live {
        Live {
            cwds: vec![PathBuf::from("/nonexistent-jack-test-cwd")],
            sessions: BTreeSet::new(),
            unknown: false,
        }
    }

    /// #167: chmod a test path. Unix-only, like the repair it exercises.
    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    // ---- requirement 1: default mode deletes nothing ----

    /// The whole safety property of the default invocation, asserted the way an operator would
    /// check it: the registered worktree set is identical before and after a report run.
    #[test]
    fn a_report_run_removes_nothing() {
        let repo = repo("report");
        // One merged branch (a real candidate) and one that is not (never a candidate).
        let merged = add_worktree(&repo, "merged");
        git_ok(
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge wt-merged",
                "wt-merged",
            ],
            &repo,
        );
        let unmerged = add_worktree(&repo, "unmerged");
        std::fs::write(unmerged.join("wip.txt"), "wip\n").expect("wip file");

        let before = worktree_paths(&repo);
        assert!(before.iter().any(|p| p.ends_with("merged")));
        assert!(before.iter().any(|p| p.ends_with("unmerged")));

        let roots = Roots {
            repo: repo.clone(),
            temp_root: std::env::temp_dir()
                .join(format!("jack-604-gc-none-{}", std::process::id())),
        };
        let plan = Plan {
            delete: false,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        let mut summary = Summary::default();
        sweep(&roots, &plan, &nothing_live(), &mut summary).expect("the sweep runs");

        assert_eq!(
            worktree_paths(&repo),
            before,
            "a report run must not change the fleet"
        );
        assert!(merged.is_dir(), "the merged checkout must still be on disk");
        assert_eq!(summary.removed, 0, "a report run removes nothing");
        assert_eq!(
            summary.candidates, 1,
            "the merged clean checkout is the one candidate"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    // ---- requirement 2: a dirty worktree is never removed, even with --delete ----

    /// A merged branch with an uncommitted edit. `--delete` authorises acting on the candidates the
    /// guards selected; it never widens what a candidate is.
    #[test]
    fn a_dirty_worktree_survives_delete() {
        let repo = repo("dirty");
        let dirty = add_worktree(&repo, "dirty");
        git_ok(
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge wt-dirty",
                "wt-dirty",
            ],
            &repo,
        );
        std::fs::write(dirty.join("uncommitted.txt"), "work in progress\n").expect("dirty file");

        let roots = Roots {
            repo: repo.clone(),
            temp_root: std::env::temp_dir()
                .join(format!("jack-604-gc-none2-{}", std::process::id())),
        };
        let plan = Plan {
            delete: true,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        let mut summary = Summary::default();
        sweep(&roots, &plan, &nothing_live(), &mut summary).expect("the sweep runs");

        assert!(
            dirty.is_dir(),
            "a worktree with untracked changes must never be removed"
        );
        assert!(dirty.join("uncommitted.txt").is_file());
        assert_eq!(summary.removed, 0);
        assert_eq!(summary.failures, 0, "sparing is not a failure");
        let _ = std::fs::remove_dir_all(&repo);
    }

    // ---- requirement 3: a live session's scratch dir is skipped ----

    /// The scratch tree of a session the registry still reports running is never a candidate, and
    /// the dead session beside it is — so the test fails both if liveness is ignored and if the
    /// sweep simply spares everything.
    #[test]
    fn a_live_session_scratch_dir_is_spared_and_a_dead_one_is_not() {
        let temp_root =
            std::env::temp_dir().join(format!("jack-604-gc-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let uid_root = temp_root.join("jack-4242");
        let project = uid_root.join("-work-proj");
        let live = project.join(LIVE_SESSION);
        let dead = project.join(DEAD_SESSION);
        std::fs::create_dir_all(&live).expect("live scratch tree");
        std::fs::create_dir_all(&dead).expect("dead scratch tree");
        std::fs::write(live.join("keep.txt"), "live\n").expect("live file");

        let mut sessions = BTreeSet::new();
        sessions.insert(LIVE_SESSION.to_string());
        let live_view = Live {
            cwds: vec![PathBuf::from("/nonexistent-jack-test-cwd")],
            sessions,
            unknown: false,
        };
        let roots = Roots {
            repo: PathBuf::from("/nonexistent-jack-test-repo"),
            temp_root: temp_root.clone(),
        };

        // Report mode first: the live tree is spared, the dead one is a named candidate.
        let mut summary = Summary::default();
        let plan = Plan {
            delete: false,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        scratch(&roots, &plan, &live_view, &mut summary);
        assert!(
            live.is_dir(),
            "a live session's scratch dir is never removed"
        );
        assert!(dead.is_dir(), "report mode removes nothing");
        assert_eq!(
            summary.candidates, 1,
            "only the dead session is a candidate"
        );

        // Delete mode: the dead tree goes, the live one stays.
        let mut summary = Summary::default();
        let plan = Plan {
            delete: true,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        scratch(&roots, &plan, &live_view, &mut summary);
        assert!(
            live.is_dir(),
            "a live session's scratch dir must survive --delete"
        );
        assert!(live.join("keep.txt").is_file());
        assert!(!dead.exists(), "a dead session's scratch dir is reclaimed");
        assert_eq!(summary.removed, 1);
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// #777: the leaf is a hash, so the OWNER RECORD decides — and a pre-#777 tree whose leaf is
    /// the session id must still be sweepable through the fallback.
    ///
    /// Both shapes are asserted in one test on purpose: a sweep that only understood the record
    /// would leave every old tree on disk forever, and a sweep that only understood the leaf would
    /// reclaim a live session whose hash happens to look like a name.
    #[test]
    fn the_owner_record_identifies_a_hashed_leaf_and_the_leaf_name_is_the_fallback() {
        let temp_root = std::env::temp_dir().join(format!("jack-777-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let project = temp_root.join("jack-4242").join("s");
        // The short shape: a hash leaf that names nothing on its own.
        let live = project.join("0badc0de");
        let dead = project.join("1badc0de");
        // The pre-#777 shape, still on disk from an older build: the leaf IS the session id.
        let legacy = project.join(DEAD_SESSION);
        for dir in [&live, &dead, &legacy] {
            std::fs::create_dir_all(dir).expect("a scratch leaf");
        }
        std::fs::write(live.join(jack_core::scratch::OWNER_FILE), LIVE_SESSION)
            .expect("live owner");
        std::fs::write(dead.join(jack_core::scratch::OWNER_FILE), DEAD_SESSION)
            .expect("dead owner");

        let mut sessions = BTreeSet::new();
        sessions.insert(LIVE_SESSION.to_string());
        let live_view = Live {
            cwds: vec![PathBuf::from("/nonexistent-jack-test-cwd")],
            sessions,
            unknown: false,
        };
        let roots = Roots {
            repo: PathBuf::from("/nonexistent-jack-test-repo"),
            temp_root: temp_root.clone(),
        };
        let mut summary = Summary::default();
        let plan = Plan {
            delete: true,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        scratch(&roots, &plan, &live_view, &mut summary);

        assert!(
            live.is_dir(),
            "the hash leaf whose RECORD names a live session must survive"
        );
        assert!(
            !dead.exists(),
            "the hash leaf whose record names a dead session goes"
        );
        assert!(
            !legacy.exists(),
            "a pre-#777 leaf must still be swept by its own name"
        );
        assert_eq!(summary.removed, 2, "both dead shapes are reclaimed");
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    // ---- requirement: a killed session's leftovers are swept on the NEXT START ----

    /// #167 — the reported shape: a dead session's leaf is removable except that something it ran
    /// left a subdirectory at mode `0o000`, which `remove_dir_all` cannot traverse.
    ///
    /// The fix is the chmod-and-retry in [`remove_locked_down`], so the assertion is that the leaf
    /// is GONE and counted as removed — not spared — and that the sweep reports no failure. The
    /// `u+rwx` repair is only ever applied to a same-uid directory and only after an outright
    /// `remove_dir_all` failure, so a sweeping machine never pays for it on a clean tree.
    #[test]
    fn a_dead_leaf_holding_a_mode_000_subdir_is_still_removed() {
        let temp_root = std::env::temp_dir().join(format!("jack-167-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let project = temp_root.join("jack-4242").join("s");
        let dead = project.join(DEAD_SESSION);
        let locked = dead
            .join("tmp.PognHMQAl7")
            .join("ctl")
            .join("zz-planted-trunc");
        std::fs::create_dir_all(&locked).expect("the planted tree");
        std::fs::write(dead.join(jack_core::scratch::OWNER_FILE), DEAD_SESSION)
            .expect("dead owner");
        std::fs::write(locked.join("payload"), "x").expect("planted file");
        set_mode(&locked, 0o000);

        let roots = Roots {
            repo: PathBuf::from("/nonexistent-jack-test-repo"),
            temp_root: temp_root.clone(),
        };
        let plan = Plan {
            delete: true,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        let mut summary = Summary::default();
        scratch(&roots, &plan, &nothing_live(), &mut summary);

        assert_eq!(
            summary.failures, 0,
            "a mode-000 child is repaired, not reported as a failure"
        );
        assert_eq!(summary.removed, 1, "the dead leaf is reclaimed");
        assert!(!dead.exists(), "the leaf holding a mode-000 subdir goes");
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// The guard on the repair: it must not depend on the removal having failed for an unrelated
    /// reason. A tree that is already traversable is removed by the plain path and stays correct.
    #[test]
    fn a_clean_dead_leaf_is_removed_by_the_plain_path() {
        let temp_root = std::env::temp_dir().join(format!("jack-167-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let dead = temp_root.join("jack-4242").join("s").join(DEAD_SESSION);
        std::fs::create_dir_all(dead.join("nested")).expect("a plain leaf");
        std::fs::write(dead.join(jack_core::scratch::OWNER_FILE), DEAD_SESSION)
            .expect("dead owner");

        let roots = Roots {
            repo: PathBuf::from("/nonexistent-jack-test-repo"),
            temp_root: temp_root.clone(),
        };
        let plan = Plan {
            delete: true,
            verbose: false,
            quiet: true,
            min_age: None,
        };
        let mut summary = Summary::default();
        scratch(&roots, &plan, &nothing_live(), &mut summary);

        assert_eq!(summary.removed, 1);
        assert_eq!(summary.failures, 0);
        assert!(!dead.exists());
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// #671 — the case no in-process cleanup can reach. A `SIGKILL` runs no destructor, so the
    /// `SessionScratchGuard` never fires and the leaf stays. The next session start sweeps it.
    ///
    /// The assertion is the pair: the dead leaf is GONE and the live one beside it is untouched —
    /// a sweep that removed both would satisfy "no litter" while destroying a running session's
    /// `TMPDIR`, which is the one unrecoverable mistake here.
    #[test]
    fn a_killed_sessions_scratch_leaf_is_swept_at_the_next_start() {
        let temp_root = std::env::temp_dir().join(format!("jack-671-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let project = temp_root.join("jack-4242").join("-work-proj");
        let dead = project.join(DEAD_SESSION);
        let live = project.join(LIVE_SESSION);
        std::fs::create_dir_all(dead.join("nested")).expect("dead leaf");
        std::fs::create_dir_all(&live).expect("live leaf");
        std::fs::write(dead.join("nested").join("residue.txt"), "left by a kill\n").expect("write");
        std::fs::write(live.join("in-use.txt"), "a running session's temp dir\n").expect("write");

        // The dead leaf must look OLD enough to be judged: the creation time cannot be set, so
        // wait past the grace window the sweep is given below (zero here — the guard is exercised
        // separately by `a_leaf_younger_than_the_grace_window_is_spared`).
        let mut sessions = BTreeSet::new();
        sessions.insert(LIVE_SESSION.to_string());
        let live_view = Live {
            cwds: vec![PathBuf::from("/nonexistent-jack-test-cwd")],
            sessions,
            unknown: false,
        };

        let summary = sweep_stale_scratch_with(
            temp_root.clone(),
            Path::new("/nonexistent-config-home"),
            std::time::Duration::ZERO,
            &live_view,
        );

        assert!(!dead.exists(), "a killed session's leaf must be reclaimed");
        assert!(
            live.is_dir(),
            "a live session's leaf must survive the sweep"
        );
        assert!(
            live.join("in-use.txt").is_file(),
            "the live session's own TMPDIR contents must be untouched"
        );
        assert_eq!(summary.removed, 1, "exactly the dead leaf is removed");

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// #671 — the ordering guard. The drivers create the scratch leaf BEFORE the registry entry
    /// that proves the owner is alive (`turn.rs` 2249 vs 1469, `interactive.rs` 751 vs 1854), so
    /// between those two statements the leaf belongs to a session that has not registered yet. A
    /// sweep that trusted the registry alone would delete a running session's `TMPDIR`.
    ///
    /// The leaf here is fresh, so the grace window spares it even though its session is not in the
    /// live set — which is exactly the state a just-started sibling is in.
    #[test]
    fn a_leaf_younger_than_the_grace_window_is_spared() {
        let temp_root = std::env::temp_dir().join(format!("jack-671-young-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let leaf = temp_root
            .join("jack-4242")
            .join("-work-proj")
            .join(DEAD_SESSION);
        std::fs::create_dir_all(&leaf).expect("young leaf");

        // A session that is NOT in the live set — indistinguishable from a live one yet to bind.
        let live_view = Live {
            cwds: vec![PathBuf::from("/nonexistent-jack-test-cwd")],
            sessions: BTreeSet::new(),
            unknown: false,
        };
        let summary = sweep_stale_scratch_with(
            temp_root.clone(),
            Path::new("/nonexistent-config-home"),
            STALE_GRACE,
            &live_view,
        );

        assert!(
            leaf.is_dir(),
            "a leaf inside the grace window must be spared: its owner may be binding right now"
        );
        assert_eq!(summary.removed, 0);

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// #671 — an unprovable liveness read sweeps nothing. Same rule as `jack gc`: "the check did
    /// not run" must be impossible to read as "nothing owns this".
    #[test]
    fn a_start_sweep_deletes_nothing_when_liveness_is_unknown() {
        let temp_root = std::env::temp_dir().join(format!("jack-671-unk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let leaf = temp_root
            .join("jack-4242")
            .join("-work-proj")
            .join(DEAD_SESSION);
        std::fs::create_dir_all(&leaf).expect("leaf");

        let summary = sweep_stale_scratch_with(
            temp_root.clone(),
            Path::new("/nonexistent-config-home"),
            std::time::Duration::ZERO,
            &Live::unknown(),
        );

        assert!(leaf.is_dir(), "unknown liveness must delete nothing");
        assert_eq!(summary.removed, 0);

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// Unknown liveness spares everything, in both classes. This is the guard that makes "the
    /// check did not run" impossible to read as "nothing owns this".
    #[test]
    fn unprovable_liveness_spares_everything() {
        let repo = repo("unknown");
        add_worktree(&repo, "merged2");
        git_ok(
            &["merge", "--quiet", "--no-ff", "-m", "merge", "wt-merged2"],
            &repo,
        );

        let temp_root =
            std::env::temp_dir().join(format!("jack-604-gc-unk-{}", std::process::id()));
        let dead = temp_root
            .join("jack-4242")
            .join("-work-proj")
            .join(DEAD_SESSION);
        std::fs::create_dir_all(&dead).expect("scratch tree");

        let roots = Roots {
            repo: repo.clone(),
            temp_root: temp_root.clone(),
        };
        let plan = Plan {
            delete: true,
            verbose: true,
            quiet: false,
            min_age: None,
        };
        let before = worktree_paths(&repo);
        let mut summary = Summary::default();
        sweep(&roots, &plan, &Live::unknown(), &mut summary).expect("the sweep runs");

        assert_eq!(
            worktree_paths(&repo),
            before,
            "unknown liveness removes nothing"
        );
        assert!(dead.is_dir(), "unknown liveness removes no scratch dir");
        assert_eq!(summary.removed, 0);
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    /// The positive reason does hold for a merged, clean checkout: with `--delete` it is reclaimed,
    /// which is what proves the sparing above is a guard and not an inability to act.
    #[test]
    fn a_merged_clean_worktree_is_removed_when_delete_is_passed() {
        let repo = repo("remove");
        let merged = add_worktree(&repo, "merged3");
        git_ok(
            &["merge", "--quiet", "--no-ff", "-m", "merge", "wt-merged3"],
            &repo,
        );
        assert!(merged.is_dir());

        let roots = Roots {
            repo: repo.clone(),
            temp_root: std::env::temp_dir()
                .join(format!("jack-604-gc-none3-{}", std::process::id())),
        };
        let plan = Plan {
            delete: true,
            verbose: false,
            quiet: false,
            min_age: None,
        };
        let mut summary = Summary::default();
        sweep(&roots, &plan, &nothing_live(), &mut summary).expect("the sweep runs");

        assert!(!merged.exists(), "a merged clean checkout is reclaimed");
        assert_eq!(summary.removed, 1, "and it is reported as a removal");
        assert_eq!(summary.failures, 0);
        // `git worktree remove` unregisters the checkout, and it touches no ref (I1): the branch
        // the checkout was on is still there.
        assert!(
            git(&repo, &["rev-parse", "--verify", "--quiet", "wt-merged3"]).is_ok(),
            "removing the checkout must not delete the branch"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    // ---- the current worktree and the main checkout ----

    /// Both standing places are spared by name, because the sweep must never remove the checkout it
    /// was launched from or the one that owns the repository.
    #[test]
    fn the_main_checkout_and_the_current_worktree_are_both_spared() {
        let repo = repo("trees");
        let entry = |path: &Path| Entry {
            path: path.to_path_buf(),
            head: String::new(),
            branch: None,
            detached: false,
            prunable: None,
            locked: None,
        };
        let primary = entry(&repo);
        let other = entry(&repo.join("other"));

        // The main checkout, reached from an entry that merely names the same path.
        assert_eq!(
            decide_worktree(
                &primary,
                &primary,
                None,
                Path::new("/nonexistent"),
                &repo,
                &nothing_live()
            ),
            Verdict::Spare("the main checkout".to_string())
        );
        // The current worktree, decided by the path this process is actually in.
        assert_eq!(
            decide_worktree(
                &other,
                &primary,
                Some(&repo.join("other")),
                Path::new("/nonexistent"),
                &repo,
                &nothing_live()
            ),
            Verdict::Spare("the current worktree".to_string())
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A live process standing anywhere at or below a checkout owns it, which is what keeps the
    /// sweep off a lane that has a session inside it.
    #[test]
    fn a_live_process_cwd_inside_a_checkout_is_recognised() {
        let repo = repo("owns");
        let checkout = add_worktree(&repo, "busy");
        // A session runs in a SUB-directory of its checkout, so the cwd is the nested one and the
        // checkout is still its owner: `path` is an ancestor of the live cwd.
        let nested = checkout.join("sub");
        std::fs::create_dir_all(&nested).expect("nested dir");
        let live = Live {
            cwds: vec![canonical(&nested)],
            sessions: BTreeSet::new(),
            unknown: false,
        };
        assert!(
            live.owns_cwd(&checkout),
            "a cwd nested below the checkout means a live session owns it"
        );
        assert!(live.owns_cwd(&nested), "an exact cwd match owns it too");
        assert!(
            !live.owns_cwd(&repo.join("elsewhere")),
            "an unrelated path is not owned"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    // ---- the temp root and the scratch shape ----

    /// A `TMPDIR` repointed at a scratch directory must still resolve to the root the sweep scans;
    /// otherwise running `jack gc` from inside a session would scan an empty leaf.
    #[test]
    fn a_repointed_tmpdir_steps_back_out_to_the_temp_root() {
        let root = Path::new("/tmp");
        let scratch = root.join("jack-1000").join("s").join("0badc0de");
        assert_eq!(
            real_temp_root(scratch.clone()),
            root,
            "the scratch shape is climbed"
        );
        // An ordinary temp root is returned untouched, including one that merely looks similar.
        assert_eq!(real_temp_root(root.to_path_buf()), root);
        assert_eq!(
            real_temp_root(root.join("jack-1000")),
            root.join("jack-1000"),
            "one segment short of the shape is not a scratch dir"
        );
        assert_eq!(
            real_temp_root(root.join("jack-1000").join("s")),
            root.join("jack-1000").join("s"),
            "two segments short is not a scratch dir"
        );
    }

    /// The uid-root name rule: only `jack-<digits>` and the documented fallback mark a scratch
    /// tree, so an ordinary directory that happens to start with `jack-` is not swept into it.
    #[test]
    fn only_a_numeric_uid_root_is_a_scratch_tree() {
        for name in ["jack-1000", "jack-0", "jack-unknown"] {
            assert!(is_uid_root(name), "`{name}` names a scratch tree");
        }
        for name in [
            "jack-",
            "jack-x",
            "jack-1000-old",
            "jackson",
            "jack_1000",
            "",
        ] {
            assert!(!is_uid_root(name), "`{name}` does not name a scratch tree");
        }
    }

    // ---- symlinks ----

    /// A symlinked candidate is refused, in both classes: a removal that follows one edits whatever
    /// it points at.
    #[test]
    fn a_symlinked_candidate_is_never_removed() {
        let base = std::env::temp_dir().join(format!("jack-604-gc-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = base.join("target");
        std::fs::create_dir_all(&target).expect("target dir");
        std::fs::write(target.join("keep.txt"), "keep\n").expect("target file");
        let link = base.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        #[cfg(unix)]
        {
            assert!(is_symlink(&link));
            assert!(!is_symlink(&target));
            assert!(!is_symlink(&base.join("absent")));
            // The chain check refuses the link and accepts the real directory it points at.
            assert!(!no_symlink_between(&link, &base));
            assert!(no_symlink_between(&target, &base));
            // A path that is not under the scan root fails closed.
            assert!(!no_symlink_between(Path::new("/tmp"), &base));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // ---- the porcelain parser ----

    /// Locked and prunable lines carry free text on newer git and nothing on older git; both must
    /// be read, because both spare (locked) or identify (prunable) a checkout.
    #[test]
    fn porcelain_marks_locked_and_prunable_entries() {
        let text = "\
worktree /r
HEAD aaa
branch refs/heads/main

worktree /r/locked
HEAD bbb
branch refs/heads/w1
locked busy lane

worktree /r/gone
HEAD ccc
branch refs/heads/w2
prunable gitdir file points to non-existent location
";
        let entries = parse_porcelain(text);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, Path::new("/r"));
        assert_eq!(entries[1].locked.as_deref(), Some("busy lane"));
        assert_eq!(entries[1].branch.as_deref(), Some("w1"));
        assert_eq!(
            entries[2].prunable.as_deref(),
            Some("gitdir file points to non-existent location")
        );
        assert!(entries[2].locked.is_none());
        // A bare flag still records the state.
        let bare = parse_porcelain("worktree /r/gone\nHEAD ddd\nprunable\n");
        assert_eq!(bare.len(), 1);
        assert_eq!(
            bare[0].prunable.as_deref(),
            Some("checkout directory is gone")
        );
    }
}
