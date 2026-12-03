//! #774: the per-**USER TASK** re-plan budget, and the refusal to re-plan over an unfinished step.
//!
//! The graph planner has two injection sites in the turn loop, and both push a `User`-role directive
//! that tells the working model to re-plan. Measured (issue #774, session `pptp-fix`): eleven branch
//! steers in 2.5 hours, each one landing between the main thread's steps, so the main thread spent
//! the window re-planning instead of finishing the read it was on and made 4 tool calls in total.
//!
//! Two things are wrong with an unbounded re-plan and each has its own answer here:
//!
//! * **Frequency** — a steer is only worth a main-thread round if the plan it buys is still news.
//!   After a couple of them the graph the worker holds is the one the planner would produce again,
//!   so [`REPLANS_PER_ASK`] bounds the count and the main thread is left to finish its work.
//! * **Placement** — a steer is a *re-plan*, so it belongs where the model is between steps. Folded
//!   in while a tool call is still unanswered, the model reads it as a request to abandon the step
//!   it opened and plan again. [`Self::may_inject`] refuses on that shape.
//!
//! The budget is **per user task**, not per run: one ask can take a session through many turns, and
//! a budget that reset per turn would grow with the length of the session instead of bounding an
//! interruption. The ask boundary is [`jack_dynmem::live_ask_index`] — the same seam the progress
//! and read ledgers already use to decide "this turn" (`crate::progress_ledger`) — so a queued
//! prompt surfaced mid-run starts a fresh budget for its own work.
//!
//! "In flight" is not a second notion of a step: it is the one the ledgers already apply, read
//! through [`crate::progress_ledger::step_in_flight`]. A completed tool round means the step
//! finished; a `ToolUse` with no matching `ToolResult` in the newest round means it did not.

use std::time::{Duration, Instant};

use jack_provider::{ContentBlock, Message, Role};

use crate::progress_ledger;

/// The transcript index of the newest genuine user ask, for re-seating the budget.
///
/// [`jack_dynmem::live_ask_index`] is the right idea but not this one: it accepts any non-meta user
/// turn carrying text, and this loop pushes every **tool result** turn as `Role::User` with a text
/// block (agent.rs, the `results` array). So under it every round looks like a brand-new ask: the
/// per-ask budget re-seats on each round and never exhausts (measured: 6 steers against a bound of
/// 2), and the stall window re-opens on each round so the latch can never trip.
///
/// A tool-result turn is therefore excluded by its blocks — a turn holding any `ToolResult` is tool
/// traffic whatever else it carries. Everything else that reaches here is either the user's own
/// words or a meta turn (`is_meta`, excluded as before).
fn live_ask_index(messages: &[Message]) -> Option<usize> {
    messages.iter().rposition(|message| {
        message.role == Role::User
            && !message.is_meta
            && !message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            && message.content.iter().any(
                |block| matches!(block, ContentBlock::Text { text } if !text.trim().is_empty()),
            )
    })
}

