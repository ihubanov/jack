//! An exclusive cross-process lock held by an *open file description*, released by the kernel.
//!
//! ## Why not judge-the-mtime-and-unlink
//!
//! The shape this replaces is two steps: `metadata().modified()` decides a lock is stale, then a
//! separate `remove_file` acts on that decision. The two read different filesystem states, so a
//! process that took a **fresh** lock in between has it deleted out from under it:
//!
//! ```text
//! A: metadata -> "2 minutes old, stale"
//! B: unlink, create_new            (B now holds a fresh lock)
//! A: unlink                        (A drops B's lock)
//! A: create_new                    (A holds; B holds; both are inside)
//! ```
//!
//! `flock(2)` removes the judgement entirely. The lock is an open file description, not the file's
//! existence or its age, so there is nothing to compare and nothing to unlink: the kernel refuses
//! the second `LOCK_EX` while the first description lives, and releases it when the holder dies —
//! `SIGKILL` included. Re-taking a lock a previous holder left behind is a plain acquisition.
//!
//! The file is deliberately NOT unlinked on release. Unlinking is what reintroduces the race (a
//! third process can hold a description on a name that a later `create` brings back as a different
//! inode), so the file is allowed to persist as an inert sidecar and only its flock means anything.
//!
//! ## `O_CLOEXEC`
//!
//! `flock` rides the open file description, so a descriptor inherited across `fork` keeps the lock
//! alive in a child that has no business holding it (#857). `O_CLOEXEC` closes that at `execve`.
//!
//! The node-start lock's critical section *spawns the node*, so this is load-bearing there rather
//! than theoretical: without it the spawned node inherits the description and the lock outlives the
//! start that was meant to release it.
//!
//! ## Never a wait
//!
//! [`try_lock`] answers [`None`] instead of blocking, so each caller keeps its own budget, poll
//! interval and error text — the tick skips this pass, the attach keeps waiting, the teardown gives
//! up sooner. A caller that wants to wait loops.

#[cfg(unix)]
use std::fs::File;
use std::io;
use std::path::Path;

/// A held advisory lock, released when this value drops (the descriptor closes).
#[derive(Debug)]
pub struct HeldFileLock {
    /// The description the kernel holds `LOCK_EX` on. Dropped at release.
    #[cfg(unix)]
    _file: File,
    /// Without `flock` there is no description to hold, so holding the guard IS the lock.
    #[cfg(not(unix))]
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Try to take the exclusive lock at `path` without waiting.
///
/// Returns `Ok(Some(_))` when this call now holds it, `Ok(None)` when a live holder has it, and
/// `Err` only for a failure the caller cannot act on. The parent directory is created first.
///
/// # Errors
///
/// The IO error from the open (permissions, no space, a parent that cannot be made) or from the
/// `flock` itself once it is not the `EWOULDBLOCK` "someone else has it".
pub fn try_lock(path: impl AsRef<Path>) -> io::Result<Option<HeldFileLock>> {
    lock(path.as_ref())
}

#[cfg(unix)]
fn lock(path: &Path) -> io::Result<Option<HeldFileLock>> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // `create` without `truncate`: a loser must not wipe the holder's file, and the contents are
    // only an operator's hint — the lock itself is the description.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        // #857: a child spawned inside the critical section must not inherit this description.
        .custom_flags(libc::O_CLOEXEC)
        .open(path)?;
    // SAFETY: `file` owns a valid fd for the duration of the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(HeldFileLock { _file: file }));
    }
    let err = io::Error::last_os_error();
    // `EWOULDBLOCK` and `EAGAIN` are the same value on Linux, so the portable kind is the one test
    // worth making: std maps both spellings onto `WouldBlock`. A held lock is `Ok(None)`, not a
    // failure.
    if err.kind() == io::ErrorKind::WouldBlock {
        return Ok(None);
    }
    // An `ENOLCK`-style refusal means `flock` is unavailable on this mount; that is a real
    // condition the caller's error text should name, not a silent "busy".
    Err(err)
}

