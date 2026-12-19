//! Debug-only **capture of every judge request** (#455).
//!
//! Jack's bundled Hunch judge moves from v1.6.2 to v2.1.0, and the bump is held until a
//! **no-regression replay** runs on *real* `judge()` requests. Nothing captured those requests, so
//! this module is the unblocker: it records the exact payload Jack sends at the transport seam,
//! one JSON object per line, so the bump can be replayed against the emitted requests instead of
//! hand-made ones.
//!
//! # What is recorded
//!
//! One JSONL line per request, in the shape the judge receives:
//!
//! ```json
//! {"id":1,"context":{…},"checks":{…},"effort":"high"}
//! ```
//!
//! * `id` — the JSON-RPC request id the library child is sent (`None` for the HTTP arm, which has
//!   no correlation id).
//! * `context` / `checks` — verbatim from the request builder.
//! * `model` / `effort` — only when the caller actually sent them. **Nothing is invented**: the
//!   record is the request body plus the id, never a verdict, a timing, or a guessed field.
//!
//! # Activation (default OFF)
//!
//! A capture file exists **iff** one of these resolves a path, in this order:
//!
//! 1. `JACK_JUDGE_CAPTURE` set to a non-empty path — that exact path wins, debug or not.
//! 2. `--debug` on and no env path — `~/.jack/debug/judge-capture.jsonl` (the config home,
//!    honouring `JACK_CONFIG_DIR`, so a scratch home keeps the capture beside its own debug log).
//! 3. Otherwise — no path, no file, no I/O.
//!
//! # The size cap (never unbounded)
//!
//! A capture file can carry session content, so it must not grow without bound. Every append is
//! refused once [`MAX_CAPTURE_BYTES`] (5 MiB) would be exceeded: the file is a **fixed prefix** of
//! the session's requests and is never truncated or rotated. A single line larger than the whole
//! cap is likewise dropped, so the bound is a hard ceiling on the file, not merely on how many
//! lines it holds. The cap is documented here and in [`append`].
//!
//! # Local only
//!
//! The file holds session text. It is a **debug artifact**: never shipped in an installed bundle,
//! never committed (its default location is outside the tree, and the repo ignores the file name),
//! and no test fixture embeds captured content. Every I/O error is swallowed (fail-open), exactly
//! like [`crate::debug::emit`]: a capture must never affect a turn.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value};

/// The capture file written when `--debug` is on and `JACK_JUDGE_CAPTURE` names no path.
pub const CAPTURE_FILE_NAME: &str = "judge-capture.jsonl";

/// The hard size ceiling for one capture file: 5 MiB. Once the next element would cross it,
/// appends are refused, so the file can never grow unbounded.
pub const MAX_CAPTURE_BYTES: u64 = 5 * 1024 * 1024;

/// Serialises the size check and the append so two judge sites cannot race past the cap or
/// interleave a line. The library child already serialises calls; this also covers the HTTP arm
/// and more than one transport in one process.
static APPEND_LOCK: Mutex<()> = Mutex::new(());

/// Resolve the capture path **purely** — the testable core of [`capture_path`].
///
/// `debug` says whether the session's `--debug` sink exists; `get` is an env getter shaped like
/// [`jack_config::env_first_set`] (first non-empty key wins); `home` is the user's home directory.
/// The precedence is the module contract: a non-empty `JACK_JUDGE_CAPTURE` always wins; the
/// debug default needs a home and a debug session.
#[must_use]
pub fn capture_path_from(
    debug: bool,
    get: impl Fn(&[&str]) -> Option<String>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = get(jack_config::JUDGE_CAPTURE_KEYS)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path));
    }
    if !debug {
        return None;
    }
    let home = home?;
    let config_home =
        jack_config::resolve_config_home(get(jack_config::CONFIG_DIR_KEYS).as_deref(), home);
    Some(config_home.join("debug").join(CAPTURE_FILE_NAME))
}

/// Resolve the capture path from the process environment. `debug` is whether the session's debug
/// sink exists (`--debug` / `--debug-file`).
#[must_use]
pub fn capture_path(debug: bool) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    capture_path_from(debug, jack_config::env_first_set, home.as_deref())
}

/// Build the captured record from a request body (the library child's `params`, or the HTTP
/// body), adding the JSON-RPC `id` only when the transport has one. The body is copied verbatim:
/// no field is added, renamed, or dropped.
#[must_use]
pub fn request_record(id: Option<u64>, body: &Map<String, Value>) -> Value {
    let mut record = body.clone();
    if let Some(id) = id {
        record.insert("id".to_string(), Value::from(id));
    }
    Value::Object(record)
}

