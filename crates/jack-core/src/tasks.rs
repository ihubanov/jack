//! The **task registry** — the harness's own record that a child was dispatched (§11.5).
//!
//! A directive string is not evidence that a teammate exists; a spawned child is. The lead holds
//! one registry, the `Agent`-tool runner registers every child it spawns, and the registry is the
//! seam the acceptance test (and the worker cap) reads. It is deliberately small: an entry is the
//! spawn id, the brief the model wrote, and the child's lifecycle state.
//!
//! #306 S2 extends it into the **live** view: the child's start time, its last observable
//! activity (the tool it is running), its token totals, and a stall transition. The turn observer
//! ([`crate::TurnObserver`]) writes those from the child's own callbacks — the registry never
//! polls the child.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The lifecycle state of one dispatched child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    /// Spawned; the child has not reported yet.
    Running,
    /// The child returned normally.
    Completed,
    /// The child returned an error.
    Failed,
    /// No observable progress for longer than the stall threshold. A flag, never a cancellation:
    /// a stalled child keeps running and can become [`Self::Running`] again on its next activity.
    Stalled,
    /// The child returned because it was cancelled (its turn ended `Aborted`).
    Cancelled,
}

impl TaskStatus {
    /// The trace spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stalled => "stalled",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether this state means "the child still exists and may make progress".
    #[must_use]
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::Stalled)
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
    /// When the spawn was recorded (monotonic; `None` only for a hand-built test entry).
    pub started_at: Option<Instant>,
    /// The last callback the child made — model call or tool activity. The stall check compares
    /// against this, so it advances on every observable step, not only on tool calls.
    pub last_activity_at: Option<Instant>,
    /// The most recent activity, rendered for the live view (`"Read crates/…/agent.rs"`).
    pub activity: String,
    /// Cumulative input tokens across the child's model calls.
    pub input_tokens: u64,
    /// Cumulative output tokens across the child's model calls.
    pub output_tokens: u64,
}

impl TaskEntry {
    /// The short label a status line shows: the model-supplied description, else the brief
    /// (trimmed for display), else the agent type.
    ///
    /// The brief outranks the agent type because the status line renders the type as its own
    /// field — letting the type win here printed the same word twice and hid what the child was
    /// actually asked to do.
    #[must_use]
    pub fn label(&self) -> &str {
        let brief = self.brief.trim();
        self.description
            .as_deref()
            .filter(|description| !description.trim().is_empty())
            .or_else(|| (!brief.is_empty()).then_some(brief))
            .or(self.agent_type.as_deref())
            .unwrap_or(brief)
    }

