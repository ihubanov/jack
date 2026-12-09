//! `jack worktree-gc <mode> [repo]` — the sweep for finished worktrees (#550).
//!
//! The contract is `docs/spec/agents/worktree-gc.md`; its executable form is
//! `conformance/gates/worktree-gc/check.py`, which audits this command in DRY RUN ONLY on a
//! throwaway repository and never lets it act.
//!
//! Two properties shape everything below:
//!
//! * **Spare is the default.** Every branch here is a reason NOT to remove; a removal needs a
//!   positive reason, and `audit` has none — it only reports.
//! * **An unprovable check spares.** A failed `git status`, an unreadable `/proc`, an unsupported
//!   `merge-tree`: each keeps the worktree. Reading "the check did not run" as "nothing is there"
//!   is the defect this contract exists to prevent (I5), and it is the one the fleet's older
//!   catch-up script gets wrong in the worst way — with `/proc` absent every checkout reads dead.
//!
//! The only mutating call is `git worktree remove`, reached only when `DRYRUN=0` was set
//! explicitly (I6). Nothing here deletes a branch or rewrites a reflog (I1); the sweep never
//! constructs the subagent `Worktree` type, whose `Drop` is the one place in the crate that runs
//! `git branch -D`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// The four modes, least to most aggressive (page §3).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Audit,
    Retire,
    Squash,
    Junk,
}

impl Mode {
    fn parse(name: &str) -> Option<Mode> {
        match name {
            "audit" => Some(Mode::Audit),
            "retire" => Some(Mode::Retire),
            "squash" => Some(Mode::Squash),
            "junk" => Some(Mode::Junk),
            _ => None,
        }
    }
}

/// `jack worktree-gc <mode> [repo]` — hidden, because it is fleet maintenance rather than part of
/// Jack's user-facing CLI. The arg shape is also the shape the contract gate drives:
/// `<cmd> <mode> <repo>` (`conformance/gates/worktree-gc/check.py`).
#[derive(Debug, clap::Args)]
pub(crate) struct WorktreeGcArgs {
    /// One of: audit, retire, squash, junk — least to most aggressive.
    pub mode: String,
    /// The repository whose worktrees to sweep. Defaults to the current directory.
    pub repo: Option<PathBuf>,
    /// Idle threshold in days. Unset by default: spec §6 leaves the number an operator decision,
    /// so the sweep reports age rather than inventing a value to compare it against.
    #[arg(long = "idle-days")]
    pub idle_days: Option<u64>,
}

/// One registered checkout, as `git worktree list --porcelain` describes it.
struct Entry {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    detached: bool,
}

/// What the sweep decided about one entry: the printed line, and whether it may act.
enum Verdict {
    /// Nothing is decided — `audit` prints facts and stops.
    Audit(String),
    Spare(String),
    Remove {
        reason: &'static str,
        force: bool,
    },
}

/// Entry point for the hidden `jack worktree-gc` subcommand.
///
/// `idle_days` is `None` unless the operator passed `--idle-days`: the contract leaves the
/// threshold UNMEASURED and UNOWNED (page §6), so inventing a default number here would be the
/// sweep deciding, on its own authority, a trade between disk and someone's unfinished work.
pub(crate) fn run(mode: &str, repo: &Path, idle_days: Option<u64>) -> ExitCode {
    let Some(mode) = Mode::parse(mode) else {
        eprintln!("jack: `worktree-gc` takes one of audit, retire, squash, junk — not {mode:?}");
        return ExitCode::from(2);
    };
    // I6 — dry is the default. Only the exact string "0" acts; any other value, the documented "1"
    // included, keeps the sweep read-only, and the sweep says which it is.
    let dry = !matches!(std::env::var("DRYRUN").as_deref(), Ok("0"));
    match idle_days {
        Some(days) => eprintln!("worktree-gc: idle threshold: {days} days (operator-set)"),
        None => eprintln!(
            "worktree-gc: idle threshold: none (unowned — spec §6; age alone never removes)"
        ),
    }

    let entries = match inventory(repo) {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!("worktree-gc: {err}");
            return ExitCode::from(2);
        }
    };
    // The primary checkout is never a candidate: it is where the operator is standing.
    let Some((_, candidates)) = entries.split_first() else {
        eprintln!("worktree-gc: {} registered no worktrees", repo.display());
        return ExitCode::from(2);
    };
    let main_tree = match main_tree(repo) {
        Ok(tree) => tree,
        Err(err) => {
            eprintln!("worktree-gc: cannot resolve the main tree: {err}");
            return ExitCode::from(2);
        }
    };
    let live = live_cwds();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut acted = 0usize;
    let mut kept = 0usize;
    for entry in candidates {
        match decide(&mode, entry, repo, &main_tree, &live, idle_days, now) {
            Verdict::Audit(line) => println!("{line}"),
            Verdict::Spare(line) => {
                kept += 1;
                println!("{line}");
            }
            Verdict::Remove { reason, force } => {
                if dry {
                    let force = if force { " --force" } else { "" };
                    // §5 output contract: the path, the reason, and that nothing was done.
                    println!(
                        "DRYRUN would-remove{force} {} ({reason})",
                        entry.path.display()
                    );
                } else {
                    acted += 1;
                    match remove(repo, &entry.path, force) {
                        Ok(()) => println!("REMOVED {} ({reason})", entry.path.display()),
                        // A removal git refused is not a removal: report it as a spare and carry
                        // on, because one stuck checkout must not abandon the rest of the sweep.
                        Err(err) => {
                            eprintln!(
                                "worktree-gc: could not remove {}: {err}",
                                entry.path.display()
                            );
                            println!(
                                "SPARED {} (spared: removal refused: {err})",
                                entry.path.display()
                            );
                        }
                    }
                }
            }
        }
    }
    if dry {
        eprintln!(
            "worktree-gc: dry run ({} candidates, {kept} spared); set DRYRUN=0 to act",
            candidates.len()
        );
    } else {
        eprintln!("worktree-gc: acted — {acted} removed, {kept} spared");
    }
    ExitCode::SUCCESS
}

