//! # jack-tui — the `Ui` seam
//!
//! This crate owns Jack's `Ui` trait and the headless renderer that implements it.
//! It is a **leaf**: it depends on neither `jack-core` nor any other Jack crate, so
//! `jack-core` can depend on it to drive whichever renderer is in play — the headless
//! `-p` path, the ratatui TUI (M5), or an out-of-tree renderer (herdr) — without core
//! ever knowing which one it is.
//!
//! ## The two directions
//!
//! `Ui` is the whole interaction boundary between the agent loop and the user. It moves
//! data both ways and nothing else:
//!
//! - **core → ui**: [`UiEvent`]s are pushed with [`Ui::emit`] — streamed model text,
//!   tool-call lifecycle, notices, the terminal stop reason.
//! - **ui → core**: [`InputEvent`]s are pulled with [`Ui::next_input`] — a submitted
//!   prompt, an interrupt, a quit. In an interactive renderer this future resolves when
//!   the user types; in [`HeadlessUi`] it resolves immediately from a scripted queue (or
//!   never yields a `Submit`, for a non-interactive `-p` run).
//!
//! Permission is the one place the loop must block on the human: [`Ui::request_permission`]
//! returns the user's [`PermissionDecision`]. A headless renderer answers from policy.
//!
//! ## Interior mutability
//!
//! Implementations are reached through `&self` and must be `Send + Sync`, because `core`
//! will hold an `Arc<dyn Ui>` and call it from both the streaming loop and spawned tool
//! tasks. A renderer that needs mutable state (the ratatui terminal, a scripted input
//! queue) keeps it behind a `Mutex`/channel of its own. This keeps the *contract* free of
//! locking policy instead of forcing every caller to guess.
//!
//! ## Clean-room note
//!
//! This trait is Jack's own design (§5 of the plan names `Ui` as a seam). It does not
//! reproduce behaviour of another implementation, so it carries no fixture — see
//! `docs/provenance.md`. The *behavior* a renderer must match is captured later, per
//! event, against the shipped CLI.

#![deny(missing_docs)]

pub mod asset_menu;
pub mod build_stamp;
pub mod composer;
pub mod headless;
#[cfg(feature = "herdr")]
pub mod herdr;
pub mod highlight;
pub mod irc;
pub mod keymap;
pub mod model_picker;
pub mod notice;
pub mod path_complete;
pub mod permission_dialog;
pub mod question_dialog;
pub mod rewind;
pub mod session_picker;
pub mod slash_menu;
pub mod splash;
pub mod status;
pub mod stream_batch;
pub mod stream_json;
pub mod theme;
pub mod tool_render;
#[cfg(feature = "tui")]
pub mod tui;
// #700: the per-main-build version — `MAJOR.MINOR` from the latest `vX.Y.0` tag, `PATCH` from
// the commit count since it. `build.rs` includes this SAME file, so the value the build bakes
// in and the value `cargo test` exercises come from one implementation, not two that drift.
pub mod version_from_tag;
// #253: the one scrolling viewport every list that can outgrow its box shares.
pub mod viewport;

pub use composer::Composer;
pub use headless::{HeadlessUi, OutputFormat};
#[cfg(feature = "herdr")]
pub use herdr::HerdrPublisher;
pub use keymap::{
    composer_key, dialog_key, ComposerKey, DialogKey, Key, KeyCode, Keymap, PermMode,
    PointerAction, PointerKind,
};
pub use model_picker::ModelPicker;
pub use permission_dialog::PermissionDialog;
pub use question_dialog::{
    DialogChoice, DialogQuestion, QuestionDialog, QuestionKey, QuestionOutcome,
};
pub use rewind::{Checkpoint, RewindChoice, RewindDialog, RewindScope};
pub use session_picker::{SessionChoice, SessionPicker, SessionRow};
pub use splash::SplashMode;
pub use status::{effort_status_token, header_line, POOL_WAIT_VERB};

/// #782: the pool the main thread is blocked on, shared by `Arc` between the turn loop and the
/// renderer.
///
/// The pool blocks the turn thread INSIDE one call, so there is no point between arming and return
/// at which an event could be carried: a pushed event would be delivered after the wait was over.
/// These are the numbers the row needs, read live by the ticker, in one atomic struct so a frame
/// never mixes the counts of two different waits.
///
/// `subtasks` is the frontier the pool was handed and `tools` the pooled children's own call count
/// — both observed, never estimated. `started` is the wait's clock, so the row can draw the elapsed
/// figure the operator actually wants; it is `None` when nothing is being waited on.
#[derive(Debug, Default)]
pub struct PoolWait {
    /// How many subtasks the pool is working through. `0` with `started: Some(_)` is still a wait.
    pub subtasks: std::sync::atomic::AtomicUsize,
    /// Tool calls the pooled subtasks have made since the wait began.
    pub tools: std::sync::atomic::AtomicUsize,
    /// When the wait began, or `None` when no pool is running.
    pub started: std::sync::Mutex<Option<std::time::Instant>>,
    /// #120 crit 4: the round's rows and their state, in claim order.
    ///
    /// `subtasks` is the frontier's SIZE, which says a wait exists but not what it is doing: three
    /// rows read identically as `2 subtasks` whether they are starting, running or finishing, and a
    /// round that spends forty minutes on one row is indistinguishable from a hang — the exact
    /// "what is the graph doing" the criterion asks the footer to answer.
    ///
    /// Filled from the renderer's own child events, not a second cross-crate seam. The pool's
    /// children already arrive as `AgentStarted` labelled `graph subtask <id>` and end on
    /// `AgentFinished`/`AgentSettled`; only the STATE between start and end was missing. Rows are
    /// keyed on that id, so a duplicate lifecycle event can never make the footer claim two rows.
    pub rows: std::sync::Mutex<Vec<PoolRow>>,
}

/// The `description` a pooled subtask is spawned with, ahead of its graph node id (#120 crit 4).
///
/// It is the bridge between the pool and the footer: the child's `AgentStarted` already carries the
/// description as its label, so this prefix is how the renderer tells a graph row from an ordinary
/// child. Defined here and used by the spawner (`crates/jack-cli/src/subagents.rs`) so the two can
/// never disagree about the spelling.
pub const GRAPH_SUBTASK_LABEL: &str = "graph subtask ";

/// The `detail` an `AgentFinished` carries when **Esc** stopped the child, rather than the child
/// ending on its own (#120 crit 4).
///
/// It rides `detail` because that field is free exactly here: `subagents.rs` fills it only on
/// error, so a `detail` beside `ok = true` never meant anything before. That keeps the fix off
/// the `TurnObserver` trait, which lives in `jack-core` and is shared with every other observer.
/// A cancelled child reports `ok = true` — the stop is the operator's, and the partial findings
/// are real — so without this marker its row lands in `Done` and the footer calls a stopped
/// subtask finished, on the one exit path crit 4 has to demonstrate.
pub const SUBTASK_CANCELLED_DETAIL: &str = "stopped by Esc";

/// One subtask of the armed round, as the footer names it (#120 crit 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolRow {
    /// The row's spawn id — the key every later child event carries, so it is what a state change
    /// matches on.
    pub id: String,
    /// The plan's own line for the row (the graph node id the pool labelled it with).
    pub label: String,
    /// What the row is doing.
    pub state: SubtaskState,
}

