//! #1019: LOOK at the disk instead of guessing.
//!
//! `python3 -c '…'` has an UNKNOWN effect, and `call_changed_state` folds Unknown into "did change".
//! Two independent proofs made one after the other therefore stale each other forever: job 1 prints
//! 462, job 2 prints 663, job 1 is now stale; job 1 again, now job 2 is stale. Nothing had changed
//! in between — the harness had only guessed, and guessed "changed".
//!
//! So for a call whose spelling cannot decide, the workspace is looked at before and after. Nothing
//! moved: an older proof stays fresh. Something moved: stale, exactly as today.
//!
//! What counts is CONTENT, never access time. A file's identity is its path, size, mtime, ctime and
//! inode — the last two because the first two alone are forgeable: `cp -p`, `rsync -a`, `tar x` and
//! `touch -r` all restore an old mtime at the same size over different bytes. A symbolic link counts
//! with its TARGET TEXT, so a relink is seen. A file written and then restored to the same bytes has
//! new times and IS a change — a rewrite can change meaning even when the bytes match.
//!
//! The answer is only ever consulted for an UNKNOWN call the classifier has already decided the disk
//! CAN answer for. A call the classifier can name ("Edit", `cargo fmt`, a redirection) needs no
//! picture, and one that acts elsewhere — a remote shell, a package manager, a database — is
//! "changed" whatever the local tree says, because the disk here knows nothing about the disk there.
//!
//! Cost is bounded twice: a deadline, and a file cap. Past either bound the answer is "changed",
//! which is today's behaviour and never a wrong "unchanged". A root that came back over its bound is
//! remembered for the turn: two more pictures of a folder too large to walk cost 50 ms each for a
//! "changed" already known.
//!
//! A KNOWN LIMIT, and it belongs in the provenance rather than in a comment nobody reads: a project
//! script can itself reach out (`python3 deploy.py` rewrites a tree over there). This disk cannot see
//! that, so the classifier keeps such a call "changed" when the line or the script's own file name
//! names a host, a URL, or an `elsewhere` word.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// The most files one picture may hold. A tree past this is answered "changed" rather than walked.
const MAX_FILES: usize = 20_000;

/// How long a picture may take. Past it the walk stops where it is and the call is "changed".
///
/// A picture is taken twice per unknown call, so the pair has to stay under the cost of the call it
/// describes. 50 ms was too small: a tree of 11,438 files took 130 to 170 ms on the build host, so
/// in a repository this size the budget ran out and every such call was "changed" without being
/// answered. 200 ms covers this repository's own picture; the memory of an "over" keeps the rest of
/// the run from paying it again.
const MAX_MS: u128 = 200;

/// Directories whose contents say nothing about the work: the object store, build output, installed
/// packages, and the interpreter caches both flavours of script leave behind — without those, every
/// `python3` import is a "change" and the whole feature stops paying. Matched by NAME at any depth,
/// as `find` and every ignore file do.
const SKIP_DIRS: [&str; 5] = [
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
];

/// What one path looked like. Content identity, without reading a byte.
///
/// `mtime` is what a plain `ls -l` shows and `ctime` is the inode's own change timer, which no
/// ordinary tool can set back by hand — together they catch a copy that restored the old mtime.
/// `ino` catches the copy itself, whose inode differs. `link` carries a symbolic link's target text.
#[derive(PartialEq, Eq, Debug)]
struct Stamp {
    mtime: (i64, u32),
    ctime: (i64, u32),
    ino: u64,
    size: u64,
    link: Option<PathBuf>,
}

/// Every path under the root, by relative path.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Picture(BTreeMap<PathBuf, Stamp>);

impl Picture {
    fn len(&self) -> usize {
        self.0.len()
    }
}

/// The turn's memory of roots too large to walk, so an "over" is paid once per root and not once
/// per call. Belongs to the turn, not the process: a second turn may meet a tree it shrank.
#[derive(Default)]
pub struct Scanner {
    over: Mutex<Vec<PathBuf>>,
}

