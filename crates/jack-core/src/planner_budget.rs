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
    /// The exhausted set the last **citing** re-plan named, with each row's reason, sorted by id.
    ///
    /// The ladder's memory (#782 item 3), and the reason the `spent` count alone cannot carry it: a
    /// citing re-plan has already told the main thread which rows failed and why, so when the same
    /// set is still `Exhausted` on a later round, that re-plan bought nothing and another would only
    /// re-word the same list. Holding the reasons here also lets the end-of-turn report name what
    /// each row tried without needing a later pool report to re-list it: the pool only reports rows
    /// it CLAIMED, and an `Exhausted` row is never handed out again.
    ///
    /// Reseated with the ask, beside the count: a new user task gets a fresh ladder, and a row left
    /// `Exhausted` by the previous ask cannot short-circuit the new one's first re-plan.
    cited: Option<Vec<(String, String)>>,
    /// The turn [`Self::cited`] was recorded at. Escalating in the SAME turn the citing steer was
    /// pushed would be premature — the model has not read it yet — so the ladder waits for the next
    /// model round before judging the re-plan spent.
    cited_at: u32,
    /// #782 item 3: the latch that makes the escalation fire ONCE per failure set.
    ///
    /// Without it a run that escalated and still had another row ready would escalate again on
    /// every following iteration and re-emit the report — the same hammer as an unbounded steer.
    /// Cleared with the ask, and by [`Self::record_cited`]: a set the ladder has not informed a
    /// re-plan about yet is a new failure, not a repeat of the one already escalated.
    escalated: bool,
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
            cited: None,
            cited_at: 0,
            escalated: false,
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
            // And the ladder: a new ask's failures are its own, so nothing is cited, escalated or
            // waiting on the previous ask's round count.
            self.cited = None;
            self.cited_at = 0;
            self.escalated = false;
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

    /// Whether the ask may still be steered at all, ignoring placement.
    ///
    /// Split out from [`Self::may_inject`] because the ladder (#782) needs the same answer at a
    /// place that is not a re-plan: the end-of-turn escalation must not fire while a citing steer is
    /// still pending, or it would report a failure the model has not been given a chance to act on.
    ///
    /// The shapes that refuse: the budget is spent (the branch arm's outer bound), or the ask has
    /// already escalated — at which point every further steer would be the same hammer #774
    /// removed. Placement (an unfinished step) is [`Self::may_inject`]'s, not this.
    pub(crate) fn injection_allowed(&self) -> bool {
        self.remaining() > 0 && !self.escalated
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
        self.ask.is_some() && self.injection_allowed() && !progress_ledger::step_in_flight(messages)
    }

    /// #877: whether a NEW ask has just arrived, reseating first.
    ///
    /// `true` once per arriving message and never again for it: [`Self::reseat`] moves the seat, so
    /// the comparison is against the previous one. Reseating here rather than only in
    /// [`Self::may_inject`] is what lets the arrival survive an in-flight refusal — the flag is
    /// already recorded when the placement rule turns the turn away, and the next turn's
    /// evaluation consumes it. First seat included, which is the run's first real ask.
    pub(crate) fn take_arrival(&mut self, messages: &[Message]) -> bool {
        let before = self.ask;
        self.reseat(messages);
        self.ask.is_some() && before != self.ask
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

    /// Record the exhausted set an informed (citing) re-plan was just pushed for, and the turn it
    /// went out on.
    ///
    /// Called beside [`Self::spend`] at the citing arm, exactly when that directive reached the
    /// transcript. The turn is kept because the ladder may not judge the re-plan spent in the same
    /// round: the model has not read the steer yet, and escalating immediately would name a failure
    /// it never got the chance to act on.
    pub(crate) fn record_cited(&mut self, rows: Vec<(String, String)>, turn: u32) {
        let mut rows = rows;
        rows.sort();
        self.cited = Some(rows);
        self.cited_at = turn;
        // A set the ladder has not yet informed a re-plan about is a NEW failure: whatever was
        // escalated before cannot also stand for this one.
        self.escalated = false;
    }

    /// The reason recorded for `id` by the last citing re-plan, when it named that row.
    ///
    /// The report needs it after the fact, and the pool cannot supply it: a report only carries the
    /// rows the pool CLAIMED, and an `Exhausted` row is never handed out again.
    pub(crate) fn reason_for(&self, id: &str) -> Option<&str> {
        self.cited
            .as_ref()?
            .iter()
            .find(|(row, _)| row == id)
            .map(|(_, why)| why.as_str())
    }

    /// Whether the ladder has spent its informed re-plan on a set that is STILL failing, so the
    /// next thing is an escalation rather than a third steer (#782 item 3).
    ///
    /// The conditions are the whole ladder, and each rules out a different premature escalation: no
    /// citation means no informed re-plan has been tried yet; a row that is no longer exhausted
    /// means the steer WORKED; and the turn guard means the citing steer is still in the same round
    /// and unread.
    ///
    /// Deliberately NOT keyed on [`Self::escalated`], and that is the difference from a plain
    /// latch: escalation is per-ROW, not an abort. A turn that escalates with another row still
    /// ready runs that row to completion and must then be free to END — so the predicate keeps
    /// answering `true` while the cited rows stand, and [`Self::escalated`] separately holds the
    /// REPORT to one. Keying this on the latch too would let the turn run on after the last row
    /// finished with no steer and no way to end, which is the indefinite stall the issue forbids.
    ///
    /// Also deliberately not keyed on `remaining()`: on the pool arm the citing steer IS the
    /// ladder's one rung, so `2` re-plans left with a citing steer already spent must still
    /// escalate rather than re-cite the same rows. [`REPLANS_PER_ASK`] stays the outer bound for
    /// the branch arm.
    pub(crate) fn may_escalate(&self, turn: u32, exhausted_now: &[String]) -> bool {
        if turn <= self.cited_at {
            return false;
        }
        let Some(cited) = self.cited.as_ref() else {
            return false;
        };
        // Every row the citing steer named must STILL be exhausted. A row that recovered means the
        // steer worked and the ladder stops there; a NEW failing row is not this ladder's, it is
        // what [`Self::record_cited`] re-arms.
        cited
            .iter()
            .all(|(id, _)| exhausted_now.iter().any(|row| row == id))
    }

    /// Whether the citing steer is still owed for this ask, so the `Re-plan:` directive goes out at
    /// most once per failure set (#782's "exactly one re-plan that cites the failure").
    pub(crate) fn may_cite(&self, exhausted_now: &[String]) -> bool {
        match self.cited.as_ref() {
            None => true,
            // A DIFFERENT failure set is a new rung: the previous cite named other rows (or was
            // answered) and the ladder starts again for these. Compared as sets, so a row failing
            // in a different order is the same set and does not re-arm.
            Some(cited) => {
                cited.len() != exhausted_now.len()
                    || !cited
                        .iter()
                        .all(|(id, _)| exhausted_now.iter().any(|row| row == id))
            }
        }
    }

    /// Whether the ladder has been entered at all, i.e. a steer has cited a failure.
    ///
    /// The cheap gate for the end-of-turn escalation: below this, the graph need not be replayed
    /// on every iteration just to learn there is nothing to escalate.
    pub(crate) fn is_laddered(&self) -> bool {
        self.cited.is_some()
    }

    /// Whether the BRANCH steer (site 1, the planner split) may still land.
    ///
    /// Refused once a citing steer has gone out: the acceptance is exactly ONE re-plan after the
    /// failure, and a branch steer landing beside the citing one would read as two — the main thread
    /// would get a plan with no failure in it and the citing line at almost the same moment. The
    /// branch steer is the rung BELOW the citing one, so it yields to it.
    pub(crate) fn may_branch_steer(&self) -> bool {
        self.cited.is_none()
    }

    /// Latch the escalation, so the report goes out once for this failure set.
    pub(crate) fn escalate(&mut self) {
        self.escalated = true;
    }

    /// Whether this ask has already escalated. The latch [`Self::escalate`] sets: it holds the
    /// failure REPORT to one even though [`Self::may_escalate`] keeps answering `true` while the
    /// cited rows stand (#489 — the arm no longer ends the turn, so it can be reached again).
    pub(crate) fn is_escalated(&self) -> bool {
        self.escalated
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
        // An escalated ask is over (#782): the report has named the failure, and a stall notice now
        // would be a second, redundant way of saying the same thing.
        if self.stalled || self.escalated {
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
    use jack_provider::Origin;

    fn ask(body: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: body.to_string(),
            }],
            is_meta: false,
            origin: Origin::Legacy,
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
            origin: Origin::Legacy,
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
            origin: Origin::ToolRound,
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
            origin: Origin::Legacy,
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

    /// The citing steer is owed once per failure set, and a set is compared as a SET: the same rows
    /// failing in a different order is the same failure and must not re-arm the rung.
    #[test]
    fn the_citing_steer_is_owed_once_per_failure_set() {
        let mut budget = ReplanBudget::new();
        assert!(budget.may_cite(&["a".into()]), "the first failure cites");
        budget.record_cited(
            vec![("a".into(), "why a".into()), ("b".into(), "why b".into())],
            3,
        );
        assert!(
            !budget.may_cite(&["b".into(), "a".into()]),
            "the same two rows in the other order are the same set — already cited"
        );
        assert!(
            budget.may_cite(&["a".into(), "b".into(), "c".into()]),
            "a row that has newly failed is a different set and re-arms the rung"
        );
    }

    /// The escalation needs the citing steer to be both READ (a later turn) and SPENT IN VAIN (every
    /// cited row still exhausted). Each half rules out a different premature escalation.
    #[test]
    fn the_escalation_waits_for_the_next_turn_and_a_still_failing_set() {
        let mut budget = ReplanBudget::new();
        let failed = ["a".to_string()];
        assert!(
            !budget.may_escalate(4, &failed),
            "no citation yet: nothing has informed a re-plan, so there is nothing to escalate past"
        );

        budget.record_cited(vec![("a".into(), "why".into())], 4);
        assert!(
            !budget.may_escalate(4, &failed),
            "same turn as the cite: the model has not read the steer yet"
        );
        assert!(
            budget.may_escalate(5, &failed),
            "next turn, row still exhausted: the steer was spent and did not work"
        );
        assert!(
            !budget.may_escalate(5, &["b".to_string()]),
            "a cited row that is no longer exhausted means the steer WORKED"
        );
        assert!(
            !budget.may_escalate(5, &[]),
            "an empty frontier has not demonstrated the cited set is still failing"
        );
    }

    /// The report is held to one per failure set by the latch, while the predicate keeps answering:
    /// that split is what lets a turn escalate with another row still running and then END when it
    /// finishes. A new set clears the latch, or the second failure would never report.
    #[test]
    fn the_latch_holds_the_report_to_one_and_a_new_set_clears_it() {
        let mut budget = ReplanBudget::new();
        budget.record_cited(vec![("a".into(), "why".into())], 1);
        budget.escalate();

        assert!(budget.is_laddered(), "a citation enters the ladder");
        assert!(
            budget.may_escalate(2, &["a".into()]),
            "the latch does not gate the predicate, only the report"
        );
        assert!(
            !budget.injection_allowed(),
            "and while escalated no further re-plan may land"
        );

        budget.record_cited(vec![("b".into(), "why b".into())], 7);
        assert!(
            budget.injection_allowed(),
            "a NEW failure set clears the latch, so its own report can go out"
        );
        assert!(
            !budget.is_laddered() || budget.reason_for("b").is_some(),
            "and the set is the new one"
        );
    }

    /// The branch steer is the rung BELOW the citing one, so it yields once a citation exists: the
    /// main thread must not receive a plan with no failure in it beside the citing line.
    #[test]
    fn the_branch_steer_yields_to_a_citation() {
        let mut budget = ReplanBudget::new();
        assert!(budget.may_branch_steer(), "free before anything is cited");
        budget.record_cited(vec![("a".into(), "why".into())], 1);
        assert!(!budget.may_branch_steer(), "the citing rung is taken");
    }

    /// #120 criterion 2: an escalation is NOT an exit from the ladder, so a stall that arrives after
    /// one has neither rung left and cannot resolve — the one unexplained shape the 48 h recount
    /// found (`jack-2563672.txt:12612`, escalated at `:12511`).
    ///
    /// Both refusals are asserted together because either alone would be survivable: a stall with
    /// the branch rung still open would get a plan, and one with the escalation rung still open
    /// would get a second report. Only their conjunction is the wedge, so a future change that
    /// re-opens one of them has to fail here rather than silently soften the incident class.
    #[test]
    fn an_escalated_ask_leaves_a_later_stall_no_rung() {
        let mut budget = ReplanBudget::new();
        budget.record_cited(vec![("a".into(), "why".into())], 1);
        budget.escalate();

        assert!(
            !budget.may_branch_steer(),
            "the citing rung is still taken after the escalation, so no branch steer can land"
        );
        assert!(
            !budget.injection_allowed(),
            "and the latch holds every further steer out"
        );
        // Deliberately asserted as a FACT about the ladder rather than as a defect: the ask never
        // leaves it, which is why the stall is explained only by the ladder being spent.
        assert!(
            budget.is_laddered(),
            "the ask stays on the ladder for the rest of the turn; nothing clears it"
        );
    }

    /// The report reads the reason back after the fact, because the pool holds only the rows it
    /// CLAIMED and an exhausted row is never handed out again.
    #[test]
    fn a_cited_reason_is_readable_afterwards() {
        let mut budget = ReplanBudget::new();
        budget.record_cited(vec![("a".into(), "the child ran out of reads".into())], 2);
        assert_eq!(
            budget.reason_for("a"),
            Some("the child ran out of reads"),
            "the reason survives for the report"
        );
        assert_eq!(budget.reason_for("zzz"), None, "an uncited row has none");
    }
}
