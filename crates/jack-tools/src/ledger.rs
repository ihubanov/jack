//! The session **read-ledger** — which files have been `Read` (issue #41) and which files this
//! session's own tools **wrote** (#680).
//!
//! `Edit` and `Write` refuse to touch a file that has not been `Read` this session
//! (`docs/spec/tools/edit-write.md` §1). `ToolContext` carries no session state and tools are
//! reached through `&self`, so the ledger is a shared handle threaded into the filesystem
//! tools by [`default_set`](crate::default_set).
//!
//! ## The written half (#680)
//!
//! `Read`'s scope gate refuses a path outside the workspace root and every `--add-dir` root. The
//! motivating failure is self-inflicted: a session runs `mkdir -p /tmp/frames` and an image loop
//! writing `f%03d.png` through `Bash`, then cannot `Read` a frame back — the file it just produced
//! is outside the boundary. So the same handle also records paths this session's tools created,
//! and `Read`/`Grep` admit those **regardless of the switch**
//! ([`OUTSIDE_READ_ENV`](crate::outside_read::OUTSIDE_READ_ENV)), because a session reading its own
//! artifact is not the boundary this gate exists to defend.
//!
//! The written paths live in their own set ([`CreatedPaths`]), never in the read ledger: a read is
//! not a creation, and merging the two would make the "this session made it" claim vacuous.
//!
//! The set is bounded two ways, and by construction rather than by a cap that could silently drop
//! the path a caller needs. A `Write`/`Edit`/`NotebookEdit` contributes exactly one absolute path.
//! A `Bash` call contributes any **absolute** path the command names that now EXISTS — a bounded
//! lexical scan that deliberately refuses to parse a shell, so a variable, a pattern or a range
//! (`f%03d.png`, `*.png`) contributes nothing. The frame-loop case is served by the recorded
//! DIRECTORY instead: `mkdir -p /tmp/frames` records `/tmp/frames`, and a recorded directory admits
//! everything under it ([`created`]). What the scan misses costs a read that still needs the
//! switch; what it never does is admit a path the command did not create.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A shared, mutable set of file paths that have been `Read` this session.
pub type ReadLedger = Arc<Mutex<HashSet<PathBuf>>>;

/// A fresh, empty ledger.
#[must_use]
pub fn new_ledger() -> ReadLedger {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Record `path` as read. A poisoned lock is recovered (the set is trivial).
///
/// Both sides canonicalise, exactly as [`record_created`]/[`created`] do for the written set
/// (#780). Without it the key is the SPELLING a caller happened to hold: a read through a
/// symlinked scratch directory and an edit through the resolved one were two different keys, and
/// the edit was refused for a file the session had just read. A path that cannot be canonicalised
/// (it was deleted between the read and the check) is stored in its textual form, which is also
/// what [`has`] falls back to.
pub fn record(ledger: &ReadLedger, path: &std::path::Path) {
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key);
}

/// Whether `path` has been read this session.
///
/// Matches on either the canonical form or the textual one, so the answer does not depend on
/// which spelling the read and the check happened to use (#780).
#[must_use]
pub fn has(ledger: &ReadLedger, path: &std::path::Path) -> bool {
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    guard.contains(path) || guard.contains(&target)
}

/// The paths recorded in `ledger`, sorted, for a refusal's self-diagnosing `--debug` line (#780).
///
/// Sorted so two runs of the same session produce comparable evidence, and read under the same
/// lock as [`has`] so a concurrent `Read` cannot tear the snapshot.
#[must_use]
pub fn recorded(ledger: &ReadLedger) -> Vec<PathBuf> {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<PathBuf> = guard.iter().cloned().collect();
    out.sort();
    out
}

/// A shared, mutable set of paths this session's own tools WROTE (#680).
///
/// Deliberately a **separate** set from [`ReadLedger`], not a second meaning for it. A `Read`
/// records the path it read so a later `Edit` may proceed; folding that into the written set would
/// make every file the session ever read count as self-created, which is the very claim this set
/// exists to make honestly — and, because `ExitWorktree` narrows `allowed_roots`, a read recorded
/// under a wider scope would stay admitted after the scope shrank.
pub type CreatedPaths = Arc<Mutex<HashSet<PathBuf>>>;