    /// Seconds since the spawn, when the entry carries a start time.
    #[must_use]
    pub fn elapsed_secs(&self, now: Instant) -> Option<u64> {
        self.started_at
            .map(|started| now.saturating_duration_since(started).as_secs())
    }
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
    /// Per-spawn cancellation tokens, kept OUT of [`TaskEntry`]: an entry is data a renderer
    /// reads, and a live `Arc<AtomicBool>` in it would make every snapshot a shared handle.
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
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
    ///
    /// A start time supplied by the caller is preserved (a test can pin it); otherwise it is
    /// stamped now. A cancellation token is minted for this spawn even when no one has asked for
    /// it yet, so [`Self::cancellation`] is never `None` for a registered child.
    pub fn register(&self, mut entry: TaskEntry) -> String {
        let now = Instant::now();
        if entry.started_at.is_none() {
            entry.started_at = Some(now);
        }
        if entry.last_activity_at.is_none() {
            entry.last_activity_at = Some(now);
        }
        let id = entry.id.clone();
        self.cancels
            .lock()
            .expect("task cancels poisoned")
            .insert(id.clone(), Arc::new(AtomicBool::new(false)));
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

    /// Record observable progress: the tool the child is running (or any callback). Stamps
    /// `last_activity_at`, so the stall window restarts, and un-stalls a [`TaskStatus::Stalled`]
    /// child — a child that moved again is running again. Terminal entries are left alone.
    pub fn note_activity(&self, id: &str, activity: impl Into<String>) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            if !entry.status.is_live() {
                return;
            }
            entry.status = TaskStatus::Running;
            entry.last_activity_at = Some(Instant::now());
            entry.activity = truncate_activity(activity.into());
        }
        drop(entries);
        self.wake();
    }

    /// Stamp progress without changing the rendered activity (a completed text stream, a finished
    /// tool call). Same un-stall rule as [`Self::note_activity`]: a child that moved again is
    /// Running again. Terminal entries are left alone.
    pub fn touch(&self, id: &str) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            if !entry.status.is_live() {
                return;
            }
            entry.status = TaskStatus::Running;
            entry.last_activity_at = Some(Instant::now());
        }
        drop(entries);
        self.wake();
    }

    /// Accumulate a model call's token usage for `id` and treat it as activity (a served call is
    /// progress even when it produces no tool round). Terminal entries are left alone.
    pub fn add_usage(&self, id: &str, input: u64, output: u64) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            if !entry.status.is_live() {
                return;
            }
            entry.status = TaskStatus::Running;
            entry.last_activity_at = Some(Instant::now());
            entry.input_tokens = entry.input_tokens.saturating_add(input);
            entry.output_tokens = entry.output_tokens.saturating_add(output);
        }
        drop(entries);
        self.wake();
    }

    /// Mark every live child that has been silent for at least `limit` as [`TaskStatus::Stalled`]
    /// and return the transitions (id, idle seconds) so the caller can emit one notice each.
    ///
    /// Stall is a flag: nothing is cancelled, and [`Self::note_activity`] moves the child back to
    /// Running. `now` is a parameter so the transition is testable without sleeping.
    pub fn mark_stalled(&self, limit: Duration, now: Instant) -> Vec<(String, u64)> {
        let mut transitions = Vec::new();
        let mut entries = self.entries.lock().unwrap();
        for entry in entries.iter_mut() {
            if entry.status != TaskStatus::Running {
                continue;
            }
            let Some(last) = entry.last_activity_at else {
                continue;
            };
            let idle = now.saturating_duration_since(last);
            if idle >= limit {
                entry.status = TaskStatus::Stalled;
                transitions.push((entry.id.clone(), idle.as_secs()));
            }
        }
        drop(entries);
        if !transitions.is_empty() {
            self.wake();
        }
        transitions
    }

    /// Request cancellation of `id`: set its token and wake the driver. The child stops at its
    /// next model/tool boundary and the dispatcher finishes the entry as
    /// [`TaskStatus::Cancelled`]. Returns `false` for an unknown or already-terminal child.
    pub fn cancel(&self, id: &str) -> bool {
        let cancels = self.cancels.lock().expect("task cancels poisoned");
        match cancels.get(id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                drop(cancels);
                self.wake();
                true
            }
            None => false,
        }
    }

    /// The cancellation token for `id`, for an [`crate::Agent`] to poll at its loop boundaries.
    #[must_use]
    pub fn cancellation(&self, id: &str) -> Option<Arc<AtomicBool>> {
        self.cancels
            .lock()
            .expect("task cancels poisoned")
            .get(id)
            .cloned()
    }

    /// Everything registered, in spawn order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<TaskEntry> {
        self.entries.lock().unwrap().clone()
    }

    /// The live-teammate block for the lead's system prompt (#306 S2, note 15459): rendered while
    /// any child is Running/Stalled, never persisted and never shown to the user as such. `None`
    /// when no child is live, so an idle session carries no extra prompt text.
    #[must_use]
    pub fn teammates_block(&self, now: Instant) -> Option<String> {
        let entries = self.entries.lock().unwrap();
        let mut block = String::new();
        for entry in entries.iter().filter(|entry| entry.status.is_live()) {
            let mut parts: Vec<String> = Vec::new();
            parts.push(entry.label().to_string());
            if let Some(kind) = entry.agent_type.as_deref() {
                parts.push(kind.to_string());
            }
            if !entry.activity.is_empty() {
                parts.push(entry.activity.clone());
            }
            if let Some(secs) = entry.elapsed_secs(now) {
                parts.push(format!("{secs}s"));
            }
            if entry.input_tokens > 0 || entry.output_tokens > 0 {
                parts.push(format!(
                    "{}in/{}out tok",
                    entry.input_tokens, entry.output_tokens
                ));
            }
            if entry.status == TaskStatus::Stalled {
                parts.push("STALLED".to_string());
            }
            if block.is_empty() {
                block.push_str("<teammates>");
            }
            block.push_str("\n- ");
            block.push_str(&parts.join(" · "));
        }
        if block.is_empty() {
            return None;
        }
        block.push_str("\n</teammates>");
        Some(block)
    }

    /// How many children are still live (running or stalled) — the input to the worker-cap rule.
    /// A stalled child is NOT finished: it still holds its slot and may resume.
    #[must_use]
    pub fn running(&self) -> usize {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.status.is_live())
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

