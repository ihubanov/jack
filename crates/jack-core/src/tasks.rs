//! The **task registry** — the harness's own record that a child was dispatched (§11.5).
//!
//! A directive string is not evidence that a teammate exists; a spawned child is. The lead holds
//! one registry, the `Agent`-tool runner registers every child it spawns, and the registry is the
//! seam the acceptance test (and the worker cap) reads. It is deliberately small: an entry is the
//! spawn id, the brief the model wrote, and the child's lifecycle state.

use std::sync::{Arc, Mutex};

/// The lifecycle state of one dispatched child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    /// Spawned; the child has not reported yet.
    Running,
    /// The child returned normally.
    Completed,
    /// The child returned an error.
    Failed,
}

impl TaskStatus {
    /// The trace spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// One dispatched child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntry {
    /// The spawn id (`SubagentStart`/`SubagentStop` share it).
    pub id: String,
    /// The task prompt the model wrote — the brief the child actually received. Non-empty is the
    /// property the acceptance asserts: a spawn with no brief cannot do the work.
    pub brief: String,
    /// The child's short label, when the model supplied one.
    pub description: Option<String>,
    /// The selected agent type, when one was named.
    pub agent_type: Option<String>,
    /// Whether the child runs detached.
    pub background: bool,
    /// Current lifecycle state.
    pub status: TaskStatus,
}

/// The lead's shared record of dispatched children.
///
/// #306 S2 (note 15456 R1): the registry is the ONE wake decision point. `register`, `finish` and
/// the S2 activity updates bump the installed waker; both drivers (interactive and `-p`) install a
/// callback that only calls `Notify::notify_one`. [`crate::NotificationChannel`] no longer carries
/// a waker — it is a pure report queue — so a relay cannot be decided in two places.
#[derive(Default)]
pub struct TaskRegistry {
    entries: Mutex<Vec<TaskEntry>>,
    /// The runtime-agnostic wake callback (#306 S2). Shared behind an `Arc` so a clone reaches the
    /// same callback; core stays free of a tokio type here, exactly as the channel's S1 hook was.
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for TaskRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entries = self
            .entries
            .lock()
            .map(|entries| entries.len())
            .unwrap_or(0);
        f.debug_struct("TaskRegistry")
            .field("entries", &entries)
            .finish_non_exhaustive()
    }
}

impl TaskRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry shared between the lead, the `Agent`-tool runner, and a test.
    #[must_use]
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// Install the wake callback invoked after any lifecycle change (#306 S2). It runs on the
    /// **changing** thread, so it must be cheap and must not block on the session's executor — the
    /// drivers' callbacks only call `Notify::notify_one`. A later call replaces the previous one.
    pub fn on_change(&self, waker: impl Fn() + Send + Sync + 'static) {
        *self.waker.lock().expect("task waker poisoned") = Some(Arc::new(waker));
    }

    /// Fire the installed wake callback, if any. Clone the callback out and release the lock
    /// BEFORE calling it, so a waker that (however indirectly) reaches back into the registry can
    /// never deadlock the changing thread.
    fn wake(&self) {
        let waker = self.waker.lock().expect("task waker poisoned").clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    /// Record a spawn and return its id. An empty brief is recorded as-is — the acceptance
    /// asserts on it, so silently repairing it would hide exactly the defect the registry exists
    /// to surface.
    pub fn register(&self, entry: TaskEntry) -> String {
        let id = entry.id.clone();
        self.entries.lock().unwrap().push(entry);
        self.wake();
        id
    }

    /// Move a child to a terminal state. Unknown ids are ignored (fail-open).
    pub fn finish(&self, id: &str, status: TaskStatus) {
        if let Some(entry) = self
            .entries
            .lock()
            .unwrap()
            .iter_mut()
            .find(|entry| entry.id == id)
        {
            entry.status = status;
        }
        self.wake();
    }

    /// Everything registered, in spawn order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<TaskEntry> {
        self.entries.lock().unwrap().clone()
    }

    /// How many children are still running — the input to the worker-cap rule.
    #[must_use]
    pub fn running(&self) -> usize {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.status == TaskStatus::Running)
            .count()
    }

    /// How many children were ever registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    /// Whether the registry has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, brief: &str, background: bool) -> TaskEntry {
        TaskEntry {
            id: id.into(),
            brief: brief.into(),
            description: None,
            agent_type: None,
            background,
            status: TaskStatus::Running,
        }
    }

    #[test]
    fn registers_counts_running_and_finishes() {
        let registry = TaskRegistry::new();
        registry.register(entry("a", "fix the pty test", false));
        registry.register(entry("b", "audit the CI gate", true));
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.running(), 2);
        assert_eq!(registry.snapshot()[0].brief, "fix the pty test");
        registry.finish("a", TaskStatus::Completed);
        assert_eq!(registry.running(), 1);
        // Unknown id is a quiet no-op.
        registry.finish("missing", TaskStatus::Failed);
        assert_eq!(registry.snapshot()[1].status, TaskStatus::Running);
    }
}
