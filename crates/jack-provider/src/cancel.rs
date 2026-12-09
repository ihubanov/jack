//! #480: an ambient cancellation scope for the **synchronous** transport seam.
//!
//! [`Transport::send`](crate::Transport) is blocking by contract: it returns once the response
//! headers (and the first body byte) are in, and a caller parked inside it cannot poll a
//! cancellation future. The agent loop therefore needs a way to tell the transport, per request,
//! "this turn was cancelled" — without adding a cancellation parameter to the public
//! [`Transport`](crate::Transport) or [`Provider`](crate::Provider) traits (every capture
//! transport, replay transport and test double would have to change for a signal only the live
//! one can act on).
//!
//! The scope below is that channel. The caller wraps the synchronous request start in
//! [`with_cancel`]; the live transport polls [`is_cancelled`] while it waits for headers and
//! returns [`CANCELLED_BEFORE_HEADERS`](crate::CANCELLED_BEFORE_HEADERS) instead of parking until
//! the upstream answers. The scope is **thread-local** and covers exactly the blocking call: the
//! agent loop calls [`Provider::stream_attempt`](crate::Provider) synchronously on its own
//! thread, so the transport reads the scope on the same thread that set it. Nothing is global and
//! nothing outlives the call — two agents with requests in flight on different threads never see
//! each other's signal.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A shared "cancelled" flag a transport can poll (#480).
///
/// The flag is monotonic: once [`Self::cancel`] runs, [`Self::is_cancelled`] answers `true`
/// forever. Cloning shares the same flag, which is how the agent loop's token and the ambient
/// scope refer to one signal.
#[derive(Clone, Default)]
pub struct CancelSignal(Arc<AtomicBool>);

impl std::fmt::Debug for CancelSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelSignal")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancelSignal {
    /// A fresh, un-cancelled signal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Idempotent.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

thread_local! {
    /// The ambient scope for THIS thread. `RefCell` (not a Cell of `Option<*const>`) so a shared
    /// signal is held by refcount, never by a borrowed raw pointer.
    static CURRENT: RefCell<Option<CancelSignal>> = const { RefCell::new(None) };
}

/// Run `f` with `signal` as this thread's ambient cancel scope (#480).
///
/// `None` installs no scope, so a caller without a token pays nothing. Nested scopes are
/// supported: the previous signal is restored when `f` returns, so an inner request cannot leave
/// the outer caller's signal installed (or cleared).
pub fn with_cancel<R>(signal: Option<&CancelSignal>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<CancelSignal>);

    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            CURRENT.with(|current| *current.borrow_mut() = previous);
        }
    }

    let previous = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let previous = current.take();
        *current = signal.cloned();
        previous
    });
    let _restore = Restore(previous);
    f()
}

/// Whether a cancel scope is installed on this thread — the live transport skips its polling loop
/// entirely when none is, so an ordinary request waits exactly as it did before #480.
#[must_use]
pub fn has_scope() -> bool {
    CURRENT.with(|current| current.borrow().is_some())
}

/// Whether the scope installed on this thread has been cancelled. `false` when there is none.
#[must_use]
pub fn is_cancelled() -> bool {
    CURRENT.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_some_and(CancelSignal::is_cancelled)
    })
}

/// How long the live transport waits between polls of the ambient scope (#480): short enough that
/// a stop chord is felt promptly, long enough that an idle wait is not a busy loop.
pub const CANCEL_POLL: Duration = Duration::from_millis(25);

#[cfg(test)]
mod tests {
    use super::{has_scope, is_cancelled, with_cancel, CancelSignal};

    #[test]
    fn a_scope_is_visible_inside_and_gone_outside() {
        let signal = CancelSignal::new();
        assert!(!has_scope());
        let seen = with_cancel(Some(&signal), || (has_scope(), is_cancelled()));
        assert_eq!(seen, (true, false));
        assert!(!has_scope(), "the scope leaked past the call");
    }

    #[test]
    fn a_cancel_is_visible_to_the_scope() {
        let signal = CancelSignal::new();
        let fired = with_cancel(Some(&signal), || {
            signal.cancel();
            is_cancelled()
        });
        assert!(fired, "the scope did not observe its own signal");
    }

    #[test]
    fn nested_scopes_restore_the_outer_signal() {
        let outer = CancelSignal::new();
        let inner = CancelSignal::new();
        let seen = with_cancel(Some(&outer), || {
            inner.cancel();
            let inside = with_cancel(Some(&inner), is_cancelled);
            (inside, is_cancelled())
        });
        assert_eq!(
            seen,
            (true, false),
            "the inner cancel leaked into the outer scope"
        );
    }

    #[test]
    fn no_signal_installs_no_scope() {
        let seen = with_cancel(None, || (has_scope(), is_cancelled()));
        assert_eq!(seen, (false, false));
        assert!(!has_scope());
    }
}