/// ISO-8601-ish activity budget: one status row, never a wrapped line. Truncation is on a char
/// boundary so a non-ASCII path cannot panic the observer.
fn truncate_activity(mut activity: String) -> String {
    const MAX: usize = 80;
    if activity.chars().count() <= MAX {
        return activity;
    }
    let mut end = 0;
    for (taken, (offset, _)) in activity.char_indices().enumerate() {
        if taken == MAX {
            end = offset;
            break;
        }
    }
    activity.truncate(end);
    activity
}

/// The default stall threshold in seconds (#306 S2, note 15459 R4).
pub const DEFAULT_STALL_SECS: u64 = 300;

/// The stall threshold from `JACK_STALL_SECS` (#306 S2, note 15459 R4). A malformed value falls
/// back to the default: a typo must not switch the stall flag off.
#[must_use]
pub fn stall_limit_from_env() -> Duration {
    let secs = std::env::var("JACK_STALL_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_STALL_SECS);
    Duration::from_secs(secs)
}

/// The progress observer a dispatched child writes through (#306 S2, note 15459).
///
/// Deliberately thin: the child owns the callbacks and the registry owns the state, so this is
/// only the adapter between them and [`crate::TurnObserver`] stays free of a registry dependency.
pub struct TaskProgress {
    registry: Arc<TaskRegistry>,
    id: String,
}

impl TaskProgress {
    /// An observer for the child registered as `id`.
    #[must_use]
    pub fn new(registry: Arc<TaskRegistry>, id: impl Into<String>) -> Self {
        Self {
            registry,
            id: id.into(),
        }
    }
}

impl crate::TurnObserver for TaskProgress {
    /// Hot path — one callback per streamed chunk. [`Self::text_done`] stamps the same progress
    /// once the call's text is complete, so waking per chunk would buy nothing and cost a lock.
    fn text_delta(&self, _text: &str) {}

    fn text_done(&self) {
        self.registry.touch(&self.id);
    }

    fn tool_call(&self, _call_id: &str, name: &str, input: &Value) {
        let target = tool_target(input);
        let activity = if target.is_empty() {
            name.to_string()
        } else {
            format!("{name} {target}")
        };
        self.registry.note_activity(&self.id, activity);
    }

    fn tool_result(&self, _call_id: &str, _content: &Value, _is_error: bool) {
        self.registry.touch(&self.id);
    }

    fn usage(&self, input_tokens: u32, output_tokens: u32) {
        self.registry
            .add_usage(&self.id, u64::from(input_tokens), u64::from(output_tokens));
    }
}

/// The first path/command-looking argument of a tool call — the one token the live row shows.
fn tool_target(input: &Value) -> &str {
    const KEYS: [&str; 6] = ["file_path", "path", "command", "pattern", "query", "url"];
    let Some(map) = input.as_object() else {
        return "";
    };
    for key in KEYS {
        if let Some(text) = map.get(key).and_then(Value::as_str) {
            return text;
        }
    }
    map.values().find_map(Value::as_str).unwrap_or("")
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
            started_at: None,
            last_activity_at: None,
            activity: String::new(),
            input_tokens: 0,
            output_tokens: 0,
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

    #[test]
    fn a_stalled_child_still_counts_as_live_and_resumes_on_activity() {
        let registry = TaskRegistry::new();
        let started = Instant::now();
        let mut task = entry("slow", "watch CI", true);
        task.started_at = Some(started);
        task.last_activity_at = Some(started);
        registry.register(task);

        let stalled =
            registry.mark_stalled(Duration::from_secs(300), started + Duration::from_secs(301));
        assert_eq!(stalled, vec![("slow".to_string(), 301)]);
        assert_eq!(registry.snapshot()[0].status, TaskStatus::Stalled);
        assert_eq!(
            registry.running(),
            1,
            "a stall is a flag, not a finish — the slot is still held"
        );

        registry.note_activity("slow", "Bash cargo test");
        assert_eq!(registry.snapshot()[0].status, TaskStatus::Running);
        assert_eq!(registry.snapshot()[0].activity, "Bash cargo test");
    }

    #[test]
    fn activity_is_bounded_and_tokens_accumulate() {
        let registry = TaskRegistry::new();
        registry.register(entry("a", "audit", true));
        registry.note_activity("a", "Read ".to_string() + &"x".repeat(200));
        assert_eq!(registry.snapshot()[0].activity.chars().count(), 80);
        registry.add_usage("a", 120, 30);
        registry.add_usage("a", 80, 20);
        let task = &registry.snapshot()[0];
        assert_eq!((task.input_tokens, task.output_tokens), (200, 50));
    }

    #[test]
    fn cancel_sets_the_token_and_ignores_unknown_ids() {
        let registry = TaskRegistry::new();
        registry.register(entry("a", "audit", true));
        let token = registry
            .cancellation("a")
            .expect("a registered child has a token");
        assert!(!token.load(Ordering::SeqCst));
        assert!(registry.cancel("a"));
        assert!(token.load(Ordering::SeqCst));
        assert!(!registry.cancel("missing"));
    }

    #[test]
    fn the_label_prefers_description_then_brief_then_type() {
        let mut task = entry("s", "  watch CI  ", true);
        task.agent_type = Some("Explore".into());
        assert_eq!(
            task.label(),
            "watch CI",
            "a whitespace-free brief is trimmed and outranks the type"
        );

        task.description = Some("survey the parser".into());
        assert_eq!(
            task.label(),
            "survey the parser",
            "the model's description outranks the brief"
        );

        task.description = Some("   ".into());
        assert_eq!(
            task.label(),
            "watch CI",
            "a blank description is not a label — the blank test is on the trimmed value"
        );

        task.brief = "  ".into();
        assert_eq!(
            task.label(),
            "Explore",
            "with no usable title the type is the label"
        );
    }

    #[test]
    fn the_teammates_block_renders_live_children_only() {
        let registry = TaskRegistry::new();
        let started = Instant::now();
        let mut slow = entry("s", "watch CI", true);
        slow.agent_type = Some("Explore".into());
        slow.started_at = Some(started);
        slow.last_activity_at = Some(started);
        registry.register(slow);
        let mut done = entry("d", "audit the gate", false);
        done.started_at = Some(started);
        registry.register(done);
        registry.note_activity("s", "Bash cargo test");
        registry.add_usage("s", 120, 30);
        registry.finish("d", TaskStatus::Completed);

        let block = registry
            .teammates_block(started + Duration::from_secs(5))
            .expect("one live child");
        assert!(block.starts_with("<teammates>"));
        assert!(block.contains("watch CI"), "{block}");
        assert!(block.contains("Explore"), "{block}");
        assert!(block.contains("Bash cargo test"), "{block}");
        assert!(block.contains("120in/30out tok"), "{block}");
        assert!(
            !block.contains("audit the gate"),
            "a finished child is not a live teammate: {block}"
        );

        registry.finish("s", TaskStatus::Completed);
        assert!(
            registry.teammates_block(started).is_none(),
            "no live child means no block — an idle prompt carries no extra text"
        );
    }
}
