//! #556 — the **open file**: a session's *unfinished* objectives survive a restart as live pins.
//!
//! The done file ([`crate::done`]) already persisted objectives a reply had **finished**, and a cold
//! start restored those as *done context* — one `thread://done` item reading "NOT pending work". What
//! was missing is the other half: work the session had **not** finished. On a `--resume` the live pin
//! set (`ThreadState::pins`) started empty (`thread.rs` `ThreadState::new`), so a resumed session had
//! no current objective at all — and the transcript replay was left to supply one, which is how a
//! merged objective came back as live work (`docs/spec/core/resume-objectives.md` §2, §6).
//!
//! This module persists each **live** objective as it is pinned, and removes it in the same step that
//! retires it to the done file. A cold start therefore restores exactly the **open** objectives into
//! `pins`, and the done file keeps supplying the finished ones as context.
//!
//! # The separation this module exists to enforce
//!
//! A finished objective must **never** arrive in the live pin set. Three things hold that line:
//!
//! 1. The open file is the **only** restore path into `pins`.
//! 2. Retirement writes the done file **before** removing the open entry. A crash between the two
//!    leaves the id in **both** files — recoverable, never lost.
//! 3. Restore therefore **filters open entries by the done set**: an id present in both is finished,
//!    and is dropped from the live set. That is what makes the ordering in (2) safe rather than
//!    merely optimistic.
//!
//! Same discipline as the done file: **best-effort and off the turn path** (a filesystem failure never
//! reaches the turn path), **session-scoped** (another session's entries are never restored), and the
//! text is capped verbatim at [`crate::done::DONE_TEXT_CAP`].

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::done::{now_secs, truncate_chars, DONE_FILE_NAME, DONE_TEXT_CAP};
use crate::thread::{Pin, PinKind};

/// The open-file name, written under the same per-project directory as [`DONE_FILE_NAME`].
pub const OPEN_FILE_NAME: &str = "open.jsonl";

/// One persisted **live** objective — the verbatim ask, the topic it is about, the session, and when
/// it was pinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRecord {
    /// The session id the objective belongs to (restore filter).
    pub sid: String,
    /// The pin's stable id (the dedupe/supersede key).
    pub id: String,
    /// The verbatim ask, capped at [`DONE_TEXT_CAP`] chars.
    pub text: String,
    /// The topic key, so a restored pin still participates in topic-switch retirement.
    pub topic: String,
    /// When the objective was pinned, in Unix seconds.
    pub at: u64,
}

impl OpenRecord {
    /// Build a record from a live pin, stamping `at` with now and capping the text verbatim.
    #[must_use]
    pub fn from_pin(sid: &str, pin: &Pin, at: u64) -> Self {
        Self {
            sid: sid.to_string(),
            id: pin.id.clone(),
            text: truncate_chars(&pin.text, DONE_TEXT_CAP),
            topic: pin.topic.clone(),
            at,
        }
    }

    /// Reconstruct the pin this record restores. `kind` fails toward objective (the flat tier's
    /// fail-toward value) and `turn`/`touched` start at the restored turn, since neither is
    /// meaningful across a process boundary.
    #[must_use]
    fn to_pin(&self) -> Pin {
        Pin {
            id: self.id.clone(),
            text: self.text.clone(),
            topic: self.topic.clone(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 0,
            touched: 0,
        }
    }
}

/// The per-project open file a session appends to and restores from.
#[derive(Debug, Clone)]
pub struct OpenLog {
    dir: PathBuf,
    sid: String,
}

impl OpenLog {
    /// An open log rooted at `dir`, scoped to `sid`.
    pub fn new(dir: impl Into<PathBuf>, sid: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            sid: sid.into(),
        }
    }

    /// This log's session id.
    #[must_use]
    pub fn sid(&self) -> &str {
        &self.sid
    }

    /// Record one live objective. Best-effort: the caller ignores the result.
    pub fn append(&self, pin: &Pin) -> std::io::Result<()> {
        append_open(&self.dir, &self.sid, pin)
    }

    /// Drop objectives that are no longer open (they were retired to the done file). Best-effort.
    pub fn remove(&self, ids: &[String]) -> std::io::Result<()> {
        remove_open(&self.dir, &self.sid, ids)
    }

