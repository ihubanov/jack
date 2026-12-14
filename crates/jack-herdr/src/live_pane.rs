//! Resolve the herdr pane this process is ACTUALLY in (#295).
//!
//! `herdr pane move` relocates a pane without restarting the process inside it, so
//! `$HERDR_PANE_ID` goes stale the moment a pane is moved: the env keeps naming the old pane while
//! herdr has moved on. Registering, status and cards then all land on a pane nobody is looking at.
//!
//! The env is therefore only a **first guess**. The live answer comes from herdr itself: the pane
//! whose foreground process set holds this process, or one of its ancestors.
//!
//! ## Why the ANCESTRY and not `std::process::id()`
//!
//! The calling binary is not the pane's foreground process — the session shell, and the agent, are
//! between them. `jack herdr register`, run by the agent, has the agent as a parent, and the agent
//! *is* the pane's foreground process. Matching only the caller's own pid finds nothing; matching
//! the ancestor chain finds the pane the caller is standing in.
//!
//! ## Wire shapes (pinned against a live herdr 0.8.2, read-only)
//!
//! ```text
//! herdr pane list                     → {result:{panes:[{pane_id,tab_id,workspace_id,…},…]}}
//! herdr pane process-info --pane <p>  → {result:{process_info:{foreground_processes:[{pid,…}],
//!                                        foreground_process_group_id:N}}}
//! ```
//!
//! `process-info` exits non-zero for a pane herdr no longer knows, which is how a stale guess is
//! detected rather than trusted.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

use crate::registration::Error;

/// How far up the process tree to look. Deep enough for `jack → shell → agent → pane`, shallow
/// enough that a container PID 1 walk cannot run away.
pub const MAX_HOPS: usize = 8;

/// The pane this process is standing in, preferring `guess` when it still holds us.
///
/// `guess` is checked FIRST and costs one call in the healthy case; only a guess that no longer
/// holds this process makes it fall back to scanning `pane list`.
///
/// `Ok(None)` is "herdr knows of no pane holding us" — a detached session, or a herdr that does
/// not implement the query. `Err` is reserved for a binary that cannot be spawned at all, so a
/// broken install stays distinguishable from a moved pane.
///
/// # Errors
///
/// [`Error::Spawn`] when `herdr` cannot be run.
pub fn resolve(bin: &Path, guess: Option<&str>) -> Result<Option<String>, Error> {
    let ours = ancestry();
    if let Some(guess) = guess {
        if holds_ours(bin, guess, &ours)? {
            return Ok(Some(guess.to_string()));
        }
    }
    for pane in list_panes(bin)? {
        if Some(pane.as_str()) == guess {
            continue;
        }
        if holds_ours(bin, &pane, &ours)? {
            return Ok(Some(pane));
        }
    }
    Ok(None)
}

/// This process and its ancestors, nearest first.
///
/// Non-unix has no `/proc`, so a platform there resolves to its own pid alone — still worth
/// matching, just without the walk.
fn ancestry() -> Vec<u32> {
    let mut pids = vec![std::process::id()];
    #[cfg(unix)]
    {
        let mut current = std::process::id();
        for _ in 0..MAX_HOPS {
            let Some(parent) = parent_of(current) else {
                break;
            };
            if parent == 0 || pids.contains(&parent) {
                break;
            }
            pids.push(parent);
            current = parent;
        }
    }
    pids
}

