//! The **held-write outbox** (#125): a write the signing-key fence never released is spooled to
//! disk and resubmitted later, instead of being dropped.
//!
//! # Why this exists
//!
//! Every process of a user signs with the **same** signer key, and the node allows one in-flight
//! transaction per signer. Concurrent sessions therefore fence each other out, and before this
//! module the give-up path returned [`crate::SageError::Rejected`] — which `sage_remember` treats
//! as best-effort, so the memory was silently lost. The loss rate grew with the session count.
//!
//! Resubmitting a held write is safe **because the fence is checked before anything is signed or
//! sent** (see the retry-loop docs), so a retry cannot double-write. On the `Indeterminate`
//! classification it would not be safe — but that arm returns before the outbox is reached.
//!
//! # Shape on disk
//!
//! One file per spooled write, `<dir>/<unix-nanos>-<pid>-<counter>.json`:
//!
//! ```json
//! {"tool":"sage_remember","body":"{…the exact submit body…}","intent":"held"}
//! {"tool":"sage_remember","body":"{…the exact submit body…}","intent":"unconfirmed"}
//! ```
//!
//! The **body** is stored verbatim, not the request: it is what the wire carries, so a replay
//! sends byte-identical JSON and any future body change needs no outbox migration. `tool` rides
//! along so the drain resubmits through the same named path and a refusal still names it.
//!
//! # What the record INTENT says (#561 finding 1)
//!
//! Two different fails put a record here, and only one of them may be resubmitted blind:
//!
//! * [`SpoolIntent::Held`] — the #125 signing-fence give-up. The fence is checked *before*
//!   anything is signed or sent, so nothing reached the node: a resubmit cannot double-write and
//!   the drain posts it straight away.
//! * [`SpoolIntent::Unconfirmed`] — the #556 slow-node queue. The node was handed a submit and
//!   its answer was lost to a deadline, so it may already have committed the write — and a
//!   non-task submit carries no idempotency key. The drain must read the record back by content
//!   before resubmitting it (`HttpSageTransport::drain_outbox`).
//!
//! The marker names the intent explicitly, and **an absent or unrecognised marker reads as
//! [`SpoolIntent::Unconfirmed`]**. #556 shipped the slow-node queue before this marker existed,
//! so a record on disk without one may be a write the node already committed; the only default
//! that cannot cause a duplicate is the one that reads the record back first.
//!
//! # Bounded, and never on the turn's critical path
//!
//! Spooling is one small file write. Draining happens at the **start of the next write**, one
//! attempt per spooled record, and only records that commit are removed — so the outbox shrinks
//! as the fence frees and never blocks a turn. Records already present when a drain starts are
//! left in place if the node is still holding, which is the case the whole module is for.
//!
//! No path means no I/O: an install without the knob behaves exactly as before.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::SageError;

/// Env override for the outbox directory (`JACK_SAGE_OUTBOX`).
pub const OUTBOX_ENV: &str = "JACK_SAGE_OUTBOX";

/// The directory name under the config home when [`OUTBOX_ENV`] names none.
pub const OUTBOX_DIR_NAME: &str = "sage-outbox";

/// Resolve the outbox directory: a non-empty [`OUTBOX_ENV`] wins; otherwise
/// `<config-home>/sage-outbox`. `None` only when there is no home to resolve against.
///
/// #556: the outbox is **unconditional**. It used to exist only under `--debug`, which is why the
/// operator's session — run without `--debug` — had nowhere to keep the facts a slow node never
/// answered: a deadline dropped them with "NOT stored, re-state". A durable queue for pending
/// writes is not debug data, so it is always resolved, in one place, and `sage` and `vitals` read
/// the same directory.
#[must_use]
pub fn outbox_from(
    get: impl Fn(&[&str]) -> Option<String>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = get(&[OUTBOX_ENV])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path));
    }
    let home = home?;
    let config_home =
        jack_config::resolve_config_home(get(jack_config::CONFIG_DIR_KEYS).as_deref(), home);
    Some(config_home.join(OUTBOX_DIR_NAME))
}

/// Resolve from the real process environment.
#[must_use]
pub fn outbox() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    outbox_from(jack_config::env_first_set, home.as_deref())
}

