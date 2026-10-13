//! # jack-tasks — the on-disk task board
//!
//! Reproduces the reference's `tasks/` **shape** (spec `docs/spec/core/task-board.md`, issue
//! #175): one directory per board entry under `<config-home>/tasks`, each holding an empty
//! `.lock` and a bare-decimal `.highwatermark` (no trailing newline). The board path is derived
//! from the **one** config-home resolver, [`jack_config::resolve_config_home`] (`JACK_CONFIG_DIR`
//! else `~/.jack`, operator ruling 1a37ce3 / #153) joined the same way `session.rs` joins
//! `projects` and `team.rs` joins `teams` — never from a second config-dir constant.
//!
//! ## Clean-room note
//!
//! The location, unit, and file **contents** are reproduced from the M0 observation
//! (`docs/spec/core/task-board.md` §1–§3): `.lock` is always 0 bytes; `.highwatermark` is one
//! ASCII decimal integer with no newline. The reference was inspected only as **on-disk
//! artefacts**; its source was never read.
//!
//! ## What is Jack's own design (the spec could not establish it)
//!
//! The spec marks the *semantics* as **not established** (§5): what the high-water mark means,
//! whether it is an allocation counter, and the locking protocol. This crate therefore states its
//! own behaviour plainly rather than claiming parity:
//!
//! - [`HIGHWATERMARK_FILE`] is treated as a monotonic allocation counter: a caller reads it,
//!   allocates `value + 1`, and writes it back ([`TaskBoard::read_highwatermark`] /
//!   [`TaskBoard::set_highwatermark`]).
//! - [`TaskLock`] takes an **advisory** exclusive lock (`flock`) on the persistent `.lock` — the
//!   shape (a persistent, empty file) is observed, but the protocol is **not**.
//!
//! The `N.json` item shape some reference directories carry (spec §4) is deliberately **not**
//! modelled: whether it belongs to this subsystem is not established.

#![deny(missing_docs)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// The board directory name, directly under the config home (spec §1).
pub const TASKS_DIR: &str = "tasks";
/// The lock file inside each board entry (spec §3) — observed to be always empty.
pub const LOCK_FILE: &str = ".lock";
/// The high-water-mark file inside each board entry (spec §2) — a bare decimal integer.
pub const HIGHWATERMARK_FILE: &str = ".highwatermark";

/// The board: `<config-home>/tasks`, holding one directory per entry.
#[derive(Debug, Clone)]
pub struct TaskBoard {
    root: PathBuf,
}

/// One board entry as seen on disk (spec §1–§3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntry {
    /// The entry's directory name (usually a UUID; may be a slug — spec §1).
    pub id: String,
    /// The parsed `.highwatermark`, or `None` when the file is absent (spec §2/§4).
    pub highwatermark: Option<u64>,
    /// Whether a `.lock` file is present (spec §3).
    pub locked: bool,
}

impl TaskBoard {
    /// Open the board under a resolved config home — `<config_home>/tasks` (spec §1).
    #[must_use]
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            root: config_home.into().join(TASKS_DIR),
        }
    }

    /// Open the board from the **one** config-home resolver: `config_dir` (Jack's
    /// `JACK_CONFIG_DIR`) if set and non-empty, else `home/.jack` — the exact rule in
    /// [`jack_config::resolve_config_home`] (#153). No second config-dir constant is introduced.
    #[must_use]
    pub fn from_resolved(config_dir: Option<&str>, home: &Path) -> Self {
        Self::new(jack_config::resolve_config_home(config_dir, home))
    }

    /// The board root, `<config-home>/tasks`.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of one entry, `<board>/<id>`.
    #[must_use]
    pub fn entry_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// The lock file of one entry, `<board>/<id>/.lock`.
    #[must_use]
    pub fn lock_path(&self, id: &str) -> PathBuf {
        self.entry_dir(id).join(LOCK_FILE)
    }

    /// The high-water-mark file of one entry, `<board>/<id>/.highwatermark`.
    #[must_use]
    pub fn highwatermark_path(&self, id: &str) -> PathBuf {
        self.entry_dir(id).join(HIGHWATERMARK_FILE)
    }

    /// List the board's entries, sorted by id. A missing board root is an **empty** board
    /// (spec §1: nothing has been written yet) — not an error.
    pub fn list(&self) -> io::Result<Vec<TaskEntry>> {
        let mut entries = Vec::new();
        let dir = match fs::read_dir(&self.root) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(entries),
            Err(err) => return Err(err),
        };
        for entry in dir {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let highwatermark = self.read_highwatermark(&id)?;
            let locked = self.lock_path(&id).is_file();
            entries.push(TaskEntry {
                id,
                highwatermark,
                locked,
            });
        }
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(entries)
    }

    /// Read and parse `.<id>/.highwatermark`. `None` when the file is absent; an
    /// [`io::ErrorKind::InvalidData`] error when it is present but not a canonical decimal
    /// (so a corrupt marker is visible, not silently treated as "no mark").
    pub fn read_highwatermark(&self, id: &str) -> io::Result<Option<u64>> {
        let path = self.highwatermark_path(id);
        let mut bytes = Vec::new();
        match File::open(&path) {
            Ok(mut file) => {
                file.read_to_end(&mut bytes)?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
        parse_highwatermark(&bytes).map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is not a canonical decimal integer: {:?}",
                    path.display(),
                    bytes
                ),
            )
        })
    }

    /// Create an entry: the directory, an empty `.lock`, and no `.highwatermark` (the reference
    /// leaves the mark unwritten until a value exists — spec §2/§4).
    pub fn create_entry(&self, id: &str) -> io::Result<TaskEntry> {
        let dir = self.entry_dir(id);
        fs::create_dir_all(&dir)?;
        // The `.lock` is empty (spec §3). create+truncate only if absent, so a concurrent
        // holder's lock file is not clobbered.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock_path(id))?;
        Ok(TaskEntry {
            id: id.to_owned(),
            highwatermark: None,
            locked: true,
        })
    }

    /// Write `.<id>/.highwatermark` as a **bare decimal integer with no trailing newline**
    /// (spec §2). Written via a temp file + rename so a reader never sees a torn value.
    pub fn set_highwatermark(&self, id: &str, value: u64) -> io::Result<()> {
        let path = self.highwatermark_path(id);
        let tmp = path.with_extension("highwatermark.tmp");
        {
            let mut file = File::create(&tmp)?;
            // `write!` of the number only: no `\n`, matching the observed byte content (§2).
            write!(file, "{value}")?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &path)
    }
}