/// Queue one request record for the background writer, fail-open.
///
/// A `None` path (capture off) does no I/O at all. Parent directories are created for a path that
/// does not exist yet; any failure — an unwritable path, a full disk, a queue that is full — is
/// ignored, because a diagnostic must never affect a turn.
///
/// The record is **handed to another thread**, not written here: see [`capture_writer`].
pub fn append(path: Option<&Path>, record: &Value) {
    let Some(path) = path else {
        return;
    };
    // `try_send`, never `send`: when the writer is parked on a bad path the queue fills and this
    // record is dropped. A capture record is worth losing; a turn is not.
    if capture_writer()
        .try_send((path.to_path_buf(), record.clone()))
        .is_ok()
    {
        #[cfg(test)]
        CAPTURE_QUEUED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Test-only counters behind [`flush`]: records handed to the writer, and records the writer has
/// finished with. `WRITTEN` is bumped only after the write completes, so a reader that waits for it
/// sees a complete line.
#[cfg(test)]
static CAPTURE_QUEUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static CAPTURE_WRITTEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Block until every record handed to the writer so far has been written (or 5 s elapse, so a
/// genuinely wedged writer fails a test instead of hanging it).
///
/// Needed because [`append`] is a handoff: a test that reads the capture file right after calling it
/// would race the writer thread. Test-only — production code never waits on the capture.
#[cfg(test)]
pub(crate) fn flush() {
    use std::sync::atomic::Ordering;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while CAPTURE_WRITTEN.load(Ordering::Relaxed) < CAPTURE_QUEUED.load(Ordering::Relaxed) {
        if std::time::Instant::now() > deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// How many records may be waiting for the background writer before new ones are dropped. The
/// capture is a diagnostic, so a full queue drops rather than grows without bound.
const CAPTURE_QUEUE: usize = 64;

/// The one background writer thread and its queue.
///
/// #566 — why the write cannot happen on the caller's thread. [`append`] is **blocking file I/O**
/// and [`crate::judge::judge_yes_no`] is `async`, so calling it from inside that future put a
/// blocking syscall on the async runtime. A task parked in a syscall never polls, so *nothing* on
/// that runtime advances: the judge's reply sits unread in the socket and no tokio timer can fire —
/// the reported pair of symptoms from one cause. Measured directly on the fleet host: with
/// `JACK_JUDGE_CAPTURE` pointed at a FIFO (so `open(2)` blocks with no reader) the caller hung for
/// the full 10 s watchdog. Moving the write to `spawn_blocking` with a `tokio::time::timeout` did
/// **not** rescue it — the caller was still parked when the watchdog fired, because the timer also
/// needs the runtime to be driven.
///
/// So the caller hands the record to this dedicated OS thread and never waits: [`append`] only
/// copies it into a bounded queue. A capture must never affect a turn — not its latency, not its
/// success — and the writer may block on a bad path while every judge call proceeds.
fn capture_writer() -> &'static std::sync::mpsc::SyncSender<(PathBuf, Value)> {
    static WRITER: std::sync::OnceLock<std::sync::mpsc::SyncSender<(PathBuf, Value)>> =
        std::sync::OnceLock::new();
    WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, Value)>(CAPTURE_QUEUE);
        let _ = std::thread::Builder::new()
            .name("jack-judge-capture".to_string())
            .spawn(move || {
                // A path that blocks (FIFO, hung mount) parks THIS thread alone; the queue then
                // fills and later records are dropped by `try_send`.
                for (path, record) in rx {
                    append_capped(&path, &record, MAX_CAPTURE_BYTES);
                    // Bumped only AFTER the write completes, so `flush` implies a complete line.
                    #[cfg(test)]
                    CAPTURE_WRITTEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
        tx
    })
}

/// [`append`] with an explicit ceiling, so the cap is testable with a handful of bytes.
///
/// This runs on the background writer thread ([`capture_writer`]), never on a caller's thread, so
/// the blocking `open`/`write` here cannot stall a turn.
pub(crate) fn append_capped(path: &Path, record: &Value, cap: u64) {
    let Ok(mut line) = serde_json::to_string(record) else {
        return;
    };
    line.push('\n');
    // Reject anything that cannot fit BEFORE opening: `open` would otherwise create an empty file
    // for a record that is then dropped, and "never written past the cap" would become "written as
    // an empty file".
    let current = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let next = current.saturating_add(line.len() as u64);
    if current >= cap || next > cap {
        return;
    }
    if let Some(parent) = path.parent() {
        // #386: the capture lives under `<config-home>/debug`, so the directory is created through
        // the ONE choke point — this call may be what first creates the config home itself.
        let _ = jack_config::create_private_dir_all(parent);
    }
    // `open` is the call that can BLOCK — a FIFO with no reader parks here indefinitely, and so
    // does a hung network mount. It is safe to block here only because this is the writer thread.
    let Ok(mut file) = jack_config::open_private_append(path) else {
        return;
    };
    // In production only the writer thread reaches this, so the lock is not load-bearing for the
    // cap; it is kept because unit tests call `append_capped` directly and could otherwise
    // interleave with a queued record for the same path.
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = file.write_all(line.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "jack-judge-capture-{tag}-{}-{n}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn body() -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("context".into(), json!({ "turn": "build the table" }));
        map.insert("checks".into(), json!({ "pin": { "kind": "yesno" } }));
        map
    }

    #[test]
    fn capture_is_off_by_default() {
        let home = Path::new("/home/u");
        // No env path, no --debug: no file, no I/O.
        assert_eq!(capture_path_from(false, |_| None, Some(home)), None);
        // A blank env value is unset, not a path named "".
        let blank = |keys: &[&str]| (keys == jack_config::JUDGE_CAPTURE_KEYS).then(String::new);
        assert_eq!(capture_path_from(false, blank, Some(home)), None);
    }

    #[test]
    fn the_env_path_wins_over_the_debug_default() {
        let home = Path::new("/home/u");
        let env = |keys: &[&str]| {
            (keys == jack_config::JUDGE_CAPTURE_KEYS).then(|| "/tmp/judge-cap.jsonl".to_string())
        };
        // Set AND --debug: the explicit path wins.
        assert_eq!(
            capture_path_from(true, env, Some(home)),
            Some(PathBuf::from("/tmp/judge-cap.jsonl"))
        );
        // Set without --debug: still active, because the env path itself is the opt-in.
        assert_eq!(
            capture_path_from(false, env, Some(home)),
            Some(PathBuf::from("/tmp/judge-cap.jsonl"))
        );
    }

    #[test]
    fn debug_defaults_under_the_config_home() {
        let home = Path::new("/home/u");
        assert_eq!(
            capture_path_from(true, |_| None, Some(home)),
            Some(PathBuf::from("/home/u/.jack/debug/judge-capture.jsonl")),
            "the debug default lives under the config home"
        );
        // A named config home moves the default with it, like every other Jack debug file.
        let cfg = |keys: &[&str]| {
            (keys == jack_config::CONFIG_DIR_KEYS).then(|| "/scratch/cfg".to_string())
        };
        assert_eq!(
            capture_path_from(true, cfg, Some(home)),
            Some(PathBuf::from("/scratch/cfg/debug/judge-capture.jsonl"))
        );
        // With no home there is no default path to name.
        assert_eq!(capture_path_from(true, |_| None, None), None);
    }

    #[test]
    fn a_record_is_the_request_body_plus_an_id_when_given() {
        let with_id = request_record(Some(7), &body());
        assert_eq!(with_id["id"], 7);
        assert_eq!(with_id["context"]["turn"], "build the table");
        assert_eq!(with_id["checks"]["pin"]["kind"], "yesno");

        let without_id = request_record(None, &body());
        assert!(
            without_id.get("id").is_none(),
            "the HTTP arm has no correlation id; one is not invented"
        );
        assert_eq!(without_id["context"]["turn"], "build the table");
    }

    /// Wait (briefly) for `path` to hold `want` lines. The write is handed to the background writer
    /// thread, so a read immediately after [`append`] would otherwise race it — the wait is on the
    /// handoff being *processed*, not on a fixed sleep.
    fn wait_for_lines(path: &Path, want: usize) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.lines().count() >= want || std::time::Instant::now() > deadline {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn each_request_is_one_json_line() {
        let dir = scratch("lines");
        let path = dir.join("cap.jsonl");
        append(Some(&path), &request_record(Some(1), &body()));
        append(Some(&path), &request_record(Some(2), &body()));

        let text = wait_for_lines(&path, 2);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "one line per request, append mode: {text:?}"
        );
        for (n, line) in lines.iter().enumerate() {
            let value: Value = serde_json::from_str(line).expect("each line parses");
            assert_eq!(value["id"], (n + 1) as u64);
            assert_eq!(value["context"]["turn"], "build the table");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_capture_stops_at_the_size_cap() {
        let dir = scratch("cap");
        let path = dir.join("cap.jsonl");
        let cap = 200;
        // Each line is far smaller than the cap, so several fit and then the bound binds.
        for id in 0..100 {
            append_capped(&path, &request_record(Some(id), &body()), cap);
        }
        let first = std::fs::metadata(&path).unwrap().len();
        assert!(
            first <= cap,
            "the file never exceeds the cap: {first} <= {cap}"
        );

        // Once the cap is reached further requests are refused: the file stays a fixed prefix.
        for id in 100..200 {
            append_capped(&path, &request_record(Some(id), &body()), cap);
        }
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            first,
            "the cap refuses later appends instead of growing the file"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.lines().count() > 1,
            "the cap is a prefix, not a single refused line: {text:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_single_line_larger_than_the_cap_is_dropped() {
        let dir = scratch("oversized");
        let path = dir.join("cap.jsonl");
        let mut huge = body();
        huge.insert("context".into(), json!({ "turn": "x".repeat(400) }));
        append_capped(&path, &request_record(Some(1), &huge), 100);
        assert!(
            !path.exists(),
            "an element that cannot fit inside the cap is dropped, never written past it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_off_does_no_io() {
        // `None` is capture off: no path, no file, no panic.
        append(None, &request_record(Some(1), &body()));
    }
}