/// How one pooled subtask stands (#120 crit 4).
///
/// Taken from the terminal's own events rather than guessed: `Running` on the child's start, `Done`
/// or `Exhausted` on its outcome. There is deliberately no `Pending` — a row enters the list when
/// the pool actually spawns it, so the footer never claims work that has not begun.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtaskState {
    /// The child is executing.
    Running,
    /// The child finished and reported success.
    Done,
    /// The child ended failed (its read budget, a hard tool failure).
    Exhausted,
    /// The child's loop stopped, verdict still behind the §13 capture.
    Settled,
    /// Esc stopped the child (#120 crit 4). Distinct from [`Self::Exhausted`] because the stop is
    /// the operator's and the findings it had gathered are real — and distinct from [`Self::Done`],
    /// which is where a cancelled row used to land, since a cancelled child still reports `ok`.
    Cancelled,
}

impl SubtaskState {
    /// The footer's word for this state.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Exhausted => "failed",
            Self::Settled => "settling",
            Self::Cancelled => "cancelled",
        }
    }
}

impl PoolWait {
    /// Arm the wait for `subtasks` rows: counts reset, clock starts, tool total zero, rows dropped.
    pub fn arm(&self, subtasks: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.subtasks.store(subtasks, Relaxed);
        self.tools.store(0, Relaxed);
        self.rows.lock().unwrap().clear();
        *self.started.lock().unwrap() = Some(std::time::Instant::now());
    }

    /// Whether a wait is running — the gate a caller checks before it records a row.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.started.lock().unwrap().is_some()
    }

    /// Add a row the pool just spawned, or move an existing one to `state`.
    ///
    /// Idempotent on `id`: a repeated lifecycle event changes the state and not the identity.
    pub fn set_row(&self, id: &str, label: &str, state: SubtaskState) {
        let mut rows = self.rows.lock().unwrap();
        match rows.iter_mut().find(|row| row.id == id) {
            Some(row) => row.state = state,
            None => rows.push(PoolRow {
                id: id.to_string(),
                label: label.to_string(),
                state,
            }),
        }
    }

    /// Move an EXISTING row to `state`, and say whether there was one.
    ///
    /// The finish and settle arms must not insert: an armed round can contain children that are not
    /// graph rows at all (the lead's own `Explore`, say), and their `AgentFinished` carries no label
    /// to identify them by. Inserting on those would add a row the pool never claimed — a phantom
    /// that inflates the tally while the `· label` half stays blank for it.
    pub fn advance_row(&self, id: &str, state: SubtaskState) -> bool {
        match self
            .rows
            .lock()
            .unwrap()
            .iter_mut()
            .find(|row| row.id == id)
        {
            Some(row) => {
                row.state = state;
                true
            }
            None => false,
        }
    }

    /// The armed round's rows, in claim order.
    #[must_use]
    pub fn rows(&self) -> Vec<PoolRow> {
        self.rows.lock().unwrap().clone()
    }

    /// Count one more tool call from a pooled subtask.
    pub fn bump_tool(&self) {
        self.tools
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// End the wait. A late bump after this changes nothing, because `started` is what gates the
    /// row — the counts are only read while it is `Some`.
    pub fn clear(&self) {
        *self.started.lock().unwrap() = None;
    }

    /// `(subtasks, tools, elapsed)` while a wait is running, else `None`.
    #[must_use]
    pub fn snapshot(&self) -> Option<(usize, usize, std::time::Duration)> {
        use std::sync::atomic::Ordering::Relaxed;
        let started = (*self.started.lock().unwrap())?;
        Some((
            self.subtasks.load(Relaxed),
            self.tools.load(Relaxed),
            started.elapsed(),
        ))
    }
}
pub use stream_batch::coalesce_stream_events;
pub use stream_json::{AssistantEvent, McpServerStatus, PluginRef, ResultEvent, SessionInit};
pub use theme::{Rgb, Theme, Token};
pub use tool_render::{Tone, ToolKind, ToolRow};
// #758: which zone the display clock renders in. Exported so the runner can resolve `ui.clock`
// once at launch, exactly as it resolves the theme, instead of the renderer reading env per frame.
#[cfg(feature = "tui")]
pub use tui::ClockZone;
// The ratatui backend bound `TuiUi<B>` is generic over, re-exported so a downstream driver
// (jack-cli's interactive loop) can name it without taking its own ratatui dependency.
#[cfg(feature = "tui")]
pub use ratatui::backend::Backend;
// #349: ratatui's in-memory backend, re-exported for the same reason as `Backend` — a downstream
// crate's test can build a `TuiUi<TestBackend>` without taking its own ratatui dependency. This is
// ratatui's own public type; nothing that was not already reachable is exposed.
#[cfg(feature = "tui")]
pub use ratatui::backend::TestBackend;
#[cfg(feature = "tui")]
pub use tui::{BlockKey, MenuKey, MouseHint, ScrollCmd, TuiUi};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Monotonic turn counter, unique within a session.
pub type TurnId = u64;

/// Identifier for a single tool invocation, echoed back by the model's wire protocol.
pub type CallId = String;

/// Why a turn stopped. Mirrors the terminal conditions of the model's Messages wire
/// format (§4.1); `ToolUse` is not terminal — the loop continues with tool results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its answer.
    EndTurn,
    /// Output hit the token ceiling.
    MaxTokens,
    /// A configured stop sequence was produced.
    StopSequence,
    /// The model requested a tool; the agent loop continues.
    ToolUse,
    /// The user interrupted the turn.
    Interrupted,
    /// #919: the turn stopped because a **verify allowance ran out** — not because anything broke.
    ///
    /// Kept apart from [`Self::Error`] because of the operator rule behind the issue: *a budget
    /// never stops the job*, and the two need different words. `Error` says "this run is
    /// defective"; a spent budget says "the work stopped being proved, and the gap is named". The
    /// same run under `Error` was read by a harness as a failure and retried as one.
    BudgetExhausted,
    /// The turn ended in an error.
    Error,
}

impl StopReason {
    /// The footer text a terminal renderer may draw for this stop reason, or `None` when there is
    /// **nothing worth saying** (#145).
    ///
    /// The wire vocabulary (`end_turn`, `max_tokens`, `tool_use`, …) is the `serde`/`stream-json`
    /// spelling (`stream_json::stop_reason_str`) and must **never** be drawn as UI text: a user
    /// does not read `end_turn`. #132 "fixed" the literal `EndTurn` by mapping it to a display
    /// form — and the display form *was* the wire value, so the footer read `end_turn` and the
    /// gate (which asserted the literal `EndTurn`) stayed green. There is deliberately **no**
    /// `Display` impl now: the only way to a string is this method, whose `None` arms make the
    /// normal case draw nothing at all (a finished turn needs no footer) and whose `Some` arms are
    /// plain English, disjoint from every wire spelling.
    #[must_use]
    pub fn footer(&self) -> Option<&'static str> {
        match self {
            // A normal end of turn, and the non-terminal tool-use hand-off, say nothing.
            StopReason::EndTurn | StopReason::ToolUse => None,
            StopReason::MaxTokens => Some("output limit reached"),
            StopReason::StopSequence => Some("halted early"),
            StopReason::Interrupted => Some("cancelled"),
            // #919: says what happened and that the run may continue, rather than "failed".
            StopReason::BudgetExhausted => Some("stopped: evidence gap"),
            StopReason::Error => Some("failed"),
        }
    }
}

