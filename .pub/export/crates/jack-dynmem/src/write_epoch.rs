//! #699 stage 2 — the **memory write epoch**: the one signal the hot set is invalidated by.
//!
//! The memory hot set keeps a warm, re-scored slice of what recall already returned, so a different
//! cue inside one turn need not pay the slow distinct search again. Its whole risk is **staleness**:
//! if a memory is written mid-turn and the warm slice is injected anyway, the request hides a memory
//! that exists — silently, and in a way no pass read-out can see. So the set must be dropped the
//! moment a write lands.
//!
//! # What Jack can actually see
//!
//! A **process-global counter**. Every write surface in this process bumps it, and the hot set
//! compares the value it was filled at against the value now. That covers the writers one session
//! actually makes:
//!
//! - the agent's own writes (`remember_fact`, stage, commit, commit-staged);
//! - every **sub-agent's** writes, because a child shares the parent's process.
//!
//! It does **not** cover another lane's write in a different process, nor the node's own auto-voter
//! committing a row a client was told was `proposed`. Neither is observable from here without a new
//! node-side signal — the recall wire carries no store revision, and `sage-gui` is a pinned binary
//! with no source in this repo. That gap is deliberately **not** papered over with a TTL: a TTL is a
//! bound on how long a write stays invisible, not a way to see it. It is closed on the admission
//! side instead, where a held row never enters the set.
//!
//! # Why a global and not a handle
//!
//! The write happens in `jack-cli`'s SAGE surface and the read happens in `jack-core`'s request
//! assembly; threading an `Arc<AtomicU64>` through both would put a plumbing parameter on five
//! public builders to carry one integer. The counter is a process fact, so it is stored as one.
//! Its monotonicity is all the hot set needs: it compares two values for equality, never order.
//!
//! `Relaxed` is sufficient and deliberate: no data is published through this counter, so there is
//! no happens-before to establish. All it must do is change when a write lands, and it does.

use std::sync::atomic::{AtomicU64, Ordering};

/// The process-global memory write counter.
static MEMORY_WRITE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Publish that a memory write landed. Called by every write surface; costs one relaxed add.
///
/// Bumping on a **failed** write is intentionally harmless: the counter's only job is "something
/// may have changed, re-check", and a spurious bump costs one cold recall, never a wrong answer.
pub fn note_write() {
    MEMORY_WRITE_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// The current write epoch. Equal values mean no write landed between two observations.
#[must_use]
pub fn epoch() -> u64 {
    MEMORY_WRITE_EPOCH.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counter only ever moves forward, and a bump is visible to the next read — the whole
    /// contract the hot set relies on. Asserted as *inequality*, not an absolute value: other tests
    /// in this binary share the global, so a fixed number would be a flake.
    #[test]
    fn a_write_moves_the_epoch() {
        let before = epoch();
        note_write();
        assert!(
            epoch() != before,
            "a published write must move the epoch the hot set compares"
        );
    }

    /// Reading does not move it: a hot set that checked the signal must not invalidate itself.
    #[test]
    fn reading_the_epoch_does_not_move_it() {
        let first = epoch();
        let second = epoch();
        assert_eq!(
            first, second,
            "observation is not a write; two reads with no write between must agree"
        );
    }
}