/// Parse the exact byte content of a `.highwatermark` (spec §2): non-empty, all ASCII digits, and
/// **no leading zero** unless the value is exactly `0`. A trailing newline, sign, or whitespace
/// is rejected — the observed file has none.
#[must_use]
pub fn parse_highwatermark(bytes: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(bytes).ok()?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse::<u64>().ok()
}

/// An **advisory** exclusive lock on an entry's `.lock` (Jack's own design — the protocol is not
/// established, spec §5). Held for the guard's lifetime; released on drop.
#[derive(Debug)]
pub struct TaskLock {
    file: File,
}

impl TaskLock {
    /// Take the exclusive lock on `<board>/<id>/.lock`, creating the (empty) file if needed.
    /// Blocks until the lock is available.
    pub fn acquire(board: &TaskBoard, id: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(board.lock_path(id))?;
        flock(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }
}

impl Drop for TaskLock {
    fn drop(&mut self) {
        // Best-effort release; the process exit also drops it. LOCK_UN never fails meaningfully.
        let _ = flock(&self.file, libc::LOCK_UN);
    }
}

/// `flock(2)` on an open file descriptor. Returns an `io::Error` on failure (e.g. contention with
/// a non-blocking caller).
fn flock(file: &File, operation: libc::c_int) -> io::Result<()> {
    // SAFETY: `file` owns a valid, open fd for the call's duration; `flock` reads no memory.
    let rc = unsafe { libc::flock(file.as_raw_fd(), operation) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-tasks-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn highwatermark_parse_is_strict() {
        assert_eq!(parse_highwatermark(b"1"), Some(1));
        assert_eq!(parse_highwatermark(b"15"), Some(15));
        assert_eq!(parse_highwatermark(b"0"), Some(0));
        // A trailing newline is NOT the observed shape (§2) and must not parse.
        assert_eq!(parse_highwatermark(b"15\n"), None);
        // Leading zeros are non-canonical.
        assert_eq!(parse_highwatermark(b"007"), None);
        assert_eq!(parse_highwatermark(b""), None);
        assert_eq!(parse_highwatermark(b"-1"), None);
        assert_eq!(parse_highwatermark(b" 5"), None);
    }

    #[test]
    fn create_entry_makes_dir_and_empty_lock() {
        let home = scratch("create");
        let board = TaskBoard::new(&home);
        let entry = board.create_entry("abc").unwrap();
        assert!(board.entry_dir("abc").is_dir());
        assert_eq!(fs::metadata(board.lock_path("abc")).unwrap().len(), 0);
        assert!(!board.highwatermark_path("abc").exists());
        assert_eq!(entry.highwatermark, None);
    }

    #[test]
    fn highwatermark_round_trips_without_a_newline() {
        let home = scratch("hwm");
        let board = TaskBoard::new(&home);
        board.create_entry("e1").unwrap();
        board.set_highwatermark("e1", 15).unwrap();
        assert_eq!(board.read_highwatermark("e1").unwrap(), Some(15));
        // The on-disk bytes are exactly "15" — no newline (§2).
        assert_eq!(fs::read(board.highwatermark_path("e1")).unwrap(), b"15");
    }

    #[test]
    fn list_sorts_and_reports_absence() {
        let home = scratch("list");
        let board = TaskBoard::new(&home);
        assert!(board.list().unwrap().is_empty()); // missing root = empty board
        board.create_entry("b").unwrap();
        board.create_entry("a").unwrap();
        board.set_highwatermark("a", 3).unwrap();
        let ids: Vec<_> = board.list().unwrap().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["a".to_owned(), "b".to_owned()]);
        let a = &board.list().unwrap()[0];
        assert_eq!(a.highwatermark, Some(3));
        assert!(a.locked);
    }

    #[test]
    fn board_path_comes_from_the_one_resolver() {
        let home = Path::new("/home/u");
        // No override → the resolver's default home name, never a second constant.
        let board = TaskBoard::from_resolved(None, home);
        assert_eq!(
            board.root(),
            jack_config::resolve_config_home(None, home).join("tasks")
        );
        let board = TaskBoard::from_resolved(Some("/tmp/jackcfg"), home);
        assert_eq!(board.root(), Path::new("/tmp/jackcfg/tasks"));
    }

    #[test]
    fn lock_is_exclusive_then_reusable() {
        let home = scratch("lock");
        let board = TaskBoard::new(&home);
        board.create_entry("l").unwrap();
        {
            let _guard = TaskLock::acquire(&board, "l").unwrap();
        }
        // Released on drop — reacquiring must not deadlock.
        let _again = TaskLock::acquire(&board, "l").unwrap();
    }
}