/// Token usage for a run, from the provider's terminal usage report.
///
/// Deliberately minimal: only the counts the provider actually reports. The `result`
/// frame's richer usage (cache tiers, `server_tool_use`, …) is not fabricated here —
/// absent buckets are emitted as `null`/zero and documented as an M1 gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunUsage {
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Completion tokens.
    pub output_tokens: u64,
    /// #657: how many model calls this run made. Every one is billed.
    #[serde(default)]
    pub calls: u32,
    /// #657: how many of those calls reported **no** count.
    ///
    /// Non-zero means the sums above under-report the run's cost, and that must stay visible
    /// instead of being folded in. A boolean cannot say it: "did anything report?" cannot
    /// distinguish a complete measurement from a run whose first round reported and tenth did not.
    #[serde(default)]
    pub unreported_calls: u32,
    /// #661: prompt tokens the provider served from its **prefix cache**, summed across the run.
    ///
    /// `None` until some model call reports a cache breakdown, then a running sum — the same
    /// discipline as the counts above, never a defaulted `0`. This is a **breakdown of**
    /// `input_tokens`, not an addition to it: the OpenAI `usage` shape counts cached tokens inside
    /// `prompt_tokens`, so adding would double a warm prefix's prompt cost.
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    /// #661: prompt tokens written **to** the provider's prefix cache, on the same terms as
    /// [`Self::cache_read_input_tokens`].
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
}

impl RunUsage {
    /// Whether this is a **complete** measurement: a call ran and every call reported.
    #[must_use]
    pub fn reported(&self) -> bool {
        self.calls > 0 && self.unreported_calls == 0
    }

    /// Whether there is any number worth emitting. A partial total IS a number (a real
    /// under-report); with no call reporting there is none, and the frame emits `null`.
    #[must_use]
    pub fn measured(&self) -> bool {
        self.calls > self.unreported_calls
    }
}

/// One live detached child, as the background-task view draws it (#295 gap 2b).
///
/// A plain row on purpose: this crate is a leaf and must not depend on the task registry's own
/// entry type. The driver maps its registry entry onto this shape, so the renderer gets the
/// identity it needs (what the child is doing, what it was asked to do, for how long) without
/// learning where that identity came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundTaskRow {
    /// The spawn id — the same id `TaskStop`/`TaskOutput` name.
    pub id: String,
    /// The short human label: the model's description, else its brief, else the agent type.
    pub label: String,
    /// The child's agent type, when one was named (`Explore`, `general-purpose`, …).
    #[serde(default)]
    pub agent_type: Option<String>,
    /// The most recent activity the child reported, rendered for the live view.
    #[serde(default)]
    pub activity: String,
    /// The command line this row runs, when the producer knows it (#432).
    ///
    /// A background shell keeps its command in the task's `brief`, not in `activity` (which stays
    /// empty — `progressed` deliberately does not overwrite it), and a watch keeps it in `target`.
    /// The `^B` preview names the command before the output bytes, so the row carries it rather
    /// than letting the renderer show a bare `output` heading.
    #[serde(default)]
    pub command: Option<String>,
    /// The lifecycle state, in the wire spelling (`running`, `stalled`, `settled`).
    pub status: String,
    /// What kind of background work this row is: [`KIND_AGENT`] for a sub-agent, [`KIND_SHELL`]
    /// for a `run_in_background` shell, [`KIND_MONITOR`] for an armed `Monitor` watch (#617,
    /// #772). [`KIND_CHILD`] is the umbrella for a producer that knows only "detached child".
    ///
    /// The panel needs the distinction twice over. The STOP path differs: a child is cancelled
    /// through the task registry, a monitor through its own process group on the monitor sink.
    /// And the OPENED view differs (#772 §2): an agent row reuses the #387 agent view, a shell row
    /// shows a stdout/stderr tail with scrollback, a monitor its event stream.
    ///
    /// Empty reads as `child`, so a payload from a runner that predates this field still renders
    /// every row it sends.
    #[serde(default)]
    pub kind: String,
    /// Seconds since the spawn, when the registry recorded a start time.
    #[serde(default)]
    pub elapsed_secs: Option<u64>,
    /// The file holding this job's combined stdout+stderr, for the two kinds whose live view is a
    /// **tail** of it ([`KIND_SHELL`], [`KIND_MONITOR`]) (#772 §2).
    ///
    /// Both producers already write such a file — the detached shell's output capture and the
    /// watch's own `output_path` — so an opened view reads the bytes the report does rather than a
    /// second buffer kept only for the pane. `None` for an agent row (its view is the #387
    /// transcript) and for any producer with no file, so a payload from a runner that predates this
    /// field still renders and simply opens no tail.
    #[serde(default)]
    pub output_path: Option<std::path::PathBuf>,
}

/// A row for a **sub-agent** (#772): a dispatched child whose live view is the #387 agent view.
///
/// The activity panel groups under `agent` and the status bar counts it by name, so the operator
/// reads *what* is running rather than only how many (#772 §1, §3).
pub const KIND_AGENT: &str = "agent";

/// A row for a **background shell** (#772): a `run_in_background` shell whose live view is a tail.
///
/// Distinct from [`KIND_AGENT`] because the opened view differs — a shell row is a stdout/stderr
/// tail with scrollback, an agent row that agent's own transcript (#772 §2). It is also distinct
/// from [`KIND_CHILD`], which stays the registry's umbrella spelling: a payload from a producer
/// that cannot tell the two apart keeps sending `child` and still renders.
pub const KIND_SHELL: &str = "shell";

/// A row for a detached `run_in_background` shell or subagent (#617) — the registry's own kind.
///
/// The **umbrella** behind [`KIND_AGENT`] and [`KIND_SHELL`]: the registry names its entry `child`
/// and does not itself distinguish those two, so a producer that has only an umbrella keeps this
/// spelling rather than guessing. It stays valid everywhere, which is what lets a pre-#772 payload
/// render unchanged.
pub const KIND_CHILD: &str = "child";

/// A row for an armed `Monitor` watch (#617): a detached shell that is not a registry entry.
///
/// The model's `Monitor.txt` promises its `description` is "a short label shown in the background
/// tasks indicator" and that a watch can be killed "via the background tasks dialog", so a watch
/// has to appear on this surface under its own label and be stoppable from it.
pub const KIND_MONITOR: &str = "monitor";

/// A row for a live `WatchOutput` watcher (#242).
///
/// Distinct from [`KIND_MONITOR`] because the two are owned by DIFFERENT registries: a `Monitor`
/// lives in the monitor relay, a watcher in the watch registry. Both used to publish
/// [`KIND_MONITOR`], so the panel's stop key routed a watcher to the relay — which has never heard
/// of it — and every watch stop reported "no longer live" while the watch ran on. The view is the
/// same stdout tail, so only the stop target differs.
pub const KIND_WATCH: &str = "watch";

impl BackgroundTaskRow {
    /// Whether this row is a live `Monitor` watch (#617). An empty kind reads as a child.
    #[must_use]
    pub fn is_monitor(&self) -> bool {
        self.kind == KIND_MONITOR
    }

    /// Whether this row is a live `WatchOutput` watcher (#242), stopped through the watch registry.
    #[must_use]
    pub fn is_watch(&self) -> bool {
        self.kind == KIND_WATCH
    }

    /// Whether this row is a sub-agent (#772), which opens in the #387 agent view.
    ///
    /// A plain [`KIND_CHILD`] row is deliberately **not** an agent: the umbrella does not promise
    /// a transcript, and guessing one would open the wrong view for a shell.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        self.kind == KIND_AGENT
    }

    /// Whether this row is a background shell (#772), which opens as a stdout/stderr tail.
    #[must_use]
    pub fn is_shell(&self) -> bool {
        self.kind == KIND_SHELL
    }
}

/// Severity for [`UiEvent::Notice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    /// Informational.
    Info,
    /// Something the user should probably see.
    Warn,
    /// Something went wrong.
    Error,
}

/// The result of a tool invocation, as the UI needs it for display.
///
/// Deliberately loose: the tool layer's richer outcome type is not a dependency of this
/// crate. `content` is the human-readable rendering; `data` is an optional structured
/// payload (e.g. for `--output-format stream-json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    /// The tool ran and produced output.
    Ok {
        /// Human-readable output.
        content: String,
        /// Optional structured result.
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// The tool ran and failed.
    Error {
        /// Failure message.
        message: String,
    },
    /// The call was denied by the permission layer; the tool never ran.
    Denied {
        /// Why it was denied.
        reason: String,
    },
}