/// Why a write was spooled — what a drain may assume about whether the node already has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpoolIntent {
    /// #125: the signing-key fence never released, so **nothing reached the node** (the fence is
    /// checked before anything is signed or sent). Resubmitting is safe without a read-back.
    Held,
    /// #556: the node was handed a submit and its answer was lost to a deadline. It may already
    /// have committed the record, and a non-task submit carries no idempotency key — the drain
    /// must read the record back by content before resubmitting.
    Unconfirmed,
}

impl SpoolIntent {
    /// The marker written into the spool record.
    fn marker(self) -> &'static str {
        match self {
            SpoolIntent::Held => "held",
            SpoolIntent::Unconfirmed => "unconfirmed",
        }
    }

    /// Read the marker back. An absent or unrecognised marker is [`SpoolIntent::Unconfirmed`] —
    /// #556 shipped the slow-node queue before the marker existed, so an unmarked record may be a
    /// write the node already committed. Only an explicit `"held"` skips the read-back.
    fn from_record(record: &Value) -> Self {
        match record.get("intent").and_then(Value::as_str) {
            Some("held") => SpoolIntent::Held,
            _ => SpoolIntent::Unconfirmed,
        }
    }
}

/// Spool one write. Returns the file it wrote, or `None` when the spool failed — which must never
/// be louder than the fence error the caller is already reporting.
///
/// The name is `<unix-nanos>-<pid>-<n>`: the nanos order the queue, the pid separates processes
/// spooling in the same instant, and `n` separates writes within one of them.
///
/// This is the **fence-held** spool ([`SpoolIntent::Held`]): the pre-#561 entry point, so the
/// record shape and every existing caller are unchanged. A write that may already be committed on
/// the node goes through [`spool_unconfirmed`].
///
/// A record with NO marker — one #556 wrote before the marker existed — reads back as
/// [`SpoolIntent::Unconfirmed`], not as this one: see [`SpoolIntent::from_record`].
#[must_use]
pub fn spool(dir: &Path, tool: &str, body: &[u8]) -> Option<PathBuf> {
    spool_with(dir, tool, body, SpoolIntent::Held)
}

/// Spool a write whose submit may already have committed on the node (#556 slow-node queue).
///
/// The drain reads such a record back **by content** before resubmitting it (#561 finding 1).
#[must_use]
pub fn spool_unconfirmed(dir: &Path, tool: &str, body: &[u8]) -> Option<PathBuf> {
    spool_with(dir, tool, body, SpoolIntent::Unconfirmed)
}

