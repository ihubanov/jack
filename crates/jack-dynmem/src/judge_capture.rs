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

/// Append one request record to `path`, capped at [`MAX_CAPTURE_BYTES`], fail-open.
///
/// A `None` path (capture off) does no I/O at all. Parent directories are created for a path that
/// does not exist yet; any failure — an unwritable path, a serialisation error, a full disk — is
/// ignored, because a diagnostic must never affect a turn.
pub fn append(path: Option<&Path>, record: &Value) {
    let Some(path) = path else {
        return;
    };
    append_capped(path, record, MAX_CAPTURE_BYTES);
}

/// [`append`] with an explicit ceiling, so the cap is testable with a handful of bytes. The check
/// and the write run under one process-wide lock: the file is a hard ceiling, not a target.
pub(crate) fn append_capped(path: &Path, record: &Value, cap: u64) {
    let Ok(mut line) = serde_json::to_string(record) else {
        return;
    };
    line.push('\n');
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let next = current.saturating_add(line.len() as u64);
    if current >= cap || next > cap {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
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

    #[test]
    fn each_request_is_one_json_line() {
        let dir = scratch("lines");
        let path = dir.join("cap.jsonl");
        append(Some(&path), &request_record(Some(1), &body()));
        append(Some(&path), &request_record(Some(2), &body()));

        let text = std::fs::read_to_string(&path).unwrap();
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