/// An event pushed from `jack-core` to the renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    /// A new turn began.
    TurnStarted {
        /// The turn id.
        turn: TurnId,
    },
    /// The user's own submitted prompt, echoed back so the transcript can attribute it (#145).
    ///
    /// Before this, the transcript carried only the assistant's text: nothing marked who was
    /// speaking, and the user's own turn never appeared. The interactive runner emits this once
    /// per turn, so a renderer can draw the user's turn with its own attribution on a line of its
    /// own. It is **not** necessarily the first event of the turn: a prompt typed while the turn
    /// was running is delivered at the next tool round (#332), so the emission can arrive after
    /// assistant text and tool cards have already streamed — a renderer must handle it at any point
    /// in the turn, not only at turn start. A renderer must not satisfy attribution by merely
    /// falling back to the raw prompt text: the model may quote that text back in its reply.
    UserTurn {
        /// The turn this belongs to.
        turn: TurnId,
        /// The prompt text the user submitted.
        text: String,
    },
    /// #799: an inbound **peer** message opened a turn. Like [`UiEvent::UserTurn`] it opens the
    /// exchange, but it is attributed `<peer:name>` so the transcript never reads as if the
    /// operator typed it — the peer's name is self-asserted and the operator must be able to tell
    /// the two apart at a glance (§1).
    PeerTurn {
        /// The turn this belongs to.
        turn: TurnId,
        /// The peer that sent it, as it named itself.
        from: String,
        /// The body, folded with its warnings (`peer_message_text`).
        text: String,
    },
    /// #846: an `is_meta` user turn replayed on resume — a nudge the harness injected (a
    /// done-check refusal, the `[empty-reply]` re-ask, a memory or peer attachment), not the
    /// operator's words.
    ///
    /// Live, these are painted as a notice, so a replay that emits [`UiEvent::UserTurn`] for them
    /// re-attributes the operator with text they never typed. This event lets the restored screen
    /// draw the same `-!-` row the live one did. Not an exchange: a meta turn continues the turn
    /// already open, so it opens no rule.
    MetaTurn {
        /// The turn this belongs to.
        turn: TurnId,
        /// The injected text, exactly as it was sent to the model.
        text: String,
    },
    /// #891: a prompt was submitted while a turn was running, and is now QUEUED.
    ///
    /// Drawn at once as a pending row — the operator's own text, dimmed, behind a `(queued)`
    /// marker (a text marker, not colour alone, so a plain terminal reads it too). Before this the
    /// pane showed only a fixed note saying a message had been taken: not the text, so the
    /// operator could not see what they had queued, whether they had typed it right, or that it
    /// was still waiting.
    ///
    /// `seq` binds this row to the delivery ([`UiEvent::QueuedDelivered`]) or the drop
    /// ([`UiEvent::QueuedDropped`]): the row is rewritten in place, never duplicated. It does not
    /// reuse [`UiEvent::UserTurn`] because that event is also the ordinary turn attribution and
    /// carries no identity to rebind.
    QueuedPending {
        /// The turn this was submitted during.
        turn: TurnId,
        /// The binding tag (`QueuedPrompt::seq`).
        seq: u64,
        /// The prompt text exactly as submitted.
        text: String,
    },
    /// #413: the acknowledgement notice for a prompt that is still waiting.
    ///
    /// Separate from [`UiEvent::Notice`] because this row is bound to the prompt it announces:
    /// when the prompt reaches the model ([`UiEvent::QueuedDelivered`]) the renderer rewrites it
    /// in place to say it was delivered, so the operator can tell a delivered message from one
    /// still waiting. A prompt that has not been delivered keeps its notice untouched.
    QueuedNotice {
        /// The turn this was submitted during.
        turn: TurnId,
        /// The binding tag from [`UiEvent::QueuedPending`].
        seq: u64,
        /// The notice text, exactly as emitted.
        message: String,
    },
    /// #891: the model received a queued prompt. Its pending row becomes the ordinary user row —
    /// the same text, solid, in the same place, so the steer appears on the grid exactly once.
    QueuedDelivered {
        /// The turn it was folded into.
        turn: TurnId,
        /// The binding tag from [`UiEvent::QueuedPending`].
        seq: u64,
        /// The prompt text as it reached the model. For a burst this is the blended block, which
        /// is why the row cannot be found again by matching the pending text.
        text: String,
    },
    /// #891: the queue was dropped (a cancel) and this pending prompt will not be delivered. The
    /// row is kept and marked rather than vanishing, so the operator learns it did not go.
    QueuedDropped {
        /// The turn that was cancelled.
        turn: TurnId,
        /// The binding tag from [`UiEvent::QueuedPending`].
        seq: u64,
        /// `true` when this row was folded into an earlier prompt of the same burst, so it DID
        /// reach the model while its own row never will. The marker says `(merged)` rather than
        /// `(dropped)`, which would wrongly report it lost.
        merged: bool,
    },
    /// A chunk of streamed assistant text. Zero or more per turn.
    AssistantTextDelta {
        /// The turn this belongs to.
        turn: TurnId,
        /// The text chunk.
        text: String,
    },
    /// The assistant's text for this turn is complete (the next may be a tool call).
    AssistantTextDone {
        /// The turn this belongs to.
        turn: TurnId,
    },
    /// #515 gap 1: this turn's draft was **rejected after it had already been painted**, and the
    /// turn is being streamed again from scratch. The live renderer must un-paint what it drew and
    /// leave one marker row: the operator must never be left reading an answer the harness threw
    /// away.
    ///
    /// Deliberately NOT [`Self::Notice`]. A notice lands *beside* the answer and leaves it on
    /// screen, which is precisely the defect (issue #515 note 32922: the operator saw the
    /// wrong-language text even though the guard logged `action=redo`). This event says the answer
    /// itself is void, so its rows go.
    AssistantDiscarded {
        /// The turn whose draft was discarded.
        turn: TurnId,
        /// Why, in the guard's own words (`wrong language`), for the marker row.
        cause: String,
    },
    /// Provider-reported token accounting for the turn's **current model call** (T-09, #295-U2).
    ///
    /// A turn with tool rounds makes several model calls, so this may arrive more than once per
    /// turn; the counts describe the call that just reported. A live renderer draws them on the
    /// status row next to the elapsed time (token **in** = prompt, **out** = completion). The
    /// terminal run-level totals travel separately in [`UiEvent::RunResult`].
    UsageUpdated {
        /// The turn this belongs to.
        turn: TurnId,
        /// Prompt tokens for this model call.
        input_tokens: u64,
        /// Completion tokens for this model call.
        output_tokens: u64,
    },
    /// A chunk of streamed **thinking** (reasoning) text (**T-24**). Zero or more per turn, before
    /// the turn's answer or its first tool call.
    ///
    /// Display-only: thinking is never echoed back to the model, so it has no wire block
    /// representation — a renderer draws it dimmed and may let the user collapse it. A renderer
    /// must not treat it as assistant text: the model may restate the same words in its answer.
    ThinkingDelta {
        /// The turn this belongs to.
        turn: TurnId,
        /// The text chunk.
        text: String,
    },
    /// The assistant's thinking for this turn is complete; the answer (or a tool call) follows.
    ThinkingDone {
        /// The turn this belongs to.
        turn: TurnId,
    },
    /// The model asked to call a tool. The loop is paused pending permission/execution.
    ToolCallRequested {
        /// The turn this belongs to.
        turn: TurnId,
        /// Call identifier.
        call_id: CallId,
        /// Tool name.
        name: String,
        /// Raw arguments as the model supplied them.
        input: Value,
    },
    /// A tool call started executing (after permission was granted).
    ToolCallStarted {
        /// Call identifier.
        call_id: CallId,
    },
    /// A chunk of a running tool's output (#319), in arrival order.
    ///
    /// Display-only: the model still sees only the final [`UiEvent::ToolCallFinished`] result.
    /// A renderer keeps the last few lines as the live card's tail and the whole text for the
    /// expand pager, so tool output never interleaves with chat prose.
    ToolOutputDelta {
        /// Call identifier — correlates with the card this chunk belongs to.
        call_id: CallId,
        /// Raw output bytes as text (stdout/stderr already merged, as the tool reports them).
        chunk: String,
    },
    /// A tool call finished.
    ToolCallFinished {
        /// Call identifier.
        call_id: CallId,
        /// What happened.
        outcome: ToolOutcome,
    },
    /// A sub-agent started, so the live activity tree can show it (#319).
    AgentStarted {
        /// The spawned agent's id.
        agent_id: String,
        /// The agent type (`Explore`, `general-purpose`, …).
        kind: String,
        /// The task description the lead supplied.
        label: String,
    },
    /// A sub-agent's own tool call is now running (rendered as a child row of the tree, #319).
    AgentToolCall {
        /// The sub-agent this call belongs to.
        agent_id: String,
        /// Call identifier within the child's own run.
        call_id: CallId,
        /// Tool name.
        name: String,
        /// Raw arguments.
        input: Value,
    },
    /// A sub-agent's tool call finished.
    AgentToolFinished {
        /// The sub-agent this call belongs to.
        agent_id: String,
        /// Call identifier within the child's own run.
        call_id: CallId,
        /// What happened.
        outcome: ToolOutcome,
    },
    /// A sub-agent streamed assistant text (#387). Displayed only in that agent's own view; the
    /// lead's transcript receives the folded report, never this text.
    AgentTextDelta {
        /// The sub-agent this chunk belongs to.
        agent_id: String,
        /// The text chunk, in arrival order.
        text: String,
    },
    /// A sub-agent streamed model thinking (#387). Display-only, exactly as for the lead (T-24).
    AgentThinkingDelta {
        /// The sub-agent this chunk belongs to.
        agent_id: String,
        /// The reasoning chunk.
        text: String,
    },
    /// A sub-agent's tool call produced its result (#387) — rendered beneath the call in that
    /// agent's own view.
    AgentToolOutput {
        /// The sub-agent this call belongs to.
        agent_id: String,
        /// Call identifier within the child's own run.
        call_id: CallId,
        /// The result content.
        content: Value,
        /// Whether the call failed.
        is_error: bool,
    },
    /// A sub-agent completed a tool round (#387): the boundary between one model call and the
    /// next in that agent's own transcript. (The design note called this `AgentToolResult`; the
    /// core callback carries the whole message list and no call id, so a round boundary is what
    /// the renderer can actually use. The result itself rides `AgentToolOutput`.)
    AgentRoundFinished {
        /// The sub-agent whose round completed.
        agent_id: String,
    },
    /// A sub-agent finished (the tree row collapses to its one-line result, #319).
    AgentFinished {
        /// The spawned agent's id.
        agent_id: String,
        /// Whether the child run succeeded.
        ok: bool,
        /// Why a failed child failed, in one plain-English line (#295 U3, one layer out).
        ///
        /// The join has always known this — `run_child_for_report` returns the `Err`, and
        /// `subagent_error` renders it — but only `run.is_ok()` crossed the seam, so the header
        /// could say nothing but `failed`. `None` on success and wherever no reason was
        /// captured, so a healthy child's header reads exactly as it did before this field.
        detail: Option<String>,
    },
    /// A sub-agent's model loop has stopped (#433): it will ask the model nothing further, but
    /// the dispatcher's `AgentFinished` — the row's outcome — cannot fire until the child's §13
    /// turn-end memory capture has returned, and that write is a **synchronous** SAGE call with no
    /// caller deadline.
    ///
    /// The row keeps its identity and its frozen clock; what ends here is the *liveness* claim.
    /// The lead's footer stops naming the child as the thing the turn waits on, and the tree stops
    /// drawing it as a running `▖` row with live child calls beneath — both said "working" about a
    /// child whose work was done (dogfood #433: a pushed, finished worker read `running` with a
    /// frozen `51 tools` for over two hours). The ✔/✘ mark still waits for `AgentFinished`, which
    /// knows the outcome; this event deliberately carries none.
    AgentSettled {
        /// The spawned agent's id.
        agent_id: String,
    },
    /// A transient, non-fatal message (progress, warnings, hook output).
    Notice {
        /// Severity.
        level: NoticeLevel,
        /// The message.
        message: String,
    },
    /// #798: the **persistent** memory-hold marker for the status row, or `None` to clear it.
    ///
    /// Deliberately not a [`Self::Notice`]: the bug was 1,451 held writes over weeks behind a
    /// once-per-turn line indistinguishable from a blip, and a notice scrolls away. This is
    /// state — one value, repainted on every frame — so it outlives the transcript row that
    /// announced it. `None` is the recovery signal and takes the marker down.
    MemoryHold {
        /// The marker (`mem: HELD xN`), or `None` for a recovered gate.
        marker: Option<String>,
    },
    /// A multi-line notice that keeps **one row per source line** (#757).
    ///
    /// Deliberately NOT [`Self::Notice`]. `Notice` is one row by contract (#685): several of its
    /// producers carry newlines on purpose -- a child's `header\nbody`, a monitor's
    /// `header\noutput` -- and the renderer welds those into single spaces, which is exactly what
    /// lets `notice::source_key` group them. A *block* producer means the opposite: the `/takeover`
    /// short help is one verb per row and its columns are its indentation, so welding it into one
    /// paragraph is the reported defect (a run-on line nobody can read).
    ///
    /// So this variant says "these newlines are structure, keep them": each line becomes its own
    /// dimmed row, carrying the theme's notice prefix, with the source's leading spaces intact.
    /// Redaction still applies per line, so a block cannot leak a path or a raw uuid that a
    /// one-row notice would have hidden.
    NoticeBlock {
        /// The block, one source line per row.
        message: String,
    },
    /// A multi-line, **verbatim** block for output the operator has to act on (#736).
    ///
    /// Deliberately NOT [`Self::Notice`]. A notice is ONE dimmed row, and the renderer runs its
    /// text through `crate::notice::shorten`, which does two things a report cannot survive: every
    /// uuid becomes the literal `<id>`, and `\n` is welded into single spaces. Both are right for a
    /// pass-through progress line and both destroy `/takeover`'s output -- the ids it prints are
    /// exactly the ones the operator must paste into `--resume`, and its listing is one session per
    /// row by design. That collision is the reported defect: the listing and the resume line both
    /// came back as `<id>`, and the whole report as a single line (#736 items b and e).
    ///
    /// So this event is rendered as written: each `\n` becomes its own transcript row, no token is
    /// rewritten, and the text can be copied back out of the pane. Presentation only -- like every
    /// event, the model-facing side is untouched.
    Report {
        /// The block to show, verbatim, one transcript row per line.
        text: String,
    },
    /// A fatal-for-this-turn error.
    Error {
        /// The message.
        message: String,
    },
    /// The turn ended.
    TurnFinished {
        /// The turn that ended.
        turn: TurnId,
        /// Why.
        stop_reason: StopReason,
        /// The one-line, plain-English cause when the turn did not end normally (#290), e.g.
        /// `the model asked to use a tool but its tool call did not arrive`. A renderer draws this
        /// instead of [`StopReason::footer`]'s generic label. It is **never** a wire spelling
        /// (#145), and it is absent on a normal end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The core's model loop has stopped: this turn will ask the model nothing further (#433).
    ///
    /// Distinct from [`UiEvent::TurnFinished`], which carries the stop reason and can only be
    /// emitted once the turn's reply has been persisted — and once the §13 turn-end memory write
    /// has returned. That write is a **synchronous** call into the SAGE bridge and can take as
    /// long as the bridge takes, so a renderer that waits for `TurnFinished` to stop drawing a
    /// live turn can sit on `Writing…` with the interrupt chord advertised long after the core
    /// stopped (measured: `Writing… 170m`, debug trace ended at the memory commit). A renderer
    /// clears its live row on THIS event and still draws `TurnFinished`'s stop label when it
    /// arrives.
    TurnSettled {
        /// The turn that settled.
        turn: TurnId,
    },
    /// #819: how many schedules THIS session has armed.
    ///
    /// Unlike #471's monitors these are not running — they wait for a later tick — so the footer
    /// draws the count at rest, and a cleared count therefore has to reach the bar on its own. It
    /// is pushed only when the count CHANGES, by whichever of arm, fire or cancel caused it.
    SchedulesChanged {
        /// Armed schedules owned by this session.
        count: usize,
    },
    /// #471: how many background monitors this session has live.
    ///
    /// Pushed by the runner from the monitor sink's own registry — a monitor is deliberately not a
    /// `TaskRegistry` row (see `monitor_relay`), so the renderer has no other way to derive the
    /// count. The status row appends it; `0` clears it, so an ordinary session's row is unchanged.
    MonitorsChanged {
        /// Live watches, session-wide.
        count: usize,
        /// #617: the same watches as rows, in arm order — what the background-task view lists
        /// beside the detached children, each under the `description` it was armed with.
        ///
        /// The count and the rows come from ONE registry read on the same event, for the reason
        /// `BackgroundTasksChanged` states below: a figure and a list that are pushed separately can
        /// disagree about a watch that ended between the two.
        #[serde(default)]
        rows: Vec<BackgroundTaskRow>,
    },
    /// #295 gap 2: how many **detached** children this session still has live — the background-task
    /// count the status row draws.
    ///
    /// Pushed by the runner from the task registry, which is the one place that knows a child runs
    /// off the lead's turn (`TaskEntry::background`). The renderer cannot derive it from its own
    /// rows: a background shell or subagent draws a start event and then nothing until it reports.
    /// `0` clears the figure, so an ordinary session's row is byte-identical.
    ///
    /// #295 gap 2b: it also carries the **rows themselves**, so the count the row draws has a list
    /// behind it. Both are built from the registry's one filter, so the figure and the list can
    /// never disagree; `count` stays the authority for the status row, unchanged.
    BackgroundTasksChanged {
        /// Live detached children, session-wide.
        count: usize,
        /// The same children as rows, in registration order — what the background-task view
        /// draws. Empty whenever `count` is `0`.
        #[serde(default)]
        rows: Vec<BackgroundTaskRow>,
    },
    /// #295 gap 5: how many messages the request just dispatched **folded away** — still on disk,
    /// no longer on the wire. `0` means the request carried the full history and draws nothing.
    ///
    /// Pushed by the core's `TurnObserver::history_folded` once per model call, after the request
    /// was shaped. The renderer cannot derive it: the transcript it holds is the whole
    /// conversation, so a folded session and a short one paint identically without this figure —
    /// which is the defect, because the model is no longer being shown what the operator sees.
    HistoryFolded {
        /// Messages the request left out.
        older: usize,
    },
    /// The run's terminal result — emitted **once**, at the end of a non-interactive (`-p`)
    /// run, alongside the per-turn [`UiEvent::TurnFinished`]. Carries the summary the
    /// `result` frame needs (`docs/spec/tui/stream-json.md` §4.3). A streaming renderer emits
    /// it as the final `result` line; an interactive renderer may ignore it.
    RunResult {
        /// Session id (uuid).
        session_id: String,
        /// The final assistant text (echoed as the frame's `result`).
        result: String,
        /// Why the run stopped.
        stop_reason: StopReason,
        /// Number of turns taken.
        num_turns: u32,
        /// Wall-clock duration of the run.
        duration_ms: u64,
        /// #680: how much of [`Self::duration_ms`] was spent waiting on model calls.
        duration_api_ms: u64,
        /// Token usage.
        usage: RunUsage,
    },
}