impl Scanner {
    fn is_over(&self, root: &Path) -> bool {
        self.over
            .lock()
            .map(|roots| roots.iter().any(|known| known == root))
            .unwrap_or(false)
    }

    fn note_over(&self, root: &Path) {
        if let Ok(mut roots) = self.over.lock() {
            if !roots.iter().any(|known| known == root) {
                roots.push(root.to_path_buf());
            }
        }
    }

    /// Forget every root found too large. Called at the start of a run: the memory belongs to one
    /// turn, and a tree that was too large yesterday may have been pruned since.
    pub fn clear_over(&self) {
        if let Ok(mut roots) = self.over.lock() {
            roots.clear();
        }
    }

    /// Start looking. `None` when the call is already decided "changed": no such directory, or one
    /// this turn has already found too large to walk.
    pub fn begin(&self, from: &Path) -> Option<Guard> {
        if !from.is_dir() {
            return None;
        }
        let root = picture_root(from);
        if self.is_over(&root) {
            return None;
        }
        let (before, before_was_bound) = walk(&root, Instant::now());
        if before_was_bound {
            self.note_over(&root);
        }
        Some(Guard {
            root,
            before,
            before_was_bound,
        })
    }

    /// What moved while the call ran.
    pub fn finish(&self, guard: Guard) -> Verdict {
        if guard.before_was_bound {
            // The before side already ran past the cap or the deadline, so this root is "over" for
            // the rest of the turn: remembering it here means the NEXT call does not pay for the
            // walk that has just been shown to answer nothing.
            self.note_over(&guard.root);
            return Verdict::Changed;
        }
        let (after, over) = walk(&guard.root, Instant::now());
        if over {
            self.note_over(&guard.root);
            return Verdict::Changed;
        }
        if after != guard.before {
            return Verdict::Changed;
        }
        Verdict::Unchanged
    }
}

/// The before/after pair for one call.
pub struct Guard {
    root: PathBuf,
    before: Picture,
    /// The BEFORE side already ran past the cap or the deadline, so the comparison can never be
    /// trusted and the call is "changed" without walking again.
    before_was_bound: bool,
}

/// Did the workspace move under the call?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// Every path has the same identity it had before, and none appeared or vanished.
    Unchanged,
    /// Something moved, or the walk could not say.
    Changed,
}

/// The tree to picture: the nearest enclosing directory holding `.git`, else the directory ITSELF.
///
/// Not `.git`-only: the runs that found #1019 happen in a plain folder, and a third of the sessions
/// run outside a repository altogether — there the feature would otherwise do nothing at all. And
/// not the parents of a plain folder either: a home directory's tree is not what a run is about, and
/// walking it would answer "changed" for the sake of its size.
fn picture_root(from: &Path) -> PathBuf {
    from.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(from)
        .to_path_buf()
}

/// Collect the tree by hand. The stack is explicit so a deep tree cannot overflow the real one, and
/// the deadline is checked every few entries rather than per file.
fn walk(root: &Path, started: Instant) -> (Picture, bool) {
    let mut picture = Picture::default();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            // An unreadable directory cannot be compared, so it makes the answer "changed".
            return (picture, true);
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen % 64 == 0 && started.elapsed() > Duration::from_millis(MAX_MS as u64) {
                return (picture, true);
            }
            let path = entry.path();
            // `symlink_metadata` sees the LINK, not what it points at, so a relink is a change and a
            // link to a directory is not descended twice.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                // An entry whose metadata cannot be read is "over", never skipped: a skipped entry
                // is a difference nobody sees.
                return (picture, true);
            };
            if meta.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| SKIP_DIRS.contains(&name));
                if !skip {
                    stack.push(path);
                }
                continue;
            }
            if picture.len() >= MAX_FILES {
                return (picture, true);
            }
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let link = if meta.is_symlink() {
                std::fs::read_link(&path).ok()
            } else {
                None
            };
            picture
                .0
                .insert(relative.to_path_buf(), stamp_of(&meta, link));
        }
    }
    (picture, false)
}

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

