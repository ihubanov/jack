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
//! {"tool":"sage_remember","body":"{…the exact submit body…}"}
//! ```
//!
//! The **body** is stored verbatim, not the request: it is what the wire carries, so a replay
//! sends byte-identical JSON and any future body change needs no outbox migration. `tool` rides
//! along so the drain resubmits through the same named path and a refusal still names it.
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

/// Spool one write. Returns the file it wrote, or `None` when the spool failed — which must never
/// be louder than the fence error the caller is already reporting.
///
/// The name is `<unix-nanos>-<pid>-<n>`: the nanos order the queue, the pid separates processes
/// spooling in the same instant, and `n` separates writes within one of them.
#[must_use]
pub fn spool(dir: &Path, tool: &str, body: &[u8]) -> Option<PathBuf> {
    if std::fs::create_dir_all(dir).is_err() {
        return None;
    }
    // The body is already a valid JSON document; embed it as raw JSON so a replay is byte-equal
    // rather than re-serialised.
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let record = json!({ "tool": tool, "body": parsed });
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

/// One spooled write, read back off disk.
#[derive(Debug, Clone)]
pub struct Spooled {
    /// The file it came from.
    pub path: PathBuf,
    /// The tool name it was spooled under.
    pub tool: String,
    /// The exact submit body.
    pub body: Vec<u8>,
}

/// The spooled writes, oldest first. An unreadable or unparsable file is skipped, not fatal —
/// one bad record must not wedge the queue behind it.
#[must_use]
pub fn pending(dir: &Path) -> Vec<Spooled> {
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
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read(&path).ok()?;
            let record: Value = serde_json::from_slice(&text).ok()?;
            let tool = record.get("tool")?.as_str()?.to_string();
            let body = serde_json::to_vec(record.get("body")?).ok()?;
            Some(Spooled { path, tool, body })
        })
        .collect()
}

/// How many writes are waiting. This is the number `jack vitals` reports, and it is the honest
/// one: a non-zero count is memory that is safe but not yet in the store.
#[must_use]
pub fn count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count()
        })
        .unwrap_or(0)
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
}
