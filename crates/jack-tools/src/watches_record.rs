//! The watches a live session has armed, written to disk **as they arm** (#298).
//!
//! A background monitor and a long-running background shell are the two things a session holds on
//! the operator's behalf: a CI poll, a deploy wait, a log tail. Every one of them used to be lost
//! silently when the session exited, rolled or crashed — nothing wrote them down, so a session
//! opened again on the same id had no way to know they had ever existed.
//!
//! ## Why the line is written at ARM time, not at exit
//!
//! Exit hooks run on a clean exit and (through the signal watcher) on `SIGTERM`/`SIGHUP`/`SIGINT`.
//! They do **not** run on `SIGKILL` or an OOM kill — the two ways a session most often dies on the
//! dev lanes. A record written only on the way out is exactly the record a crash never writes, so
//! the append happens where the watch is armed and the *ending* is what gets stamped later.
//!
//! ## The file
//!
//! `<config-home>/projects/<slug>/<session-id>.watches.ndjson`, one JSON object per line. A
//! sibling of the transcript, so it is deleted with the session it describes and a reader that
//! already knows how to find a session finds this too. `watches.ndjson` deliberately does not
//! start with a dot: the directory is globbed for transcripts by extension.
//!
//! The schema is a contract with the reader that restores these on a resume, so the keys are
//! exactly: `id`, `kind`, `command`, `description`, `cwd`, `started_at`, `timeout`, `purpose`,
//! `read_only`, `ended_at`, `end_reason`. `end_reason` is unset, `"exited"`, or
//! `"interrupted_by_exit"` — never anything else.
//!
//! ## Read-only classification is not invented here
//!
//! `read_only` answers "may this be re-armed with no side effect?", which is the same question
//! [`crate::bash::repeat_read_only`] already answers for a repeated poll. Reusing that fence
//! rather than writing a second one keeps the two from disagreeing about whether a `grep` is a
//! read.
//!
//! ## Fail-open, always
//!
//! Nothing decides anything by reading this file back inside the process, and no watch may fail to
//! arm because the record could not be appended. Every function here degrades to a silent no-op:
//! a read-only home, a full disk and an unset session all leave the watch running exactly as it
//! did before.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// A `Monitor` watch.
pub const KIND_MONITOR: &str = "monitor";
/// A `Bash` `run_in_background` shell.
pub const KIND_BACKGROUND_SHELL: &str = "background-shell";
/// The watch reached its own end.
pub const EXITED: &str = "exited";
/// The session ended first and took the watch with it.
pub const INTERRUPTED_BY_EXIT: &str = "interrupted_by_exit";

/// One watch, as it is written and later read.
///
/// Built by [`WatchRecord::new`] at arm time — `started_at` and `read_only` are derived there so no
/// call site can forget either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRecord {
    /// The job id already minted for this watch.
    pub id: String,
    /// [`KIND_MONITOR`] or [`KIND_BACKGROUND_SHELL`].
    pub kind: &'static str,
    /// The script, verbatim.
    pub command: String,
    /// The model's `description` label.
    pub description: String,
    /// Where the script runs.
    pub cwd: String,
    /// When it was armed, RFC3339 UTC.
    pub started_at: String,
    /// The wall-clock cap in seconds, when the arming call had one.
    pub timeout: Option<u64>,
    /// The purpose line the model gave, when it gave one.
    pub purpose: Option<String>,
    /// Whether a re-run cannot have changed anything by itself.
    pub read_only: bool,
    /// When it ended, RFC3339 UTC; `None` while it is still live.
    pub ended_at: Option<String>,
    /// One of [`EXITED`], [`INTERRUPTED_BY_EXIT`], or `None` while it is still live.
    pub end_reason: Option<&'static str>,
}