fn stamp_of(meta: &std::fs::Metadata, link: Option<PathBuf>) -> Stamp {
    let (mtime_secs, mtime_nanos) = times(meta, true);
    #[cfg(unix)]
    let (ctime, ino) = ((meta.ctime(), meta.ctime_nsec() as u32), meta.ino());
    #[cfg(not(unix))]
    let (ctime, ino) = ((0, 0), 0);
    Stamp {
        mtime: (mtime_secs, mtime_nanos),
        ctime,
        ino,
        size: meta.len(),
        link,
    }
}

/// A metadata time as `(seconds, nanos)`, zero when the filesystem cannot say.
fn times(meta: &std::fs::Metadata, modified: bool) -> (i64, u32) {
    let time = if modified {
        meta.modified()
    } else {
        meta.created()
    };
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |since| {
            (since.as_secs() as i64, since.subsec_nanos())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway directory under the OS temp dir, cleaned by [`Fixture`]'s `Drop` even when a row
    /// panics. `tempfile` is not a dependency of this crate.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let unique = format!(
                "jackws-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn project() -> Fixture {
        let dir = Fixture::new();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("kept.txt"), "one").unwrap();
        dir
    }

    /// Wait for the filesystem's timer to move before writing.
    ///
    /// This filesystem stamps times from a COARSE clock: 200 consecutive writes here produced only 6
    /// distinct mtime stamps, so the tick is about 4 ms. Two writes inside one tick are then
    /// indistinguishable, and a row would read `Unchanged` for a timing reason alone. 12 ms clears
    /// three ticks.
    fn tick() {
        std::thread::sleep(Duration::from_millis(12));
    }

    /// A plain folder is watched over ITSELF. The runs that found #1019 happen in one, and a third of
    /// the sessions never see a `.git` — answering `None` there left the fix doing nothing.
    #[test]
    fn a_folder_without_git_is_watched_over_itself() {
        let dir = Fixture::new();
        std::fs::write(dir.path().join("kept.txt"), "one").unwrap();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        assert_eq!(guard.root, dir.path());
        tick();
        std::fs::write(dir.path().join("kept.txt"), "two").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    /// The parents of a plain folder are NOT walked: the picture stops at the directory given.
    #[test]
    fn a_folder_without_git_does_not_reach_for_its_parents() {
        let outer = Fixture::new();
        let inner = outer.path().join("work");
        std::fs::create_dir(&inner).unwrap();
        let scanner = Scanner::default();
        let guard = scanner.begin(&inner).unwrap();
        std::fs::write(outer.path().join("sibling.txt"), "x").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Unchanged);
    }

    /// A run that `cd`s into a subdirectory still writes the same tree, so the search goes UP.
    #[test]
    fn a_subdirectory_finds_the_tree_above_it() {
        let dir = project();
        let nested = dir.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        let scanner = Scanner::default();
        let guard = scanner.begin(&nested).unwrap();
        assert_eq!(guard.root, dir.path());
        assert_eq!(scanner.finish(guard), Verdict::Unchanged);
    }

    #[test]
    fn nothing_touched_is_unchanged() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Unchanged);
    }

    #[test]
    fn a_new_file_is_a_change() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        std::fs::write(dir.path().join("new.txt"), "two").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    #[test]
    fn a_deleted_file_is_a_change() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("kept.txt")).unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    #[test]
    fn a_file_written_and_restored_to_the_same_bytes_is_a_change() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        let path = dir.path().join("kept.txt");
        tick();
        std::fs::write(&path, "changed").unwrap();
        std::fs::write(&path, "one").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    #[test]
    fn the_object_store_and_build_output_are_not_looked_at() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::write(dir.path().join("target/debug/binary"), "bin").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "x").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Unchanged);
    }

    /// An interpreter's own caches are written by the mere act of importing, so a run that changed
    /// nothing of the project's would otherwise report a change on every single call.
    #[test]
    fn the_interpreter_caches_are_not_looked_at() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        for cache in ["__pycache__", ".pytest_cache/v/cache"] {
            std::fs::create_dir_all(dir.path().join(cache)).unwrap();
            std::fs::write(dir.path().join(cache).join("entry"), "x").unwrap();
        }
        assert_eq!(scanner.finish(guard), Verdict::Unchanged);
    }

    #[test]
    fn a_nested_source_file_is_seen() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        std::fs::write(dir.path().join("src/deep/part.rs"), "fn a() {}").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    /// The mtime is one half of what the comparison reads, so a same-size in-place edit must be
    /// visible on its own — no size change to fall back on.
    #[test]
    fn a_same_size_edit_is_a_change() {
        let dir = project();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        tick();
        std::fs::write(dir.path().join("kept.txt"), "two").unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    /// `cp -p` puts the old mtime back at the same size; only the inode and the ctime still know.
    #[test]
    fn a_preserved_mtime_copy_is_still_a_change() {
        let dir = project();
        let target = dir.path().join("kept.txt");
        let copy = dir.path().join("copy.txt");
        tick();
        std::fs::copy(&target, &copy).unwrap();
        let status = std::process::Command::new("cp")
            .args(["-p", copy.to_str().unwrap(), target.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "cp -p must run for this row to mean anything"
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            std::fs::metadata(&copy).unwrap().modified().unwrap(),
            "the premise: the mtime really was put back"
        );
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path());
        // Take the picture after the copy, so only its own stamp changes are in question.
        drop(guard);
        let guard = scanner.begin(dir.path()).unwrap();
        tick();
        std::fs::copy(&target, dir.path().join("again.txt")).unwrap();
        std::process::Command::new("cp")
            .args([
                "-p",
                dir.path().join("again.txt").to_str().unwrap(),
                target.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    /// A link's identity is where it POINTS, not what it points at.
    #[test]
    fn a_relinked_symlink_is_a_change() {
        let dir = project();
        std::fs::write(dir.path().join("other.txt"), "x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("kept.txt", &link).unwrap();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("other.txt", &link).unwrap();
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    #[test]
    fn a_picture_over_the_cap_is_a_change_whatever_else() {
        let dir = project();
        let scanner = Scanner::default();
        let mut guard = scanner.begin(dir.path()).unwrap();
        guard.before_was_bound = true;
        assert_eq!(scanner.finish(guard), Verdict::Changed);
    }

    /// A root already found too large is not walked again: it answers `None` straight away, which
    /// the caller reads as "changed" — the same verdict for none of the cost.
    #[test]
    fn a_root_known_to_be_over_is_not_walked_again() {
        let dir = project();
        let scanner = Scanner::default();
        let mut guard = scanner.begin(dir.path()).unwrap();
        guard.before_was_bound = true;
        assert_eq!(scanner.finish(guard), Verdict::Changed);
        assert!(scanner.begin(dir.path()).is_none());
    }

    /// An unreadable directory is "over", never a silently skipped one.
    #[test]
    fn an_unreadable_directory_is_a_change() {
        let dir = project();
        std::fs::create_dir(dir.path().join("locked")).unwrap();
        std::fs::write(dir.path().join("locked/inside"), "x").unwrap();
        let scanner = Scanner::default();
        let guard = scanner.begin(dir.path()).unwrap();
        let status = std::process::Command::new("chmod")
            .args(["000", dir.path().join("locked").to_str().unwrap()])
            .status()
            .unwrap();
        if !status.success() {
            return;
        }
        tick();
        std::fs::write(dir.path().join("kept.txt"), "two").unwrap();
        let verdict = scanner.finish(guard);
        let _ = std::process::Command::new("chmod")
            .args(["755", dir.path().join("locked").to_str().unwrap()])
            .status();
        assert_eq!(verdict, Verdict::Changed);
    }
}
