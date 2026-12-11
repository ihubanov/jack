//! One poison-recovery policy for the shared session state (#326).

use std::sync::{Mutex, MutexGuard};

/// Lock a shared [`Mutex`], recovering its payload if a holder panicked.
///
/// #326 policy: a panic in one thread must degrade that thread's turn, never take the whole
/// session down. `Mutex::lock().unwrap()` turns a poisoned mutex into a second panic on every
/// later acquisition, which kills the TUI session and the task registry with it.
///
/// The payloads behind these locks are plain state (histories, queues, registries) with no
/// invariant a panicking thread can leave structurally broken, so [`PoisonError::into_inner`]
/// is sound: the session carries on with the last value written and reports the recovery on
/// stderr once. Every shared-state acquisition goes through this method; do not add a second
/// recovery policy.
///
/// [`PoisonError::into_inner`]: std::sync::PoisonError::into_inner
pub trait MutexExt<T> {
    /// Lock, recovering the payload instead of propagating a poisoned panic.
    fn lock_ok(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for Mutex<T> {
    fn lock_ok(&self) -> MutexGuard<'_, T> {
        match self.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                crate::diag::emit("jack: recovering from a poisoned shared lock");
                poisoned.into_inner()
            }
        }
    }
}
