//! #303 S2b — the **active-turn shadow**: the mid-turn memory-writer record.
//!
//! The persisted state ([`ThreadState`](crate::ThreadState), the done ledger, the transcript) is the
//! authority **at a turn boundary**. During a turn, the live tier state is only in process memory;
//! this module shadows it to disk so a mid-turn reader has the phase's state, and — just as
//! importantly — so a **stale** shadow is never readable after its phase ends.
//!
//! # The record
//!
//! One JSON object per session at `<dir>/active-<key>.json` (never JSONL): the exact session id,
//! the phase counter (`turn`), the capture point, and the three collections the tier injects into a
//! request — standing slots, live pins, done ledger. The content is **exactly** the state that
//! request assembly uses; nothing is invented and no placeholder is written. The session id is
//! encoded into the filename (`[A-Za-z0-9-]` kept, every other byte as `_XX` hex) so two sessions
//! sharing one store directory can never collide.
//!
//! # Phase and supersession
//!
//! There is **one** phase counter: `turn` is [`ThreadState`](crate::ThreadState)'s own in-memory
//! counter (it is not restored across a restart — it starts at 0). A shadow is accepted on read iff
//! the `sid` matches **and** its `turn` equals the current in-memory turn; any mismatch deletes it.
//! A shadow is **superseded** by an atomic replacement (`active-<key>.json.tmp` + rename) when the
//! next phase writes, and **discarded** at the turn boundary — removal happens **before** the
//! boundary records are written. Superseded therefore means **the file is absent**; there is no
//! marker field.
//!
//! # Off the turn path, fail-open
//!
//! Every write and every discard is **best-effort**, exactly like the done file: a filesystem
//! failure never reaches the turn path and never fails a turn. The per-turn capture runs inside the
//! tier's existing fire-and-forget thread, and [`ShadowPhase`] — **not the state lock**, so closing
//! never blocks on a judge call — keeps a late writer out of a phase it no longer belongs to. Its
//! counter is a **monotonic epoch** (odd = open, even = closed), because a boolean cannot tell
//! "closed" from "closed and re-opened": a writer captures the epoch, and a short write gate held
//! only across file I/O refuses it if the phase moved. So no late writer can land stale bytes on a
//! newer phase, and no close can delete a newer phase's record.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::done::DONE_TEXT_CAP;
use crate::thread::{Pin, PinKind};

/// The filename prefix of a session's active-turn shadow.
pub const ACTIVE_PREFIX: &str = "active-";

/// The filename suffix of a session's active-turn shadow.
pub const ACTIVE_SUFFIX: &str = ".json";

/// The capture point a shadow record was written at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturePoint {
    /// The phase's initial state: written after the done-ledger restore and **before** the first
    /// model request.
    SessionStart,
    /// The state after a live turn was judged and pinned, still inside the turn.
    PerTurn,
}

/// One pin as it appears in a shadow record — the fields the tier injects, with the verbatim text
/// capped at [`DONE_TEXT_CAP`] chars (the same cap and the same verbatim rule as the done ledger).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowPin {
    /// The pin's stable id (the turn id — dedupe and supersede key).
    pub id: String,
    /// The verbatim turn text, capped at [`DONE_TEXT_CAP`] chars.
    pub text: String,
    /// The judge's topic key.
    pub topic: String,
    /// Whether the pin is an objective or a referent.
    pub kind: ShadowKind,
    /// The turn the pin was inserted at.
    pub turn: u64,
    /// The last turn the pin's topic was cued at.
    pub touched: u64,
    /// #789: whether the pin has been read (and so renders as a compact reference). `default` so a
    /// record written before the field still deserialises.
    #[serde(default)]
    pub acknowledged: bool,
}


impl ShadowPin {
    /// Project a live [`Pin`] into its serialised shadow form (the verbatim text capped).
    #[must_use]
    pub fn from_pin(pin: &Pin) -> Self {
        Self {
            id: pin.id.clone(),
            text: pin.text.chars().take(DONE_TEXT_CAP).collect(),
            topic: pin.topic.clone(),
            kind: match pin.kind {
                PinKind::Objective => ShadowKind::Objective,
                PinKind::Referent => ShadowKind::Referent,
            },
            turn: pin.turn,
            touched: pin.touched,
            acknowledged: pin.acknowledged,
        }
    }
}


/// The serialised form of [`PinKind`] (`"objective"` / `"referent"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowKind {
    /// A goal to pursue.
    Objective,
    /// A term or entity the conversation binds.
    Referent,
}