/// An image the operator pasted into the composer (#740).
///
/// The bytes are held base64-encoded, which is the form the provider wire wants (`source.data` on
/// the Messages wire, a `data:` URL on the OpenAI one) — so an attachment costs one encode at the
/// clipboard and no decode/encode round trip per turn. `label` is what the composer and transcript
/// show (`[Image #1]`), never the payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerImage {
    /// The `[Image #N]` label the operator saw and can delete.
    pub label: String,
    /// The base64 payload.
    pub data: String,
    /// The MIME type of that payload (`image/png`, `image/jpeg`, …).
    pub media_type: String,
    /// The payload's size in BYTES (decoded), for the size line and the cap.
    pub bytes: usize,
}

/// An input event pulled from the renderer by `jack-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    /// The user submitted a prompt.
    Submit {
        /// The prompt text — what the MODEL receives, with any paste placeholder already expanded
        /// back to its stored blob.
        text: String,
        /// #718: what the TRANSCRIPT should show. For a large paste this is the compact
        /// `[pasted #<id>, <N> lines]` placeholder the operator actually saw in the composer, never
        /// the expanded blob: echoing the blob pushed a 8 kB paste into ~100 wrapped rows and
        /// scrolled the turn's own `operator@jack ❯ ` attribution row off the viewport. Absent
        /// (or empty) means "show `text`", which is every non-paste submit.
        #[serde(default)]
        display: String,
        /// #740: images the operator attached to this prompt, each already read off the clipboard (or
        /// off a pasted image path) before the submit was sent.
        ///
        /// They travel BESIDE `text` rather than inside it because the model needs them as real
        /// image blocks, not prose: a "[Image #1]" marker in the text would be a description of a
        /// picture the model was never given. Empty for every ordinary submit, which is what keeps
        /// the wire shape unchanged for a text-only prompt.
        #[serde(default)]
        images: Vec<ComposerImage>,
    },
    /// The user interrupted the current turn (e.g. Ctrl-C).
    Interrupt,
    /// The user asked to stop the sub-agents left running in the background (#371).
    ///
    /// A background child is deliberately detached: cancelling the turn does not kill it, so it
    /// needs its own stop. The driver cancels every live background child it owns and reports how
    /// many it stopped.
    StopAgents,
    /// The user asked to stop ONE row of the open background-task list (#617).
    ///
    /// `StopAgents` is the session-wide instrument: it cancels every live child and signals every
    /// live monitor. With several background rows alive — two detached shells, or three armed
    /// `Monitor` watches where the operator is chasing one — that ended the healthy ones too, which
    /// is what this issue is about. The key reader resolves the panel's SELECTED row and sends its
    /// id; `kind` tells the driver which registry owns the stop, because a `Monitor` watch is
    /// deliberately not a `TaskRegistry` entry (see `monitor_relay`) and a detached shell is.
    StopBackgroundRow {
        /// The id of the selected row, as pushed by its producer.
        id: String,
        /// [`KIND_WATCH`] or [`KIND_MONITOR`] for a watch, [`KIND_CHILD`] (or empty) for a detached
        /// child.
        kind: String,
    },
    /// The user wants to quit.
    Quit,
    /// A **modal was resolved by a keystroke** (#247): the open permission dialog was answered.
    /// Carries the human's [`PermissionDecision`] to the driver, which feeds it back to the tool
    /// that asked. Emitted by the key reader while the dialog is open — not by the composer.
    PermissionResolved {
        /// The decision the user chose (allow / allow-always / deny).
        decision: PermissionDecision,
    },
    /// The open **/rewind picker** was resolved by a keystroke (#247): carries the chosen
    /// [`RewindChoice`] to the driver.
    RewindResolved {
        /// The checkpoint to restore, or `Cancel`.
        choice: RewindChoice,
    },
    /// The open **`AskUserQuestion` dialog** was resolved by a keystroke (#431): carries the human's
    /// [`QuestionOutcome`] to the driver, which hands it back to the tool that asked.
    QuestionResolved {
        /// The answers, a decline, or a free-text reply.
        outcome: QuestionOutcome,
    },
    /// The open **`/model` picker** was resolved by a keystroke (#507): carries the chosen model
    /// index (into the choices the driver handed the picker) or a cancel to the driver, which
    /// applies the switch and updates the status line.
    ModelResolved {
        /// The pick, or `Cancel`.
        choice: ModelChoice,
    },
    /// The open **`/takeover session` picker** was resolved by a keystroke (#589): carries the
    /// session id to import (or a cancel) to the driver, which runs the importer and offers
    /// `jack --resume <id>`.
    SessionResolved {
        /// The session to import, or `Cancel`.
        choice: SessionChoice,
    },
    /// A key was pressed on the open **listings menu** (#847). Unlike the pickers this is not a
    /// one-shot resolution: the menu stays open across tab switches and actions, so the driver
    /// performs `action` and decides whether the menu survives.
    MenuKey {
        /// What the driver must do.
        action: crate::asset_menu::MenuAction,
    },
    /// The **permissive-mode opt-in dialog** was resolved by a keystroke (T-41). `accepted: true`
    /// means the human confirmed entering the most permissive mode (`bypassPermissions`); `false`
    /// cancels and the session stays in its current mode.
    ModeConfirmResolved {
        /// Whether the human accepted the opt-in.
        accepted: bool,
    },
    /// The **restart confirmation** was resolved by a keystroke (#398): `accepted: true` means the
    /// human moved the cursor to `Restart now` and confirmed it; `false` is a decline — `Esc`,
    /// `Ctrl-C`, or `Enter` on the row the dialog opens on (`Not now`). The renderer closes the
    /// dialog as part of resolving it; only the driver can act on the approval.
    RestartResolved {
        /// Whether the human approved the restart.
        accepted: bool,
    },
    /// A **fatal input failure** (#329): the terminal could not be read, so no further keystroke
    /// can arrive and the session cannot continue. Distinct from [`InputEvent::Quit`], which is
    /// the human asking to leave — a session that ends because its input stream died must not
    /// report success. `reason` carries the plain-English cause.
    Fatal {
        /// The cause of the failure.
        reason: String,
    },
}