/// Decide one checkout. Guard ORDER is part of the contract: the protections that hold in EVERY
/// mode are asked before any mode's positive reason, so no mode can reach a removal past a
/// protection it did not re-check — `junk` forces, so it is the mode where that matters most.
fn decide(
    mode: &Mode,
    entry: &Entry,
    repo: &Path,
    main_tree: &str,
    live: &Liveness,
    idle_days: Option<u64>,
    now: u64,
) -> Verdict {
    // §3: `audit` prints facts and decides nothing, so it can remove nothing.
    if *mode == Mode::Audit {
        return Verdict::Audit(audit_line(entry, repo, live, now));
    }

    // I4 — a read-only mirror is spared in EVERY mode, `junk` included. The path suffix is the
    // whole test: these are reference copies the fleet re-reads.
    if is_mirror(&entry.path) {
        return Verdict::Spare(spare(entry, "read-only mirror"));
    }

    // I5 before I3 — an unprovable liveness test must never be read as "nothing is live".
    match live {
        Liveness::Unknown => return Verdict::Spare(spare(entry, "liveness unprovable")),
        Liveness::Known(cwds) => {
            if is_live(&entry.path, cwds) {
                return Verdict::Spare(spare(entry, "live process cwd inside"));
            }
        }
    }

    // I7 — a detached checkout may hold commits no ref points at, so I1 cannot protect it.
    if entry.detached {
        return Verdict::Spare(spare(entry, "detached HEAD may hold unreferenced commits"));
    }

    // I2 — git's own refusal, which `--force` bypasses. A sweep that forces must run this test
    // itself, because when it forces there is nothing else standing there.
    let status = match git(&entry.path, &["status", "--porcelain"]) {
        Ok(text) => text,
        Err(err) => return Verdict::Spare(spare(entry, &format!("status unprovable: {err}"))),
    };
    let mut tracked_edits = false;
    let mut non_junk_untracked = false;
    for line in status.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match line.strip_prefix("?? ") {
            Some(rest) => {
                if !is_junk(Path::new(rest)) {
                    non_junk_untracked = true;
                }
            }
            None => tracked_edits = true,
        }
    }
    if tracked_edits {
        return Verdict::Spare(spare(entry, "tracked edits"));
    }
    if non_junk_untracked {
        return Verdict::Spare(spare(entry, "untracked non-junk files"));
    }

    // §6: the idle test is an operator decision. With no threshold given, age is reported and never
    // consulted; with one, it narrows a removal that already had a positive reason.
    let age = age_days(entry, now);
    if let Some(threshold) = idle_days {
        match age {
            Some(days) if days >= threshold => {}
            Some(_) => return Verdict::Spare(spare(entry, "not idle")),
            None => return Verdict::Spare(spare(entry, "age unprovable")),
        }
    }

    match mode {
        Mode::Audit => unreachable!("audit returned above"),
        Mode::Retire => match is_ancestor(&entry.head, repo) {
            Ok(true) => Verdict::Remove {
                reason: "merged",
                force: false,
            },
            Ok(false) => Verdict::Spare(spare(entry, "not merged")),
            Err(err) => Verdict::Spare(spare(entry, &format!("merge test unprovable: {err}"))),
        },
        // `squash` claims only what `retire` does not: the branch is NOT an ancestor, yet merging
        // it into main yields exactly the main tree, so a squash-merge already landed the change.
        Mode::Squash => match squash_merged(entry, repo, main_tree) {
            Ok(true) => Verdict::Remove {
                reason: "squash-merged",
                force: false,
            },
            Ok(false) => Verdict::Spare(spare(entry, "net change not in main")),
            Err(err) => Verdict::Spare(spare(entry, &format!("squash test unprovable: {err}"))),
        },
        Mode::Junk => Verdict::Remove {
            reason: "junk-only-untracked",
            force: true,
        },
    }
}

/// The git ref the sweep measures against: `origin/main` where the repository has it, `main`
/// otherwise.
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