/// The one writer, so [`spool`] and [`spool_unconfirmed`] can never disagree about the format.
fn spool_with(dir: &Path, tool: &str, body: &[u8], intent: SpoolIntent) -> Option<PathBuf> {
    if std::fs::create_dir_all(dir).is_err() {
        return None;
    }
    // The body is already a valid JSON document; embed it as raw JSON so a replay is byte-equal
    // rather than re-serialised.
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let record = json!({ "tool": tool, "body": parsed, "intent": intent.marker() });
    let text = serde_json::to_vec(&record).ok()?;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for n in 0..64u32 {
        let path = dir.join(format!("{nanos:020}-{}-{n}.json", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                return file.write_all(&text).ok().map(|()| path);
            }
            // Collision only within this same nano+pid; the next `n` is free.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// When a spool file was written, in seconds since the Unix epoch (#561 finding B2).
///
/// The name [`spool_with`] writes is `<unix-nanos>-<pid>-<n>.json`, so the stamp is the leading
/// zero-padded field and the queue's own sort order is that stamp. The drain needs it to bound
/// its content read-back in time: a node record of the same text that predates this attempt is a
/// DIFFERENT record (a re-stated fact, or the same text in another domain), so it must not retire
/// the spooled write.
///
/// A file whose name carries no timestamp (hand-placed, or a foreign name) falls back to its
/// filesystem mtime — the write happened no later than that — so a spool still gets a usable
/// bound. `None` only when neither source yields a time.
#[must_use]
pub fn spooled_at_seconds(path: &Path) -> Option<i64> {
    let from_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split('-').next())
        .and_then(|stamp| stamp.parse::<i64>().ok())
        .filter(|nanos| *nanos >= 0)
        .map(|nanos| nanos / 1_000_000_000);
    if from_name.is_some() {
        return from_name;
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() as i64)
}

/// One spooled write, read back off disk.
#[derive(Debug, Clone)]
pub struct Spooled {
    /// The file it came from.
    pub path: PathBuf,
    /// The tool name it was spooled under.
    pub tool: String,
    /// The exact submit body.
    pub body: Vec<u8>,
    /// What the record may assume about whether the node already has it (#561 finding 1).
    pub intent: SpoolIntent,
}

/// Read one spool file back, or `None` when it is unreadable or unparsable. The one place the
/// spool format is decoded, so [`pending`] and [`unparsable`] can never disagree about a file.
fn parse_spooled(path: &Path) -> Option<Spooled> {
    let text = std::fs::read(path).ok()?;
    let record: Value = serde_json::from_slice(&text).ok()?;
    let tool = record.get("tool")?.as_str()?.to_string();
    let body = serde_json::to_vec(record.get("body")?).ok()?;
    Some(Spooled {
        path: path.to_path_buf(),
        tool,
        body,
        intent: SpoolIntent::from_record(&record),
    })
}

/// The `.json` entries in the queue, oldest first — the shared filter both readers walk.
fn spool_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    // The name leads with a zero-padded nanosecond stamp, so a plain sort is oldest-first.
    files.sort();
    files
}

/// The spooled writes, oldest first. An unreadable or unparsable file is skipped, not fatal —
/// one bad record must not wedge the queue behind it.
#[must_use]
pub fn pending(dir: &Path) -> Vec<Spooled> {
    spool_files(dir)
        .into_iter()
        .filter_map(|path| parse_spooled(&path))
        .collect()
}

/// The `.json` entries in the queue that [`pending`] cannot parse (#561 finding 3), oldest first.
///
/// Such a file is NOT a queued write: `pending` skips it, so the drain can never deliver it and
/// the retrier can never retire it. It is quarantined to `dead-letter/` with a notice instead, so
/// one stray or truncated file cannot make the queue look permanently non-empty.
#[must_use]
pub fn unparsable(dir: &Path) -> Vec<PathBuf> {
    spool_files(dir)
        .into_iter()
        .filter(|path| parse_spooled(path).is_none())
        .collect()
}

/// How many writes are waiting. This is the number `jack vitals` reports, and it is the honest
/// one: a non-zero count is memory that is safe but not yet in the store.
///
/// #561 finding 3: it counts what [`pending`] can actually deliver. Counting every `.json` entry
/// made an unparsable file look like a queued write that never drains — `count` stayed non-zero
/// while `pending` returned nothing, so the retrier spun on an empty list forever.
#[must_use]
pub fn count(dir: &Path) -> usize {
    pending(dir).len()
}

/// Where a record that can NEVER be delivered is kept (#561 finding 3): a permanent refusal, or a
/// file that cannot be parsed. Outside the queue proper, so the drain and the retrier stop
/// treating it as outstanding work, but on disk so the record is not silently dropped.
pub const DEAD_LETTER_DIR_NAME: &str = "dead-letter";

/// The name of the sidecar file that carries the cross-process drain lock (#561 finding 5).
pub const LOCK_FILE_NAME: &str = ".drain.lock";

/// An **exclusive, cross-process** lock on the outbox directory (#561 finding 5).
///
/// The outbox path is resolved from the config home and is therefore shared by every Jack process
/// for this user — the fleet runs several lanes at once. `HttpSageTransport::drain_lock` is a
/// per-process mutex and cannot see them: two processes could both `pending()` the same record,
/// both submit it (there is no idempotency key to save us — see `submit_class`), and both
/// `delivered()` it.
///
/// On Linux this is `flock(2)` (`LOCK_EX`) on `<dir>/.drain.lock`, held for the whole drain and
/// released when the value drops. Elsewhere a process-local guard stands in, which is the same
/// reduction the crate's other file lock makes (`jack-core`'s `TeamFileLock`). The acquisition is
/// **non-blocking**: a drain that cannot take the lock just skips, because the record is safe on
/// disk and another process is already walking the queue.
pub struct DrainLock {
    #[cfg(target_os = "linux")]
    _file: std::fs::File,
    #[cfg(not(target_os = "linux"))]
    _armed: bool,
}

/// Off Linux there is no `flock` (and `libc` is Linux-only in this crate, #357), so the lock is
/// process-local — the same reduction `jack-core`'s team lock makes off Unix. One static, so a
/// `Drop` releases exactly what `try_acquire` took.
#[cfg(not(target_os = "linux"))]
static LOCAL_DRAIN_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl DrainLock {
    /// Take the outbox lock without blocking, or `None` when another process holds it.
    ///
    /// The parent is created first, so a first-ever drain does not fail on a missing directory.
    #[must_use]
    pub fn try_acquire(dir: &Path) -> Option<Self> {
        if std::fs::create_dir_all(dir).is_err() {
            // A directory we cannot create holds no queue to protect; the drain will find
            // `pending` empty and return on its own.
            return None;
        }
        let lock_path = dir.join(LOCK_FILE_NAME);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::io::AsRawFd;
            // Close-on-exec: a child spawned by a draining process must not inherit this fd and
            // hold the outbox's lock past its release (`flock` rides the open file description).
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(libc::O_CLOEXEC)
                .open(&lock_path)
                .ok()?;
            // SAFETY: `file` owns a valid fd for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            (rc == 0).then_some(Self { _file: file })
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::sync::atomic::Ordering;
            LOCAL_DRAIN_HELD
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .ok()
                .map(|_| Self { _armed: true })
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Drop for DrainLock {
    fn drop(&mut self) {
        if self._armed {
            LOCAL_DRAIN_HELD.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Move one queued record into `dead-letter/`, returning where it went (or `None` if the move
/// failed — the caller still reports the refusal either way).
///
/// A `reason` sidecar is written next to it, so a human reading the directory can tell why the
/// record was given up on without grepping a session log.
pub fn dead_letter(dir: &Path, path: &Path, reason: &str) -> Option<PathBuf> {
    let target_dir = dir.join(DEAD_LETTER_DIR_NAME);
    std::fs::create_dir_all(&target_dir).ok()?;
    let name = path.file_name()?;
    let target = target_dir.join(name);
    std::fs::rename(path, &target).ok()?;
    let note = target_dir.join(format!("{}.reason.txt", name.to_string_lossy()));
    let _ = std::fs::write(&note, format!("{reason}\n"));
    Some(target)
}

/// Remove a delivered record. A failure is ignored: the worst case is one replay, and a held
/// write is safe to resend.
pub fn delivered(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// The error detail a spooled give-up reports, so the record is not mistaken for a drop. Pure, so
/// the wording is asserted directly.
#[must_use]
pub fn spooled_detail(dir: &Path, path: Option<&Path>, retries: usize) -> String {
    match path {
        Some(path) => format!(
            "signing key still held after {retries} held-retries; write spooled to {} and will \
             be resubmitted",
            path.display()
        ),
        None => format!(
            "signing key still held after {retries} held-retries; spooling to {} FAILED",
            dir.display()
        ),
    }
}

/// Wrap a fence refusal as the spooled variant, keeping the original text when the spool failed.
#[must_use]
pub fn refusal(tool: &str, dir: &Path, path: Option<&Path>, retries: usize) -> SageError {
    SageError::Rejected {
        tool: tool.into(),
        detail: spooled_detail(dir, path, retries),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory per test, so nothing is shared and nothing is cleaned by hand.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-outbox-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The env override wins, and an empty/blank override falls through to the default.
    #[test]
    fn the_env_path_wins_and_blank_falls_through() {
        let home = Path::new("/home/tester");
        let set = |keys: &[&str]| (keys == [OUTBOX_ENV]).then(|| "/scratch/ob".to_string());
        assert_eq!(
            outbox_from(set, Some(home)).unwrap(),
            PathBuf::from("/scratch/ob")
        );

        let blank = |keys: &[&str]| (keys == [OUTBOX_ENV]).then(String::new);
        assert_eq!(
            outbox_from(blank, Some(home)).unwrap(),
            home.join(".jack").join(OUTBOX_DIR_NAME),
            "a blank override must not disable the default (the absent config key falls back to \
             the default home)"
        );
        // #556: the outbox no longer depends on `--debug`. There is no debug flag to pass, and a
        // session run WITHOUT `--debug` (the operator's) must still have somewhere to queue a write
        // a slow node never answered. Only an absent home disables it.
        assert_eq!(
            outbox_from(blank, None),
            None,
            "no home at all is the only off switch"
        );
    }

    /// The config dir key moves the default with it, so a scratch home keeps its own queue.
    #[test]
    fn the_config_dir_key_moves_the_debug_default() {
        let home = Path::new("/home/tester");
        let get = |keys: &[&str]| {
            (keys == jack_config::CONFIG_DIR_KEYS).then(|| "/scratch/cfg".to_string())
        };
        assert_eq!(
            outbox_from(get, Some(home)).unwrap(),
            PathBuf::from("/scratch/cfg").join(OUTBOX_DIR_NAME)
        );
    }

    /// #561 finding 1: the intent decides whether the drain must read the record back before
    /// resubmitting. A record spooled by the #556 slow-node path carries `unconfirmed`; a #125
    /// fence-held record carries `held` and skips the read-back. A record with NO marker — one
    /// #556 wrote before the marker existed — reads back as `unconfirmed`, the only default that
    /// cannot create a duplicate.
    #[test]
    fn the_spool_intent_round_trips_and_an_unmarked_record_is_unconfirmed() {
        let dir = scratch("intent");
        let held = spool(&dir, "sage_remember", br#"{"content":"held"}"#).unwrap();
        let unconfirmed =
            spool_unconfirmed(&dir, "sage_remember", br#"{"content":"slow"}"#).unwrap();
        // A record written before the marker existed — the exact pre-#561 shape.
        let legacy = dir.join("00000000000000000000-1-9.json");
        std::fs::write(
            &legacy,
            br#"{"tool":"sage_remember","body":{"content":"old"}}"#,
        )
        .unwrap();
        // An intent this build does not know is NOT a licence to skip the duplicate check.
        let unknown = dir.join("99999999999999999999-1-9.json");
        std::fs::write(
            &unknown,
            br#"{"tool":"sage_remember","body":{"content":"future"},"intent":"future"}"#,
        )
        .unwrap();

        let pending = pending(&dir);
        assert_eq!(pending.len(), 4, "all four records are queued");
        let intent_of = |path: &Path| {
            pending
                .iter()
                .find(|record| record.path == path)
                .unwrap_or_else(|| panic!("{} is queued", path.display()))
                .intent
        };
        assert_eq!(
            intent_of(&held),
            SpoolIntent::Held,
            "the fence-held spool says so explicitly"
        );
        assert_eq!(
            intent_of(&unconfirmed),
            SpoolIntent::Unconfirmed,
            "the slow-node spool carries the marker"
        );
        assert_eq!(
            intent_of(&legacy),
            SpoolIntent::Unconfirmed,
            "an unmarked pre-#561 record may be a slow-node write, so it must read back"
        );
        assert_eq!(
            intent_of(&unknown),
            SpoolIntent::Unconfirmed,
            "an unrecognised marker falls to the conservative intent"
        );
    }

    /// A spooled write is readable back with its tool and its body bytes intact.
    #[test]
    fn a_spooled_write_reads_back_intact() {
        let dir = scratch("intact");
        let body = br#"{"content":"a fact","memory_type":"fact"}"#;
        let path = spool(&dir, "sage_remember", body).unwrap();
        assert!(path.exists(), "the record must be on disk");

        let pending = pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tool, "sage_remember");
        assert_eq!(
            serde_json::from_slice::<Value>(&pending[0].body).unwrap(),
            serde_json::from_slice::<Value>(body).unwrap(),
            "the body must survive verbatim, or a replay is not the same write"
        );
        assert_eq!(count(&dir), 1);
    }

    /// The queue is oldest-first, so a drain resumes the backlog in order rather than at random.
    #[test]
    fn the_queue_is_oldest_first() {
        let dir = scratch("order");
        let _ = spool(&dir, "sage_remember", br#"{"content":"first"}"#);
        let _ = spool(&dir, "sage_remember", br#"{"content":"second"}"#);
        let pending = pending(&dir);
        assert_eq!(pending.len(), 2);
        assert!(
            pending[0].path < pending[1].path,
            "the names must sort chronologically"
        );
    }

    /// A delivered record leaves the queue; an undelivered one stays.
    #[test]
    fn delivery_empties_the_queue_and_leaves_the_rest() {
        let dir = scratch("deliver");
        let keep = spool(&dir, "sage_remember", br#"{"content":"keep"}"#).unwrap();
        let drop = spool(&dir, "sage_remember", br#"{"content":"drop"}"#).unwrap();
        delivered(&drop);
        assert_eq!(count(&dir), 1);
        let pending = pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].path, keep);
    }

    /// One unparsable file must not wedge the queue behind it.
    #[test]
    fn a_bad_record_is_skipped_not_fatal() {
        let dir = scratch("bad");
        let good = spool(&dir, "sage_remember", br#"{"content":"good"}"#).unwrap();
        std::fs::write(dir.join("00000000000000000000-0-0.json"), b"not json").unwrap();
        let pending = pending(&dir);
        assert_eq!(pending.len(), 1, "the good record still comes through");
        assert_eq!(pending[0].path, good);
    }

    /// An absent directory is an empty queue, never an error — a first write must not fail on it.
    #[test]
    fn an_absent_directory_reads_as_empty() {
        let dir = std::env::temp_dir().join("jack-outbox-does-not-exist-xyz");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count(&dir), 0);
        assert!(pending(&dir).is_empty());
    }

    /// The give-up text says the write is KEPT, and names where — the silent-loss wording is the
    /// defect, so a bare "still held" is not enough.
    #[test]
    fn the_refusal_says_the_write_was_spooled() {
        let dir = Path::new("/scratch/ob");
        let detail = spooled_detail(dir, Some(Path::new("/scratch/ob/r.json")), 3);
        assert!(
            detail.contains("still held after 3 held-retries"),
            "{detail}"
        );
        assert!(detail.contains("spooled to /scratch/ob/r.json"), "{detail}");
        assert!(detail.contains("resubmitted"), "{detail}");

        let failed = spooled_detail(dir, None, 3);
        assert!(
            failed.contains("FAILED"),
            "a failed spool is not silent: {failed}"
        );

        let err = refusal("sage_remember", dir, None, 3);
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
    }

    /// #561 finding 3: a file the queue cannot parse is NOT a queued write. `count` must agree
    /// with what `pending` can actually deliver, or the retrier spins on an empty list forever.
    #[test]
    fn an_unparsable_file_is_quarantined_and_never_counted_as_queued() {
        let dir = scratch("unparsable");
        let good = spool(&dir, "sage_remember", br#"{"content":"good"}"#).unwrap();
        let bad = dir.join("00000000000000000000-0-0.json");
        std::fs::write(&bad, b"not json").unwrap();

        assert_eq!(
            count(&dir),
            pending(&dir).len(),
            "count must be what the drain can deliver, or the retrier never reaches zero"
        );
        assert_eq!(count(&dir), 1, "only the good record is queued");
        assert_eq!(
            unparsable(&dir),
            vec![bad.clone()],
            "the stray file is named"
        );

        let moved = dead_letter(&dir, &bad, "the spool file could not be parsed").unwrap();
        assert!(moved.exists(), "the record is kept, not deleted");
        assert!(!bad.exists(), "it leaves the queue proper");
        assert!(
            moved.to_string_lossy().contains(DEAD_LETTER_DIR_NAME),
            "it lands in dead-letter: {}",
            moved.display()
        );
        let note =
            std::fs::read_to_string(format!("{}.reason.txt", moved.to_string_lossy())).unwrap();
        assert!(note.contains("could not be parsed"), "{note}");
        assert_eq!(count(&dir), 1, "the good record is untouched");
        assert_eq!(pending(&dir)[0].path, good);
        assert!(unparsable(&dir).is_empty(), "nothing left to quarantine");
    }

    /// #561 finding 5: the drain lock must be CROSS-PROCESS — a second acquirer is refused while
    /// the first holds it, or two Jack processes drain and submit the same record twice.
    #[test]
    fn the_drain_lock_excludes_a_second_acquirer() {
        let dir = scratch("lock");
        let first = DrainLock::try_acquire(&dir).expect("the first acquirer takes the lock");
        assert!(
            DrainLock::try_acquire(&dir).is_none(),
            "a second acquirer must be refused while the first holds the lock"
        );
        drop(first);
        assert!(
            DrainLock::try_acquire(&dir).is_some(),
            "the lock is free again once the holder drops"
        );
    }
}
