//! The flip lock (#299): a lock around the `current` symlink swap and NOTHING else.
//!
//! The download, the verify and the unpack all run outside it — they are slow and they cannot
//! corrupt anything, so holding a lock across them would serialise launches for no gain. Only the
//! swap is a read-modify-write on shared state, which is why only the swap is guarded.
//!
//! # Why `mkdir` and not `flock`
//!
//! `flock` is what a first implementation reaches for, and it fails two of this feature's own
//! requirements. It does not exist on macOS in a form the client can rely on, so a lock built on
//! it silently does nothing there. Worse, it is inherited across a fork/exec of a child that keeps
//! the fd, so a long-lived child can pin the lock long after the flip finished and stall the next
//! launch.
//!
//! `mkdir` is atomic on every filesystem this ships on, needs no fd at all, and therefore cannot be
//! inherited by anyone. The cost is that a crashed holder leaves the directory behind, so the
//! holder writes its pid and the acquire is allowed to break a lock that is provably stale.
//!
//! This is used ONLY by the updater; it is deliberately not the locking primitive for anything else.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a lock may sit before another process may break it.
///
/// The guarded region is one symlink rename, so a holder that is still alive after this long is
/// wedged rather than merely slow.
const STALE_AFTER: Duration = Duration::from_secs(120);

/// How long an acquire waits for the current holder before giving up.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(20);

/// A held lock, released on drop.
#[derive(Debug)]
pub struct FlipLock {
    path: PathBuf,
    /// Only the owner removes the directory; a process that merely gave up must not.
    owned: bool,
}

impl FlipLock {
    /// Acquire the lock in `dir`, breaking it if the recorded holder is stale.
    ///
    /// Returns `None` on timeout rather than erroring: a caller that cannot take the lock can skip
    /// an update harmlessly, and the next launch will try again.
    #[must_use]
    pub fn acquire(dir: &Path) -> Option<Self> {
        let path = dir.join(".flip.lock");
        let deadline = SystemTime::now() + ACQUIRE_TIMEOUT;
        loop {
            match fs::create_dir(&path) {
                Ok(()) => {
                    // Best effort: the pid is a diagnostic and the staleness rule is time-based, so
                    // a failed write must not fail the acquire.
                    if let Ok(mut f) = fs::File::create(path.join("pid")) {
                        let _ = writeln!(f, "{}", std::process::id());
                    }
                    return Some(Self { path, owned: true });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if is_stale(&path) {
                        // Another process may have broken it first; losing that race just means the
                        // next loop iteration creates instead of finding.
                        let _ = fs::remove_dir_all(&path);
                        continue;
                    }
                    if SystemTime::now() >= deadline {
                        eprintln!(
                            "jack: {} stayed held for {ACQUIRE_TIMEOUT:?}; continuing unlocked",
                            path.display()
                        );
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for FlipLock {
    fn drop(&mut self) {
        if self.owned {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Whether the lock at `path` was left behind by a holder that is gone.
///
/// Age alone is the signal, because reading the pid cannot distinguish "alive but wedged" from
/// "this pid was recycled" without a second source of truth. Age is generous against the guarded
/// region, so the only way to reach it while the holder still matters is for the holder to be
/// stuck.
fn is_stale(path: &Path) -> bool {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        // Raced with a drop between the create failing and this read; not stale, retry.
        Err(_) => return false,
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > STALE_AFTER)
}