/// A stable fingerprint of everything a re-plan is supposed to react to: the graph's nodes, their
/// kinds, and their states (#774, the note's item 2).
///
/// This is the answer to "would another plan actually differ?". The trigger alone cannot answer it —
/// the measured loop fired `blocked` four times on an identical `ready=0 stalled=1` — so the
/// comparison is made on the INPUTS instead: a new goal, a new subtask, a fact that arrived, or a
/// row that finished all change the number, and nothing else does.
///
/// Deliberately structural: the model's prose is not in here, so a planner re-wording the same plan
/// reads as unchanged. Node ids and states are sorted, because the graph's iterator is a hash map's
/// and an unsorted fold would make the same graph fingerprint differently between two calls.
///
/// A plain `u64` FNV-1a fold rather than a hasher dependency: the value is only ever compared to
/// itself, never persisted, so a collision costs one redundant re-plan and nothing else.
pub(crate) fn inputs_fingerprint(graph: &jack_graph::Graph) -> u64 {
    let mut rows: Vec<(String, &'static str, String)> = graph
        .nodes()
        .map(|node| {
            let kind = match node.kind {
                jack_graph::NodeKind::Goal => "goal",
                jack_graph::NodeKind::Subtask => "subtask",
                jack_graph::NodeKind::Observation => "observation",
                jack_graph::NodeKind::Artifact => "artifact",
            };
            // The state is what "a row that finished" changes; `None` (a node with no state
            // record) folds as its own token rather than as a blank that could collide.
            let state = graph
                .state(&node.id)
                .map_or_else(|| "none".to_string(), |state| format!("{state:?}"));
            (node.id.clone(), kind, state)
        })
        .collect();
    rows.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (id, kind, state) in &rows {
        for byte in id.bytes().chain(kind.bytes()).chain(state.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // A separator so ("ab","c") and ("a","bc") do not fold alike.
        hash ^= u64::from(b'\x1f');
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// How many re-plan injections one USER TASK may spend.
///
/// Deliberately a different knob from [`crate::agent`]'s `PLANNER_TURNS_MAX`, which bounds planner
/// **inferences per run**: that bound exists so a stagnating run cannot spend an unbounded number
/// of model calls, and it still applies. This one bounds **interruptions of the main thread** and
/// is the tighter, operator-facing number.
///
/// `2` is a design value, like [`crate::planner::STAGNATION_REPEATS`]: the #774 session left no
/// distribution of "re-plans that produced a new plan", so this is set from the shape of the
/// defect. One steer is sometimes not enough (a plan that branched twice needs the second look);
/// after the second, the frontier the planner reads is the one it has just written, and another
/// steer buys a plan the worker has rather than the step it owes.
pub(crate) const REPLANS_PER_ASK: u32 = 2;

/// How few main-thread tool calls, across [`STALL_WINDOW`], count as "the thread has stopped moving".
///
/// `1` is deliberately nearly nothing rather than a rate: the #774 main thread made **4** calls in
/// 2.5 hours, so any threshold above one would have missed it by an order of magnitude. One call
/// inside the window is already the shape of a thread that is being outrun — it did something and
/// then went quiet while the pool kept working — and zero is the shape of a wedged one. Both are the
/// same verdict, so one number covers them.
///
/// Ties to [`crate::planner_spend`]'s: a planner inference can easily take longer than the whole
/// window, which is exactly the state this latch exists to notice.
pub(crate) const STALL_CALLS: u32 = 1;

/// The wall-clock window the call count is taken across before the stall latch is set.
///
/// `10 min` comes from the observed cadence rather than from a round number: the #774 steers landed
/// every **6-10 minutes**, and each one bought the main thread a round it had not earned. A window
/// slightly longer than the shortest observed gap means a healthy interleaving (a call, then a
/// steer, then a call) never latches, while the observed pattern — steer, no call, steer — latches
/// on the first window.
///
/// Deliberately NOT `DEFAULT_STALL_SECS` (300 s) from [`crate::tasks`]: that is a per-**child** clock
/// answering "did this child wedge mid-stream", and it stays with the child. This one is about the
/// main thread *relative to its pool* and is the only clock that can see the two diverging.
pub(crate) const STALL_WINDOW: Duration = Duration::from_secs(600);

/// The per-ask spend, with the ask it belongs to.
///
/// Held as a run local of [`crate::agent`]'s loop rather than on the `Agent`: the count is about
/// one conversation stretch, and an agent outlives it (an interactive session keeps the same agent
/// across prompts). Reseating on the ask index is what makes a run local still mean "per user
/// task" when a queued prompt opens a second ask inside one run.
#[derive(Debug)]
pub(crate) struct ReplanBudget {
    /// The live ask these counts belong to. `None` until a transcript carries a text-bearing user
    /// turn — the bootstrap shape, where nothing may fire anyway.
    ask: Option<usize>,
    /// Injections spent on that ask.
    spent: u32,
    /// The stall latch (want 3): set once the main thread has been seen making fewer than
    /// [`STALL_CALLS`] calls across [`STALL_WINDOW`] of wall clock. Latched because stopping pool
    /// spawns is not something to oscillate: once the pool has clearly outrun the main thread, every
    /// further spawn makes the imbalance worse, not better. Cleared with the ask's budget, so a new
    /// ask's work gets its own spawns.
    stalled: bool,
    /// The start of the window the last call count was taken against, and the count of main-thread
    /// tool calls since it. Together they answer "is the main thread being outrun", which the ask
    /// budget alone cannot: the budget bounds INTERRUPTIONS, and a run whose subtasks churn while
    /// its own thread does nothing can still have re-plans left.
    window: Option<(Instant, u32)>,
    /// How long a window runs before it is judged. A field rather than a bare use of
    /// [`STALL_WINDOW`] so a test can shorten it: the shipped ten minutes cannot be waited out in a
    /// unit test, and a latch that only its own arithmetic can reach would be untested where it
    /// matters (the loop, with real rounds). [`Self::new`] uses the shipped value; only
    /// [`Self::with_window`] differs.
    window_len: Duration,
    /// The inputs the last re-plan was decided against (see [`Self::inputs_changed`]). `None` until
    /// one is recorded, which is the bootstrap shape: nothing has been planned yet, so there is
    /// nothing for a repeat to be redundant against.
    seen_inputs: Option<u64>,
}

impl Default for ReplanBudget {
    fn default() -> Self {
        Self {
            ask: None,
            spent: 0,
            stalled: false,
            window: None,
            window_len: STALL_WINDOW,
            seen_inputs: None,
        }
    }
}

impl ReplanBudget {
    /// A budget on its first ask. A run starts with no ask yet: the loop refuses on `turns == 0`
    /// for its own reasons, so the first reseat happens on the turn after it.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The same budget with a shortened stall window, for a test that cannot wait out the shipped
    /// ten minutes. Shipped callers keep [`Self::new`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_window(window_len: Duration) -> Self {
        Self {
            window_len,
            ..Self::default()
        }
    }

    /// Re-seat the count on the transcript's newest ask, when it moved.
    ///
    /// The live ask only moves FORWARD (the loop appends; nothing rewrites history), so an index
    /// that differs from the held one is a new ask and not a fold or a reorder. A transcript with
    /// no ask at all keeps the count it had — resetting on `None` would hand a fresh budget to
    /// every meta-only stretch.
    fn reseat(&mut self, messages: &[Message]) {
        let ask = live_ask_index(messages);
        // The FIRST seat is not a move. `live_ask_index` runs at the top of an iteration, after
        // `note_call` has already opened a window at the previous round's end, so clearing on
        // `None -> Some` would discard the very window the first round opened and the latch could
        // never trip on a two-round run (measured: the window was `None` at every call). Only a
        // seat that actually moves the ask to a DIFFERENT one is a new stretch of work.
        let moved = self.ask.is_some() && ask != self.ask;
        if ask.is_some() && moved {
            self.ask = ask;
            self.spent = 0;
            // The latch and the window belong to the same stretch of work as the count: a new ask
            // is a new chance for the main thread to make progress on its own.
            self.stalled = false;
            self.window = None;
            // And the fingerprint: a new ask is new input, so the first re-plan for it is never
            // redundant against the previous ask's graph.
            self.seen_inputs = None;
        } else if ask.is_some() {
            self.ask = ask;
        }
    }

    /// Injections left on the current ask.
    pub(crate) fn remaining(&self) -> u32 {
        REPLANS_PER_ASK.saturating_sub(self.spent)
    }

    /// How many injections this ask has already spent.
    pub(crate) fn spent(&self) -> u32 {
        self.spent
    }

    /// Whether a re-plan injection may land **now**: the ask's budget is not spent, and the main
    /// thread has no concrete step in flight.
    ///
    /// The reseat happens here rather than at a separate call site, so no path can consult or
    /// spend the budget without first being sure which ask it is spending against.
    ///
    /// A refusal because a step is in flight does NOT consume budget: the injection is deferred,
    /// not skipped, and the next loop iteration (the one the unfinished call returns for) asks
    /// again.
    pub(crate) fn may_inject(&mut self, messages: &[Message]) -> bool {
        self.reseat(messages);
        // No ask yet is the bootstrap shape: the run has no user turn to be between steps of, so
        // nothing may fire whatever the count says. A fresh budget's count is zero, which would
        // otherwise read as a full allowance.
        self.ask.is_some() && self.remaining() > 0 && !progress_ledger::step_in_flight(messages)
    }

    /// Record one injection. Called only where a directive actually reached the transcript — a
    /// planner that was asked and declined pushed nothing, so it charged nothing.
    pub(crate) fn spend(&mut self) {
        self.spent = self.spent.saturating_add(1);
    }

    /// Record the planner inputs a re-plan is about to be spent against, so the NEXT one can tell
    /// whether anything moved in between. Called beside [`Self::spend`].
    pub(crate) fn record_inputs(&mut self, fingerprint: u64) {
        self.seen_inputs = Some(fingerprint);
    }

    /// Whether the planner's inputs differ from those the last re-plan was decided against.
    ///
    /// This is the note's item 2, and the sharpest of the three: a trigger firing is not evidence
    /// that the *plan* would differ. In the measured loop every one of four inferences carried the
    /// same `ready=0 stalled=1`, so the second, third and fourth each bought a plan identical to the
    /// one before it. Comparing the inputs instead of the trigger is what makes a repeat refuse.
    ///
    /// `true` on the first call of an ask by construction ([`Self::reseat`] clears the record), so
    /// the first re-plan is never refused for having nothing to compare against.
    ///
    /// A fingerprint is only as good as what it covers, so see [`inputs_fingerprint`]: it is the
    /// graph's own structure and state — new goals, new subtasks, and every row that finished —
    /// which is exactly "new goals, hints, facts or outcomes". It deliberately excludes the model's
    /// prose, so a planner that words the same plan differently is judged unchanged.
    pub(crate) fn inputs_changed(&self, fingerprint: u64) -> bool {
        self.seen_inputs != Some(fingerprint)
    }

    /// The one-line operator status: `planner: 2 re-plans, 12 subtasks`.
    ///
    /// It rides [`crate::agent::TurnObserver::notice`] (and the debug sink), never the message
    /// wire, because it is a statement ABOUT the turn — folded in as text it would become one more
    /// thing for the model to read and act on.
    pub(crate) fn line(&self, subtasks: u32) -> String {
        format!("planner: {} re-plans, {subtasks} subtasks", self.spent())
    }

    /// Whether the stall latch has tripped: the pool must stop spawning for this ask.
    pub(crate) fn is_stalled(&self) -> bool {
        self.stalled
    }

    /// Take one main-thread tool call at `now`, and trip the latch when the newest window shows
    /// fewer than [`STALL_CALLS`] of them.
    ///
    /// Called once per completed tool round, which is the only place the main thread's own progress
    /// is observable. The window is taken from the FIRST call of a stretch rather than from the
    /// previous call, so a thread making one call every nine minutes trips it (each call closes a
    /// window that holds one) while a thread making one every eleven does too — the rate is what the
    /// latch is about, not the gaps between calls.
    ///
    /// Returns `true` only on the transition, so the caller pushes ONE notice line and not one per
    /// round thereafter.
    pub(crate) fn note_call(&mut self, now: Instant) -> bool {
        if self.stalled {
            return false;
        }
        let (start, count) = match self.window {
            Some(window) => window,
            // The opening call only OPENS: it is not counted, because a window that counted its own
            // opener could never hold zero calls and the `count < STALL_CALLS` verdict below would be
            // unreachable (`STALL_CALLS` is 1).
            None => {
                self.window = Some((now, 0));
                return false;
            }
        };
        if now.saturating_duration_since(start) < self.window_len {
            self.window = Some((start, count.saturating_add(1)));
            return false;
        }
        if count >= STALL_CALLS {
            // The thread did enough inside the window; start the next one here rather than
            // accumulating, so one busy stretch cannot buy a later stall the verdict.
            self.window = Some((now, 1));
            return false;
        }
        self.stalled = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use jack_provider::{ContentBlock, Role};

    use super::*;

    fn ask(body: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: body.to_string(),
            }],
            is_meta: false,
        }
    }

    fn call(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: "Read".to_string(),
                input: serde_json::json!({"file_path": "/a"}),
            }],
            is_meta: false,
        }
    }

    fn result(id: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                content: serde_json::Value::String("ok".to_string()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
        }
    }

    /// The budget is the ask's, so a second ask re-opens it. This is the whole point of the count:
    /// a session that asks four times gets four re-plans, not the first ask's two spread over all
    /// of them.
    #[test]
    fn a_new_ask_re_opens_the_budget() {
        let mut budget = ReplanBudget::new();
        let mut messages = vec![ask("first")];
        assert!(budget.may_inject(&messages));
        budget.spend();
        assert_eq!(budget.remaining(), REPLANS_PER_ASK - 1);
        budget.spend();
        assert!(!budget.may_inject(&messages), "the ask's budget is spent");

        messages.push(ask("second"));
        assert!(
            budget.may_inject(&messages),
            "a new ask gets its own budget"
        );
        assert_eq!(budget.spent(), 0);
    }

    /// A meta-only stretch carries no ask, and must not hand back a fresh budget: the injected
    /// steers themselves are meta user turns, so resetting on `None` would reset on every one.
    #[test]
    fn a_transcript_without_an_ask_keeps_the_count() {
        let mut budget = ReplanBudget::new();
        let messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "[planner] x".to_string(),
            }],
            is_meta: true,
        }];
        budget.spend();
        assert!(!budget.may_inject(&messages));
        assert_eq!(budget.spent(), 1);
    }

    /// The placement rule: the newest round opened a call and no result has come back, so the main
    /// thread is mid-step and a re-plan would cut across it.
    #[test]
    fn an_unanswered_call_defers_the_injection() {
        let mut budget = ReplanBudget::new();
        let messages = vec![ask("go"), call("c1")];
        assert!(!budget.may_inject(&messages));
        assert_eq!(budget.spent(), 0, "a deferral charges nothing");
    }

    /// The completed-round shape is the opposite answer, and it is what the loop actually reaches
    /// the seam with in the healthy case: the call is answered, so the step is finished.
    #[test]
    fn an_answered_round_permits_the_injection() {
        let mut budget = ReplanBudget::new();
        let messages = vec![ask("go"), call("c1"), result("c1")];
        assert!(budget.may_inject(&messages));
    }

    /// A partly answered round is still mid-step: one call of two came back, so the step the model
    /// opened is not finished.
    #[test]
    fn a_partly_answered_round_still_defers() {
        let mut budget = ReplanBudget::new();
        let mut second = call("c2");
        if let ContentBlock::ToolUse { id, .. } = &mut second.content[0] {
            *id = "c2".to_string();
        }
        let mut first = call("c1");
        first.content.extend(second.content);
        let messages = vec![ask("go"), first, result("c1")];
        assert!(!budget.may_inject(&messages));
    }

    /// The status line names the two numbers the operator needs to see the wandering.
    #[test]
    fn the_status_line_states_both_counts() {
        let mut budget = ReplanBudget::new();
        budget.spend();
        budget.spend();
        assert_eq!(budget.line(12), "planner: 2 re-plans, 12 subtasks");
    }

    /// #774 want 3: a main thread that makes one call and then goes quiet for the window while its
    /// subtasks churn has been outrun. The latch trips on the round that closes the window, once.
    #[test]
    fn a_quiet_thread_trips_the_stall_latch_once() {
        let mut budget = ReplanBudget::new();
        let start = Instant::now();
        assert!(!budget.note_call(start), "the window has only just opened");
        assert!(!budget.is_stalled());
        assert!(
            budget.note_call(start + STALL_WINDOW + Duration::from_secs(1)),
            "one call in a whole window is a thread being outrun"
        );
        assert!(budget.is_stalled());
        assert!(
            !budget.note_call(start + STALL_WINDOW * 3),
            "the latch reports its transition once, not once per round"
        );
    }

    /// A thread that keeps calling is not stalled however long the run goes: the window is a RATE,
    /// not a deadline. Without this reset a long healthy run would latch on its first quiet spell
    /// regardless of how much work it had done.
    #[test]
    fn a_busy_thread_does_not_trip_the_latch() {
        let mut budget = ReplanBudget::new();
        let start = Instant::now();
        assert!(!budget.note_call(start));
        assert!(!budget.note_call(start + Duration::from_secs(5)));
        assert!(!budget.note_call(start + STALL_WINDOW + Duration::from_secs(1)));
        assert!(!budget.is_stalled(), "two calls in the window is progress");
    }

    /// A new ask clears the latch: it is a new chance to work, and the pool should be allowed to
    /// spawn for it.
    ///
    /// The first ask SEATS the budget rather than moving it (see [`ReplanBudget::reseat`]), so it is
    /// fed on its own before the second one arrives — a two-ask transcript handed in once would seat
    /// on the newest and clear nothing.
    #[test]
    fn a_new_ask_clears_the_latch() {
        let mut budget = ReplanBudget::new();
        let start = Instant::now();
        budget.note_call(start);
        budget.note_call(start + STALL_WINDOW + Duration::from_secs(1));
        assert!(budget.is_stalled());
        let seeded = vec![ask("a")];
        budget.may_inject(&seeded);
        assert!(
            budget.is_stalled(),
            "seating alone must not clear the latch"
        );
        let moved = vec![ask("a"), ask("b")];
        budget.may_inject(&moved);
        assert!(!budget.is_stalled());
    }

    /// The note's item 2, in the small: a re-plan is refused until something the planner reads has
    /// actually changed. The first call is permitted (there is nothing to compare against), and
    /// recording an unchanged fingerprint keeps the next one refused.
    #[test]
    fn an_unchanged_fingerprint_refuses_the_replan() {
        let mut budget = ReplanBudget::new();
        assert!(
            budget.inputs_changed(11),
            "the first re-plan of an ask has nothing to be redundant against"
        );
        budget.record_inputs(11);
        assert!(!budget.inputs_changed(11), "same inputs, same plan");
        assert!(budget.inputs_changed(12), "a moved input reopens it");
    }

    /// The prediction the measured loop needed: three inferences on an identical graph, of which
    /// only the first is spent. The other two are exactly the redundancy in `pptp-fix`.
    #[test]
    fn only_the_first_of_three_identical_rounds_plans() {
        let mut budget = ReplanBudget::new();
        let mut spent = 0;
        for _ in 0..3 {
            if budget.inputs_changed(7) {
                budget.record_inputs(7);
                spent += 1;
            }
        }
        assert_eq!(spent, 1, "repeats on unchanged inputs must not re-plan");
    }

    /// The fingerprint itself must move on a real change and hold on a re-derivation: the graph's
    /// iterator is a hash map's, so an unsorted fold would make the SAME graph fingerprint
    /// differently between two calls and the gate would never refuse anything.
    #[test]
    fn the_fingerprint_tracks_the_graphs_own_structure() {
        let mut graph = jack_graph::Graph::default();
        let first = inputs_fingerprint(&graph);
        assert_eq!(
            first,
            inputs_fingerprint(&graph),
            "the same graph must fingerprint alike across calls"
        );
        graph
            .apply(&jack_graph::GraphEvent::Node {
                id: "todo-a".to_string(),
                kind: jack_graph::NodeKind::Subtask,
                ts: 1,
                fields: serde_json::json!({}),
            })
            .expect("a fresh graph accepts a node");
        assert_ne!(
            first,
            inputs_fingerprint(&graph),
            "a new subtask is new input"
        );
    }

    /// A new ask forgets the fingerprint, so its first re-plan is permitted even when the graph is
    /// byte-identical to the previous ask's: a new instruction is new input by definition.
    ///
    /// Seated on the first ask first, for the same reason as [`a_new_ask_clears_the_latch`]: only a
    /// MOVED ask clears the record.
    #[test]
    fn a_new_ask_forgets_the_fingerprint() {
        let mut budget = ReplanBudget::new();
        budget.may_inject(&[ask("first")]);
        budget.record_inputs(5);
        assert!(!budget.inputs_changed(5));
        let messages = vec![ask("first"), ask("second")];
        budget.may_inject(&messages);
        assert!(budget.inputs_changed(5));
    }
}
