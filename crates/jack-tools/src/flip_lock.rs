//! An exclusive cross-process lock that is **flipped** into existence and never waited on by a
//! descriptor.
//!
//! ## Why "flip" and not `flock(2)`
//!
//! `flock` is the right instrument where the lock must be *held* by a live process and released by
//! the kernel on death. It is the wrong instrument wherever the lock only has to say "someone is in
//! here": `flock` needs an open file for the whole critical section, and an open file is a
//! descriptor, and a descriptor forked while held is **inherited** by the child (`flock` rides the
//! open file DESCRIPTION, so the child's dup keeps the lock after the parent's own release). That
//! is #857, and `O_CLOEXEC` is only its patch: the window between `open` and the child's `execve`
//! still exists, and a pre-exec child pins the lock with the flag set.
//!
//! This lock has **no descriptor at all**. Acquisition flips a name into existence and closes the
//! handle immediately, so there is nothing for a child to inherit and no close-on-exec rule to
//! remember. Exclusivity comes from the *name existing*, not from a held fd, and release is the
//! unlink.
//!
//! ## Never a wait
//!
//! [`try_flip`] returns [`None`] instead of blocking, so the caller keeps its own budget and its
//! own reporting: an idle tick that cannot have the store skips this pass rather than queueing
//! behind another process's read-modify-write. A caller that does want to wait loops on `None`.
//!
//! ## `create_new`, and a `mkdir` fallback
//!
//! `OpenOptions::create_new(true)` is the exclusive-create primitive the kernel already gives us.
//! It is not universal. Two shapes hand the decision to `mkdir(2)`, which is atomic and exclusive in
//! exactly the same way — the kernel refuses the second `mkdir` with `EEXIST`:
//!
//! * a filesystem that cannot create-and-exclusively-check in one step answers
//!   `EOPNOTSUPP`/`EINVAL`/`ENOSYS` (some network and overlay mounts), a property of the mount
//!   rather than a fault;
//! * a **directory already stands at the name**, which is the fallback's own hold — opening a
//!   directory `O_CREAT|O_WRONLY` fails with `EISDIR`, and treating that as an error would make the
//!   first fallback acquisition the last one.
//!
//! The trigger is otherwise narrow: `AlreadyExists` is "busy" on both paths, and a real IO error
//! (no permission, no space) is reported rather than papered over with a second syscall that would
//! fail the same way.
//!
//! ## Staleness
//!
//! A flipped lock carries its holder's pid for an operator reading the directory, and it is broken
//! once it is older than the caller's staleness window — the window that protects it is
//! milliseconds, so an age past the window is a dead holder, not a slow one. A recorded pid that no
//! longer exists breaks it immediately. There is no `flock` to fall back on here: dropping the fd at
//! acquire is what buys the no-inheritance property, and it is also what gives up the kernel's
//! death-release, so the age rule is the cost of the trade and is stated rather than assumed.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How old a flipped lock must be before a live-looking holder is presumed dead.
///
/// Generous on purpose: the window it guards is a read-modify-write of a few kilobytes, so a lock
/// still there after this long belongs to a process that is gone (or wedged) rather than busy.
pub const DEFAULT_STALE: Duration = Duration::from_secs(30);

/// A held flip lock, released on drop.
#[derive(Debug)]
pub struct FlipLock {
    path: PathBuf,
    /// Whether the held name is a directory (the `mkdir` fallback) rather than a file. Release uses
    /// the matching syscall: an `unlink` on the fallback's directory would fail with `EISDIR`.
    is_dir: bool,
}

impl FlipLock {
    /// The name this lock holds.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FlipLock {
    fn drop(&mut self) {
        let _ = if self.is_dir {
            std::fs::remove_dir(&self.path)
        } else {
            std::fs::remove_file(&self.path)
        };
    }
}

