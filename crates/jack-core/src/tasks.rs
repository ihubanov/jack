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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::task::AtomicWaker;
use jack_provider::ToolDefinition;
use serde_json::{json, Value};

use crate::agent::{ToolOutput, ToolRunner};
use crate::MutexExt;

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

/// Which clock expired for a child reported by [`TaskRegistry::mark_stalled`] (#306 S2).
///
/// Two clocks decide, so a bare `(id, idle_secs)` pair cannot tell the two failures apart: one
/// child never started streaming while the other started and then wedged. The notice emitter
/// needs that distinction, so the predicate names it here rather than inferring it from the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallCause {
    /// The model call was dispatched, no chunk had arrived, and the first-byte budget is spent.
    NoFirstChunk,
    /// Chunks had arrived, then the delta clock went idle for at least the stall limit.
    WedgedMidStream,
}

impl StallCause {
    /// The stable, machine-readable token a notice or trace line carries (#306 S2).
    ///
    /// A caller must not infer the cause from the child's id or activity text: this is the one
    /// spelling the two clocks are rendered under.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NoFirstChunk => "no-first-chunk",
            Self::WedgedMidStream => "wedged-mid-stream",
        }
    }

    /// The sentence a notice renders beside [`Self::label`], naming the clock that expired.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::NoFirstChunk => {
                "the model call was dispatched but produced no chunk within the first-byte budget \
                 (JACK_TTFB_SECS)"
            }
            Self::WedgedMidStream => {
                "streamed text stopped for longer than the stall limit (JACK_STALL_SECS)"
            }
        }
    }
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

/// The model-facing name of the targeted stop tool (#399).
pub const STOP_WORKER_TOOL_NAME: &str = "StopWorker";

/// The `StopWorker` tool as advertised to the lead (#399): stop exactly ONE running worker,
/// named by the label the lead sees (the spawn id is not visible to the model).
#[must_use]
pub fn stop_worker_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: STOP_WORKER_TOOL_NAME.into(),
        description: "Stop ONE running worker and leave every other worker running. Name it \
                      with `worker`: the label you gave it, or a unique fragment of that label. \
                      Use this instead of stopping all background agents when only one is \
                      finished, wrong, or no longer needed."
            .into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "worker": {
                    "type": "string",
                    "description": "The label of the single worker to stop."
                }
            },
            "required": ["worker"]
        }),
    }
}

/// A [`ToolRunner`] implementing `StopWorker` over the lead's [`TaskRegistry`] (#399).
///
/// Every other tool falls through to `inner`, so this runner can front the whole set. The stop
/// cancels exactly the one resolved child; every other child keeps running.
pub struct StopWorkerRunner {
    tasks: Arc<TaskRegistry>,
    inner: Option<Box<dyn ToolRunner>>,
}

impl StopWorkerRunner {
    /// Build a runner over the lead's task registry.
    pub fn new(tasks: Arc<TaskRegistry>) -> Self {
        Self { tasks, inner: None }
    }

    /// Hand every non-`StopWorker` tool to `inner`.
    pub fn with_inner(mut self, inner: Box<dyn ToolRunner>) -> Self {
        self.inner = Some(inner);
        self
    }
}