/// Without `flock`, fall back to a process-local mutex.
///
/// Honest about what it is: it serializes writers within one process only, which is all a platform
/// with no advisory locks can offer. Both callers are process-coordinated on those platforms today.
#[cfg(not(unix))]
fn lock(_path: &Path) -> io::Result<Option<HeldFileLock>> {
    fn cell() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        &LOCK
    }
    // The guard is moved INTO the held value: kept here as a local it would be dropped at the end
    // of the arm and the lock released before the caller ever saw it.
    match cell().try_lock() {
        Ok(guard) => Ok(Some(HeldFileLock { _guard: guard })),
        // A poisoned cell still serializes: the previous holder panicked mid-section, and refusing
        // to take the lock thereafter would wedge every later caller.
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            // `into_inner` re-acquires the guard rather than dropping it.
            Ok(Some(HeldFileLock {
                _guard: poisoned.into_inner(),
            }))
        }
        Err(std::sync::TryLockError::WouldBlock) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch directory, removed on drop.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jack-adv-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).expect("scratch");
            Self(dir)
        }

        fn lock(&self) -> std::path::PathBuf {
            self.0.join("a.lock")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Wait until `path` is free, or fail the test.
    ///
    /// A released lock is NOT instantly free in a running suite. `Command::spawn` FORKS, and a fork
    /// dups every open descriptor in the process into the child before `execve` can let `O_CLOEXEC`
    /// close them — so a spawn racing another test's `drop` can hold that test's lock for the length
    /// of its exec. Serial runs pass, and the killed-holder test paired with these fails 2/10. This
    /// polls exactly that window and never a fixed sleep; the deadline is generous only so a real
    /// leak still fails rather than hangs.
    fn wait_until_free(path: &std::path::Path) -> HeldFileLock {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(held) = try_lock(path).expect("free") {
                return held;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the lock at {} never came free",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn the_first_holder_wins_and_the_second_is_told_busy() {
        let scratch = Scratch::new("busy");
        let held = try_lock(scratch.lock()).expect("free").expect("acquired");
        assert!(try_lock(scratch.lock()).expect("free").is_none());
        drop(held);
        wait_until_free(&scratch.lock());
    }

    /// The reported defect, and the reason age is no longer consulted: a lock that is BACK-DATED
    /// past any staleness window, while a live holder still has it, must read as busy — not as
    /// stale. The old shape unlinked it and put a second process inside with the first.
    #[test]
    fn an_old_lock_under_a_live_holder_is_still_busy() {
        let scratch = Scratch::new("aged");
        let held = try_lock(scratch.lock()).expect("free").expect("acquired");
        // Back-date the file well past every window either lock uses (30 s and 120 s).
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(scratch.lock())
            .expect("open")
            .set_modified(old)
            .expect("back-date");
        assert!(
            try_lock(scratch.lock()).expect("free").is_none(),
            "an aged lock with a live description is NOT stale"
        );
        // And it is still the SAME description: release frees it for the next taker.
        drop(held);
        wait_until_free(&scratch.lock());
    }

    /// A `SIGKILL`ed holder is released at once, with no window to wait out. The holder here is a
    /// real killed child, so the kernel's death-release is what is being exercised, not a rule.
    ///
    /// The child `exec`s the sleeper rather than running it: a shell that FORKS `sleep` leaves the
    /// sleeper holding the inherited description, so SIGKILLing the shell releases nothing and the
    /// test fails on the runner even though the kernel behaves. With the `exec` the pid we kill is
    /// the only holder, so the lock is genuinely the killed holder's.
    #[test]
    fn a_killed_holders_lock_is_free_at_once() {
        let scratch = Scratch::new("dead");
        let lock = scratch.lock();
        std::fs::write(&lock, "").expect("plant");
        // fd 9 is opened here and deliberately has no `O_CLOEXEC` in `sh`, so it survives the exec.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "exec 9<>{} && flock -x 9 && echo held && exec sleep 60",
                lock.display()
            ))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn a holder");
        {
            use std::io::Read as _;
            let mut seen = [0u8; 4];
            child
                .stdout
                .as_mut()
                .expect("piped")
                .read_exact(&mut seen)
                .expect("the holder announced it took the lock");
            assert_eq!(&seen, b"held");
        }
        assert!(
            try_lock(&lock).expect("free").is_none(),
            "the child holds it"
        );
        child.kill().expect("SIGKILL");
        // Reap FIRST: `wait` returns once the child is gone and its descriptors are closed, so the
        // single try below is a real assertion rather than a poll.
        child.wait().expect("reap");
        assert!(
            try_lock(&lock).expect("free").is_some(),
            "the kernel must release a killed holder's lock with no window"
        );
    }

    /// Release must not unlink: the name stays, and its flock is what a later taker contends for.
    #[test]
    fn release_leaves_the_name_in_place() {
        let scratch = Scratch::new("persist");
        let held = try_lock(scratch.lock()).expect("free").expect("acquired");
        drop(held);
        assert!(
            scratch.lock().exists(),
            "the sidecar file stays; only the description was released"
        );
    }

    #[test]
    fn the_parent_directory_is_created() {
        let scratch = Scratch::new("parent");
        let nested = scratch.0.join("a/b/c.lock");
        let held = try_lock(&nested).expect("free").expect("acquired");
        drop(held);
        assert!(scratch.0.join("a/b").is_dir());
    }
}
