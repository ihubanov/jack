//! #480: the ambient cancellation signal for the tool call running on this thread.
//!
//! The agent loop races a tool call against the run's [`CancelToken`], but a tool that **blocks
//! its thread** — `Bash` waits in `try_wait` — cannot be reached by dropping its future. The call
//! has to poll the token itself and stop its own work. `jack-tools` must not depend on this crate
//! (the tool seam stays a leaf), so the signal reaches it the same way the provider's does: an
//! ambient scope the caller installs around the synchronous call, which the caller-side adapter
//! reads back out.
//!
//! Concretely: [`Agent::run_tool_cancellable`](crate::Agent) enters this scope around
//! `ToolRunner::run`, and the CLI's runner — which builds the [`jack_tools::ToolContext`] — asks
//! [`current`] for the token and hands `Bash` a poll closure. The scope covers the first poll of
//! the tool future, which is where a blocking tool does all of its waiting.

use std::cell::RefCell;

use crate::tasks::CancelToken;

thread_local! {
    /// The token of the tool call running on THIS thread. `None` outside a call.
    static CURRENT: RefCell<Option<CancelToken>> = const { RefCell::new(None) };
}

/// Restores the previous scope when dropped, so nested calls cannot leak a token.
pub struct Scope(Option<CancelToken>);

impl Drop for Scope {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Enter the cancellation scope for one tool call. `None` installs no scope (a caller with no
/// token pays nothing and every pre-#480 path stays byte-identical).
pub(crate) fn enter(token: Option<&CancelToken>) -> Scope {
    let previous = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let previous = current.take();
        *current = token.cloned();
        previous
    });
    Scope(previous)
}

/// The cancellation token for the tool call running on this thread, if one is installed.
#[must_use]
pub fn current() -> Option<CancelToken> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Whether the tool call running on this thread has been cancelled. `false` when there is no
/// scope (nothing to cancel) or no token was handed in.
#[must_use]
pub fn is_cancelled() -> bool {
    current().is_some_and(|token| token.is_cancelled())
}

#[cfg(test)]
mod tests {
    use super::{current, enter, is_cancelled};
    use crate::tasks::CancelToken;

    #[test]
    fn a_scope_is_visible_inside_and_gone_outside() {
        let token = CancelToken::new();
        assert!(current().is_none());
        let seen = {
            let _scope = enter(Some(&token));
            (current().is_some(), is_cancelled())
        };
        assert_eq!(seen, (true, false));
        assert!(current().is_none(), "the scope leaked past the call");
    }

    #[test]
    fn a_cancel_is_visible_to_the_scope() {
        let token = CancelToken::new();
        let fired = {
            let _scope = enter(Some(&token));
            token.cancel();
            is_cancelled()
        };
        assert!(fired, "the scope did not observe its own token");
    }

    #[test]
    fn no_token_installs_no_scope() {
        let seen = {
            let _scope = enter(None);
            (current().is_some(), is_cancelled())
        };
        assert_eq!(seen, (false, false));
        assert!(current().is_none());
    }
}