#[async_trait]
impl ToolRunner for StopWorkerRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        if tool != STOP_WORKER_TOOL_NAME {
            return match &self.inner {
                Some(inner) => inner.run(call_id, tool, input).await,
                None => ToolOutput {
                    content: format!("no tool runner configured; cannot run `{tool}`"),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                },
            };
        }
        let who = input
            .get("worker")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match self.tasks.stop(who) {
            Some(id) => ToolOutput {
                content: format!(
                    "stopped worker `{id}` (matched `{}`); every other worker is still running",
                    who.trim()
                ),
                blocks: None,
                transcript: None,
                is_error: false,
            },
            None => ToolOutput {
                content: format!(
                    "no single running worker matches `{}`: nothing was stopped (the name is \
                     unknown, already finished, or matches more than one worker — pass a more \
                     specific label)",
                    who.trim()
                ),
                blocks: None,
                transcript: None,
                is_error: true,
            },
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

/// A cancellation signal shared between a child's turn loop and whoever may stop it (#371).
///
/// This is the runtime-agnostic successor of the bare `Arc<AtomicBool>` #306 S2 polled at loop
/// boundaries: the flag stays the authority ([`Self::is_cancelled`]), and the paired waker lets an
/// **in-flight** tool call be interrupted rather than waiting for the child's next boundary. The
/// waker is an [`AtomicWaker`] and [`Self::cancel`] is safe from any thread, so the api needs no
/// executor of its own — the caller's runtime drives [`Self::cancelled`].
#[derive(Clone, Default)]
pub struct CancelToken(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    flag: AtomicBool,
    waker: AtomicWaker,
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancelToken {
    /// A fresh, un-cancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Idempotent; also wakes any loop parked on [`Self::cancelled`].
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
        self.0.waker.wake();
    }

    /// Whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst)
    }

    /// Resolve as soon as cancellation is requested — the arm a running tool call races against,
    /// so a cancel reaches a call already in flight, not only the next loop boundary.
    pub async fn cancelled(&self) {
        futures_util::future::poll_fn(|cx| {
            if self.is_cancelled() {
                return std::task::Poll::Ready(());
            }
            self.0.waker.register(cx.waker());
            // Re-check AFTER registering: a cancel that raced the registration woke nothing, but
            // the flag is already set, so the future must not stay parked.
            if self.is_cancelled() {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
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
    /// reads, and a live [`CancelToken`] in it would make every snapshot a shared handle.
    cancels: Mutex<HashMap<String, CancelToken>>,
    /// Per-spawn progress clocks (#306 S2), out of [`TaskEntry`] for the same reason. The child's
    /// observer captures its clock ONCE at dispatch, so the streamed hot path is a single relaxed
    /// store and takes no registry lock.
    clocks: Mutex<HashMap<String, Arc<ProgressClock>>>,
    /// The runtime-agnostic wake callback (#306 S2). Shared behind an `Arc` so a clone reaches the
    /// same callback; core stays free of a tokio type here, exactly as the channel's S1 hook was.
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for TaskRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entries = self.entries.lock_ok().len();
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
        *self.waker.lock_ok() = Some(Arc::new(waker));
    }

    /// Fire the installed wake callback, if any. Clone the callback out and release the lock
    /// BEFORE calling it, so a waker that (however indirectly) reaches back into the registry can
    /// never deadlock the changing thread.
    fn wake(&self) {
        let waker = self.waker.lock_ok().clone();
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
            .lock_ok()
            .insert(id.clone(), CancelToken::new());
        // Mint the progress clock before the entry exists, so an observer built the instant
        // `register` returns always finds its own clock.
        self.clocks.lock_ok().insert(id.clone(), Arc::default());
        self.entries.lock_ok().push(entry);
        self.wake();
        id
    }

    /// Move a child to a terminal state. Unknown ids are ignored (fail-open).
    pub fn finish(&self, id: &str, status: TaskStatus) {
        if let Some(entry) = self
            .entries
            .lock_ok()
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
        let mut entries = self.entries.lock_ok();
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
        let mut entries = self.entries.lock_ok();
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
        let mut entries = self.entries.lock_ok();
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

    /// Mark every live child that has stopped making **forward progress** as
    /// [`TaskStatus::Stalled`] and return the transitions `(id, idle seconds, cause)` so the
    /// caller can emit one notice each. `cause` says which clock expired — [`StallCause`] — so a
    /// notice can distinguish "no first chunk within the first-byte budget" from "wedged after
    /// deltas" without inspecting the id.
    ///
    /// Two clocks decide, not one (#306 S2): a child whose model call is still in flight and has
    /// not emitted its first chunk yet is *slow to start*, not stalled, until `ttfb` has elapsed
    /// since dispatch. Once a delta has arrived, `ttfb` no longer applies — a generation that
    /// streams and then wedges must fire, which is the case the flag exists to catch.
    ///
    /// Stall is a flag: nothing is cancelled, and [`Self::note_activity`] moves the child back to
    /// Running. `now` is a parameter so the transition is testable without sleeping.
    pub fn mark_stalled(
        &self,
        limit: Duration,
        ttfb: Duration,
        now: Instant,
    ) -> Vec<(String, u64, StallCause)> {
        // Snapshot the clocks before taking the entries lock: `register` takes clocks before
        // entries, so the reverse order here would be a lock-order inversion.
        let clocks: HashMap<String, Arc<ProgressClock>> = self.clocks.lock_ok().clone();
        let mut transitions = Vec::new();
        let mut entries = self.entries.lock_ok();
        for entry in entries.iter_mut() {
            if entry.status != TaskStatus::Running {
                continue;
            }
            let clock = clocks.get(&entry.id);
            let dispatched = clock.and_then(|clock| clock.dispatched_at());
            let delta = clock.and_then(|clock| clock.delta_at());
            let waiting_for_first_byte = delta.is_none()
                && dispatched.is_some_and(|start| now.saturating_duration_since(start) < ttfb);
            if waiting_for_first_byte {
                continue;
            }
            let mut last = entry.last_activity_at;
            if let Some(at) = delta {
                last = Some(last.map_or(at, |previous| previous.max(at)));
            }
            let Some(last) = last else {
                continue;
            };
            let idle = now.saturating_duration_since(last);
            if idle >= limit {
                // A delta that exists means text reached us and then stopped; its absence here
                // means the first-byte budget already expired above. The two are distinct causes,
                // and the id must never stand in for this fact.
                let cause = if delta.is_some() {
                    StallCause::WedgedMidStream
                } else {
                    StallCause::NoFirstChunk
                };
                entry.status = TaskStatus::Stalled;
                transitions.push((entry.id.clone(), idle.as_secs(), cause));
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
        let cancels = self.cancels.lock_ok();
        match cancels.get(id) {
            Some(token) => {
                token.cancel();
                drop(cancels);
                self.wake();
                true
            }
            None => false,
        }
    }

    /// Stop ONE worker, named by id or by the label the lead sees (#399).
    ///
    /// This is the primitive behind the `StopWorker` tool: the lead cannot see a spawn id, so the
    /// label (or a unique fragment of it) is the handle it actually has.
    ///
    /// The CLI's stop-all cancels every child at once, which is the wrong instrument for a lead
    /// running two: the failed one is stopped and the other must keep going. Resolution is by
    /// registry id, then by an exact label match, then by a substring that names exactly one live
    /// child — the model cannot see the spawn id, so the label is the handle it has; two matches
    /// is a refusal, never a guess at which worker to kill. Returns the stopped id, or `None`
    /// when nothing live matched (an already-finished child has nothing left to carry on).
    #[must_use]
    pub fn stop(&self, who: &str) -> Option<String> {
        let who = who.trim();
        if who.is_empty() {
            return None;
        }
        let id = {
            let entries = self.entries.lock_ok();
            let live: Vec<&TaskEntry> = entries
                .iter()
                .filter(|entry| entry.status.is_live())
                .collect();
            if let Some(entry) = live.iter().find(|entry| entry.id == who) {
                Some(entry.id.clone())
            } else if let Some(entry) = live
                .iter()
                .find(|entry| entry.label().eq_ignore_ascii_case(who))
            {
                Some(entry.id.clone())
            } else {
                let needle = who.to_ascii_lowercase();
                let mut hits = live
                    .iter()
                    .filter(|entry| entry.label().to_ascii_lowercase().contains(&needle))
                    .map(|entry| entry.id.clone());
                match (hits.next(), hits.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            }
        };
        let id = id?;
        // Outside the entries lock: `cancel` takes the cancels lock and wakes the driver.
        self.cancel(&id).then_some(id)
    }

    /// The progress clock for `id` (#306 S2). Captured once when the child's observer is built;
    /// the observer then writes it lock-free and the stall check reads it.
    #[must_use]
    pub fn clock(&self, id: &str) -> Option<Arc<ProgressClock>> {
        self.clocks.lock_ok().get(id).cloned()
    }

    /// The cancellation token for `id`, for an [`crate::Agent`] to poll at its loop boundaries
    /// and to race against an in-flight tool call (#371).
    #[must_use]
    pub fn cancellation(&self, id: &str) -> Option<CancelToken> {
        self.cancels.lock_ok().get(id).cloned()
    }

    /// Everything registered, in spawn order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<TaskEntry> {
        self.entries.lock_ok().clone()
    }

    /// The live-teammate block for the lead's system prompt (#306 S2, note 15459): rendered while
    /// any child is Running/Stalled, never persisted and never shown to the user as such. `None`
    /// when no child is live, so an idle session carries no extra prompt text.
    #[must_use]
    pub fn teammates_block(&self, now: Instant) -> Option<String> {
        let entries = self.entries.lock_ok();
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
            .lock_ok()
            .iter()
            .filter(|entry| entry.status.is_live())
            .count()
    }

    /// How many children were ever registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock_ok().len()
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

/// The default time-to-first-byte budget in seconds (#306 S2).
///
/// Deliberately a different knob from `JACK_STALL_SECS`, and larger by default: if the two shared
/// one value, "slow to produce its first token" and "wedged mid-stream" would be the same age and
/// the flag could not distinguish them.
pub const DEFAULT_TTFB_SECS: u64 = 600;

/// The stall threshold from `JACK_STALL_SECS` (#306 S2, note 15459 R4). A malformed value falls
/// back to the default: a typo must not switch the stall flag off.
#[must_use]
pub fn stall_limit_from_env() -> Duration {
    secs_from_env("JACK_STALL_SECS", DEFAULT_STALL_SECS)
}

/// The time-to-first-byte budget from `JACK_TTFB_SECS` (#306 S2), with the same fall-back rule as
/// [`stall_limit_from_env`].
#[must_use]
pub fn ttfb_budget_from_env() -> Duration {
    secs_from_env("JACK_TTFB_SECS", DEFAULT_TTFB_SECS)
}

fn secs_from_env(key: &str, default: u64) -> Duration {
    let secs = std::env::var(key)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default);
    Duration::from_secs(secs)
}

/// The monotonic epoch the lock-free progress clocks count from.
static CLOCK_BASE: OnceLock<Instant> = OnceLock::new();

/// The tick meaning "never stamped". Tick values are milliseconds since [`CLOCK_BASE`], so this
/// sentinel is unreachable in any real session.
const NO_TICK: u64 = u64::MAX;

fn clock_base() -> Instant {
    *CLOCK_BASE.get_or_init(Instant::now)
}

fn tick_of(instant: Instant) -> u64 {
    u64::try_from(instant.saturating_duration_since(clock_base()).as_millis())
        .unwrap_or(NO_TICK - 1)
}

fn instant_of(tick: u64) -> Option<Instant> {
    (tick != NO_TICK).then(|| clock_base() + Duration::from_millis(tick))
}

/// The two clocks a stall check reads for one child (#306 S2).
///
/// The child's own callbacks write them and the stall check reads them, so both fields are
/// atomics: the delta stamp runs once per streamed chunk and must never take the registry lock.
/// The registry's `last_activity_at` stays the coarse clock — it is not moved per chunk, because
/// that would be a lock and a wake on the hot path — and these supply the fine ones.
#[derive(Debug)]
pub struct ProgressClock {
    /// When the current (or most recent) model call was dispatched.
    dispatched: AtomicU64,
    /// When the current call's most recent streamed chunk arrived. Only a **delta** moves this:
    /// a keepalive or transport ping must not make a wedged generation look alive again.
    delta: AtomicU64,
}

impl Default for ProgressClock {
    fn default() -> Self {
        Self {
            dispatched: AtomicU64::new(NO_TICK),
            delta: AtomicU64::new(NO_TICK),
        }
    }
}

impl ProgressClock {
    /// Stamp that a model call is now in flight, and clear the previous call's delta so a call
    /// that has not produced its first chunk is distinguishable from one that stopped mid-stream.
    pub fn call_started(&self) {
        self.delta.store(NO_TICK, Ordering::Relaxed);
        self.dispatched
            .store(tick_of(Instant::now()), Ordering::Relaxed);
    }

    /// Stamp one streamed chunk.
    pub fn delta(&self) {
        self.delta.store(tick_of(Instant::now()), Ordering::Relaxed);
    }

    /// When the current (or most recent) model call was dispatched.
    #[must_use]
    pub fn dispatched_at(&self) -> Option<Instant> {
        instant_of(self.dispatched.load(Ordering::Relaxed))
    }

    /// When the current call's most recent streamed chunk arrived.
    #[must_use]
    pub fn delta_at(&self) -> Option<Instant> {
        instant_of(self.delta.load(Ordering::Relaxed))
    }

    /// Pin both clocks to chosen instants. The stall arms need controllable ages without
    /// sleeping, and the base epoch is process-global.
    #[cfg(test)]
    fn pin(&self, dispatched: Option<Instant>, delta: Option<Instant>) {
        self.dispatched
            .store(dispatched.map_or(NO_TICK, tick_of), Ordering::Relaxed);
        self.delta
            .store(delta.map_or(NO_TICK, tick_of), Ordering::Relaxed);
    }
}

/// The progress observer a dispatched child writes through (#306 S2, note 15459).
///
/// Deliberately thin: the child owns the callbacks and the registry owns the state, so this is
/// only the adapter between them and [`crate::TurnObserver`] stays free of a registry dependency.
pub struct TaskProgress {
    registry: Arc<TaskRegistry>,
    id: String,
    /// Captured once here so [`Self::text_delta`] is a single relaxed store: no map lookup, no
    /// registry lock on the streamed hot path.
    clock: Arc<ProgressClock>,
}

impl TaskProgress {
    /// An observer for the child registered as `id`.
    #[must_use]
    pub fn new(registry: Arc<TaskRegistry>, id: impl Into<String>) -> Self {
        let id = id.into();
        let clock = registry.clock(&id).unwrap_or_default();
        Self {
            registry,
            id,
            clock,
        }
    }
}

impl crate::TurnObserver for TaskProgress {
    /// A model call is being dispatched. Stamps the time-to-first-byte clock, so a call that has
    /// not produced its first chunk yet is not mistaken for a stalled one (#306 S2).
    fn model_call_start(&self) {
        self.clock.call_started();
    }

    /// Hot path — one callback per streamed chunk. The registry field `last_activity_at` stays
    /// untouched here (a per-chunk lock and wake would buy nothing: `text_done` stamps the same
    /// progress once per model call); the lock-free delta clock is what the stall check reads.
    fn text_delta(&self, _text: &str) {
        self.clock.delta();
    }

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

    /// #399: a lead stops ONE of two running workers by its label; the other keeps running.
    #[tokio::test]
    async fn stopping_one_worker_leaves_the_other_running() {
        let registry = TaskRegistry::shared();
        registry.register(entry("keep", "audit the gate", true));
        registry.register(entry("wrong", "rewrite the parser", true));
        let runner = StopWorkerRunner::new(Arc::clone(&registry));

        let out = runner
            .run(
                "call_1",
                STOP_WORKER_TOOL_NAME,
                &serde_json::json!({"worker": "rewrite the parser"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("`wrong`"), "{}", out.content);

        assert!(
            registry
                .cancellation("wrong")
                .expect("registered")
                .is_cancelled(),
            "the named worker must be stopped"
        );
        assert!(
            !registry
                .cancellation("keep")
                .expect("registered")
                .is_cancelled(),
            "the other worker must carry on"
        );
    }

    /// #326: a panic while the shared registry lock is held poisons it, and the registry must keep
    /// answering through the one recovery policy (`MutexExt::lock_ok`) instead of killing the
    /// session on the next acquisition.
    #[test]
    fn registry_recovers_from_a_poisoned_shared_lock() {
        let registry = TaskRegistry::shared();
        registry.register(entry("child-1", "audit the gate", false));

        // (a) Panic inside the locked section, on another thread.
        let poisoner = Arc::clone(&registry);
        let poison_thread = std::thread::spawn(move || {
            let _guard = poisoner.entries.lock_ok();
            panic!("holder panics while the registry lock is held");
        });
        let outcome = poison_thread.join();

        // (b) Non-vacuous: the holder really panicked AND the mutex is really poisoned.
        assert!(outcome.is_err(), "the lock holder must have panicked");
        assert!(
            registry.entries.is_poisoned(),
            "the registry lock must be poisoned, not merely contended"
        );

        // (c) The real recovery path: ordinary registry calls go through `lock_ok` and carry on.
        assert_eq!(registry.len(), 1);
        assert!(!registry.is_empty());
        assert_eq!(registry.snapshot()[0].id, "child-1");
    }

    #[test]
    fn a_stalled_child_still_counts_as_live_and_resumes_on_activity() {
        let registry = TaskRegistry::new();
        let started = Instant::now();
        let mut task = entry("slow", "watch CI", true);
        task.started_at = Some(started);
        task.last_activity_at = Some(started);
        registry.register(task);

        let stalled = registry.mark_stalled(
            Duration::from_secs(300),
            Duration::from_secs(600),
            started + Duration::from_secs(301),
        );
        assert_eq!(
            stalled,
            vec![("slow".to_string(), 301, StallCause::NoFirstChunk)]
        );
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

    /// An instant `secs` after the process epoch the progress clocks count from.
    fn at(secs: u64) -> Instant {
        clock_base() + Duration::from_secs(secs)
    }

    fn stall(registry: &TaskRegistry, now: Instant) -> Vec<(String, u64, StallCause)> {
        registry.mark_stalled(
            Duration::from_secs(DEFAULT_STALL_SECS),
            Duration::from_secs(DEFAULT_TTFB_SECS),
            now,
        )
    }

    /// Arm 0: chunks are still arriving, so the registry clock's age is not the verdict.
    #[test]
    fn a_streaming_call_that_outlives_the_stall_window_is_not_stalled() {
        let registry = TaskRegistry::new();
        let id = registry.register(entry("streamer", "long generation", true));
        let now = at(1_000);
        // What `text_done`-only activity looks like: the coarse clock is older than the window.
        registry.entries.lock_ok()[0].last_activity_at =
            Some(at(1_000 - (DEFAULT_STALL_SECS + 60)));
        // The child is visibly streaming: the last chunk landed five seconds ago.
        registry
            .clock(&id)
            .expect("minted at register")
            .pin(Some(at(400)), Some(at(995)));
        assert!(
            stall(&registry, now).is_empty(),
            "a call that is still emitting chunks is making progress"
        );
    }

    /// Arm 1: the case the flag exists to catch — text flowed, then the gateway wedged.
    #[test]
    fn a_generation_that_streams_then_wedges_is_stalled() {
        let registry = TaskRegistry::new();
        // A neutral id: the cause below must come from the code, never from the name.
        let id = registry.register(entry("child-a", "long generation", false));
        let now = at(1_000);
        registry.entries.lock_ok()[0].last_activity_at = Some(at(400));
        registry
            .clock(&id)
            .expect("minted at register")
            .pin(Some(at(200)), Some(at(400)));
        assert_eq!(
            stall(&registry, now),
            vec![("child-a".to_string(), 600, StallCause::WedgedMidStream)]
        );
    }

    /// A young call that wedges AFTER its first delta: dispatched at 900, chunks through 950,
    /// checked at 1260. The dispatch is only 360s old — inside the 600s first-byte budget — so a
    /// predicate that skipped every call younger than `ttfb` would miss it. The delta exists, so
    /// the first-byte gate does not apply and the 310s of silence is a mid-stream wedge.
    ///
    /// This is its own test, not a fold into Arm 1: without it the `delta.is_none() && dispatch
    /// recent` gate is an untested refinement (a call inside the budget must still fire).
    #[test]
    fn a_young_call_that_wedges_after_a_delta_is_stalled_inside_the_ttfb_budget() {
        let registry = TaskRegistry::new();
        // A neutral id: the cause below must come from the code, never from the name.
        let id = registry.register(entry("child-c", "long generation", false));
        let now = at(1_260);
        // The coarse clock is stale by itself; the delta clock is the one that decides here.
        registry.entries.lock_ok()[0].last_activity_at = Some(at(400));
        registry
            .clock(&id)
            .expect("minted at register")
            .pin(Some(at(900)), Some(at(950)));
        assert_eq!(
            stall(&registry, now),
            vec![("child-c".to_string(), 310, StallCause::WedgedMidStream)]
        );
    }

    /// Arm 2: dispatched, no chunk ever arrived, and the first-byte budget is spent.
    #[test]
    fn a_call_with_no_first_chunk_past_the_ttfb_budget_is_stalled() {
        let registry = TaskRegistry::new();
        // A neutral id: the cause below must come from the code, never from the name.
        let id = registry.register(entry("child-b", "long prompt", false));
        let now = at(1_000);
        registry.entries.lock_ok()[0].last_activity_at = Some(at(100));
        registry
            .clock(&id)
            .expect("minted at register")
            .pin(Some(at(300)), None);
        assert_eq!(
            stall(&registry, now),
            vec![("child-b".to_string(), 900, StallCause::NoFirstChunk)]
        );
    }

    /// Arm 3: a healthy slow start. The coarse clock is older than the stall window, but the
    /// call is younger than the first-byte budget — a one-clock predicate fires here.
    #[test]
    fn a_slow_first_chunk_inside_the_ttfb_budget_is_not_stalled() {
        let registry = TaskRegistry::new();
        let id = registry.register(entry("slow-start", "long prompt", false));
        let now = at(1_000);
        registry.entries.lock_ok()[0].last_activity_at = Some(at(600));
        registry
            .clock(&id)
            .expect("minted at register")
            .pin(Some(at(950)), None);
        assert!(
            stall(&registry, now).is_empty(),
            "no first chunk yet is not the same fact as no progress"
        );
    }

    /// The delta clock moves on streamed text and on nothing else: a tool round, a usage report,
    /// or a new call dispatch must not make a wedged generation look alive.
    #[test]
    fn only_a_delta_moves_the_delta_clock() {
        use crate::TurnObserver as _;

        let registry = Arc::new(TaskRegistry::new());
        let id = registry.register(entry("a", "audit", true));
        let clock = registry.clock(&id).expect("minted at register");
        let observer = TaskProgress::new(Arc::clone(&registry), id.clone());

        observer.tool_call("c1", "Bash", &Value::Null);
        observer.tool_result("c1", &Value::Null, false);
        observer.usage(10, 2);
        assert!(
            clock.delta_at().is_none(),
            "a tool round is not streamed text"
        );

        observer.model_call_start();
        assert!(
            clock.dispatched_at().is_some(),
            "a dispatched call stamps the first-byte clock"
        );
        assert!(
            clock.delta_at().is_none(),
            "a fresh call has no chunk yet, and that is a distinguishable state"
        );

        observer.text_delta("hello");
        assert!(
            clock.delta_at().is_some(),
            "streamed text moves the delta clock"
        );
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
        assert!(!token.is_cancelled());
        assert!(registry.cancel("a"));
        assert!(token.is_cancelled());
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