impl WatchRecord {
    /// A live record for a watch that has just been armed.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        kind: &'static str,
        command: &str,
        description: &str,
        cwd: &Path,
        timeout: Option<u64>,
        purpose: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            command: command.to_string(),
            description: description.to_string(),
            cwd: cwd.to_string_lossy().into_owned(),
            started_at: now_rfc3339(),
            timeout,
            purpose,
            // The SAME fence a repeated poll uses (#817): one answer to "is this a read", so a
            // resumed session is never told a `git push` is safe to re-arm.
            read_only: crate::bash::repeat_read_only(command),
            ended_at: None,
            end_reason: None,
        }
    }

    /// The record as a JSON object, in the contract's key set.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "command": self.command,
            "description": self.description,
            "cwd": self.cwd,
            "started_at": self.started_at,
            "timeout": self.timeout,
            "purpose": self.purpose,
            "read_only": self.read_only,
            "ended_at": self.ended_at,
            "end_reason": self.end_reason,
        })
    }

    /// Parse one written line back. `None` for anything that is not a record.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let kind = match text("kind")?.as_str() {
            KIND_MONITOR => KIND_MONITOR,
            KIND_BACKGROUND_SHELL => KIND_BACKGROUND_SHELL,
            _ => return None,
        };
        let end_reason = match text("end_reason").as_deref() {
            Some(EXITED) => Some(EXITED),
            Some(INTERRUPTED_BY_EXIT) => Some(INTERRUPTED_BY_EXIT),
            _ => None,
        };
        Some(Self {
            id: text("id")?,
            kind,
            command: text("command").unwrap_or_default(),
            description: text("description").unwrap_or_default(),
            cwd: text("cwd").unwrap_or_default(),
            started_at: text("started_at").unwrap_or_default(),
            timeout: value.get("timeout").and_then(Value::as_u64),
            purpose: text("purpose"),
            read_only: value
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ended_at: text("ended_at"),
            end_reason,
        })
    }

    /// Still running: no `ended_at` and no `end_reason`.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.ended_at.is_none() && self.end_reason.is_none()
    }
}

/// The whole file: where it is, and the lock every write takes.
///
/// A single object rather than free functions so a test (and a child of the same process) can point
/// the writes somewhere else without touching the environment, which other tests share.
#[derive(Debug)]
pub struct WatchLog {
    path: PathBuf,
    gate: Mutex<()>,
}