/// What the `/model` picker returned (#507): one of the presented choices, or a cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelChoice {
    /// The chosen row, as a **0-based index** into the choices the picker was given.
    Chosen {
        /// Index into the choice list.
        index: usize,
    },
    /// The human dismissed the picker; the session keeps its current model.
    Cancel,
}

/// #329: the interactive session's exit status.
///
/// `None` is a normal end — the human quit, or the composer was closed — and is success.
/// `Some(cause)` means the session ended because its input stream failed; the cause is the
/// reason to report, and the status is 1.
///
/// A turn that failed *mid-session* is deliberately NOT folded in here: the session is still
/// alive and the user can retry, so only a failure that ENDS the session decides the status.
pub fn interactive_exit_code(failed: Option<&str>) -> u8 {
    if failed.is_some() {
        1
    } else {
        0
    }
}

/// A request for the user to approve or deny an action before it runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// The call this permission gates.
    pub call_id: CallId,
    /// The tool being proposed.
    pub tool: String,
    /// The proposed arguments.
    pub input: Value,
    /// Why permission is being asked (deny-rule hit, trust boundary, etc).
    pub reason: String,
}

/// The user's answer to a [`PermissionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PermissionDecision {
    /// Allow this one call.
    Allow,
    /// Allow this call and remember the choice for the rest of the session.
    AllowAlways,
    /// Deny the call.
    Deny {
        /// Optional message fed back to the model.
        #[serde(skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
}