/// One phase's shadow — a single JSON object, replaced atomically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowRecord {
    /// The exact session id (the filename carries an encoded form of it).
    pub sid: String,
    /// The in-memory phase counter at write time.
    pub turn: u64,
    /// Which capture point wrote this record.
    pub capture: CapturePoint,
    /// The standing slots injected first of all.
    pub standing: Vec<ShadowPin>,
    /// The live pins injected ahead of recall.
    pub pins: Vec<ShadowPin>,
    /// The done ledger injected after the live pins.
    pub resolved: Vec<ShadowPin>,
}

/// The per-session shadow file a state writes to and discards from. Owns the directory and the
/// session id, like [`DoneLog`](crate::DoneLog).
#[derive(Debug, Clone)]
pub struct ShadowLog {
    dir: PathBuf,
    sid: String,
}

impl ShadowLog {
    /// A shadow log rooted at `dir`, scoped to `sid`.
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

    /// The shadow file's path for this session.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join(format!(
            "{ACTIVE_PREFIX}{}{ACTIVE_SUFFIX}",
            shadow_key(&self.sid)
        ))
    }

    /// Write `record` atomically: the tmp file is replaced into place with one rename, so a reader
    /// sees either the previous record or the new one — never a torn file.
    pub fn write(&self, record: &ShadowRecord) -> io::Result<()> {
        let path = self.path();
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let line = serde_json::to_string(record).map_err(io::Error::other)?;
        fs::create_dir_all(&self.dir)?;
        fs::write(&tmp, line)?;
        fs::rename(&tmp, &path)
    }

    /// Remove this session's shadow. A missing file is success.
    pub fn discard(&self) -> io::Result<()> {
        match fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Read this session's shadow, if it exists and parses. Fail-open: anything unreadable is
    /// `None`.
    #[must_use]
    pub fn read(&self) -> Option<ShadowRecord> {
        let text = fs::read_to_string(self.path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// The S2b acceptance rule: a shadow is accepted iff its `sid` matches **and** its `turn` equals
    /// `current_turn`; any mismatch is deleted. Returns whether a stale record was discarded.
    pub fn discard_if_stale(&self, current_turn: u64) -> bool {
        let Some(record) = self.read() else {
            return false;
        };
        if record.sid == self.sid && record.turn == current_turn {
            return false;
        }
        let _ = self.discard();
        true
    }
}

/// The shared gate for one session's shadow: the file, the **phase epoch**, and a write gate held
/// only across file I/O.
///
/// The state's clones and the CLI's turn boundary share one `Arc<AtomicU64>`, so a turn boundary
/// can close the phase without taking the state lock — the fire-and-forget tier thread may hold that
/// lock across a judge call, and the reply must not wait for it. The epoch is **monotonic and
/// parity-typed**: opening bumps it to an odd value, closing bumps it to the next even one, so a
/// writer that captured an earlier phase's epoch can never be mistaken for the current phase (a
/// boolean cannot distinguish "closed" from "closed and re-opened"). Opening is **idempotent**
/// while a phase is open, because the agent opens once at construction and again at every run
/// start; only closing moves to the next even value. The gate serialises the few microseconds of a
/// write against a close — never a judge call — so a close deletes the file only when no writer is
/// mid-write, and a writer refuses if the phase moved between capture and gate.
#[derive(Debug, Clone)]
pub struct ShadowPhase {
    log: ShadowLog,
    epoch: Arc<AtomicU64>,
    gate: Arc<Mutex<()>>,
}

impl ShadowPhase {
    /// A closed (never-opened) phase over `log`.
    #[must_use]
    pub fn new(log: ShadowLog) -> Self {
        Self {
            log,
            epoch: Arc::new(AtomicU64::new(0)),
            gate: Arc::new(Mutex::new(())),
        }
    }

    /// The underlying file.
    #[must_use]
    pub fn log(&self) -> &ShadowLog {
        &self.log
    }

    /// The current epoch: odd = a phase is open, even = closed (`0` = never opened).
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Is a phase open?
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.epoch() % 2 == 1
    }

    /// Open a phase: if none is open, bump the epoch to the next odd value and return it; if one
    /// is already open, return **the same epoch** unchanged. Returns the open epoch.
    ///
    /// Idempotence is required by the agent's call order: `begin_shadow` opens at construction (to
    /// write the `session_start` record) and leaves the phase open, then `run_with` opens again at
    /// every turn start. Bumping on the second call would flip the parity to "closed" and refuse
    /// every `per_turn` write for the session's life — and leave `close()` on the wrong parity, so
    /// the next turn's open lands even too. The gate is held so an open cannot interleave with a
    /// close.
    pub fn open(&self) -> u64 {
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let epoch = self.epoch.load(Ordering::SeqCst);
        if epoch % 2 == 1 {
            return epoch;
        }
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Write `record` for the **current** phase. The epoch is captured, and the record only lands
    /// if the same phase is still open when the write gate is held — so a writer from a closed
    /// phase can neither land its bytes on the next phase nor touch that phase's file.
    pub fn write(&self, record: &ShadowRecord) -> bool {
        self.write_at(self.epoch(), record)
    }

    /// [`Self::write`] for a caller that captured the epoch earlier (the ordering tests' late
    /// writer). Returns whether the record was written for a still-current open phase.
    #[must_use]
    pub fn write_at(&self, epoch: u64, record: &ShadowRecord) -> bool {
        if epoch % 2 == 0 {
            return false;
        }
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.epoch.load(Ordering::SeqCst) != epoch {
            return false;
        }
        self.log.write(record).is_ok()
    }

    /// Close the phase: if one is open, bump the epoch to the next even value and remove the file;
    /// if none is open, do nothing (idempotent — a second close must not flip the parity back to
    /// "open"). Waits only for a writer's file I/O (never for a judge call), which is what makes
    /// the delete safe: no writer can be mid-write after this returns, and any later writer sees a
    /// closed epoch.
    pub fn close(&self) {
        let _gate = self
            .gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.epoch.load(Ordering::SeqCst) % 2 == 0 {
            return;
        }
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let _ = self.log.discard();
    }
}

/// Encode a session id into a path-safe filename component: ASCII alphanumerics and `-` are kept,
/// every other byte becomes `_XX` (lowercase hex). The encoding is injective, so two sessions can
/// never map to one file.
#[must_use]
pub fn shadow_key(sid: &str) -> String {
    let mut key = String::with_capacity(sid.len());
    for byte in sid.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            key.push(char::from(byte));
        } else {
            key.push('_');
            key.push_str(&format!("{byte:02x}"));
        }
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::ThreadState;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-active-{tag}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(sid: &str, turn: u64, capture: CapturePoint) -> ShadowRecord {
        ShadowRecord {
            sid: sid.into(),
            turn,
            capture,
            standing: Vec::new(),
            pins: vec![ShadowPin {
                id: "u1".into(),
                text: "ship the shadow".into(),
                topic: "shadow".into(),
                kind: ShadowKind::Objective,
                acknowledged: false,
                turn,
                touched: turn,
            }],
            resolved: Vec::new(),
        }
    }

    #[test]
    fn the_key_is_injective_and_path_safe() {
        assert_eq!(shadow_key("sess-arm"), "sess-arm");
        assert_eq!(shadow_key("a/b"), "a_2fb");
        assert_eq!(shadow_key("a_2fb"), "a_5f2fb");
        assert_ne!(shadow_key("a/b"), shadow_key("a_2fb"));
    }

    #[test]
    fn a_shadow_is_one_atomic_file_and_a_new_write_supersedes_it() {
        let dir = scratch("supersede");
        let log = ShadowLog::new(&dir, "s1");
        log.write(&record("s1", 1, CapturePoint::PerTurn)).unwrap();
        log.write(&record("s1", 2, CapturePoint::PerTurn)).unwrap();

        let read = log.read().expect("the newest record is readable");
        assert_eq!(read.turn, 2, "the later phase supersedes the earlier one");
        assert!(
            !log.path().with_extension("json.tmp").exists(),
            "no tmp left"
        );
        let files = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files, 1, "exactly one shadow file, never two phases");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_mismatched_sid_or_turn_is_discarded_on_read() {
        let dir = scratch("stale");
        let log = ShadowLog::new(&dir, "s1");
        log.write(&record("s1", 3, CapturePoint::SessionStart))
            .unwrap();

        assert!(!log.discard_if_stale(3), "matching phase is accepted");
        assert!(log.path().exists());

        assert!(log.discard_if_stale(0), "a later phase's shadow is stale");
        assert!(!log.path().exists(), "superseded means the file is absent");

        log.write(&record("s2", 0, CapturePoint::SessionStart))
            .unwrap();
        assert!(log.discard_if_stale(0), "another session's shadow is stale");
        assert!(!log.path().exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn discard_of_a_missing_file_is_success() {
        let dir = scratch("missing");
        assert!(ShadowLog::new(&dir, "s1").discard().is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The architect's ordering check: the phase closes (file removed) and a writer that runs
    /// **after** the close must neither write nor resurrect the shadow.
    #[test]
    fn a_closed_phase_cannot_be_resurrected_by_a_late_writer() {
        let dir = scratch("closed");
        let log = ShadowLog::new(&dir, "s1");
        let mut state = ThreadState::new(true).with_shadow_log(log.clone());
        state.begin_shadow();
        assert!(
            state.write_shadow(CapturePoint::PerTurn),
            "an open phase writes its shadow"
        );
        assert!(log.path().exists());

        state.shadow_phase().expect("armed").close();
        assert!(
            !log.path().exists(),
            "the boundary removes the shadow before its records are written"
        );
        assert!(
            !state.write_shadow(CapturePoint::PerTurn),
            "a late writer is refused"
        );
        assert!(
            !log.path().exists(),
            "and the closed phase's file is not resurrected"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The ABA case a boolean cannot see: a writer from phase N runs after phase N closed **and**
    /// phase N+1 opened. It must neither land its stale bytes nor delete phase N+1's record.
    #[test]
    fn a_late_writer_from_a_closed_phase_cannot_touch_the_next_phase() {
        let dir = scratch("aba");
        let log = ShadowLog::new(&dir, "s1");
        let phase = ShadowPhase::new(log.clone());

        let first = phase.open();
        assert!(phase.write_at(first, &record("s1", 1, CapturePoint::PerTurn)));
        phase.close();
        assert!(!log.path().exists(), "the close removed phase 1's file");

        let second = phase.open();
        assert!(phase.write_at(second, &record("s1", 2, CapturePoint::PerTurn)));

        assert!(
            !phase.write_at(first, &record("s1", 1, CapturePoint::PerTurn)),
            "phase 1's late writer is refused after the reopen"
        );
        let read = log
            .read()
            .expect("the newer phase's record survives the late writer");
        assert_eq!(read.turn, 2, "neither overwritten nor deleted");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The agent's real call order: `begin_shadow` opens at construction (epoch 0 → 1, writes the
    /// `session_start` record, leaves the phase open), then `run_with` opens again at the start of
    /// every turn. The second open must keep the **same** phase; a bump would make the epoch even
    /// (closed) and the tier thread's `per_turn` write would be refused on every turn — the
    /// regression this test pins. The closing cycle must still work: close deletes and the next
    /// open is a new odd phase.
    #[test]
    fn the_run_start_open_keeps_the_session_start_phase_open() {
        let dir = scratch("run-open");
        let log = ShadowLog::new(&dir, "s1");
        let mut state = ThreadState::new(true).with_shadow_log(log.clone());
        state.begin_shadow();
        let start = state.shadow_phase().expect("armed").epoch();
        assert_eq!(start % 2, 1, "session_start leaves the phase open");

        // What `Agent::run_with` does at the start of every turn.
        let run = state.shadow_phase().expect("armed").open();
        assert_eq!(run, start, "a second open is a no-op, not a close");
        assert!(
            state.shadow_phase().expect("armed").is_open(),
            "the phase is still open after the run-start open"
        );

        assert!(
            state.write_shadow(CapturePoint::PerTurn),
            "the per-turn write lands in the phase the run opened"
        );
        assert_eq!(
            log.read().expect("the per-turn shadow is readable").capture,
            CapturePoint::PerTurn
        );

        // The boundary still closes, and a second close is a no-op (it must not flip the parity
        // back to "open").
        let phase = state.shadow_phase().expect("armed");
        phase.close();
        assert!(!phase.is_open(), "a closed phase reports closed");
        assert!(!log.path().exists(), "the boundary removes the shadow");
        phase.close();
        assert!(!phase.is_open(), "a second close is a no-op");
        let next = state.shadow_phase().expect("armed").open();
        assert_eq!(next, start + 2, "close then open advances two epochs");
        assert!(
            state.write_shadow(CapturePoint::PerTurn),
            "the reopened phase writes"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_start_discards_a_foreign_phase_and_writes_the_restored_state() {
        let dir = scratch("start");
        let log = ShadowLog::new(&dir, "s1");
        log.write(&record("s1", 7, CapturePoint::PerTurn)).unwrap();

        let mut state = ThreadState::new(true).with_shadow_log(log.clone());
        state.begin_shadow();

        let read = log.read().expect("the session-start shadow is readable");
        assert_eq!(read.turn, 0, "the in-memory turn resets at a restart");
        assert_eq!(read.capture, CapturePoint::SessionStart);
        assert_eq!(read.sid, "s1");
        assert!(
            read.pins.is_empty(),
            "nothing invented: the fresh state has no pins"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_persisted_text_is_capped_verbatim() {
        let pin = Pin {
            id: "u1".into(),
            text: "x".repeat(DONE_TEXT_CAP + 10),
            topic: "t".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        };
        assert_eq!(
            ShadowPin::from_pin(&pin).text.chars().count(),
            DONE_TEXT_CAP
        );
    }
}
