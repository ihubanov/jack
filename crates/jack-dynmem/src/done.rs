//! #221 slice 6 — the **done file**: a session's finished objectives survive a restart.
//!
//! The done ledger ([`ThreadState::resolved`](crate::ThreadState)) lived only in process memory.
//! After a restart a session's finished objectives were gone, so the tier could pin and pick up work
//! it had already done again (upstream `53a1cd0`, ledger #228). This module persists each
//! **retired-as-done** objective verbatim to a per-project, newline-delimited JSON file, and restores
//! the newest few for this session on a cold start, **before** any new turn is judged.
//!
//! The write is **best-effort and off the turn path**: a filesystem failure never reaches the turn
//! path (the same fail-open floor as the rest of the tier). Restore is **session-scoped** — entries
//! belonging to another session in the same directory are never restored, matching session-scoped
//! recall (ledger #228 row 21).
//!
//! The record is exactly `{sid, id, text, at}` with the text capped verbatim at
//! [`DONE_TEXT_CAP`] chars. Only `text` is read back for injection (the done ledger renders the
//! verbatim ask); `topic`/`turn` are not persisted, so a restored pin carries them empty.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::thread::{Pin, PinKind};

/// The cap on the persisted verbatim text, in chars (the operator's `≤1500`).
pub const DONE_TEXT_CAP: usize = 1500;

/// The done-file name, written under a per-project directory (beside the dynmem store).
pub const DONE_FILE_NAME: &str = "done.jsonl";

/// One persisted finished objective — the verbatim ask, the session it belongs to, and when it was
/// retired as done (Unix seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneRecord {
    /// The session id the objective belongs to (restore filter).
    pub sid: String,
    /// The pin's stable id (the dedupe/supersede key).
    pub id: String,
    /// The verbatim ask, capped at [`DONE_TEXT_CAP`] chars.
    pub text: String,
    /// When it was retired as done, in Unix seconds.
    pub at: u64,
}

impl DoneRecord {
    /// Build a record from a retired pin, stamping `at` with now and capping the text verbatim.
    #[must_use]
    pub fn from_pin(sid: &str, pin: &Pin, at: u64) -> Self {
        Self {
            sid: sid.to_string(),
            id: pin.id.clone(),
            text: truncate_chars(&pin.text, DONE_TEXT_CAP),
            at,
        }
    }

    /// Reconstruct the pin this record restores. Only `text`/`id` were persisted; `topic`/`turn`
    /// are reconstructed empty (the done ledger injects the verbatim text, not the topic).
    #[must_use]
    fn to_pin(&self) -> Pin {
        Pin {
            id: self.id.clone(),
            text: self.text.clone(),
            topic: String::new(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 0,
            touched: 0,
        }
    }
}

/// The per-project done-file a session appends to and restores from. Owns the directory and this
/// session's id, so callers never pass the sid twice.
#[derive(Debug, Clone)]
pub struct DoneLog {
    dir: PathBuf,
    sid: String,
}

impl DoneLog {
    /// A done log rooted at `dir`, scoped to `sid`.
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

    /// Append one finished objective. Best-effort: the caller ignores the result (never on the turn
    /// path).
    pub fn append(&self, pin: &Pin) -> std::io::Result<()> {
        append_done(&self.dir, &self.sid, pin)
    }

    /// The newest `n` finished objectives for this session, most recent last.
    #[must_use]
    pub fn restore(&self, n: usize) -> Vec<Pin> {
        restore_done(&self.dir, &self.sid, n)
    }
}

/// Append one finished objective to the per-project done file, creating the directory and file as
/// needed. The persisted text is capped verbatim at [`DONE_TEXT_CAP`] chars.
pub fn append_done(dir: &Path, sid: &str, pin: &Pin) -> std::io::Result<()> {
    let record = DoneRecord::from_pin(sid, pin, now_secs());
    let line = match serde_json::to_string(&record) {
        Ok(line) => line,
        Err(e) => return Err(std::io::Error::other(e)),
    };
    fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(DONE_FILE_NAME))?;
    writeln!(file, "{line}")
}