/// The tree object of the main branch — what a `squash`-merged branch must reproduce exactly.
fn main_tree(repo: &Path) -> Result<String, String> {
    let reference = main_ref(repo)?;
    git(repo, &["rev-parse", &format!("{reference}^{{tree}}")])
}

/// Whether `head` is an ancestor of main — `retire`'s positive reason.
fn is_ancestor(head: &str, repo: &Path) -> Result<bool, String> {
    let reference = main_ref(repo)?;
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

/// Whether merging this checkout into main yields exactly the main tree — `squash`'s positive
/// reason. An unsupported `merge-tree` is an unprovable check, not a "no".
fn squash_merged(entry: &Entry, repo: &Path, main_tree: &str) -> Result<bool, String> {
    let reference = main_ref(repo)?;
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-tree", "--write-tree", reference, &entry.head])
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let tree = stdout.lines().next().unwrap_or("").trim();
    if tree.is_empty() {
        return Err("merge-tree printed no tree".to_string());
    }
    Ok(tree == main_tree.trim())
}

/// A read-only mirror, by the suffix the fleet gives them (§4 I4).
fn is_mirror(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.ends_with("-main-ro"))
        .unwrap_or(false)
}

/// The only cruft a `junk` sweep may remove alongside: `.keep`, `.tmp*`, `.watch-*`. Anything
/// else untracked is a person's half-finished work, so it spares the checkout (I2).
fn is_junk(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name == ".keep" || name.starts_with(".tmp") || name.starts_with(".watch-")
}

fn spare(entry: &Entry, why: &str) -> String {
    format!("SPARED {} (spared: {why})", entry.path.display())
}

/// The `audit` line: facts only, no verdict, so a reader can see what a later mode would do and
/// why. Age is printed because §6 asks the sweep to report it; it decides nothing here.
fn audit_line(entry: &Entry, repo: &Path, live: &Liveness, now: u64) -> String {
    let branch = match &entry.branch {
        Some(branch) => branch.clone(),
        None => "(detached)".to_string(),
    };
    let age = match age_days(entry, now) {
        Some(days) => format!("{days}d"),
        None => "age-unknown".to_string(),
    };
    let merged = match is_ancestor(&entry.head, repo) {
        Ok(true) => "merged",
        Ok(false) => "not-merged",
        Err(_) => "merge-unknown",
    };
    let liveness = match live {
        Liveness::Unknown => "live-unknown",
        Liveness::Known(cwds) => {
            if is_live(&entry.path, cwds) {
                "live"
            } else {
                "dead"
            }
        }
    };
    format!(
        "AUDIT {} ({branch}, age {age}, {merged}, {liveness})",
        entry.path.display()
    )
}

/// Days since the checkout last moved. A commit date that cannot be read is `None`, which every
/// caller treats as unprovable rather than as "brand new".
fn age_days(entry: &Entry, now: u64) -> Option<u64> {
    let text = git(&entry.path, &["log", "-1", "--format=%ct"]).ok()?;
    let committed: u64 = text.trim().parse().ok()?;
    Some(now.saturating_sub(committed) / 86_400)
}

/// The set of process working directories, or `Unknown` when it could not be built at all.
enum Liveness {
    Known(Vec<PathBuf>),
    Unknown,
}

/// Read every process's cwd from `/proc`. Unreadable `/proc` — macOS, a restricted container, a
/// hardened runner — yields `Unknown`, and `Unknown` spares (I5). This is the exact inversion the
/// older catch-up script makes: it builds the same set and treats an empty set as "nothing live".
fn live_cwds() -> Liveness {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Liveness::Unknown;
    };
    let mut cwds = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) {
            cwds.push(cwd);
        }
    }
    if cwds.is_empty() {
        // A live machine always has at least one process with a readable cwd, so an empty set means
        // the read was blocked rather than that nothing is running — not evidence of death.
        return Liveness::Unknown;
    }
    Liveness::Known(cwds)
}

/// Whether any process is standing inside this checkout.
fn is_live(path: &Path, cwds: &[PathBuf]) -> bool {
    let here = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    cwds.iter().any(|cwd| {
        let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
        cwd == here || cwd.starts_with(&here)
    })
}

/// Parse `git worktree list --porcelain`. The FIRST entry is the primary checkout, which the caller
/// drops — it is the one the operator is standing in.
fn inventory(repo: &Path) -> Result<Vec<Entry>, String> {
    let text = git(repo, &["worktree", "list", "--porcelain"])?;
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
        let Some((key, value)) = line.split_once(' ') else {
            continue;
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
                        .map(|branch| branch.to_string());
                }
            }
            _ => {}
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err(format!(
            "{} reported no worktrees — refusing to read an empty answer as an empty fleet",
            repo.display()
        ));
    }
    Ok(entries)
}

/// One `git` read. A non-zero exit is an error, never an empty answer: every caller above turns an
/// error into a `SPARED`, because an unprovable check spares.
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

/// The one mutating call, run from the PRIMARY checkout so git is not asked to remove the checkout
/// it is standing in. `git worktree remove` never touches `refs/heads/`, which is I1.
fn remove(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    let out = cmd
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