/// The parent pid from `/proc/<pid>/stat`, or `None` when it cannot be read.
///
/// Field 2 (`comm`) is parenthesised and may itself contain spaces and parentheses, so the fields
/// are parsed from the LAST `)` rather than by splitting the line.
#[cfg(unix)]
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Every pane id herdr currently reports.
fn list_panes(bin: &Path) -> Result<Vec<String>, Error> {
    let Some(doc) = ask(bin, &["pane", "list"])? else {
        return Ok(Vec::new());
    };
    Ok(doc["result"]["panes"]
        .as_array()
        .map(|panes| {
            panes
                .iter()
                .filter_map(|pane| pane["pane_id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// Does `pane`'s foreground process set contain any of `ours`?
///
/// A pane herdr does not know exits non-zero and counts as no match, so a stale guess falls through
/// rather than erroring.
fn holds_ours(bin: &Path, pane: &str, ours: &[u32]) -> Result<bool, Error> {
    let Some(doc) = ask(bin, &["pane", "process-info", "--pane", pane])? else {
        return Ok(false);
    };
    let info = &doc["result"]["process_info"];
    let group = info["foreground_process_group_id"].as_u64();
    let holds = info["foreground_processes"]
        .as_array()
        .map(|procs| {
            procs.iter().any(|proc| {
                proc["pid"]
                    .as_u64()
                    .is_some_and(|pid| ours.iter().any(|ours| u64::from(*ours) == pid))
            })
        })
        .unwrap_or(false)
        // The group id alone also identifies the pane's foreground job: a caller that has not yet
        // been reparented into its own group is still in it.
        || group.is_some_and(|group| ours.iter().any(|ours| u64::from(*ours) == group));
    Ok(holds)
}

/// Run one herdr query, returning its parsed JSON — `Ok(None)` when it ran and exited non-zero.
fn ask(bin: &Path, args: &[&str]) -> Result<Option<Value>, Error> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| Error::Spawn(format!("cannot run {}: {e}", bin.display())))?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&out.stdout).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-herdr-live-pane-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Install a fake herdr that answers from files, so no live pane is ever moved.
    ///
    /// `list` holds the pane ids (one per line). `<pane>.pids` holds the pids that pane's
    /// `process-info` reports, one per line. A pane with no file is unknown: exit 1.
    fn fake_herdr(dir: &Path, list: &str) -> PathBuf {
        let bin = dir.join("herdr");
        // Single quotes in the shell do NOT interpret backslashes, so the JSON quotes are bare.
        let script = format!(
            "#!/bin/sh\nd='{}'\n\
             if [ \"$1\" = pane ] && [ \"$2\" = list ]; then\n\
               printf '{{\"result\":{{\"panes\":['\n\
               first=1; while read -r p; do\n\
                 [ -z \"$p\" ] && continue\n\
                 [ $first -eq 1 ] || printf ','\n\
                 printf '{{\"pane_id\":\"%s\"}}' \"$p\"; first=0\n\
               done < \"$d/list\"\n\
               printf ']}}}}'\n  exit 0\n fi\n\
             if [ \"$1\" = pane ] && [ \"$2\" = process-info ]; then\n\
               f=\"$d/$4.pids\"\n\
               [ -f \"$f\" ] || exit 1\n\
               printf '{{\"result\":{{\"process_info\":{{\"foreground_processes\":['\n\
               first=1; while read -r p; do\n\
                 [ -z \"$p\" ] && continue\n\
                 [ $first -eq 1 ] || printf ','\n\
                 printf '{{\"pid\":%s}}' \"$p\"; first=0\n\
               done < \"$f\"\n\
               printf ']}}}}}}'\n  exit 0\n fi\n\
             exit 0\n",
            dir.display()
        );
        // Installed through a child: writing the executable in place leaves a write fd on its
        // inode and a sibling fork's `execve` then fails with ETXTBSY.
        let staging = bin.with_extension("tmp");
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(&script)
            .arg(&bin)
            .status()
            .expect("install fake herdr");
        assert!(status.success(), "installer failed: {status}");
        std::fs::write(dir.join("list"), list).unwrap();
        bin
    }

    fn holds(dir: &Path, pane: &str, pids: &[u32]) {
        let body: String = pids.iter().map(|p| format!("{p}\n")).collect();
        std::fs::write(dir.join(format!("{pane}.pids")), body).unwrap();
    }

    /// The reported bug: the env still names pane A after a move, while herdr reports our pid in
    /// pane B. The stale guess must NOT win.
    #[test]
    fn a_stale_guess_loses_to_the_pane_that_actually_holds_us() {
        let dir = tmp_dir("moved");
        let bin = fake_herdr(&dir, "wA:p1\nwB:p2\n");
        holds(&dir, "wA:p1", &[999_001]);
        holds(&dir, "wB:p2", &[std::process::id()]);
        assert_eq!(
            resolve(&bin, Some("wA:p1")).unwrap(),
            Some("wB:p2".to_string()),
            "the pane holding this process wins over the env"
        );
    }

    /// Our own pid is not the foreground process in practice: the pane holds an ANCESTOR (the
    /// agent). The walk must still find it.
    #[test]
    fn an_ancestor_in_the_foreground_set_identifies_the_pane() {
        let dir = tmp_dir("ancestor");
        let bin = fake_herdr(&dir, "wB:p2\n");
        holds(&dir, "wB:p2", &[1]); // PID 1 is an ancestor of every process in the container.
        assert_eq!(resolve(&bin, None).unwrap(), Some("wB:p2".to_string()));
    }

    /// A still-correct guess is returned without needing the list, and a guess herdr no longer
    /// knows falls through to the scan instead of erroring.
    #[test]
    fn a_still_valid_guess_short_circuits_and_an_unknown_one_falls_through() {
        let dir = tmp_dir("guess");
        let bin = fake_herdr(&dir, "wB:p2\n");
        holds(&dir, "wA:p1", &[std::process::id()]);
        holds(&dir, "wB:p2", &[std::process::id()]);
        assert_eq!(
            resolve(&bin, Some("wA:p1")).unwrap(),
            Some("wA:p1".to_string()),
            "a guess that still holds us is kept"
        );
        assert_eq!(
            resolve(&bin, Some("wZ:nope")).unwrap(),
            Some("wB:p2".to_string()),
            "an unknown guess resolves live rather than failing"
        );
    }

    /// No pane holds us: a detached session, reported as `None` so the caller can stop.
    #[test]
    fn no_matching_pane_is_none_not_an_error() {
        let dir = tmp_dir("detached");
        let bin = fake_herdr(&dir, "wA:p1\n");
        holds(&dir, "wA:p1", &[999_001]);
        assert_eq!(resolve(&bin, Some("wA:p1")).unwrap(), None);
        assert_eq!(resolve(&bin, None).unwrap(), None);
    }

    /// A binary that cannot be run is a spawn failure, not a detached session.
    #[test]
    fn an_unrunnable_binary_is_a_spawn_failure() {
        let dir = tmp_dir("spawn");
        let got = resolve(&dir.join("no-such-herdr"), Some("wA:p1"));
        assert!(matches!(got, Err(Error::Spawn(_))), "{got:?}");
    }
}