/// The newest `n` done records for `sid`, most recent last. Entries belonging to another session are
/// skipped. A missing file, or an unreadable line, yields no entry rather than an error (fail-open).
#[must_use]
pub fn restore_done(dir: &Path, sid: &str, n: usize) -> Vec<Pin> {
    if n == 0 {
        return Vec::new();
    }
    let Ok(file) = File::open(dir.join(DONE_FILE_NAME)) else {
        return Vec::new();
    };
    let mut records: Vec<DoneRecord> = BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<DoneRecord>(&line).ok())
        .filter(|r| r.sid == sid)
        .collect();
    if records.len() > n {
        records.drain(0..records.len() - n);
    }
    records.iter().map(DoneRecord::to_pin).collect()
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn truncate_chars(s: &str, cap: usize) -> String {
    s.chars().take(cap).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A generous restore count for the mechanism tests (the product default is `MAX_RESOLVED`).
    const MAX: usize = 32;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-done-{tag}-{}-{:?}",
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
    fn a_finished_objective_survives_a_restart_verbatim() {
        let dir = scratch("restart");
        let log = DoneLog::new(&dir, "s1");
        log.append(&pin("u3", "add the export filter")).unwrap();

        // A fresh log over the same dir = a new process; the entry is still there, verbatim.
        let restored = DoneLog::new(&dir, "s1").restore(MAX);
        assert_eq!(restored.len(), 1, "the finished objective must be restored");
        assert_eq!(restored[0].text, "add the export filter", "verbatim");
        assert_eq!(restored[0].id, "u3");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn another_sessions_entries_are_never_restored() {
        let dir = scratch("scope");
        DoneLog::new(&dir, "s1")
            .append(&pin("a", "session one work"))
            .unwrap();
        DoneLog::new(&dir, "s2")
            .append(&pin("b", "session two work"))
            .unwrap();

        let for_s1 = DoneLog::new(&dir, "s1").restore(MAX);
        assert_eq!(for_s1.len(), 1);
        assert_eq!(for_s1[0].text, "session one work");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn restore_keeps_only_the_newest_n() {
        let dir = scratch("cap");
        let log = DoneLog::new(&dir, "s1");
        for i in 0..20 {
            log.append(&pin(&format!("u{i}"), &format!("objective {i}")))
                .unwrap();
        }
        let restored = log.restore(12);
        assert_eq!(restored.len(), 12, "capped to the newest 12");
        assert_eq!(restored[0].text, "objective 8", "oldest kept");
        assert_eq!(restored[11].text, "objective 19", "newest last");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_persisted_text_is_capped_verbatim() {
        let dir = scratch("cap-text");
        let long = "x".repeat(DONE_TEXT_CAP + 500);
        DoneLog::new(&dir, "s1").append(&pin("u1", &long)).unwrap();
        let restored = DoneLog::new(&dir, "s1").restore(MAX);
        assert_eq!(restored[0].text.chars().count(), DONE_TEXT_CAP);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_restores_nothing_not_an_error() {
        let dir = scratch("empty");
        assert!(DoneLog::new(&dir, "s1").restore(MAX).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The done-file is only ever written on the **retire-as-done** path — a pin superseded by check
    /// 2. Driving `observe_turn` with a superseding judge must produce a line the next state restores.
    #[test]
    fn a_superseded_pin_is_written_and_restored_through_threadstate() {
        use crate::thread::{Objective, ThreadJudge, ThreadState};

        struct Judge;
        impl ThreadJudge for Judge {
            fn defines_objective(&self, _turn_text: &str) -> Option<Objective> {
                Some(Objective {
                    topic: "widget".into(),
                    topic_switch: false,
                })
            }
            fn supersedes(&self, _turn: &str, existing: &[Pin]) -> Option<Vec<String>> {
                Some(existing.iter().map(|p| p.id.clone()).collect())
            }
        }

        let dir = scratch("threadstate");
        let log = DoneLog::new(&dir, "s1");

        let mut first = ThreadState::new(true).with_done_log(log.clone());
        first.observe_turn("s1:u1", "build the widget", &Judge);
        // A later turn whose objective supersedes the first retires it as DONE → written to file.
        first.observe_turn("s1:u2", "ship the widget", &Judge);

        // Restart: a new state, armed with the same done log, restores the finished objective.
        let mut second = ThreadState::new(true).with_done_log(log);
        let n = second.restore_done(None);
        assert_eq!(n, 1, "one finished objective restored on cold start");
        assert_eq!(second.resolved()[0].text, "build the widget");
        std::fs::remove_dir_all(&dir).ok();
    }
}