    /// The newest `n` still-open objectives for this session, most recent last, **excluding** any id
    /// that appears in the done set (a retire interrupted between its two writes).
    #[must_use]
    pub fn restore(&self, n: usize) -> Vec<Pin> {
        restore_open(&self.dir, &self.sid, n)
    }
}

/// Append one live objective to the per-project open file, creating the directory and file as needed.
pub fn append_open(dir: &Path, sid: &str, pin: &Pin) -> std::io::Result<()> {
    let record = OpenRecord::from_pin(sid, pin, now_secs());
    let line = serde_json::to_string(&record).map_err(std::io::Error::other)?;
    // #386: `<config-home>/dynmem` is created owner-only, config home included, and the open file
    // itself is born 0600.
    jack_config::create_private_dir_all(dir)?;
    let mut file = jack_config::open_private_append(&dir.join(OPEN_FILE_NAME))?;
    writeln!(file, "{line}")
}

/// Rewrite the open file without the given ids for `sid`. Rewrite-not-append because an open set is a
/// *set* that shrinks; the file stays small (capped by `MAX_PINS` in practice). A missing file is a
/// no-op, and another session's lines are preserved verbatim.
///
/// **Each rewrite stages through its own temp file.** The store lives at `<config_home>/dynmem` and the
/// config home is machine-global (`$JACK_CONFIG_DIR` else `$HOME/.jack`), so every Jack process on the
/// machine shares this one `open.jsonl`. A fixed temp name makes two rewrites collide: one renames the
/// other's half-written temp into place, and the open set can lose entries that were neither retired nor
/// unreadable — a lost objective, or an emptied file. Stamping the temp with the process id and a
/// per-process counter means a rename always publishes a file this writer wrote in full. The
/// read-modify-write is still last-writer-wins across processes (no lock is held), so the remaining
/// exposure is a *lost removal* — the entry stays open and is retired on a later turn — never a
/// half-written file.
pub fn remove_open(dir: &Path, sid: &str, ids: &[String]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    // Unique per rewrite within this process; combined with the pid, unique across processes.
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if ids.is_empty() {
        return Ok(());
    }
    let path = dir.join(OPEN_FILE_NAME);
    let Ok(file) = File::open(&path) else {
        return Ok(());
    };
    let keep: Vec<String> = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| match serde_json::from_str::<OpenRecord>(line) {
            // Keep other sessions' entries untouched; drop only this session's retired ids.
            Ok(r) => !(r.sid == sid && ids.contains(&r.id)),
            // An unreadable line is not ours to interpret — keep it rather than silently drop work.
            Err(_) => true,
        })
        .collect();
    let mut tmp = path.clone();
    tmp.set_extension(format!(
        "jsonl.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(
        &tmp,
        keep.join("\n") + if keep.is_empty() { "" } else { "\n" },
    )?;
    fs::rename(&tmp, &path)
}

/// The newest `n` open records for `sid`, most recent last, minus anything already done. A missing
/// file, or an unreadable line, yields no entry rather than an error (fail-open).
#[must_use]
pub fn restore_open(dir: &Path, sid: &str, n: usize) -> Vec<Pin> {
    if n == 0 {
        return Vec::new();
    }
    let done_ids = done_ids(dir, sid);
    let Ok(file) = File::open(dir.join(OPEN_FILE_NAME)) else {
        return Vec::new();
    };
    let mut records: Vec<OpenRecord> = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<OpenRecord>(&line).ok())
        .filter(|r| r.sid == sid)
        // The separation: an objective that is already finished is never restored as live, however
        // it came to sit in both files (a retire interrupted after its done write).
        .filter(|r| !done_ids.contains(&r.id))
        .collect();
    if records.len() > n {
        records.drain(0..records.len() - n);
    }
    records.iter().map(OpenRecord::to_pin).collect()
}