impl WatchLog {
    /// A log at an exact path (tests, and a caller that already resolved one).
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            gate: Mutex::new(()),
        }
    }

    /// The session's own log: `<config-home>/projects/<slug>/<session-id>.watches.ndjson`.
    ///
    /// The slug is computed here rather than taken from `jack_core::session::project_slug`, because
    /// `jack-tools` sits below `jack-core` in the graph. The rule is the one line that helper is
    /// (`/` → `-`), so the two cannot drift without a reader noticing the missing file.
    #[must_use]
    pub fn for_session(config_home: &Path, cwd: &Path, session_id: &str) -> Self {
        Self::new(
            config_home
                .join("projects")
                .join(cwd.to_string_lossy().replace('/', "-"))
                .join(format!("{session_id}.watches.ndjson")),
        )
    }

    /// Where this log lives.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Append one live record. A failed append (or no directory to create) is swallowed: the watch
    /// is already armed by the time this runs and must not be taken down over a bookkeeping write.
    pub fn record(&self, record: &WatchRecord) {
        let _gate = self.lock();
        if let Some(dir) = self.path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        use std::io::Write;
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        let line = record.to_value().to_string();
        let _ = writeln!(file, "{line}");
    }

    /// Stamp the line for `id` with its ending. Returns whether a live line was found.
    ///
    /// The whole file is rewritten through a temp file and a rename, so a reader never sees a
    /// half-written line and a second ending (the exit finaliser racing a watch that just exited on
    /// its own) cannot double-stamp: only a still-live line is touched.
    pub fn ended(&self, id: &str, reason: &'static str) -> bool {
        let _gate = self.lock();
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return false;
        };
        let mut stamped = false;
        let mut out = String::with_capacity(text.len() + 64);
        for line in text.lines() {
            let Ok(mut value) = serde_json::from_str::<Value>(line) else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            let live = value.get("end_reason").is_none_or(Value::is_null)
                && value.get("ended_at").is_none_or(Value::is_null);
            if live && value.get("id").and_then(Value::as_str) == Some(id) {
                if let Some(map) = value.as_object_mut() {
                    map.insert("ended_at".to_owned(), Value::String(now_rfc3339()));
                    map.insert("end_reason".to_owned(), Value::String(reason.to_owned()));
                }
                stamped = true;
            }
            out.push_str(&value.to_string());
            out.push('\n');
        }
        if !stamped {
            return false;
        }
        let tmp = self.path.with_extension("ndjson.tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
        stamped
    }

    /// Mark every still-live line `interrupted_by_exit`. Returns how many were marked.
    ///
    /// This is the exit finaliser. It runs on `ctrl+d`, `/exit`, `SIGTERM` and the `SessionEnd`
    /// hook — the places where a live watch is about to be killed by the teardown — and its whole
    /// job is that a resumed session can tell "this ended by itself" from "the session took it".
    pub fn interrupt_all(&self) -> usize {
        let _gate = self.lock();
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return 0;
        };
        let mut count = 0usize;
        let mut out = String::with_capacity(text.len() + 64);
        for line in text.lines() {
            let Ok(mut value) = serde_json::from_str::<Value>(line) else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            let live = value.get("end_reason").is_none_or(Value::is_null)
                && value.get("ended_at").is_none_or(Value::is_null);
            if live {
                if let Some(map) = value.as_object_mut() {
                    map.insert("ended_at".to_owned(), Value::String(now_rfc3339()));
                    map.insert(
                        "end_reason".to_owned(),
                        Value::String(INTERRUPTED_BY_EXIT.to_owned()),
                    );
                }
                count += 1;
            }
            out.push_str(&value.to_string());
            out.push('\n');
        }
        if count > 0 {
            let tmp = self.path.with_extension("ndjson.tmp");
            if std::fs::write(&tmp, out).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
        count
    }

    /// Every record in the file, in write order.
    #[must_use]
    pub fn all(&self) -> Vec<WatchRecord> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|value| WatchRecord::from_value(&value))
            .collect()
    }

    /// The records still live at the moment of the read.
    #[must_use]
    pub fn live(&self) -> Vec<WatchRecord> {
        self.all()
            .into_iter()
            .filter(WatchRecord::is_live)
            .collect()
    }
}

/// The session's log, in one process-global slot.
///
/// Same shape and same reason as [`crate::active_waits`]: the arm sites are two tools deep inside
/// `jack-tools` and the exit is in `jack-cli`, and threading a handle through every `ToolContext`
/// literal would make one bookkeeping field the widest change in the tree. One session per process
/// owns the slot; a watch armed by a subagent in the same process is recorded to the session's file
/// too, which is where it dies.
static LOG: Mutex<Option<Arc<WatchLog>>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(Option<&Arc<WatchLog>>) -> R) -> R {
    let slot = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(slot.as_ref())
}

/// Point the process at a session's log. A second call replaces the first, so a rolled session
/// records over its own file rather than the one it left behind.
pub fn install(log: Arc<WatchLog>) {
    let mut slot = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(log);
}

/// The installed log, when a session installed one.
#[must_use]
pub fn installed() -> Option<Arc<WatchLog>> {
    // Spelled as a closure rather than passing `Option::cloned` straight through: the slot holds
    // `Option<Arc<_>>` behind a `&`, and `Option::cloned` alone is ambiguous between its `&T` and
    // `&mut T` impls (E0034) — the closure form is what resolves it.
    with(|slot| slot.cloned())
}

/// Append a record for a watch that has just been armed. No session, no write.
pub fn record(record: &WatchRecord) {
    if let Some(log) = installed() {
        log.record(record);
    }
}

/// Stamp one watch's own ending (`exited`). No session, no write.
pub fn ended(id: &str, reason: &'static str) {
    if let Some(log) = installed() {
        log.ended(id, reason);
    }
}

/// The exit finaliser: mark every still-live watch `interrupted_by_exit`.
///
/// Returns how many were marked, so a caller may report it; `0` is the ordinary answer for a
/// session that armed nothing and is not an error.
pub fn interrupt_all() -> usize {
    // Snapshot WITHOUT holding the slot lock across the file rewrite: the teardown may be racing a
    // sampler thread that is itself calling `ended`.
    let Some(log) = installed() else {
        return 0;
    };
    log.interrupt_all()
}