impl PermissionDecision {
    /// Whether this decision lets the proposed call run — the **decision flow** the agent loop
    /// applies after [`Ui::request_permission`].
    ///
    /// `Allow` and `AllowAlways` permit the call; `Deny` does not. (`AllowAlways` additionally
    /// means the choice is remembered for the session — acting on that is the caller's job; this
    /// only reports whether *this* call proceeds.)
    #[must_use]
    pub fn permits(&self) -> bool {
        matches!(
            self,
            PermissionDecision::Allow | PermissionDecision::AllowAlways
        )
    }

    /// The denial feedback to relay to the model, if this is a [`PermissionDecision::Deny`]
    /// carrying one (`docs/spec/perm/permission-model.md` — a refusal is fed back to the model).
    #[must_use]
    pub fn feedback(&self) -> Option<&str> {
        match self {
            PermissionDecision::Deny { feedback } => feedback.as_deref(),
            _ => None,
        }
    }
}

/// The interaction boundary between the agent loop and the user.
///
/// `jack-core` drives this from a single logical UI task while tool execution may be
/// concurrent, so implementations are reached through `&self` and must be
/// `Send + Sync` — see the crate docs on interior mutability.
#[async_trait]
pub trait Ui: Send + Sync {
    /// Push an event toward the renderer. Must not block indefinitely; a streaming
    /// caller awaits only for the renderer to accept/flush it.
    async fn emit(&self, event: UiEvent);

    /// Await the next input from the user.
    ///
    /// Interactive renderers resolve this when the user acts; a non-interactive
    /// renderer ([`HeadlessUi`]) resolves it without blocking.
    async fn next_input(&self) -> InputEvent;

    /// Ask the user to approve or deny a proposed action.
    async fn request_permission(&self, request: PermissionRequest) -> PermissionDecision;

    /// Ask the user to rewind the session to an earlier checkpoint (#232).
    ///
    /// `checkpoints` is the per-turn list (owned by `jack-core`); the renderer shows a picker and
    /// returns which checkpoint to restore and over what [`RewindScope`] — or
    /// [`RewindChoice::Cancel`] to do nothing. The picker **only returns the choice**: applying the
    /// file half (jack-tools) and the transcript half (jack-core) is the caller's job. A
    /// non-interactive renderer ([`HeadlessUi`]) cancels without blocking.
    async fn request_rewind(&self, checkpoints: &[Checkpoint]) -> RewindChoice;

    /// Put the model's structured questions to the user (#431) — the `AskUserQuestion` surface.
    ///
    /// Returns the answers in question order, one `(question, chosen labels)` pair each, or
    /// [`QuestionOutcome::Declined`] when the human pressed `Esc`. A non-interactive renderer
    /// ([`HeadlessUi`]) declines immediately without blocking: `-p` has nobody to ask, which is the
    /// same posture `AskUserQuestion` takes when no interviewer is installed.
    async fn request_question(&self, questions: Vec<DialogQuestion>) -> QuestionOutcome;

    /// #809: the session already has text, so the startup art gives way to the one-row mark.
    ///
    /// A replay emits the same [`UiEvent::UserTurn`] a live turn does. Called by the launch before
    /// a resumed session's first frame, so the art never covers the transcript the operator resumed
    /// for; a fresh session collapses at its own first message instead. One-way. Renders nothing, so
    /// a non-interactive renderer ignores it.
    fn begin_replay(&self) {}

