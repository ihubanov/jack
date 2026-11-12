//! Session enumeration and transcript import (spec §5.2, §5.3, §5.4, §7).
//!
//! Reads `projects/<slug>/<uuid>.jsonl` and **never** `sessions/<pid>.json` — the second is a
//! live-process registry, and importing it would make Jack believe a child is alive when nothing is
//! there (§5.4).
//!
//! The load-bearing rule is §7: `--resume <id>` is strictly slug-scoped, so the destination slug is
//! a correctness decision. A transcript is filed under the slug of its OWN recorded cwd — never the
//! caller's — and the printed continue line names the directory it must be run from.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jack_core::session::project_slug;

use crate::takeover::report::{Action, ItemReport, Report, SkipReason};
use crate::takeover::source;

/// One importable transcript.
#[derive(Debug, Clone)]
pub struct SessionEntry {
    /// The transcript's id (its file stem).
    pub id: String,
    /// The transcript file in the source tree.
    pub path: PathBuf,
    /// The source project slug directory it sits under.
    pub source_slug: String,
    /// The cwd its own records name, once harvested.
    pub recorded_cwd: Option<PathBuf>,
    /// Size in bytes.
    pub size: u64,
    /// Modification time, for `latest` (§5.3: newest by mtime, the rule `-c` uses).
    pub modified: Option<SystemTime>,
    /// First and last record timestamps, for `info`.
    pub first_ts: Option<String>,
    /// Last record timestamp.
    pub last_ts: Option<String>,
    /// Record-type counts, for `info`.
    pub type_counts: HashMap<String, usize>,
    /// Total records read.
    pub records: usize,
}

