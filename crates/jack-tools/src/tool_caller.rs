//! #1098: the id of the agent whose tool call is running on this thread.
//!
//! A helper runs **inside** Jack, so the parent of its shell is Jack — and Jack's group stands in
//! no `agent` wait — which made the press's `/proc`-parent pairing never match, so the helper's own
//! command was listed TWICE: once on its row and once beside it as a "second copy" that never ran.
//!
//! The fix is to carry the caller's identity instead of guessing it from the process tree. The id is
//! known where the call starts (`AgentConfig::agent_id`), and `jack-tools` must not depend on
//! `jack-core`, so it reaches the tool the same way the cancel signal does: an ambient scope the
//! caller-manager installs around the call and the tool reads back out. The lead has no id, which
//! is exactly right — the lead's own command fills no row and must stay an entry of its own.
//!
//! Same shape as [`crate::observe`]'s slot and `jack_core::tool_cancel`: thread-local, so two
//! sessions in one process cannot confuse their callers, and `None` outside a call, which is the
//! whole pre-#1098 path.
//!
//! #1098: the scope carries TWO ids, because the agent has two and they are not the same string.
//! `subagent-1` is the model-facing name `--debug` prints as `agent=`; the registry entry is a
//! uuid minted at the spawn (`agents.rs`, `Uuid::new_v4`). The press looks its snapshot up by
//! `entry.id`, so the fold must compare THAT — carrying only the display name matched nothing, and
//! the press still listed every helper's command twice, one copy of it beside the row. [`current`]
//! is the entry id (what the fold needs) and [`current_agent`] the name the log keeps printing.

use std::cell::RefCell;

thread_local! {
    /// The caller of the tool call running on THIS thread: its display name and its registry entry
    /// id. `None` for the lead and outside a call.
    static CURRENT: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Restores the previous scope when dropped, so a nested call cannot leak a caller.
pub struct Scope(Option<(String, String)>);

impl Drop for Scope {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Enter the caller scope for one tool call. `None` installs the lead's own (empty) scope.
///
/// `agent_id` is the display name (`subagent-1`), `entry_id` the registry entry the press folds
/// against. A caller that knows only one of them still gets a scope: the other side is then absent
/// and the fold falls back to the process tree.
pub fn enter(agent_id: Option<&str>, entry_id: Option<&str>) -> Scope {
    let previous = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let previous = current.take();
        *current =
            agent_id.map(|agent| (agent.to_string(), entry_id.unwrap_or_default().to_string()));
        previous
    });
    Scope(previous)
}

/// The registry entry id of the tool call running on this thread, or `None` for the lead and
/// outside a call. This is what the press's snapshot is keyed by.
#[must_use]
pub fn current() -> Option<String> {
    CURRENT
        .with(|current| current.borrow().as_ref().map(|(_, entry)| entry.clone()))
        .filter(|entry| !entry.is_empty())
}

/// The display name of the agent whose tool call is running on this thread (`subagent-1`), which is
/// the value `--debug` prints as `agent=`.
#[must_use]
pub fn current_agent() -> Option<String> {
    CURRENT.with(|current| current.borrow().as_ref().map(|(agent, _)| agent.clone()))
}

#[cfg(test)]
mod tests {
    use super::{current, current_agent, enter};

    #[test]
    fn a_caller_is_visible_inside_and_gone_outside() {
        assert!(current().is_none());
        let seen = {
            let _scope = enter(Some("child-1"), Some("row-1"));
            (current_agent(), current())
        };
        assert_eq!(seen.0.as_deref(), Some("child-1"), "the displayed name");
        assert_eq!(
            seen.1.as_deref(),
            Some("row-1"),
            "the row the press folds by"
        );
        assert!(current().is_none(), "the scope is gone with the guard");
    }

    #[test]
    fn the_lead_installs_no_caller() {
        let _scope = enter(None, None);
        assert!(
            current().is_none(),
            "the lead's own call stays unattributed"
        );
    }

    #[test]
    fn a_nested_scope_restores_the_outer_caller() {
        let _outer = enter(Some("child-1"), Some("row-1"));
        {
            let _inner = enter(Some("child-2"), Some("row-2"));
            assert_eq!(current().as_deref(), Some("row-2"));
        }
        assert_eq!(current().as_deref(), Some("row-1"));
    }

    /// #1098: a caller that knows only the displayed name must not report an EMPTY row as if it
    /// had one — the press would then fail every `rows.contains` and fold nothing.
    #[test]
    fn a_caller_without_a_row_has_no_row_id() {
        let _scope = enter(Some("child-1"), None);
        assert_eq!(current_agent().as_deref(), Some("child-1"));
        assert!(current().is_none());
    }
}