/// A fresh, empty created-path set.
#[must_use]
pub fn new_created() -> CreatedPaths {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Record `paths` as written by this session's own tools (#680).
///
/// **Only paths that EXIST are recorded**, and that is what keeps the record honest rather than
/// merely permissive: the caller passes the paths a command named, and a name that names nothing
/// is not licensed by this call.
///
/// **A recorded directory admits everything under it**, so the motivating case stays bounded. The
/// corpus failure is `mkdir -p /tmp/frames` followed by an OpenCV loop writing `f%03d.png`: the
/// loop names no concrete path any lexical scan could recover, but it names one directory, and the
/// directory is what the session made. Accepting descendants is also what stops the set growing
/// per frame — a thousand frames collapse onto the one entry that is already there.
///
/// Returns how many paths were newly added, so a caller (and a test) can tell a productive scan
/// from a vacuous one instead of asserting on a set that was always empty.
pub fn record_created(created: &CreatedPaths, paths: &[PathBuf]) -> usize {
    let mut guard = created.lock().unwrap_or_else(|e| e.into_inner());
    // The "already covered by a recorded directory" test reads the set while the insert below
    // writes it, so the two stay separate steps: one immutable scan to decide, then the insert.
    // Folding them into a single iterator chain is what the borrow checker refused.
    let mut added = 0;
    for raw in paths.iter().filter(|p| p.exists()) {
        let path = raw.canonicalize().unwrap_or_else(|_| raw.to_path_buf());
        if guard
            .iter()
            .any(|seen| path != *seen && path.starts_with(seen))
        {
            continue;
        }
        if guard.insert(path) {
            added += 1;
        }
    }
    added
}

/// Whether `path` is one this session's own tools wrote — see [`record_created`].
///
/// Both sides are canonicalised where they can be, because a command's absolutisation and a later
/// `Read` must agree about `/tmp/x` and `/private/tmp/x` (macOS) or a symlinked scratch directory.
/// A path that cannot be canonicalised (it was deleted, or it does not exist yet) falls back to the
/// textual form, which is the form [`record_created`] stored.
#[must_use]
pub fn created(created: &CreatedPaths, path: &std::path::Path) -> bool {
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let guard = created.lock().unwrap_or_else(|e| e.into_inner());
    guard.contains(path)
        || guard.contains(&target)
        || guard.iter().any(|seen| {
            target.starts_with(seen) || seen.canonicalize().is_ok_and(|c| target.starts_with(c))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory this test owns.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-780-ledger-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// #780: the key is the FILE, not the spelling. A read through a symlinked directory licenses
    /// a check through the real one and the reverse — the two sides canonicalise together.
    #[test]
    fn a_read_is_matched_across_a_symlinked_directory() {
        let real = scratch("real");
        let file = real.join("f.md");
        std::fs::write(&file, b"x").expect("write");
        let link_parent = scratch("link");
        let link = link_parent.join("via-link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let ledger = new_ledger();
        record(&ledger, &link.join("f.md"));
        assert!(
            has(&ledger, &file),
            "the real spelling must match a linked read"
        );

        let ledger = new_ledger();
        record(&ledger, &file);
        assert!(
            has(&ledger, &link.join("f.md")),
            "the linked spelling must match a real read"
        );

        let _ = std::fs::remove_dir_all(real);
        let _ = std::fs::remove_dir_all(link_parent);
    }

    /// The tightening must not have become "everything matches": an unread file stays unread.
    #[test]
    fn an_unread_file_does_not_match() {
        let dir = scratch("unread");
        let read_file = dir.join("read.md");
        let other = dir.join("other.md");
        std::fs::write(&read_file, b"x").expect("write");
        std::fs::write(&other, b"x").expect("write");

        let ledger = new_ledger();
        record(&ledger, &read_file);
        assert!(has(&ledger, &read_file));
        assert!(!has(&ledger, &other));

        let _ = std::fs::remove_dir_all(dir);
    }

    /// The refusal line's snapshot is sorted and holds exactly what was recorded (#780).
    #[test]
    fn the_recorded_snapshot_is_sorted_and_complete() {
        let dir = scratch("snapshot");
        let ledger = new_ledger();
        for name in ["c.md", "a.md", "b.md"] {
            let path = dir.join(name);
            std::fs::write(&path, b"x").expect("write");
            record(&ledger, &path);
        }
        let snapshot = recorded(&ledger);
        assert_eq!(snapshot.len(), 3);
        let mut sorted = snapshot.clone();
        sorted.sort();
        assert_eq!(snapshot, sorted, "the snapshot must be sorted");
        let _ = std::fs::remove_dir_all(dir);
    }
}