/// The records still live right now, or `None` when no session installed a log.
///
/// `None` rather than an empty vec is what lets a hook payload omit `watches` instead of inventing
/// an empty array for a session that could not answer.
#[must_use]
pub fn live_records() -> Option<Vec<Value>> {
    installed().map(|log| log.live().iter().map(WatchRecord::to_value).collect())
}

/// The records a session carries: every line that did NOT finish on its own — still live, or
/// already stamped `interrupted_by_exit`. `None` when no session installed a log.
///
/// Both hook payloads use this set and neither uses the live one. On `SessionEnd` the finaliser has
/// already stamped the live lines, so a live-only read would hand the hook an empty array exactly
/// when there is something to report; on a resume of the same id the same filter is what surfaces
/// what the previous session left. A watch that reached `exited` before either moment is the part
/// left out, and it is still on the file for anything reading directly.
#[must_use]
pub fn carried_records() -> Option<Vec<Value>> {
    installed().map(|log| {
        log.all()
            .iter()
            .filter(|record| record.end_reason != Some(EXITED))
            .map(WatchRecord::to_value)
            .collect()
    })
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
///
/// Hand-rolled because `jack-tools` carries no clock crate and the format is fixed. A clock before
/// the epoch reads as the epoch rather than panicking.
fn now_rfc3339() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days-since-epoch → (year, month, day), Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-watches-{tag}"))
    }

    /// One line carries exactly the contract's keys, in full.
    #[test]
    fn a_record_round_trips_through_its_line() {
        let record = WatchRecord::new(
            "watch-1",
            KIND_MONITOR,
            "tail -f app.log",
            "the deploy log",
            Path::new("/work"),
            Some(60),
            Some("wait for the deploy".to_string()),
        );
        let back = WatchRecord::from_value(&record.to_value()).expect("parses back");
        assert_eq!(back, record);
        assert!(back.is_live());
    }

    /// The read-only flag is the fence's answer, not a literal.
    #[test]
    fn read_only_comes_from_the_repeat_fence() {
        let read = WatchRecord::new(
            "a",
            KIND_MONITOR,
            "git log --oneline",
            "x",
            Path::new("/"),
            None,
            None,
        );
        assert!(read.read_only);
        let write = WatchRecord::new(
            "b",
            KIND_BACKGROUND_SHELL,
            "git push",
            "x",
            Path::new("/"),
            None,
            None,
        );
        assert!(!write.read_only);
    }

    /// The finaliser stamps only live lines and leaves an ended one alone.
    #[test]
    fn interrupting_stamps_live_lines_and_not_ended_ones() {
        let dir = scratch("interrupt");
        let log = WatchLog::new(dir.path().join("s.watches.ndjson"));
        let live = WatchRecord::new(
            "live",
            KIND_MONITOR,
            "sleep 9",
            "x",
            Path::new("/"),
            None,
            None,
        );
        let done = WatchRecord::new(
            "done",
            KIND_MONITOR,
            "true",
            "y",
            Path::new("/"),
            None,
            None,
        );
        log.record(&live);
        log.record(&done);
        assert!(log.ended("done", EXITED));
        assert_eq!(log.interrupt_all(), 1, "only the live line is interrupted");
        let all = log.all();
        assert_eq!(all[0].end_reason, Some(INTERRUPTED_BY_EXIT));
        assert_eq!(all[1].end_reason, Some(EXITED));
        assert!(all.iter().all(|r| r.ended_at.is_some()));
        assert!(log.live().is_empty());
        assert_eq!(
            log.interrupt_all(),
            0,
            "a second finaliser marks nothing twice"
        );
    }

    /// The session path is the transcript's sibling, under the session's own slug.
    #[test]
    fn the_session_path_sits_beside_the_transcript() {
        let log = WatchLog::for_session(Path::new("/cfg"), Path::new("/work/proj"), "sid");
        assert_eq!(
            log.path(),
            Path::new("/cfg/projects/-work-proj/sid.watches.ndjson")
        );
    }
}