    /// #809: the replay is over. The mark stays collapsed — the session has text either way.
    fn end_replay(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_event_wire_shape_is_tagged_and_snake_case() {
        let ev = UiEvent::TurnStarted { turn: 3 };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["type"], "turn_started");
        assert_eq!(json["turn"], 3);
    }

    #[test]
    fn tool_outcome_denied_carries_reason() {
        let ev = UiEvent::ToolCallFinished {
            call_id: "c1".into(),
            outcome: ToolOutcome::Denied {
                reason: "outside workspace".into(),
            },
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["outcome"]["denied"]["reason"], "outside workspace");
    }

    /// #120 crit 4: the round's rows are keyed on the spawn id, so a repeated lifecycle event
    /// advances a row instead of doubling it.
    ///
    /// Every later event for a child carries the same id as its start, and a promoted child can
    /// report `settled` before it reports `finished`. If the setter appended instead of matching,
    /// the footer's tally would count one subtask twice and read `2 running` for a single row — the
    /// exact "what is the graph doing" confusion the criterion exists to remove.
    #[test]
    fn set_row_is_idempotent_on_the_spawn_id() {
        let pool = PoolWait::default();
        pool.arm(3);
        pool.set_row("a", "todo-1", SubtaskState::Running);
        pool.set_row("b", "todo-2", SubtaskState::Running);
        assert_eq!(
            pool.rows()
                .iter()
                .map(|r| r.label.as_str())
                .collect::<Vec<_>>(),
            vec!["todo-1", "todo-2"],
            "rows keep claim order"
        );

        // The same child, twice more — settling and then finishing.
        pool.advance_row("a", SubtaskState::Settled);
        pool.advance_row("a", SubtaskState::Done);
        let rows = pool.rows();
        assert_eq!(rows.len(), 2, "no row was duplicated: {rows:?}");
        let a = rows.iter().find(|r| r.id == "a").expect("the row survives");
        assert_eq!(a.state, SubtaskState::Done);
        assert_eq!(a.label, "todo-1", "a later event keeps the original label");
    }

    /// #120 crit 4: an end event for a child the pool never claimed must not ADD a row.
    ///
    /// The lead's own ordinary children (an `Explore` beside the graph, say) start and finish while
    /// a round is armed, and `AgentFinished`/`AgentSettled` carry no label with which to identify
    /// them. Inserting on those would put rows the pool never claimed into the tally, each with a
    /// blank `· label` half — the count would overstate the round.
    #[test]
    fn an_end_event_for_an_unclaimed_child_adds_no_row() {
        let pool = PoolWait::default();
        pool.arm(1);
        pool.set_row("graph-1", "todo-1", SubtaskState::Running);

        assert!(
            !pool.advance_row("lead-child", SubtaskState::Done),
            "an unknown id reports that it matched nothing"
        );
        assert_eq!(pool.rows().len(), 1, "no phantom row was added");

        assert!(
            pool.advance_row("graph-1", SubtaskState::Done),
            "the claimed row is matched"
        );
        assert_eq!(pool.rows()[0].state, SubtaskState::Done);
    }

    /// #120 crit 4: arming a fresh round drops the previous round's rows, so a re-run cannot
    /// inherit finished rows; `is_armed` is the gate that keeps a non-graph child out.
    #[test]
    fn arming_a_new_round_drops_the_old_rows() {
        let pool = PoolWait::default();
        assert!(!pool.is_armed(), "a fresh pool is not armed");
        pool.arm(2);
        assert!(pool.is_armed());
        pool.set_row("a", "todo-1", SubtaskState::Done);
        assert_eq!(pool.rows().len(), 1);

        pool.arm(4);
        assert!(pool.rows().is_empty(), "the old round's rows are gone");
        assert_eq!(pool.subtasks.load(std::sync::atomic::Ordering::Relaxed), 4);
        assert_eq!(pool.tools.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// #329: only a session that ENDED on an input failure reports failure. A clean quit (`None`)
    /// is success; any recorded cause is 1. The `None` arm is what a normal Ctrl-D/`/exit` takes,
    /// so this is not a dead path.
    #[test]
    fn interactive_exit_code_is_zero_only_without_a_failure_cause() {
        assert_eq!(interactive_exit_code(None), 0);
        assert_eq!(interactive_exit_code(Some("terminal input: EIO")), 1);
    }

    /// #329: the split is real on the wire too — `Quit` and `Fatal` are distinct tags, and a
    /// fatal carrying a cause round-trips as a fatal (not a quit), keeping the text.
    #[test]
    fn fatal_input_event_is_distinct_from_quit() {
        let quit = serde_json::to_value(InputEvent::Quit).unwrap();
        let fatal = serde_json::to_value(InputEvent::Fatal {
            reason: "terminal input: EIO".into(),
        })
        .unwrap();
        assert_eq!(quit["type"], "quit");
        assert_eq!(fatal["type"], "fatal");
        assert_eq!(
            serde_json::from_value::<InputEvent>(fatal).unwrap(),
            InputEvent::Fatal {
                reason: "terminal input: EIO".into()
            }
        );
    }

    /// #772: the activity kinds are distinct, and the umbrella `child` is neither of them — a row
    /// that predates the split must not open the agent view by accident.
    #[test]
    fn activity_kinds_are_distinct_and_the_umbrella_is_neither() {
        let row = |kind: &str| BackgroundTaskRow {
            id: "c1".into(),
            label: "a label".into(),
            agent_type: None,
            activity: String::new(),
            command: None,
            status: "running".into(),
            kind: kind.into(),
            elapsed_secs: None,
            output_path: None,
        };
        assert!(row(KIND_AGENT).is_agent() && !row(KIND_AGENT).is_shell());
        assert!(row(KIND_SHELL).is_shell() && !row(KIND_SHELL).is_agent());
        assert!(row(KIND_MONITOR).is_monitor());
        // #242: a watch is its own kind — a `Monitor` and a watcher have different registries, so
        // sharing `monitor` sent every watch stop to the relay that owns none of them.
        assert!(row(KIND_WATCH).is_watch() && !row(KIND_WATCH).is_monitor());
        assert!(!row(KIND_MONITOR).is_watch());
        assert!(!row(KIND_CHILD).is_agent() && !row(KIND_CHILD).is_shell());
        assert!(!row("").is_agent() && !row("").is_shell());
        // An omitted kind deserialises as the umbrella child, not as an agent or a shell.
        let json = serde_json::json!({ "id": "c1", "label": "l", "status": "running" });
        let row: BackgroundTaskRow = serde_json::from_value(json).unwrap();
        assert_eq!(row.kind, "");
        assert!(!row.is_agent() && !row.is_shell() && !row.is_monitor());
    }

    #[test]
    fn permission_decision_roundtrips() {
        let d = PermissionDecision::Deny {
            feedback: Some("no".into()),
        };
        let s = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<PermissionDecision>(&s).unwrap(), d);
    }

    #[test]
    fn permission_decision_flow_permits_and_feedback() {
        // The established decision flow: Allow/AllowAlways run; Deny blocks with optional feedback.
        assert!(PermissionDecision::Allow.permits());
        assert!(PermissionDecision::AllowAlways.permits());
        let deny = PermissionDecision::Deny {
            feedback: Some("outside workspace".into()),
        };
        assert!(!deny.permits());
        assert_eq!(deny.feedback(), Some("outside workspace"));
        assert_eq!(PermissionDecision::Allow.feedback(), None);
        assert_eq!(PermissionDecision::Deny { feedback: None }.feedback(), None);
    }
}