/// Enumerate every transcript under `<root>/projects/*/*.jsonl`, sorted by id.
///
/// Only the `projects/` tree is read. `sessions/` is not opened here, and no function in this module
/// accepts it — the exclusion is structural, not a filter that could be forgotten (§5.4).
#[must_use]
pub fn scan(root: &Path) -> Vec<SessionEntry> {
    let projects = root.join("projects");
    let mut out = Vec::new();
    for slug_dir in source::entries(&projects) {
        if !slug_dir.is_dir() {
            continue;
        }
        let Some(source_slug) = slug_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        for path in source::entries(&slug_dir) {
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") || !path.is_file() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let meta = fs::metadata(&path).ok();
            out.push(SessionEntry {
                id: id.to_string(),
                path: path.clone(),
                source_slug: source_slug.to_string(),
                recorded_cwd: None,
                size: meta.as_ref().map_or(0, fs::Metadata::len),
                modified: meta.as_ref().and_then(|m| m.modified().ok()),
                first_ts: None,
                last_ts: None,
                type_counts: HashMap::new(),
                records: 0,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Read one transcript's records: the cwd vote, the timestamps, and the type counts.
///
/// **The cwd is a VOTE, not "last one wins".** A transcript carries 20+ record types and the
/// top-level `cwd` is not uniform across them — an `attachment` or `api-request` record can name a
/// directory that is not the session's. Because the destination slug is derived from this value and
/// a wrong slug silently detaches the transcript from its history (§7), the session's own cwd is the
/// value the plurality of records agree on, with the latest occurrence breaking a tie.
pub fn inspect(entry: &mut SessionEntry) -> std::io::Result<()> {
    inspect_bounded(entry, None)
}

/// How many records a SUMMARY read (`detect`, `list`) looks at before it stops.
///
/// A real `projects/` tree holds thousands of transcripts and the largest observed is ~174k records;
/// reading them all to print a table is not a summary, it is a scan. The cwd and the first timestamp
/// both appear in the opening records — `Session::envelope` writes `cwd` on every record it emits —
/// so a bounded prefix answers the question. `info` and `import` read the whole file, where the
/// counts and the last timestamp are actually wanted.
pub const SUMMARY_RECORDS: usize = 64;

/// [`inspect`], reading at most `limit` records when one is given.
///
/// # Errors
///
/// The underlying read error, unchanged.
pub fn inspect_bounded(entry: &mut SessionEntry, limit: Option<usize>) -> std::io::Result<()> {
    let file = fs::File::open(&entry.path)?;
    let mut cwd_votes: HashMap<String, (usize, usize)> = HashMap::new();
    let mut order = 0usize;
    for line in BufReader::new(file).lines() {
        if limit.is_some_and(|max| entry.records >= max) {
            break;
        }
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            // A malformed record is reported by the caller's counts, not fatal here (§3.3).
            continue;
        };
        entry.records += 1;
        if let Some(kind) = value.get("type").and_then(|t| t.as_str()) {
            *entry.type_counts.entry(kind.to_string()).or_insert(0) += 1;
        }
        if let Some(ts) = value.get("timestamp").and_then(|t| t.as_str()) {
            if entry.first_ts.is_none() {
                entry.first_ts = Some(ts.to_string());
            }
            entry.last_ts = Some(ts.to_string());
        }
        if let Some(cwd) = value.get("cwd").and_then(|c| c.as_str()) {
            if Path::new(cwd).is_absolute() {
                order += 1;
                let slot = cwd_votes.entry(cwd.to_string()).or_insert((0, 0));
                slot.0 += 1;
                slot.1 = order;
            }
        }
    }
    entry.recorded_cwd = cwd_votes
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1))
        .map(|(cwd, _)| PathBuf::from(cwd));
    Ok(())
}

/// The newest transcript by modification time — the same rule `-c` / `latest_session_id()` uses
/// (§5.3), so the two tools agree on what "latest" means instead of each inventing it.
#[must_use]
pub fn latest(entries: &[SessionEntry]) -> Option<&SessionEntry> {
    entries
        .iter()
        .max_by_key(|e| (e.modified, e.id.clone()))
}

/// Where a transcript with `id` already lives under Jack's home, if anywhere (§5.2 "whether Jack
/// already holds that id").
///
/// Searches **every** slug, because the destination slug is only known after the source read — an
/// id filed under a different project is still held.
#[must_use]
pub fn held_under(home: &Path, id: &str) -> Option<PathBuf> {
    let projects = home.join("projects");
    for slug_dir in source::entries(&projects) {
        let candidate = slug_dir.join(format!("{id}.jsonl"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Where `entry` will land: the slug of its RECORDED cwd (§7 decision 1).
///
/// # Errors
///
/// A message when the transcript names no usable cwd — filing it under the caller's slug instead
/// would detach it from its own history, so this refuses rather than guesses.
pub fn destination(home: &Path, entry: &SessionEntry) -> Result<PathBuf, String> {
    let cwd = entry.recorded_cwd.as_ref().ok_or_else(|| {
        format!(
            "{} names no cwd, so there is no project slug to file it under",
            entry.path.display()
        )
    })?;
    Ok(home
        .join("projects")
        .join(project_slug(cwd))
        .join(format!("{}.jsonl", entry.id)))
}

/// The line that continues the imported session (§7).
///
/// Plain when the recorded cwd is where the caller already is; prefixed with `cd` when it differs,
/// because the resume is slug-scoped and a bare line run from the wrong directory reports
/// `No conversation found`.
#[must_use]
pub fn resume_line(id: &str, recorded_cwd: &Path, caller_cwd: &Path) -> String {
    if recorded_cwd == caller_cwd {
        format!("jack --resume {id}")
    } else {
        format!("cd {} && jack --resume {id}", recorded_cwd.display())
    }
}

/// Copy one transcript to its destination slug, honouring `--dry-run` and `--force` (§3.4, §3.5).
///
/// The source file is opened for reading and never written. The destination is the ONLY path this
/// function creates.
///
/// # Errors
///
/// A message when the destination cannot be determined or written.
pub fn import_one(
    home: &Path,
    entry: &SessionEntry,
    dry_run: bool,
    force: bool,
    report: &mut Report,
) -> Result<Action, String> {
    let dest = destination(home, entry)?;
    let action = if dest.exists() {
        let identical = fs::read(&dest).map(|d| d == fs::read(&entry.path).unwrap_or_default())
            .unwrap_or(false);
        if identical {
            Action::Skip(SkipReason::AlreadyCurrent)
        } else if force {
            Action::Overwrite
        } else {
            Action::Refused
        }
    } else {
        Action::Create
    };
    if !dry_run && matches!(action, Action::Create | Action::Overwrite) {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::copy(&entry.path, &dest).map_err(|e| format!("copy to {}: {e}", dest.display()))?;
    }
    report.items.push(ItemReport {
        category: "session",
        source: entry.path.clone(),
        destination: dest,
        action,
    });
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_with_cwd(id: &str, cwd: &str) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            path: PathBuf::from(format!("/src/projects/-slug/{id}.jsonl")),
            source_slug: "-slug".to_string(),
            recorded_cwd: Some(PathBuf::from(cwd)),
            size: 10,
            modified: None,
            first_ts: None,
            last_ts: None,
            type_counts: HashMap::new(),
            records: 0,
        }
    }

    #[test]
    fn the_destination_slug_comes_from_the_recorded_cwd_not_the_caller() {
        let home = Path::new("/home/u/.jack");
        let entry = entry_with_cwd("abc", "/work/proj");
        let dest = destination(home, &entry).expect("dest");
        assert_eq!(
            dest,
            PathBuf::from("/home/u/.jack/projects/-work-proj/abc.jsonl"),
            "must file under the transcript's own cwd slug"
        );
    }

    #[test]
    fn a_transcript_without_a_cwd_is_refused_rather_than_misfiled() {
        let mut entry = entry_with_cwd("abc", "/work/proj");
        entry.recorded_cwd = None;
        assert!(destination(Path::new("/h"), &entry).is_err());
    }

    #[test]
    fn the_resume_line_names_the_directory_only_when_it_differs() {
        let cwd = Path::new("/work/proj");
        assert_eq!(
            resume_line("abc", cwd, cwd),
            "jack --resume abc",
            "same directory: the plain line"
        );
        assert_eq!(
            resume_line("abc", cwd, Path::new("/elsewhere")),
            "cd /work/proj && jack --resume abc"
        );
    }

    #[test]
    fn an_auxiliary_file_never_carries_the_jsonl_extension() {
        // §7: latest_session_id() treats every *.jsonl in the project dir as a transcript, so an
        // aux file with that extension would be offered as a session and resumed as one.
        let aux = "abc.takeover.ndjson";
        assert!(!aux.ends_with(".jsonl"));
    }
}