/// The ids retired as done for `sid`, read from the done file. Fail-open: an unreadable done file
/// yields an empty set, which restores the open entries as-is rather than suppressing them.
fn done_ids(dir: &Path, sid: &str) -> Vec<String> {
    let Ok(file) = File::open(dir.join(DONE_FILE_NAME)) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<crate::done::DoneRecord>(&line).ok())
        .filter(|r| r.sid == sid)
        .map(|r| r.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::done::DoneLog;
    use std::time::{SystemTime, UNIX_EPOCH};

    const MAX: usize = 32;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-open-{tag}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pin(id: &str, text: &str) -> Pin {
        Pin {
            id: id.into(),
            text: text.into(),
            topic: "t".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        }
    }

    #[test]
    fn an_open_objective_survives_a_restart_verbatim() {
        let dir = scratch("restart");
        OpenLog::new(&dir, "s1")
            .append(&pin("u1", "finish the export filter"))
            .unwrap();

        let restored = OpenLog::new(&dir, "s1").restore(MAX);
        assert_eq!(restored.len(), 1, "the open objective must be restored");
        assert_eq!(restored[0].text, "finish the export filter", "verbatim");
        assert_eq!(
            restored[0].topic, "t",
            "topic survives, so switches still work"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The regression guard for #556: a finished objective must never come back as live work.
    #[test]
    fn a_done_objective_is_never_restored_as_open() {
        let dir = scratch("separation");
        let open = OpenLog::new(&dir, "s1");
        let done = DoneLog::new(&dir, "s1");

        // A retire that was interrupted between its two writes leaves the id in BOTH files.
        open.append(&pin("u1", "merged already")).unwrap();
        done.append(&pin("u1", "merged already")).unwrap();

        assert!(
            OpenLog::new(&dir, "s1").restore(MAX).is_empty(),
            "an objective in the done file is finished and must not restore as live"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_retired_objective_leaves_the_open_set_and_enters_the_done_set() {
        let dir = scratch("retire");
        let open = OpenLog::new(&dir, "s1");
        open.append(&pin("u1", "one")).unwrap();
        open.append(&pin("u2", "two")).unwrap();

        // The product ordering: done first, then remove from open.
        DoneLog::new(&dir, "s1").append(&pin("u1", "one")).unwrap();
        open.remove(&["u1".to_string()]).unwrap();

        let live = OpenLog::new(&dir, "s1").restore(MAX);
        assert_eq!(live.len(), 1, "only the unfinished objective stays open");
        assert_eq!(live[0].id, "u2");
        let finished = DoneLog::new(&dir, "s1").restore(MAX);
        assert_eq!(finished.len(), 1, "the retired one is in the done set");
        assert_eq!(finished[0].id, "u1");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn another_sessions_entries_are_never_restored_or_removed() {
        let dir = scratch("scope");
        OpenLog::new(&dir, "s1").append(&pin("a", "one")).unwrap();
        OpenLog::new(&dir, "s2").append(&pin("b", "two")).unwrap();

        let for_s1 = OpenLog::new(&dir, "s1").restore(MAX);
        assert_eq!(for_s1.len(), 1);
        assert_eq!(for_s1[0].text, "one");

        // s2 removing its own id must leave s1's line untouched.
        OpenLog::new(&dir, "s2").remove(&["b".to_string()]).unwrap();
        let for_s1_after = OpenLog::new(&dir, "s1").restore(MAX);
        assert_eq!(
            for_s1_after.len(),
            1,
            "another session's removal is not ours"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn restore_keeps_only_the_newest_n() {
        let dir = scratch("cap");
        let log = OpenLog::new(&dir, "s1");
        for i in 0..20 {
            log.append(&pin(&format!("u{i}"), &format!("objective {i}")))
                .unwrap();
        }
        let restored = log.restore(8);
        assert_eq!(restored.len(), 8, "capped");
        assert_eq!(restored[0].text, "objective 12", "oldest kept");
        assert_eq!(restored[7].text, "objective 19", "newest last");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_restores_nothing_not_an_error() {
        let dir = scratch("empty");
        assert!(OpenLog::new(&dir, "s1").restore(MAX).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_persisted_text_is_capped_verbatim() {
        let dir = scratch("cap-text");
        let long = "x".repeat(DONE_TEXT_CAP + 500);
        OpenLog::new(&dir, "s1").append(&pin("u1", &long)).unwrap();
        let restored = OpenLog::new(&dir, "s1").restore(MAX);
        assert_eq!(restored[0].text.chars().count(), DONE_TEXT_CAP);
        std::fs::remove_dir_all(&dir).ok();
    }
}