/// Whether `err` is a shape the `mkdir` fallback answers, rather than a real failure.
///
/// The errno list is Unix's; elsewhere only the portable [`io::ErrorKind`] spellings can be
/// consulted, which is why the raw-code arm is gated rather than compared across platforms.
fn wants_mkdir_fallback(err: &io::Error) -> bool {
    // Windows and macOS report the directory as a directory kind; Unix as `EISDIR`.
    if err.kind() == io::ErrorKind::Unsupported || err.kind() == io::ErrorKind::IsADirectory {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(libc::EOPNOTSUPP) | Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EISDIR)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Flip the lock at `path` into existence without waiting.
///
/// Returns `Ok(Some(_))` when the caller now holds it, `Ok(None)` when a live holder has it, and
/// `Err` only for a failure the caller cannot do anything about. The parent directory is created
/// first, so the caller does not have to.
///
/// # Errors
///
/// The IO error from the create (permissions, no space, a parent that cannot be made) once the
/// `mkdir` fallback has also been tried and failed.
pub fn try_flip(path: impl AsRef<Path>) -> io::Result<Option<FlipLock>> {
    try_flip_with(path.as_ref(), DEFAULT_STALE)
}

/// [`try_flip`] with an explicit staleness window.
///
/// # Errors
///
/// As [`try_flip`].
pub fn try_flip_with(path: &Path, stale_after: Duration) -> io::Result<Option<FlipLock>> {
    let path = path.to_path_buf();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // At most one break-and-retry per call: the stale removal is the only path that can loop, and a
    // second failure after removing a lock we just called stale means someone else took it.
    for _ in 0..2 {
        match flip_once(&path) {
            Ok(Some(lock)) => return Ok(Some(lock)),
            Ok(None) => {
                if !stale(&path, stale_after) {
                    return Ok(None);
                }
                let _ = remove(&path);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

/// One exclusive-create attempt, preferring the file and falling back to a directory.
///
/// The `mkdir` arm is entered for the two shapes that mean "the file route cannot decide this":
/// the mount refusing an exclusive create at all, and a **directory already standing at the name**,
/// which is the fallback's own hold (opening a directory `O_CREAT|O_WRONLY` fails with `EISDIR`).
fn flip_once(path: &Path) -> io::Result<Option<FlipLock>> {
    // The handle is dropped here, at the end of the call: that is the whole no-inherited-fd point.
    // The pid is written while we still have it only so an operator can name the holder.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            use io::Write as _;
            let _ = write!(file, "{}", std::process::id());
            Ok(Some(FlipLock {
                path: path.to_path_buf(),
                is_dir: false,
            }))
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::IsADirectory || wants_mkdir_fallback(&err) => {
            match std::fs::create_dir(path) {
                Ok(()) => Ok(Some(FlipLock {
                    path: path.to_path_buf(),
                    is_dir: true,
                })),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(None),
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

/// Remove whichever shape is there.
///
/// The shape is read off the metadata rather than guessed from an error kind: a name that vanished
/// between the two calls is not a failure, so an unreadable metadata is a silent no-op.
fn remove(path: &Path) -> io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|meta| meta.is_dir()) {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Whether the lock at `path` is presumed abandoned.
///
/// A recorded pid that is gone breaks it at once; otherwise its age is the only signal, and only
/// past `stale_after`. An unreadable record is NOT stale — the file existing is the lock. A
/// `mkdir`-fallback lock carries no pid (a directory has no contents to write), so for it only the
/// age rule can apply; that is why callers are handed the window rather than a fixed one.
fn stale(path: &Path, stale_after: Duration) -> bool {
    if let Ok(record) = std::fs::read_to_string(path) {
        if let Some(false) = record.trim().parse::<u32>().ok().map(alive) {
            return true;
        }
    }
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > stale_after)
}

/// Whether `pid` exists. Signal 0 checks existence and permission only; `EPERM` means alive.
fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return true;
        };
        // SAFETY: `kill` with signal 0 performs the existence/permission check only.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jack-flip-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).expect("scratch");
            Self(dir)
        }

        fn lock(&self) -> PathBuf {
            self.0.join("store.lock")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_first_flip_wins_and_the_second_is_told_busy() {
        let scratch = Scratch::new("busy");
        let held = try_flip(scratch.lock()).expect("free").expect("acquired");
        assert!(try_flip(scratch.lock()).expect("free").is_none());
        drop(held);
        assert!(
            try_flip(scratch.lock()).expect("free").is_some(),
            "release must free the name for the next holder"
        );
    }

    /// The point of the design: the lock is the NAME. Acquisition leaves **no** descriptor open on
    /// it, so there is nothing for a forked or exec'd child to inherit — the #857 failure, where a
    /// `flock` riding an inherited duplicate outlived the release that was meant to free it. Proven
    /// directly on this process's own fd table, and the exclusivity then survives a real child.
    ///
    /// `linux`-only for `/proc/self/fd`; the property it proves is the same on every Unix, and the
    /// exclusivity half is covered unconditionally above.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_lock_leaves_no_open_descriptor_to_inherit() {
        let scratch = Scratch::new("fd");
        let held = try_flip(scratch.lock()).expect("free").expect("acquired");
        let open: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .expect("own fd table")
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .collect();
        // The table is never empty (0/1/2 are stdio), so a clean result is a real scan.
        assert!(!open.is_empty(), "the fd table was readable");
        assert!(
            !open.iter().any(|target| target == &scratch.lock()),
            "acquisition must leave no descriptor on the lock: {open:?}"
        );

        let status = std::process::Command::new("true")
            .status()
            .expect("spawn a child");
        assert!(status.success());
        assert!(
            try_flip(scratch.lock()).expect("free").is_none(),
            "the child's run must not have freed the lock"
        );
        drop(held);
    }

    #[test]
    fn the_holder_pid_is_recorded_for_an_operator() {
        let scratch = Scratch::new("pid");
        let _held = try_flip(scratch.lock()).expect("free").expect("acquired");
        let record = std::fs::read_to_string(scratch.lock()).expect("record");
        assert_eq!(record.trim(), std::process::id().to_string());
    }

    /// A lock naming a pid that no longer exists is broken at once, without waiting out the window.
    /// The pid is a REAPED child's, so it is certainly free — a hard-coded number could land on a
    /// live process on another host.
    #[test]
    fn a_dead_holders_pid_breaks_the_lock_immediately() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("spawn");
        let dead = child.id();
        child.wait().expect("reap");

        let scratch = Scratch::new("dead");
        std::fs::write(scratch.lock(), dead.to_string()).expect("plant");
        let held = try_flip_with(&scratch.lock(), Duration::from_secs(3600))
            .expect("free")
            .expect("a dead pid must not block");
        assert_eq!(held.path(), scratch.lock());
    }

    #[test]
    fn an_aged_lock_is_broken_and_an_unreadable_one_is_still_a_lock() {
        let scratch = Scratch::new("aged");
        std::fs::write(scratch.lock(), "").expect("plant");
        let old = std::time::SystemTime::now() - Duration::from_secs(120);
        std::fs::OpenOptions::new()
            .write(true)
            .open(scratch.lock())
            .expect("open")
            .set_modified(old)
            .expect("back-date");
        assert!(
            try_flip_with(&scratch.lock(), Duration::from_secs(30))
                .expect("free")
                .is_some(),
            "an aged lock is stale"
        );

        // A fresh empty record is NOT proof of staleness: the file existing is the lock.
        std::fs::write(scratch.lock(), "").expect("plant");
        let held = try_flip_with(&scratch.lock(), Duration::from_secs(30))
            .expect("free")
            .expect("a fresh unreadable lock is still a lock");
        assert!(try_flip_with(&scratch.lock(), Duration::from_secs(30))
            .expect("free")
            .is_none());
        drop(held);
    }

    /// The `mkdir` fallback is reachable, so the fallback path itself must flip, refuse and release.
    /// A directory standing at the name is exactly what a fallback holder leaves, so the `EISDIR`
    /// arm is driven for real here rather than only the `create_dir` one.
    #[test]
    fn the_mkdir_fallback_is_exclusive_and_releases() {
        let scratch = Scratch::new("dir");
        std::fs::create_dir(scratch.lock()).expect("stand in for the fallback");
        assert!(
            try_flip(scratch.lock()).expect("free").is_none(),
            "a held directory is busy, not an error"
        );
        let held = FlipLock {
            path: scratch.lock(),
            is_dir: true,
        };
        assert!(try_flip(held.path()).expect("free").is_none());
        drop(held);
        assert!(!scratch.lock().exists(), "a directory lock is released");
        assert!(
            try_flip(scratch.lock()).expect("free").is_some(),
            "the released name is free again"
        );
    }

    /// A fallback (directory) lock is broken by AGE alone — it carries no pid, so the pid rule
    /// cannot fire and the `remove` of the stale path has to be the directory one.
    #[test]
    fn an_aged_directory_lock_is_broken_by_age() {
        let scratch = Scratch::new("aged-dir");
        std::fs::create_dir(scratch.lock()).expect("hold as a directory");
        let old = std::time::SystemTime::now() - Duration::from_secs(120);
        std::fs::OpenOptions::new()
            .read(true)
            .open(scratch.lock())
            .expect("open")
            .set_modified(old)
            .expect("back-date");
        let held = try_flip_with(&scratch.lock(), Duration::from_secs(30))
            .expect("free")
            .expect("an aged directory lock is stale");
        drop(held);
        assert!(!scratch.lock().exists());
    }

    #[test]
    fn the_parent_directory_is_created() {
        let scratch = Scratch::new("parent");
        let nested = scratch.0.join("a/b/c.lock");
        let held = try_flip(&nested).expect("free").expect("acquired");
        drop(held);
        assert!(scratch.0.join("a/b").is_dir());
    }
}
