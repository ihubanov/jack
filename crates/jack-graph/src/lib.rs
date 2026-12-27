//! #610 Stage 1 — the persisted task graph: the append-only journal, its fold, and the
//! findings-driven spawn invariant (RFC #609 §2).
//!
//! Today the plan is a TODO list in the model's context: `jack-tools`' `TodoWrite` holds an
//! in-memory `Vec` that every call replaces wholesale. A kill loses it, nothing survives to
//! resume from, and a task ends when the model says so. This module is the substrate that
//! replaces it — nodes, edges, per-node state and the round counter, appended to a journal
//! beside the session transcript and folded back on resume.
//!
//! ## Why a journal and not a rewritten document
//!
//! `Session::write_line` in `jack-core`'s `session` module (the sole writer of the session
//! transcript) already carries the durability contract this needs: append,
//! `flush`, `sync_data` **before the call returns** (`Session::write_line`). A journal can be
//! appended to with the same discipline, and a torn write can cost only the final line, because
//! replaying the records in file order reproduces the state exactly. There is no rewrite path
//! that could publish a half-written graph.
//!
//! ## The invariant that keeps the tree anchored to reality
//!
//! §2: a `subtask` may only be spawned off an **existing** `observation`, `artifact`, or the root
//! `goal` — never off a plan the model merely imagined. [`Graph::apply`] is the single place that
//! enforces it: the `from` end of a `spawns` edge must resolve to a node of one of those kinds,
//! and a `subtask`→`subtask` spawn is legal only when that subtask already carries a
//! `derived_from` edge to a real observation or artifact (see [`Graph::apply_batch`] for a spawn
//! batch whose sibling edge arrives with it). A spawn that fails the check is an error, never a
//! silently dropped row.
//!
//! ## Scope of this slice
//!
//! MR 1 of the Stage 1 sequence: the store, the fold and the invariant, wired to nothing — no
//! behaviour changes, so the existing suite is untouched. Claim/lease/CAS (§5) is MR 2, the
//! `TodoWrite` write-through is MR 3, the resume replay is MR 4, and the flip is MR 5.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// How [`Graph::resumable_todos`] opens the note a resumed session gets. A resumed driver
/// recognises a history that already carries it by this header, the same way the #304 agent-type
/// reminder is recognised — so a run that resumes twice does not stack two copies.
pub const RESTORED_TODOS_HEADER: &str = "Your task list, restored from the persisted graph:";

/// The id of the session's root [`NodeKind::Goal`] node.
///
/// Fixed rather than derived from the prompt, because every reader addresses the root goal by id:
/// [`Graph::resumable_todos`] names it, the `Frontier` counts a goal's ready children through it,
/// `TodoWrite`'s `spawns` edge points at it, and [`Journal::seed_goal`] uses it to stay idempotent
/// across resumes.
pub const GOAL_ID: &str = "goal";

/// The journal `t` tag of a [`GraphEvent::ChoiceOutcome`] line (#695).
///
/// Spelled once so the writer ([`GraphEvent::to_value`]) and the reader
/// ([`GraphEvent::from_value`]) cannot drift: a tag that is only ever written is a record that
/// never replays, and a replay is the whole reason the outcome is journalled at all.
pub const CHOICE_OUTCOME_TAG: &str = "choice_outcome";

/// The journal `t` tag of a [`GraphEvent::Brief`] line (#276).
///
/// Same reason as [`CHOICE_OUTCOME_TAG`]: written once, read once, so writer and reader cannot
/// drift apart into a record that never replays.
pub const BRIEF_TAG: &str = "brief";

use serde_json::{json, Value};

// §5: claiming a subtask — the CAS that sets `running`, the lease that keeps it alive, and the
// sweep that reclaims what a killed worker left behind. MR 2 of the Stage 1 sequence.
pub mod claims;

// #642 — the reasoning agent's substrate (spec `docs/spec/dynmem/reasoning-agent.md` §2.2, §2.4,
// §10.1): the choice DOMAIN as a parameter, and the `choice` journal record. Types only — the
// agent that consumes them is #640. It lives in this crate because the record must be an ordinary
// journal event, folded and replayed like every other one, and this crate owns the journal.
pub mod choice;

pub use choice::*;

// #641 — the closed WORK kind a subtask carries, assigned by code from the subtask's own shape at
// creation time. Orthogonal to `NodeKind` below: that says what a node *is* in the record, this
// says what its work asks for, and #640's safety check compares a directive against it.
pub mod subtask_kind;

pub use subtask_kind::SubtaskKind;

// §8 Stage 3: N workers over one graph — the loop that turns the CAS on, and the knob that sets
// the pool size. One worker runs this same code, so there is no second "mode" behind a flag.
pub mod workers;

/// What a node *is* (§2's four kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// An acceptance criterion for the task — the task prompt.
    Goal,
    /// A unit of work to execute — a TODO item.
    Subtask,
    /// A measured result with `confidence` + `source` (build output, test result, command exit).
    Observation,
    /// Something *proved*: a committed diff, a green build, a passing acceptance script.
    Artifact,
}

impl NodeKind {
    /// The wire word for this kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Subtask => "subtask",
            Self::Observation => "observation",
            Self::Artifact => "artifact",
        }
    }

    /// Parse a wire word; `None` for anything outside the four kinds.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "goal" => Some(Self::Goal),
            "subtask" => Some(Self::Subtask),
            "observation" => Some(Self::Observation),
            "artifact" => Some(Self::Artifact),
            _ => None,
        }
    }
}

/// How two nodes relate (direction is parent/upstream → child/downstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// `goal` → `subtask`, or `subtask` → `subtask`.
    Spawns,
    /// `subtask` → the observation/artifact that justified creating it.
    DerivedFrom,
    /// `subtask` → the observation it produced.
    Yields,
    /// An artifact/observation → the goal it satisfies.
    Proves,
}

impl EdgeKind {
    /// The wire word for this edge.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spawns => "spawns",
            Self::DerivedFrom => "derived_from",
            Self::Yields => "yields",
            Self::Proves => "proves",
        }
    }

    /// Parse a wire word; `None` for anything outside the four kinds.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "spawns" => Some(Self::Spawns),
            "derived_from" => Some(Self::DerivedFrom),
            "yields" => Some(Self::Yields),
            "proves" => Some(Self::Proves),
            _ => None,
        }
    }
}

/// Where a subtask stands. `running` is set by a claim (MR 2); `blocked` and `exhausted` are the
/// two retry classes of §5; `paused` is a restart casualty a human has to start again (#246).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    /// Ready and unclaimed.
    Open,
    /// Claimed by a worker holding a lease.
    Running,
    /// Interrupted by a restart, and deliberately NOT dispatchable until it is resumed (#246).
    ///
    /// Distinct from `Open`: a row that was `Running` when its process died looks ready to the
    /// frontier, so a resume silently restarts the dead plan in the background beside whatever the
    /// user has just asked for. `Paused` keeps the row visible and out of the pool.
    Paused,
    /// A transient failure (model/provider) — retryable.
    Blocked,
    /// A hard tool failure — not retried.
    Exhausted,
    /// Finished.
    Done,
    /// Retired by the operator (#276): the work is not coming back, and it did not finish either.
    ///
    /// Distinct from `Done`, which claims delivery, and from `Exhausted`, which claims a failure a
    /// re-plan should read. Like `Paused` it is out of the pool, so a row left over from an earlier
    /// brief can be retired instead of being dispatched behind a new one.
    Dropped,
}

impl NodeState {
    /// The wire word for this state.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Exhausted => "exhausted",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    /// Parse a wire word; `None` for anything outside the seven states.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "running" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            "blocked" => Some(Self::Blocked),
            "exhausted" => Some(Self::Exhausted),
            "done" => Some(Self::Done),
            "dropped" => Some(Self::Dropped),
            _ => None,
        }
    }
}

/// One journalled record. Appending these in order and applying them in that order is the whole
/// persistence model — there is no update-in-place record.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphEvent {
    /// A node appeared. `fields` carries the kind-specific payload (a `priority` for a subtask, a
    /// `confidence` + `source` for an observation) so the shape can grow without a new record
    /// type; it is nested rather than merged so it can never collide with the reserved keys.
    Node {
        /// The node's id.
        id: String,
        /// What the node is.
        kind: NodeKind,
        /// Store-side timestamp (millis).
        ts: u64,
        /// Kind-specific payload.
        fields: Value,
    },
    /// An edge appeared.
    Edge {
        /// Upstream node id.
        from: String,
        /// Downstream node id.
        to: String,
        /// How they relate.
        kind: EdgeKind,
    },
    /// A node's state changed.
    State {
        /// The node's id.
        id: String,
        /// Its new state.
        state: NodeState,
        /// Store-side timestamp (millis).
        ts: u64,
    },
    /// The round counter advanced (the planner's clock, §3).
    Round {
        /// The new round.
        n: u64,
    },
    /// A **brief arrived** (#276): the operator asked for something new at `ts`.
    ///
    /// The graph is the only durable record a resumed session replays, so it is the only place the
    /// question "which brief does this row belong to" can be answered after a restart. A subtask
    /// whose creating `node` record is older than the newest of these predates the brief in front
    /// of the operator and must not be dispatched behind it.
    ///
    /// Appended once per arriving ask. Folding keeps only the newest: an older brief is history,
    /// and its exact instant has no reader.
    Brief {
        /// Store-side timestamp (millis) of the arrival.
        ts: u64,
    },
    /// One reasoning-agent choice (#642, spec §10.1). A whole record rather than a borrowed
    /// reference, because the journal is the only thing that outlives the run that made it.
    ///
    /// Boxed because the record carries ~18 fields (every §10.1 counter, lists included) while the
    /// other variants top out at a `Node`, and an unboxed payload this large would make every
    /// `GraphEvent` — including the hot `Node`/`State` ones — pay for it in both size and
    /// `clippy::large_enum_variant`.
    Choice(Box<ChoiceRecord>),
    /// What happened AFTER a choice was made (#695): the witness the choice record cannot carry.
    ///
    /// A [`ChoiceRecord`] is written at the instant of the pick, and whether that pick actually
    /// worked only becomes knowable some calls later. Keeping the two records separate is what
    /// lets the steer be judged at all: a `seq` with **no** outcome is the truthful "we never
    /// found out", never a `false` counted silently against the lesson.
    ChoiceOutcome {
        /// The `seq` of the [`ChoiceRecord`] this resolves.
        seq: u64,
        /// Whether the action the choice steered to actually progressed.
        progressed: bool,
    },
}

impl GraphEvent {
    /// Render the record as the JSON object one journal line holds.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            Self::Node {
                id,
                kind,
                ts,
                fields,
            } => json!({"t": "node", "id": id, "kind": kind.as_str(), "ts": ts, "fields": fields}),
            Self::Edge { from, to, kind } => {
                json!({"t": "edge", "from": from, "to": to, "kind": kind.as_str()})
            }
            Self::State { id, state, ts } => {
                json!({"t": "state", "id": id, "state": state.as_str(), "ts": ts})
            }
            Self::Round { n } => json!({"t": "round", "n": n}),
            Self::Brief { ts } => json!({"t": BRIEF_TAG, "ts": ts}),
            // The record renders itself: `ChoiceRecord::to_value` writes the `t` tag, because the
            // choice object IS the journal line and its own parser is the one that reads it back.
            Self::Choice(record) => record.to_value(),
            Self::ChoiceOutcome { seq, progressed } => {
                json!({"t": CHOICE_OUTCOME_TAG, "seq": seq, "progressed": progressed})
            }
        }
    }

    /// Parse one journal line.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when the record's tag or a required field is absent or unparsable.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        let malformed = |why: &str| GraphError::Malformed(why.to_string());
        let tag = v
            .get("t")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("no `t`"))?;
        match tag {
            "node" => {
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("node: no `id`"))?;
                let kind = v
                    .get("kind")
                    .and_then(Value::as_str)
                    .and_then(NodeKind::parse)
                    .ok_or_else(|| malformed("node: no `kind`"))?;
                let ts = v
                    .get("ts")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("node: no `ts`"))?;
                Ok(Self::Node {
                    id: id.to_string(),
                    kind,
                    ts,
                    fields: v.get("fields").cloned().unwrap_or(Value::Null),
                })
            }
            "edge" => {
                let from = v
                    .get("from")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("edge: no `from`"))?;
                let to = v
                    .get("to")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("edge: no `to`"))?;
                let kind = v
                    .get("kind")
                    .and_then(Value::as_str)
                    .and_then(EdgeKind::parse)
                    .ok_or_else(|| malformed("edge: no `kind`"))?;
                Ok(Self::Edge {
                    from: from.to_string(),
                    to: to.to_string(),
                    kind,
                })
            }
            "state" => {
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("state: no `id`"))?;
                let state = v
                    .get("state")
                    .and_then(Value::as_str)
                    .and_then(NodeState::parse)
                    .ok_or_else(|| malformed("state: no `state`"))?;
                let ts = v
                    .get("ts")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("state: no `ts`"))?;
                Ok(Self::State {
                    id: id.to_string(),
                    state,
                    ts,
                })
            }
            "round" => {
                let n = v
                    .get("n")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("round: no `n`"))?;
                Ok(Self::Round { n })
            }
            "choice" => Ok(Self::Choice(Box::new(ChoiceRecord::from_value(v)?))),
            BRIEF_TAG => {
                let ts = v
                    .get("ts")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("brief: no `ts`"))?;
                Ok(Self::Brief { ts })
            }
            CHOICE_OUTCOME_TAG => {
                let seq = v
                    .get("seq")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("choice_outcome: no `seq`"))?;
                let progressed = v
                    .get("progressed")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| malformed("choice_outcome: no `progressed`"))?;
                Ok(Self::ChoiceOutcome { seq, progressed })
            }
            other => Err(malformed(&format!("unknown record `{other}`"))),
        }
    }
}

/// One resolved witness: what happened after the choice at `seq` was made (#695).
///
/// Separate from [`ChoiceRecord`] rather than a field on it, because the two facts arrive at
/// different times: the pick is known the instant it is made, the outcome only after later tool
/// calls have played out. Folding the outcome back into the choice would mean rewriting a
/// journalled line, which an append-only journal cannot do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChoiceOutcome {
    /// The `seq` of the [`ChoiceRecord`] this resolves.
    pub seq: u64,
    /// Whether the action the choice steered to actually progressed.
    pub progressed: bool,
}

/// How the recovery-progress witness is judged (#695): one pending outcome per recovery choice,
/// resolved by the tool calls that follow it.
///
/// The rule, verbatim: *progressed = the call made after the steer succeeded (or the run moved on
/// to new work) within the next N tool calls; not progressed = the same failure recurs or the run
/// ends failed.*
///
/// It lives here, in the pure form, so the rule can be unit-tested without driving the agent loop
/// and so `jack-core`'s loop only has to feed it (call outcome, failure tag) and act on the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOutcome {
    /// The `seq` of the choice being watched.
    seq: u64,
    /// The failure tag that made the choice necessary — the one recurrence of which resolves
    /// `progressed: false`.
    failure: String,
    /// How many more tool calls may still resolve it.
    calls_left: u32,
}

impl PendingOutcome {
    /// Open a witness for `seq`, watching for a recurrence of `failure`.
    #[must_use]
    pub fn new(seq: u64, failure: impl Into<String>, window: u32) -> Self {
        Self {
            seq,
            failure: failure.into(),
            calls_left: window,
        }
    }

    /// The choice this witness resolves.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// How many tool calls are still left in the window.
    #[must_use]
    pub fn calls_left(&self) -> u32 {
        self.calls_left
    }

    /// Feed one observed tool call and say whether this witness is now resolved.
    ///
    /// `failure` is the call's failure tag (`None` when it succeeded).
    ///
    /// - The **same** failure recurring resolves it at once as `false`: the steer did not work, and
    ///   waiting out the window would only delay a verdict already known.
    /// - A **success** resolves it as `true`: the model retried the failed call and it worked, or
    ///   moved on to new work that worked. Either way an action after the steer made progress.
    /// - A **different** failure is *not* evidence about the steer. It stays unresolved and only
    ///   spends a call, because a second unrelated tool failing says nothing about the option the
    ///   steer named.
    /// - When the window is spent the verdict is `false`: calls followed and nothing worked.
    ///
    /// `None` means "keep waiting" — the caller keeps the witness and asks again next call.
    pub fn observe(&mut self, failure: Option<&str>) -> Option<bool> {
        match failure {
            Some(tag) if tag == self.failure => {
                self.calls_left = 0;
                Some(false)
            }
            None => {
                self.calls_left = 0;
                Some(true)
            }
            Some(_) => {
                self.calls_left = self.calls_left.saturating_sub(1);
                if self.calls_left == 0 {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    /// The run ended with this witness still open, so its choice never saw a success.
    ///
    /// Not a modelled call: this is the *no* branch of "the run moved on to new work", recorded so
    /// a resolved choice is never indistinguishable from one the run abandoned.
    #[must_use]
    pub fn abandoned(self) -> ChoiceOutcome {
        ChoiceOutcome {
            seq: self.seq,
            progressed: false,
        }
    }

    /// Consume the witness as a resolved outcome.
    #[must_use]
    pub fn resolved(self, progressed: bool) -> ChoiceOutcome {
        ChoiceOutcome {
            seq: self.seq,
            progressed,
        }
    }
}

/// One node of the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Its id.
    pub id: String,
    /// What it is.
    pub kind: NodeKind,
    /// When the CREATING record was written, in millis.
    ///
    /// Retained on the node because it is the only thing that says whether a row belongs to the
    /// brief in front of the operator or to one from days ago (#276). The fold used to drop it, so
    /// every reader saw an undated row and an arrival could not tell the two apart.
    pub ts: u64,
    /// Kind-specific payload.
    pub fields: Value,
}

/// One edge of the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// Upstream node id.
    pub from: String,
    /// Downstream node id.
    pub to: String,
    /// How they relate.
    pub kind: EdgeKind,
}

/// The folded state: what replaying the journal produces.
#[derive(Debug, Default, Clone)]
pub struct Graph {
    nodes: HashMap<String, Node>,
    edges: Vec<Edge>,
    states: HashMap<String, NodeState>,
    round: u64,
    /// When the newest brief arrived, in millis (#276); `0` when none was ever recorded.
    ///
    /// Only the newest is kept: the dispatch rule is "a row older than the current brief is not
    /// the current brief's work", so an older arrival answers nothing a newer one does not.
    brief_ms: u64,
    /// The brief GENERATION the journal has reached (#588): the number of distinct instants that
    /// advanced `brief_ms`, so `0` when the journal holds none and `1` for the single session-start
    /// stamp every armed run writes.
    ///
    /// `brief_ms` answers *when* the newest arrival was, which is all a comparison against it needs
    /// and not enough for the question the frontier has to answer: is this arrival the FIRST stamp
    /// the graph ever received, or does it supersede rows that belonged to an earlier brief? A first
    /// arrival proves nothing — `quarantine_superseded` writes one into every journal at session
    /// start, including a journal that had no brief at all, where the rows already in it predate
    /// nothing and belong to nobody's earlier task. A second, strictly NEWER one is a real
    /// transition. Counting the advancing instants is what lets `Frontier::of` key staleness on the
    /// brief generation rather than on a timestamp comparison alone.
    brief_gen: u64,
    /// When each row's state last moved, in millis (#276).
    ///
    /// Staleness is "untouched since the brief arrived", not "created before it". The difference is
    /// the resume path: a row resumed deliberately by the operator is stale no more even though its
    /// `node` record is older than the brief — the resume itself is a fresh `state` record, and it
    /// is that record's timestamp which moves the row back into the frontier. Without this, resuming
    /// a stale row would leave it stale for ever and `stale_subtasks` could never shrink.
    touched: HashMap<String, u64>,
    /// The reasoning agent's `choice` records, in applied order (#642). An ordinary journal record
    /// like the rest: appended, folded, and replayed, so a run can answer "which choice did I make
    /// and which lesson pushed it" from the journal alone (§10.1, §10.3).
    choices: Vec<ChoiceRecord>,
    /// The `choice_outcome` records, in applied order (#695). The witness a `ChoiceRecord` cannot
    /// carry: what became of the action the choice steered to. One entry per RESOLVED choice, so
    /// a `seq` with no entry is "not known yet", which is distinct from a resolved `false`.
    choice_outcomes: Vec<ChoiceOutcome>,
}

impl Graph {
    /// Apply one record, enforcing §2's spawn invariant.
    ///
    /// # Errors
    ///
    /// [`GraphError::DuplicateNode`], [`GraphError::UnknownNode`], or a spawn/edge violation —
    /// see [`GraphError`]. The graph is left unchanged when a record is refused.
    pub fn apply(&mut self, event: &GraphEvent) -> Result<(), GraphError> {
        match event {
            GraphEvent::Node {
                id,
                kind,
                ts,
                fields,
            } => {
                if self.nodes.contains_key(id) {
                    return Err(GraphError::DuplicateNode(id.clone()));
                }
                self.nodes.insert(
                    id.clone(),
                    Node {
                        id: id.clone(),
                        kind: *kind,
                        ts: *ts,
                        fields: fields.clone(),
                    },
                );
            }
            GraphEvent::Edge { from, to, kind } => {
                self.check_edge(from, to, *kind)?;
                self.edges.push(Edge {
                    from: from.clone(),
                    to: to.clone(),
                    kind: *kind,
                });
            }
            GraphEvent::State { id, state, ts } => {
                if !self.nodes.contains_key(id) {
                    return Err(GraphError::UnknownNode(id.clone()));
                }
                self.states.insert(id.clone(), *state);
                // #276: the newest touch wins, so an out-of-order record cannot make a row look
                // stale again after it was resumed.
                let slot = self.touched.entry(id.clone()).or_insert(*ts);
                *slot = (*slot).max(*ts);
            }
            GraphEvent::Round { n } => self.round = *n,
            // A brief is a fact about the session, never a node, an edge or a state: nothing can
            // fail here. The NEWEST wins — `max` rather than assignment, so a journal whose
            // arrivals were appended out of clock order still folds to the latest one. An earlier
            // brief is overwritten rather than stacked, because the only reader is a comparison
            // against it and keeping history here would be a `Vec` nothing ever scans.
            GraphEvent::Brief { ts } => {
                // #588: the generation advances only on a strictly NEWER instant. It must: the
                // session start is stamped by `reclaim_dead_leases` and `quarantine_superseded`
                // then re-appends the SAME instant (#285), and every later ask in one session
                // reuses it again, so counting records would read one session as many briefs. A
                // genuinely later stamp is what a new session / a real supersession looks like.
                if *ts > self.brief_ms {
                    self.brief_gen += 1;
                }
                self.brief_ms = self.brief_ms.max(*ts);
            }
            // Never mutates the task graph: a choice is the record of a decision, not a node, an
            // edge or a state. Nothing here can fail, which is why an absent pointer and a pick
            // by code need no special record shape.
            GraphEvent::Choice(record) => self.choices.push((**record).clone()),
            // Same rule as the choice: an outcome is a witness about the graph, never a node, an
            // edge or a state. It resolves an existing `seq` and nothing else, so it cannot fail.
            GraphEvent::ChoiceOutcome { seq, progressed } => {
                self.choice_outcomes.push(ChoiceOutcome {
                    seq: *seq,
                    progressed: *progressed,
                })
            }
        }
        Ok(())
    }

    /// Apply a batch whose records are not individually in dependency order: non-`spawns` edges go
    /// in first, then the spawns, so a `derived_from` written alongside the `subtask`→`subtask`
    /// spawn it grounds is visible when that spawn is checked. Order *within* a batch is therefore
    /// not significant; order *between* batches still is.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::apply`] returns for the first refused record.
    pub fn apply_batch(&mut self, events: &[GraphEvent]) -> Result<(), GraphError> {
        // Pass 1: the nodes (and the state/round records, which need no cross-record grounding),
        // so every edge below has both of its ends present wherever in the slice they were listed.
        for event in events
            .iter()
            .filter(|e| !matches!(e, GraphEvent::Edge { .. }))
        {
            self.apply(event)?;
        }
        // Pass 2: every edge that is not a spawn, so a `derived_from` ground is in place before
        // the spawn it justifies is checked.
        for event in events
            .iter()
            .filter(|e| matches!(e, GraphEvent::Edge { kind, .. } if *kind != EdgeKind::Spawns))
        {
            self.apply(event)?;
        }
        // Pass 3: the spawns, checked against a graph that already holds their grounding.
        for event in events.iter().filter(|e| {
            matches!(
                e,
                GraphEvent::Edge {
                    kind: EdgeKind::Spawns,
                    ..
                }
            )
        }) {
            self.apply(event)?;
        }
        Ok(())
    }

    /// The single enforcement point for §2's invariant.
    fn check_edge(&self, from: &str, to: &str, kind: EdgeKind) -> Result<(), GraphError> {
        let from_node = self
            .nodes
            .get(from)
            .ok_or_else(|| GraphError::UnknownNode(from.to_string()))?;
        let to_node = self
            .nodes
            .get(to)
            .ok_or_else(|| GraphError::UnknownNode(to.to_string()))?;

        match kind {
            EdgeKind::Spawns => {
                if to_node.kind != NodeKind::Subtask {
                    return Err(GraphError::SpawnTargetNotSubtask(to.to_string()));
                }
                // A subtask is a legal anchor only when it was itself grounded in real evidence —
                // otherwise a spawn chain could walk away from reality one imagined step at a time.
                let anchored = match from_node.kind {
                    NodeKind::Goal | NodeKind::Observation | NodeKind::Artifact => true,
                    NodeKind::Subtask => self.grounded_in_evidence(from),
                };
                if !anchored {
                    return Err(GraphError::SpawnOffImaginedPlan {
                        from: from.to_string(),
                        to: to.to_string(),
                    });
                }
            }
            EdgeKind::DerivedFrom => {
                if from_node.kind != NodeKind::Subtask {
                    return Err(GraphError::DerivedFromNotSubtask(from.to_string()));
                }
                if !matches!(to_node.kind, NodeKind::Observation | NodeKind::Artifact) {
                    return Err(GraphError::DerivedFromNotEvidence(to.to_string()));
                }
            }
            EdgeKind::Yields => {
                if to_node.kind != NodeKind::Observation {
                    return Err(GraphError::YieldsNotObservation(to.to_string()));
                }
            }
            EdgeKind::Proves => {
                if to_node.kind != NodeKind::Goal {
                    return Err(GraphError::ProvesNotGoal(to.to_string()));
                }
                if !matches!(from_node.kind, NodeKind::Observation | NodeKind::Artifact) {
                    return Err(GraphError::ProvesNotEvidence(from.to_string()));
                }
            }
        }
        Ok(())
    }

    /// Whether `subtask` already carries a `derived_from` edge to a real observation/artifact.
    fn grounded_in_evidence(&self, subtask: &str) -> bool {
        self.edges.iter().any(|edge| {
            edge.kind == EdgeKind::DerivedFrom
                && edge.from == subtask
                && self
                    .nodes
                    .get(&edge.to)
                    .is_some_and(|n| matches!(n.kind, NodeKind::Observation | NodeKind::Artifact))
        })
    }

    /// One node by id.
    #[must_use]
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id)
    }

    /// Every node, in no particular order.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> + '_ {
        self.nodes.values()
    }

    /// Every edge, in the order the journal applied them.
    #[must_use]
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// A node's state; `None` while it has never had one (which reads as open).
    #[must_use]
    pub fn state(&self, id: &str) -> Option<NodeState> {
        self.states.get(id).copied()
    }

    /// The current round.
    #[must_use]
    pub fn round(&self) -> u64 {
        self.round
    }

    /// When the newest brief arrived, in millis (#276); `0` when the journal holds no `brief`
    /// record.
    ///
    /// `0` is the "unknown" answer on purpose: every real timestamp is later than the epoch, so a
    /// caller can compare against it directly and a graph recorded before this existed keeps the
    /// frontier it always had.
    #[must_use]
    pub fn brief_ms(&self) -> u64 {
        self.brief_ms
    }

    /// The brief GENERATION the journal has reached (#588): how many distinct instants advanced
    /// `brief_ms`, so `0` when the journal holds no brief, `1` for the single session-start stamp
    /// every armed run writes, and `2` or more after a genuinely later brief.
    ///
    /// The generation of the brief, as opposed to its instant: `0` is a graph nobody has asked
    /// anything of, `1` is the single session-start stamp every armed run writes (a resume's
    /// `reclaim_dead_leases` or the arrival's `quarantine_superseded`), and `2` or more is a brief
    /// that genuinely supersedes an earlier one. Only the last can say a row belongs to another
    /// task — a first stamp proves nothing, because nothing preceded it to be superseded.
    #[must_use]
    pub fn brief_gen(&self) -> u64 {
        self.brief_gen
    }

    /// Every **unfinished subtask untouched since `ts`** — the rows an arriving brief of that
    /// instant leaves behind (#276), sorted by id.
    ///
    /// "Untouched" is measured from the row's own timestamps: when it was created, or when it was
    /// last moved if that is newer (see [`Self::touched`]). Creation alone is the wrong test because
    /// the operator can deliberately resume an old row — a resume writes a fresh `state` record, and
    /// the row must then count as live again rather than staying stale for ever.
    ///
    /// "Unfinished or stalled" is every row the arrival should surface: not `done`, and not one of
    /// the two states already out of the pool by the operator's own hand (`paused`, `dropped`). An
    /// `open` row is included — it is the most dispatchable thing there is, and the case that hurts
    /// most — and so is an `exhausted` one, which is stalled rather than delivered and is exactly
    /// what an operator wants named so they can resume or drop it.
    ///
    /// Sorted because the graph's node iterator is a hash map's: two identical journals must answer
    /// the same list, or the notice built from it is unreproducible.
    #[must_use]
    pub fn stale_subtasks_for(&self, ts: u64) -> Vec<String> {
        let mut stale: Vec<String> = self
            .nodes()
            .filter(|node| node.kind == NodeKind::Subtask)
            .filter(|node| self.touched_at(&node.id, node.ts) < ts)
            .filter(|node| {
                // NOT `Exhausted`: that row is stalled, not delivered. It stays out of the pool
                // either way, but it must be NAMED, or the operator never learns a skipped plan
                // still holds a row that burned its retries and needs a decision.
                !matches!(
                    self.state(&node.id),
                    Some(NodeState::Done) | Some(NodeState::Paused) | Some(NodeState::Dropped)
                )
            })
            .map(|node| node.id.clone())
            .collect();
        stale.sort();
        stale
    }

    /// Every **unfinished subtask that belongs to an earlier brief than the newest one** (#588),
    /// sorted by id. This is the predicate the planner FRONTIER filters with.
    ///
    /// ## Why this is not [`Self::stale_subtasks_for`]
    ///
    /// The pool still uses the timestamp rule, because a journal it reads is the operator's own and
    /// its rows always carry real wall-clock stamps. A frontier read is different: a row's *instant*
    /// answers nothing on its own, because an instant only means "earlier" relative to a brief — and
    /// a graph that holds no brief yet, or holds the single session-start stamp every armed run
    /// writes (#285), has no earlier brief for anything to belong to. Under the timestamp rule those
    /// rows looked stale, so a test journal seeded with fixture timestamps read as an empty frontier.
    ///
    /// So staleness here is **generation**, not clock:
    ///
    /// * a row the planner created carries the `brief_gen` it was created under (see
    ///   `Decomposition::to_events`), so it is stale exactly when that generation is behind the
    ///   current one — a real multi-brief supersession, which is the #581 behaviour;
    /// * a row that carries NO stamp is a legacy journal or a fixture: it belongs to no earlier
    ///   brief of its own, so it counts as current unless the journal shows a genuine supersession
    ///   (a second arrival), which is what keeps a fixture with no brief a live frontier (#588);
    /// * a row touched at or after the newest brief was resumed into it and is current again —
    ///   the same rule `stale_subtasks_for` states with `<`;
    /// * `done`, `paused` and `dropped` are out for the same reason as in `stale_subtasks_for`:
    ///   finished is not work, and the other two are the operator's own hand.
    #[must_use]
    pub fn superseded_subtasks(&self) -> Vec<String> {
        let generation = self.brief_gen;
        let superseded = self.brief_gen >= 2;
        let mut stale: Vec<String> = self
            .nodes()
            .filter(|node| node.kind == NodeKind::Subtask)
            .filter(|node| {
                // A resume writes a fresh `state` record: a row touched at or after the newest
                // brief is live again whatever generation it was planned under, or resuming it
                // would be a no-op and it would stay withheld for ever. `>=` for the same reason
                // as `stale_subtasks_for`'s `<`: #285 stamps the session start and re-opens its
                // rows at that identical millisecond.
                if self.brief_ms > 0 && self.touched_at(&node.id, node.ts) >= self.brief_ms {
                    return false;
                }
                match node.fields.get("brief_gen").and_then(Value::as_u64) {
                    // A planner-created row: stale exactly when it was planned under an earlier
                    // brief than the current one — real multi-brief staleness (#581).
                    Some(gen) => gen < generation,
                    // An unstamped row is a legacy journal or a test fixture. It predates no
                    // brief of its own, so it stays current unless the journal shows a genuine
                    // supersession (a second arrival) — that is what keeps a fixture with no
                    // brief a live frontier (#588) while #581's legacy rows are still filtered.
                    None => superseded,
                }
            })
            .filter(|node| {
                !matches!(
                    self.state(&node.id),
                    Some(NodeState::Done) | Some(NodeState::Paused) | Some(NodeState::Dropped)
                )
            })
            .map(|node| node.id.clone())
            .collect();
        stale.sort();
        stale
    }

    /// When a row was last moved: its newest `state` record, or `created` when it never had one.
    ///
    /// Public because the #973 sequence walk needs it: the pool's stale rule ([`Self::stale_subtasks_for`])
    /// deliberately leaves `paused` rows out, but a walk that STOPS at an unfinished row must treat a
    /// paused row from an earlier brief as holding nothing — otherwise it deadlocks the new brief.
    #[must_use]
    pub fn touched_at(&self, id: &str, created: u64) -> u64 {
        self.touched
            .get(id)
            .copied()
            .unwrap_or(created)
            .max(created)
    }

    /// Every reasoning-agent choice, in the order the journal applied them (#642, §10.1).
    ///
    /// This is what makes the record **replayable rather than merely logged**: a replay folds the
    /// same `choice` lines back into the same sequence, so "which lesson pushed this pick" (§10.3)
    /// is answerable from the journal with no side log. Empty on every run that never armed the
    /// agent, which is what keeps off byte-identical.
    #[must_use]
    pub fn choices(&self) -> &[ChoiceRecord] {
        &self.choices
    }

    /// Every resolved `choice-outcome` witness, in the order the journal applied them (#695).
    ///
    /// Replayable in the same sense [`Self::choices`] is: the same `choice_outcome` lines fold back
    /// into the same list. One entry per resolved choice — an unresolved `seq` is simply absent,
    /// which is what lets part B tell "never found out" from "found out, and it failed".
    #[must_use]
    pub fn choice_outcomes(&self) -> &[ChoiceOutcome] {
        &self.choice_outcomes
    }

    /// The outcome recorded for `seq`, if that choice has been resolved yet.
    ///
    /// The lookup part B needs: "did the steer that produced choice N actually work?". `None` is
    /// the honest answer while the witness is still pending or the run died before resolving it.
    #[must_use]
    pub fn choice_outcome(&self, seq: u64) -> Option<bool> {
        self.choice_outcomes
            .iter()
            .rev()
            .find(|outcome| outcome.seq == seq)
            .map(|outcome| outcome.progressed)
    }

    /// How many of this run's choices were **inert**, and why (#640 note 36788).
    ///
    /// The aggregate is derived from the folded records rather than counted by the writer for the
    /// reason every other journal reader derives rather than trusts: the fold IS the record, so a
    /// number computed from it cannot disagree with the lines it summarises, and a resumed session
    /// recounts instead of carrying a total forward.
    ///
    /// `consults` is the denominator the ratio is read against, and it is the number of choices
    /// rather than a second count for the same reason. A record carrying `inert_reason: Some(_)`
    /// with a code this version does not know is counted under [`Self::UNREPORTED`] rather than
    /// dropped: silently discarding it would let a writer fault look like a clean arm.
    #[must_use]
    pub fn inert_counts(&self) -> InertCounts {
        let mut counts = InertCounts {
            consults: self.choices.len() as u32,
            ..InertCounts::default()
        };
        for choice in &self.choices {
            let Some(reason) = choice.inert_reason.as_deref() else {
                continue;
            };
            counts.inert = counts.inert.saturating_add(1);
            let slot = counts.by_reason.entry(reason.to_string()).or_insert(0);
            *slot = slot.saturating_add(1);
        }
        counts
    }

    /// The journal's live subtasks, rendered as the checklist a resumed session owes its model —
    /// or `None` when there is nothing to restore.
    ///
    /// Stage 1's resumability promise is that a kill + restart recovers the task **from the
    /// graph**, with no transcript replay. The list that was in the dead process's context is
    /// exactly what a resume must read back, so this renders it in the shape `TodoWrite` prints:
    /// one line per subtask, a state marker, then its content. Ordering is by the `priority` field
    /// `TodoWrite` records, so the plan comes back in its own order, not hash-map order.
    ///
    /// `None` (rather than an empty string) is what tells the caller there is no note to inject: a
    /// journal with no subtasks is indistinguishable from a fresh session, and must stay
    /// byte-identical to one.
    #[must_use]
    pub fn resumable_todos(&self) -> Option<String> {
        let mut rows: Vec<(u64, &Node)> = self
            .nodes
            .values()
            .filter(|node| node.kind == NodeKind::Subtask)
            .map(|node| {
                // `priority` is a display concern, so a subtask written by something that omitted
                // it sorts last rather than being dropped.
                let priority = node.fields["priority"].as_u64().unwrap_or(u64::MAX);
                (priority, node)
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        rows.sort_by_key(|(priority, _)| *priority);

        let mut out = String::from(RESTORED_TODOS_HEADER);
        out.push('\n');
        for (_, node) in rows {
            let marker = match self.state(&node.id).unwrap_or(NodeState::Open) {
                NodeState::Done => "x",
                NodeState::Running => "~",
                // `-` rather than `!`: a paused row did not fail, it just is not started yet, and
                // the model has to be able to tell that apart from a row that burned its retries.
                NodeState::Paused => "-",
                NodeState::Blocked | NodeState::Exhausted => "!",
                // `>` rather than `x`: a dropped row was abandoned, not delivered, and the model
                // must not read it back as work it finished (#276).
                NodeState::Dropped => ">",
                NodeState::Open => " ",
            };
            let content = node.fields["content"].as_str().unwrap_or(&node.id);
            out.push_str(&format!("- [{marker}] {content}\n"));
        }
        Some(out)
    }
}

/// What can go wrong folding or appending a graph record.
#[derive(Debug)]
pub enum GraphError {
    /// The same id was journalled twice — the journal is append-only, so this is a writer bug.
    DuplicateNode(String),
    /// A record named a node that does not exist.
    UnknownNode(String),
    /// A subtask was spawned off a subtask that is not itself grounded in evidence (§2).
    SpawnOffImaginedPlan {
        /// The would-be upstream node.
        from: String,
        /// The would-be subtask.
        to: String,
    },
    /// A `spawns` edge pointed at something that is not a subtask.
    SpawnTargetNotSubtask(String),
    /// A `derived_from` edge did not start at a subtask.
    DerivedFromNotSubtask(String),
    /// A `derived_from` edge did not point at evidence.
    DerivedFromNotEvidence(String),
    /// A `yields` edge did not point at an observation.
    YieldsNotObservation(String),
    /// A `proves` edge did not point at a goal.
    ProvesNotGoal(String),
    /// A `proves` edge did not start at evidence.
    ProvesNotEvidence(String),
    /// A journal line could not be read as a record.
    Malformed(String),
    /// The journal could not be read or written.
    Io(io::Error),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateNode(id) => write!(f, "node `{id}` was journalled twice"),
            Self::UnknownNode(id) => write!(f, "no such node `{id}`"),
            Self::SpawnOffImaginedPlan { from, to } => write!(
                f,
                "refusing to spawn `{to}` off `{from}`: a subtask must be spawned off the goal, an \
                 observation or an artifact (#609 §2)"
            ),
            Self::SpawnTargetNotSubtask(id) => write!(f, "`spawns` target `{id}` is not a subtask"),
            Self::DerivedFromNotSubtask(id) => {
                write!(f, "`derived_from` source `{id}` is not a subtask")
            }
            Self::DerivedFromNotEvidence(id) => {
                write!(
                    f,
                    "`derived_from` target `{id}` is not an observation or artifact"
                )
            }
            Self::YieldsNotObservation(id) => {
                write!(f, "`yields` target `{id}` is not an observation")
            }
            Self::ProvesNotGoal(id) => write!(f, "`proves` target `{id}` is not a goal"),
            Self::ProvesNotEvidence(id) => write!(f, "`proves` source `{id}` is not evidence"),
            Self::Malformed(why) => write!(f, "malformed graph record: {why}"),
            Self::Io(err) => write!(f, "graph journal: {err}"),
        }
    }
}

impl std::error::Error for GraphError {}

impl From<io::Error> for GraphError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// The append-only journal file the graph lives in, beside the session transcript.
#[derive(Debug, Clone)]
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    /// A journal at `path` (nothing is created until the first [`Self::append`]).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Where the journal is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append the arrival stamp alone, pausing nothing (#285).
    ///
    /// The resume path calls this at SESSION START, immediately before it re-opens the rows the
    /// operator asked to continue (`reclaim_dead_leases`). Both land at the same instant, so the
    /// quarantine that later measures staleness against this stamp sees those rows as current
    /// (`touched_at` == `ts` is not `<` `ts`) and leaves an explicit resume alone, while every row
    /// of an older plan stays stale.
    ///
    /// Stamping at the arrival instead would be one instant too late: the re-open is already in the
    /// journal by then, and the rows would be quarantined straight back out of the frontier the
    /// resume just put them in.
    ///
    /// Folding keeps only the newest, so a session that never resumes simply keeps the value written
    /// at its first arrival.
    ///
    /// # Errors
    ///
    /// [`GraphError`] from the append.
    pub fn stamp_arrival(&self, ts: u64) -> Result<(), GraphError> {
        self.append(&GraphEvent::Brief { ts })
    }

    /// Record that a **brief arrived** at `ts` (#276), and report the rows it superseded.
    ///
    /// Pure bookkeeping: the `brief` record is appended and nothing else. The rows are NOT paused
    /// (#285). Pausing empties the frontier, and an empty frontier is itself a reason to plan, so
    /// the quarantine manufactured a planner inference it had no cause to spend — measured as an
    /// `arrival` re-plan in `774_planner_replan_replay`. Leaving the rows `open` also keeps the
    /// count honest: the arrival's own upgrade then fires only on a frontier that is genuinely
    /// empty (`fresh`), never on one it emptied itself.
    ///
    /// "Never run implicitly" is carried by [`Graph::stale_subtasks_for`] instead: the pool's
    /// frontier is `stale_filtered`, which excludes every row this names against the brief recorded
    /// here, and only a deliberate resume (which stamps the row past the brief) puts one back.
    ///
    /// Returned rather than re-queried: the arrival is the only moment both facts exist at once,
    /// and it is the caller's list to report.
    ///
    /// # Errors
    ///
    /// [`GraphError`] from the append or the replay.
    pub fn record_brief(&self, ts: u64) -> Result<Vec<String>, GraphError> {
        self.append(&GraphEvent::Brief { ts })?;
        Ok(self.replay()?.stale_subtasks_for(ts))
    }

    /// Establish the session's root `goal` node if the journal does not already hold one.
    ///
    /// RFC #609 §2 defines a goal as **the task prompt** — the acceptance criterion the run is
    /// serving. Every other node kind has a writer in the loop (`TodoWrite` mirrors subtasks, a
    /// graph worker yields observations, a resumed driver reads the list back), but the goal belongs
    /// to the session, which is the only thing that knows the prompt. Without it a `spawns` edge is
    /// illegal (see [`Graph::apply`]'s check) and a frontier of subtasks has no goal to count them
    /// against, so the graph is a pile of unanchored rows and the branch trigger can never fire.
    ///
    /// Seeded under the fixed [`GOAL_ID`], which every reader already addresses the root by.
    ///
    /// Idempotent — a resumed session replays the goal and appends nothing — so a caller may run
    /// this on every start without stacking goals. The prompt rides `summary`, the field the
    /// planner reads to name the goal it is re-planning.
    ///
    /// Returns whether a goal was appended (`false` when one was already there).
    ///
    /// # Errors
    ///
    /// [`GraphError`] from the replay or the append. A caller that cannot record the goal must see
    /// that rather than run a planner over a rootless graph.
    pub fn seed_goal(&self, prompt: &str, ts: u64) -> Result<bool, GraphError> {
        if self.replay()?.nodes().any(|node| node.id == GOAL_ID) {
            return Ok(false);
        }
        self.append(&GraphEvent::Node {
            id: GOAL_ID.to_string(),
            kind: NodeKind::Goal,
            ts,
            fields: json!({ "summary": prompt }),
        })?;
        Ok(true)
    }

    /// Append one record and make it durable **before returning** — the same contract
    /// `Session::write_line` holds, so a kill after this returns cannot lose the record.
    ///
    /// # Errors
    ///
    /// [`GraphError::Io`] when the file cannot be created, written, flushed or synced.
    pub fn append(&self, event: &GraphEvent) -> Result<(), GraphError> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let mut line = serde_json::to_string(&event.to_value()).map_err(io::Error::other)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    }

    /// Fold the journal back into a [`Graph`].
    ///
    /// A torn **final** line — the one append a kill can interrupt — is dropped and everything
    /// before it still replays, which is what makes "recovers at least the last committed
    /// observation" (§0 Stage 1) hold. Damage on any earlier line is real corruption and is
    /// reported rather than silently swallowed.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] for a bad line before the last, and whatever [`Graph::apply`]
    /// refuses.
    pub fn replay(&self) -> Result<Graph, GraphError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Graph::default()),
            Err(err) => return Err(err.into()),
        };

        let mut lines: Vec<&str> = text.lines().collect();
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }

        let mut graph = Graph::default();
        let total = lines.len();
        for (index, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let last = index + 1 == total;
            let event = match serde_json::from_str::<Value>(line) {
                Ok(value) => match GraphEvent::from_value(&value) {
                    Ok(event) => event,
                    Err(_) if last => break,
                    Err(err) => return Err(err),
                },
                Err(_) if last => break,
                Err(err) => {
                    return Err(GraphError::Malformed(format!("line {}: {err}", index + 1)));
                }
            };
            graph.apply(&event)?;
        }
        Ok(graph)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: NodeKind) -> GraphEvent {
        GraphEvent::Node {
            id: id.to_string(),
            kind,
            ts: 1,
            fields: Value::Null,
        }
    }

    fn edge(from: &str, to: &str, kind: EdgeKind) -> GraphEvent {
        GraphEvent::Edge {
            from: from.to_string(),
            to: to.to_string(),
            kind,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("jack-graph-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// #276: an arrival quarantines the unfinished rows that predate it, and leaves finished ones
    /// alone — they are not work to resume either way.
    #[test]
    fn a_brief_quarantines_only_the_unfinished_rows_it_superseded() {
        let mut graph = Graph::default();
        graph.apply(&node("g", NodeKind::Goal)).expect("goal");
        for id in ["open", "running", "done", "dropped"] {
            graph.apply(&node(id, NodeKind::Subtask)).expect("subtask");
            graph.apply(&edge("g", id, EdgeKind::Spawns)).expect("edge");
        }
        for (id, state) in [
            ("running", NodeState::Running),
            ("done", NodeState::Done),
            ("dropped", NodeState::Dropped),
        ] {
            graph
                .apply(&GraphEvent::State {
                    id: id.into(),
                    state,
                    ts: 2,
                })
                .expect("state");
        }

        assert_eq!(
            graph.stale_subtasks_for(10),
            vec!["open".to_string(), "running".to_string()],
            "a finished or retired row is not work to resume; done is excluded"
        );
    }

    /// The resume path: a row touched after the brief is current again, so a resume is not undone.
    ///
    /// The `Open` state is what makes the touch stamp load-bearing: `Open` is NOT one of the states
    /// the stale set excludes, so without the stamp the resumed row would answer as stale on the
    /// strength of its creation instant and stay withheld for ever.
    #[test]
    fn a_row_touched_after_the_brief_is_no_longer_stale() {
        let mut graph = Graph::default();
        graph.apply(&node("s", NodeKind::Subtask)).expect("subtask");
        // `paused` is out of the stale set whatever its age — an operator's own hand, like
        // `dropped` — so this older row is not named even though it predates the brief.
        graph
            .apply(&GraphEvent::State {
                id: "s".into(),
                state: NodeState::Paused,
                ts: 5,
            })
            .expect("pause");
        assert!(!graph.stale_subtasks_for(10).contains(&"s".to_string()));

        graph
            .apply(&GraphEvent::State {
                id: "s".into(),
                state: NodeState::Open,
                ts: 11,
            })
            .expect("resume");
        assert!(
            !graph.stale_subtasks_for(10).contains(&"s".to_string()),
            "a resume at 11 is after the brief at 10, so the row belongs to the new brief"
        );
    }

    /// #285: the resume path stamps the session start and re-opens its rows at the SAME instant, so
    /// an explicit resume survives the arrival quarantine while the rows nothing re-opened stay
    /// stale. The `<` in [`Graph::stale_subtasks_for`] is what makes same-millisecond work: a touch
    /// exactly AT the stamp is current.
    ///
    /// Both arms are needed. Without the older row, a rule that paused nothing at all would pass;
    /// without the same-instant row, the ordering bug this fixes (stamp written at the arrival,
    /// after the re-open) would come straight back.
    #[test]
    fn an_explicit_resume_at_the_session_start_stamp_survives_the_quarantine() {
        let dir = scratch("resume-at-stamp");
        let journal = Journal::new(dir.join("g.ndjson"));
        for id in ["older", "resumed"] {
            journal
                .append(&node(id, NodeKind::Subtask))
                .expect("subtask");
        }
        // The session start, then the re-open it performs — the ordering `reclaim_dead_leases` uses.
        const START: u64 = 1_000;
        journal.stamp_arrival(START).expect("stamp");
        journal
            .append(&GraphEvent::State {
                id: "resumed".into(),
                state: NodeState::Open,
                ts: START,
            })
            .expect("resume at the same instant");

        assert_eq!(
            journal.record_brief(START).expect("arrival"),
            vec!["older".to_string()],
            "only the row nothing re-opened is quarantined"
        );
        let graph = journal.replay().expect("replay");
        assert_eq!(
            graph.state("resumed"),
            Some(NodeState::Open),
            "the explicit resume must still be inside the frontier"
        );
        // #285: the older row is withheld by the filter, not by a parked state — its state stays
        // unassigned (`None` reads as open), so the stale query is what has to name it.
        assert!(matches!(graph.state("older"), None | Some(NodeState::Open)));
        assert!(
            graph
                .stale_subtasks_for(START)
                .contains(&"older".to_string()),
            "the row nothing re-opened is withheld"
        );
        assert!(
            !graph
                .stale_subtasks_for(START)
                .contains(&"resumed".to_string()),
            "so the pool dispatches the continued one and withholds the other"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A record that arrives out of clock order must not un-resume a row: the newest touch wins.
    #[test]
    fn an_out_of_order_state_record_cannot_make_a_resumed_row_stale() {
        let mut graph = Graph::default();
        graph.apply(&node("s", NodeKind::Subtask)).expect("subtask");
        // Appended resume first, then the older pause it supersedes.
        graph
            .apply(&GraphEvent::State {
                id: "s".into(),
                state: NodeState::Open,
                ts: 11,
            })
            .expect("resume");
        graph
            .apply(&GraphEvent::State {
                id: "s".into(),
                state: NodeState::Paused,
                ts: 5,
            })
            .expect("pause");
        assert!(!graph.stale_subtasks_for(10).contains(&"s".to_string()));
    }

    /// The `brief` line survives a round trip through the journal, and the fold keeps the newest:
    /// the whole rule is worthless if a restart forgets when the brief arrived.
    #[test]
    fn a_brief_survives_a_replay_and_the_newest_wins() {
        let dir = scratch("brief-replay");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal.record_brief(10).expect("first");
        journal.record_brief(30).expect("second");
        assert_eq!(
            journal.replay().expect("replay").brief_ms(),
            30,
            "an older arrival answers nothing a newer one does not"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `record_brief` reports the rows it superseded, without pausing them: the exclusion is the
    /// pool's `stale_filtered`, so a later brief names them again rather than finding nothing.
    #[test]
    fn record_brief_reports_the_rows_it_superseded_without_pausing_them() {
        let dir = scratch("brief-once");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&node("s", NodeKind::Subtask))
            .expect("subtask");

        assert_eq!(
            journal.record_brief(10).expect("first arrival"),
            vec!["s".to_string()]
        );
        // #285: bookkeeping only — the row keeps its own state (`None` reads as `open`), so the
        // frontier the pool builds is the one it already had and no planner turn is manufactured.
        assert!(
            matches!(
                journal.replay().expect("replay").state("s"),
                None | Some(NodeState::Open)
            ),
            "superseded and reported, but not parked"
        );
        assert_eq!(
            journal.record_brief(20).expect("second arrival"),
            vec!["s".to_string()],
            "still outstanding and still older than the line, so still named"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The fold is a fold: the same records in the same order produce the same state.
    #[test]
    fn applying_the_same_records_twice_is_deterministic() {
        let events = [
            node("g", NodeKind::Goal),
            node("s1", NodeKind::Subtask),
            edge("g", "s1", EdgeKind::Spawns),
        ];
        let mut a = Graph::default();
        let mut b = Graph::default();
        for event in &events {
            a.apply(event).expect("first fold");
            b.apply(event).expect("second fold");
        }
        assert_eq!(a.round(), b.round());
        assert_eq!(a.edges(), b.edges());
        assert_eq!(a.node("s1").map(|n| n.kind), Some(NodeKind::Subtask));
    }

    /// §2's invariant, the reason Stage 1 exists: a spawn off a merely imagined plan is refused.
    #[test]
    fn a_subtask_may_not_be_spawned_off_an_ungrounded_subtask() {
        let mut graph = Graph::default();
        graph.apply(&node("g", NodeKind::Goal)).expect("goal");
        graph.apply(&node("s1", NodeKind::Subtask)).expect("s1");
        graph
            .apply(&edge("g", "s1", EdgeKind::Spawns))
            .expect("grounded spawn");
        graph.apply(&node("s2", NodeKind::Subtask)).expect("s2");

        let refused = graph.apply(&edge("s1", "s2", EdgeKind::Spawns));
        assert!(
            matches!(refused, Err(GraphError::SpawnOffImaginedPlan { .. })),
            "s1 has no evidence behind it, so s2 cannot hang off it: {refused:?}"
        );
        // A refused record leaves the graph alone — the edge was not half-applied.
        assert_eq!(graph.edges().len(), 1);
    }

    /// …and the same spawn IS legal once an observation grounds the parent.
    #[test]
    fn a_grounded_subtask_may_spawn_a_child() {
        let mut graph = Graph::default();
        for event in [
            node("g", NodeKind::Goal),
            node("s1", NodeKind::Subtask),
            edge("g", "s1", EdgeKind::Spawns),
            node("o1", NodeKind::Observation),
            edge("s1", "o1", EdgeKind::DerivedFrom),
            node("s2", NodeKind::Subtask),
        ] {
            graph.apply(&event).expect("apply");
        }
        graph
            .apply(&edge("s1", "s2", EdgeKind::Spawns))
            .expect("s1 is grounded in o1");
        assert_eq!(graph.edges().len(), 3);
    }

    /// A batch is order-independent: the `derived_from` may arrive after the spawn it grounds.
    #[test]
    fn a_batch_applies_the_grounding_before_the_spawn() {
        let mut graph = Graph::default();
        graph
            .apply_batch(&[
                node("g", NodeKind::Goal),
                node("s1", NodeKind::Subtask),
                node("o1", NodeKind::Observation),
                node("s2", NodeKind::Subtask),
                edge("s1", "s2", EdgeKind::Spawns),
                edge("s1", "o1", EdgeKind::DerivedFrom),
            ])
            .expect("the batch grounds s1 before it checks the spawn");
        assert_eq!(graph.edges().len(), 2);
    }

    /// A state change against a node nobody journalled is a writer bug, not a new node.
    #[test]
    fn a_state_for_a_missing_node_is_refused() {
        let mut graph = Graph::default();
        let refused = graph.apply(&GraphEvent::State {
            id: "ghost".to_string(),
            state: NodeState::Done,
            ts: 2,
        });
        assert!(
            matches!(refused, Err(GraphError::UnknownNode(_))),
            "{refused:?}"
        );
    }

    /// A torn final append costs the last line and nothing else — the resumability property.
    #[test]
    fn a_torn_final_line_still_replays_everything_before_it() {
        let dir = scratch("torn");
        let journal = Journal::new(dir.join("s.graph.jsonl"));
        journal.append(&node("g", NodeKind::Goal)).expect("goal");
        journal
            .append(&node("o1", NodeKind::Observation))
            .expect("obs");
        journal
            .append(&edge("o1", "g", EdgeKind::Proves))
            .expect("proves");

        // Simulate the interrupted append the journal is designed to survive.
        let mut file = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .expect("open");
        file.write_all(br#"{"t":"node","id":"o2","kin"#)
            .expect("torn write");
        file.sync_data().expect("sync");

        let graph = journal.replay().expect("replay survives a torn tail");
        assert!(graph.node("g").is_some());
        assert!(
            graph.node("o1").is_some(),
            "the last committed observation survives"
        );
        assert!(graph.node("o2").is_none(), "the torn record is dropped");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #611: seeding the root goal is what makes a frontier exist at all, and it must be
    /// idempotent — a resumed session replays the goal it already has.
    #[test]
    fn seed_goal_writes_one_root_goal_and_never_a_second() {
        let dir = scratch("seed");
        let journal = Journal::new(dir.join("s.graph.jsonl"));

        let first = journal.seed_goal("ship #611", 1).expect("seed");
        assert!(first, "an empty journal gets its root goal");

        let graph = journal.replay().expect("replay");
        let goals: Vec<_> = graph.nodes().filter(|n| n.kind == NodeKind::Goal).collect();
        assert_eq!(goals.len(), 1, "exactly one root goal: {goals:?}");
        assert_eq!(goals[0].id, GOAL_ID);
        assert_eq!(
            goals[0].fields.get("summary").and_then(Value::as_str),
            Some("ship #611"),
            "the task prompt is the goal's summary (RFC #609 §2)"
        );

        // A second call — what every resume makes — appends nothing.
        let again = journal.seed_goal("ship #611", 2).expect("re-seed");
        assert!(
            !again,
            "a journal that already holds the goal gets no second"
        );
        assert_eq!(
            journal
                .replay()
                .expect("replay")
                .nodes()
                .filter(|n| n.kind == NodeKind::Goal)
                .count(),
            1
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The seed is what makes `TodoWrite`'s spawn edge legal, so a subtask written after it is
    /// anchored to the goal rather than left floating.
    #[test]
    fn a_subtask_spawned_after_seeding_is_anchored_to_the_goal() {
        let dir = scratch("anchor");
        let journal = Journal::new(dir.join("s.graph.jsonl"));
        journal.seed_goal("ship #611", 1).expect("seed");
        journal
            .append(&node("s1", NodeKind::Subtask))
            .expect("subtask");
        journal
            .append(&edge(GOAL_ID, "s1", EdgeKind::Spawns))
            .expect("the goal anchors the subtask");
        let graph = journal.replay().expect("replay");
        assert_eq!(graph.edges().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #641 acceptance: every one of the six work kinds survives the whole persistence path —
    /// append, replay and a **reload through a new `Journal` over the same file**, which is what a
    /// resumed process actually does. A kind that only survived the in-process fold would satisfy
    /// nothing, because nothing reads a graph except a replay.
    ///
    /// All six, not one: the field is a closed list and #640's check compares against it, so a
    /// member that silently failed to serialise would be a kind the check can never match.
    #[test]
    fn every_subtask_kind_survives_append_replay_and_reload() {
        let kinds = [
            SubtaskKind::Investigate,
            SubtaskKind::Edit,
            SubtaskKind::Check,
            SubtaskKind::Delegate,
            SubtaskKind::Ask,
            SubtaskKind::DeclareDone,
        ];
        let dir = scratch("kinds");
        let path = dir.join("s.graph.jsonl");
        let journal = Journal::new(&path);
        journal.seed_goal("ship #641", 1).expect("seed");
        for kind in kinds {
            let id = format!("k-{}", kind.as_str());
            journal
                .append(&GraphEvent::Node {
                    id: id.clone(),
                    kind: NodeKind::Subtask,
                    ts: 2,
                    fields: json!({ "content": id, "kind": kind.as_str() }),
                })
                .expect("subtask");
            journal
                .append(&edge(GOAL_ID, &id, EdgeKind::Spawns))
                .expect("anchored");
            // In-process replay already says it.
            let graph = journal.replay().expect("replay");
            assert_eq!(
                SubtaskKind::of_fields(&graph.node(&id).expect("node").fields),
                Some(kind),
                "{kind:?} survives the replay"
            );
        }

        // The reload: a fresh handle over the same bytes, which is the resume case.
        let reloaded = Journal::new(&path).replay().expect("reload");
        for kind in kinds {
            let id = format!("k-{}", kind.as_str());
            assert_eq!(
                SubtaskKind::of_fields(&reloaded.node(&id).expect("node").fields),
                Some(kind),
                "{kind:?} survives the reload"
            );
        }

        // And the wire form is what carries it: the field is a plain string, so a record cannot
        // round-trip through a shape only this binary understands.
        let line = std::fs::read_to_string(&path).expect("read");
        let first = line
            .lines()
            .find(|l| l.contains("\"kind\":\"edit\""))
            .expect("the edit record is on disk");
        let value: Value = serde_json::from_str(first).expect("json");
        assert_eq!(value["fields"]["kind"], json!("edit"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Damage before the last line is corruption, and is reported rather than silently dropped.
    #[test]
    fn corruption_before_the_final_line_is_an_error() {
        let dir = scratch("corrupt");
        let path = dir.join("s.graph.jsonl");
        std::fs::write(
            &path,
            "{\"t\":\"round\",\"n\":1}\nnot json at all\n{\"t\":\"round\",\"n\":3}\n",
        )
        .expect("write");

        let refused = Journal::new(&path).replay();
        assert!(
            matches!(refused, Err(GraphError::Malformed(_))),
            "{refused:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every record survives a round trip through its wire form.
    #[test]
    fn records_round_trip_through_their_wire_form() {
        let events = [
            node("g", NodeKind::Goal),
            edge("o1", "g", EdgeKind::Proves),
            GraphEvent::State {
                id: "g".to_string(),
                state: NodeState::Done,
                ts: 7,
            },
            GraphEvent::Round { n: 4 },
        ];
        for event in events {
            let wire = event.to_value();
            assert_eq!(GraphEvent::from_value(&wire).expect("parse"), event);
        }
    }

    /// A journal that was never written replays as the empty graph, not an error.
    #[test]
    fn an_absent_journal_replays_empty() {
        let dir = scratch("absent");
        let graph = Journal::new(dir.join("none.graph.jsonl"))
            .replay()
            .expect("absent journal is empty");
        assert_eq!(graph.nodes().count(), 0);
        assert_eq!(graph.round(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The round counter is the planner's clock and folds to its last value.
    #[test]
    fn the_round_counter_folds_to_its_last_value() {
        let mut graph = Graph::default();
        graph.apply(&GraphEvent::Round { n: 1 }).expect("1");
        graph.apply(&GraphEvent::Round { n: 5 }).expect("5");
        assert_eq!(graph.round(), 5);
    }

    /// The restored list is what a resumed session owes its model: the same subtasks, in the
    /// order the plan had them, with their states. Ordering by `priority` is what keeps a resume
    /// from presenting the plan in hash-map order.
    #[test]
    fn resumable_todos_renders_the_list_in_priority_order_with_state() {
        let mut graph = Graph::default();
        for (id, priority, content) in [("b", 1, "second"), ("a", 0, "first"), ("c", 2, "third")] {
            graph
                .apply(&GraphEvent::Node {
                    id: id.to_string(),
                    kind: NodeKind::Subtask,
                    ts: 1,
                    fields: json!({ "priority": priority, "content": content }),
                })
                .expect("subtask");
        }
        graph
            .apply(&GraphEvent::State {
                id: "a".to_string(),
                state: NodeState::Done,
                ts: 2,
            })
            .expect("done");

        let text = graph.resumable_todos().expect("a list to restore");
        assert!(text.starts_with(RESTORED_TODOS_HEADER), "{text}");
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(
            lines,
            vec!["- [x] first", "- [ ] second", "- [ ] third"],
            "{text}"
        );
    }

    /// A journal with no subtasks restores nothing — not an empty note. A fresh session must stay
    /// byte-identical to what it was before this wiring.
    #[test]
    fn a_graph_without_subtasks_restores_nothing() {
        let mut graph = Graph::default();
        graph.apply(&GraphEvent::Round { n: 3 }).expect("round");
        assert_eq!(graph.resumable_todos(), None);
    }

    /// **#642's load-bearing test: a choice is REPLAYED, not merely logged.** The record goes
    /// through the real journal — append to a file, fold it back — and the fold must reproduce it.
    /// If this passes only for `apply` but not for `replay`, the record is a log line and §10.3's
    /// "which lesson pushed this pick" cannot be answered from the journal on a resume.
    #[test]
    fn a_choice_survives_the_journal_and_replays() {
        let dir = scratch("choice-replay");
        let journal = Journal::new(dir.join("graph.jsonl"));
        let record = ChoiceRecord {
            seq: 3,
            ts: 1_700_000_000_123,
            domain: "recovery".to_string(),
            goal_id: GOAL_ID.to_string(),
            generation: Some(2),
            options: vec![RecordedOption {
                label: "A".to_string(),
                kind: Some("retry".to_string()),
                description: "A: retry".to_string(),
                match_text: "retry".to_string(),
            }],
            completing: None,
            situation_key: String::new(),
            prefilter: Prefilter {
                passed: true,
                survivors: 1,
            },
            matched: vec![MatchedLesson {
                lesson_id: "l1".to_string(),
                similarity: 0.75,
                stored_rank: 0,
            }],
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Some("A".to_string()),
            source: Some(PickSource::DecisionCall),
            fell_back: false,
            decision_failed: false,
            abstained: false,
            abstain_reason: None,
            calls: Calls {
                directive: 1,
                decision: 1,
            },
            prompt_tokens: 400,
            output_tokens: 12,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: Option::None,
        };

        // Interleave a task-graph record, so the test also proves a choice does not disturb the
        // fold of the nodes around it.
        journal
            .append(&node("s1", NodeKind::Subtask))
            .expect("node");
        journal
            .append(&GraphEvent::Choice(Box::new(record.clone())))
            .expect("choice append");

        let folded = journal.replay().expect("replay");
        assert_eq!(folded.choices(), std::slice::from_ref(&record));
        // The choice is not a node and not an edge: the task graph is exactly what it was.
        assert_eq!(folded.nodes().count(), 1);
        assert!(folded.edges().is_empty());
        assert_eq!(folded.state("s1"), None);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A journal that never saw a choice folds to an empty list — which is what makes a run with
    /// the agent off byte-identical: nothing is appended, so nothing replays.
    #[test]
    fn a_journal_with_no_choices_replays_an_empty_list() {
        let mut graph = Graph::default();
        graph.apply(&node("g", NodeKind::Goal)).expect("goal");
        assert!(graph.choices().is_empty());
    }

    /// #695: the outcome record survives its own wire form in BOTH directions. A `false` is the
    /// one worth asserting explicitly — a parser that defaulted `progressed` would read every
    /// failure back as a success.
    #[test]
    fn a_choice_outcome_round_trips_through_its_wire_form() {
        for progressed in [true, false] {
            let event = GraphEvent::ChoiceOutcome { seq: 7, progressed };
            let wire = event.to_value();
            assert_eq!(wire["t"], Value::from(CHOICE_OUTCOME_TAG), "{wire}");
            assert_eq!(GraphEvent::from_value(&wire).expect("parse"), event);
        }
    }

    /// A `choice_outcome` line missing its verdict is malformed, not a defaulted `false`: an
    /// absent verdict and a failed steer must never read the same.
    #[test]
    fn a_choice_outcome_without_its_verdict_is_malformed() {
        let refused = GraphEvent::from_value(&json!({"t": CHOICE_OUTCOME_TAG, "seq": 1}));
        assert!(
            matches!(refused, Err(GraphError::Malformed(_))),
            "{refused:?}"
        );
    }

    /// #695: `apply` records the outcome without touching the task graph, and the accessor both
    /// returns the log and answers the "outcome for seq N" lookup part B needs.
    #[test]
    fn apply_records_a_choice_outcome_and_the_accessor_reads_it_back() {
        let mut graph = Graph::default();
        graph.apply(&node("g", NodeKind::Goal)).expect("goal");
        graph
            .apply(&GraphEvent::ChoiceOutcome {
                seq: 3,
                progressed: true,
            })
            .expect("outcome");

        assert_eq!(
            graph.choice_outcomes(),
            &[ChoiceOutcome {
                seq: 3,
                progressed: true
            }]
        );
        assert_eq!(graph.choice_outcome(3), Some(true));
        // An unresolved seq is absent, not `false` — "we never found out" stays distinguishable.
        assert_eq!(graph.choice_outcome(4), None);
        // And it is not a node, an edge or a state.
        assert_eq!(graph.nodes().count(), 1);
        assert!(graph.edges().is_empty());
        assert_eq!(graph.state("g"), None);
    }

    /// **#695's load-bearing test: a choice and its outcome both REPLAY.** The pick goes in, then
    /// the witness about it; a fold of the journal must reproduce each, with the outcome still
    /// attached to the same `seq`. If only `apply` held them, the "did the steer work?" question
    /// after a resume would have no answer.
    #[test]
    fn a_choice_outcome_survives_the_journal_and_replays_with_its_choice() {
        let dir = scratch("outcome-replay");
        let journal = Journal::new(dir.join("graph.jsonl"));
        let record = ChoiceRecord {
            seq: 3,
            ts: 1_700_000_000_123,
            domain: "recovery".to_string(),
            goal_id: GOAL_ID.to_string(),
            generation: None,
            options: Vec::new(),
            completing: None,
            situation_key: String::new(),
            prefilter: Prefilter {
                passed: false,
                survivors: 0,
            },
            matched: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Some("A".to_string()),
            source: Some(PickSource::DecisionCall),
            fell_back: false,
            decision_failed: false,
            abstained: false,
            abstain_reason: None,
            calls: Calls {
                directive: 0,
                decision: 0,
            },
            prompt_tokens: 0,
            output_tokens: 0,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: None,
        };

        journal
            .append(&GraphEvent::Choice(Box::new(record.clone())))
            .expect("choice");
        journal
            .append(&GraphEvent::ChoiceOutcome {
                seq: 3,
                progressed: false,
            })
            .expect("outcome");

        let folded = journal.replay().expect("replay");
        assert_eq!(folded.choices(), std::slice::from_ref(&record));
        assert_eq!(
            folded.choice_outcomes(),
            &[ChoiceOutcome {
                seq: 3,
                progressed: false
            }]
        );
        assert_eq!(
            folded.choice_outcome(3),
            Some(false),
            "the witness is still attached to the pick it judges"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- #695: the progress rule, as a pure unit ------------------------------------------

    /// The supervisor's rule: the SAME failure recurring means the steer did not work, and it is
    /// known at once rather than after the window.
    #[test]
    fn the_same_failure_recurring_resolves_not_progressed() {
        let mut pending = PendingOutcome::new(1, "nonzero_exit", 3);
        assert_eq!(pending.observe(Some("nonzero_exit")), Some(false));
        assert!(!pending.resolved(false).progressed);
    }

    /// A later SUCCESS is progress: the model retried the call and it worked, or moved on to work
    /// that worked.
    #[test]
    fn a_later_success_resolves_progressed() {
        let mut pending = PendingOutcome::new(1, "nonzero_exit", 3);
        assert_eq!(pending.observe(None), Some(true));
    }

    /// A DIFFERENT tool failing says nothing about the steer, so it must NOT resolve `false`.
    /// This is the one branch the rule is easy to get wrong: a second unrelated failure has to
    /// spend a call and leave the verdict open.
    #[test]
    fn a_different_failure_does_not_resolve_not_progressed() {
        let mut pending = PendingOutcome::new(1, "nonzero_exit", 3);
        assert_eq!(pending.observe(Some("permission")), None);
        assert_eq!(pending.calls_left(), 2, "the window was spent by one call");
        assert_eq!(pending.observe(Some("timeout")), None);
        assert_eq!(
            pending.observe(Some("not_found")),
            Some(false),
            "window spent"
        );
    }

    /// Nothing worked inside the window, so the verdict is `false` — a bounded wait, so a
    /// pending witness can never outlive the run that could still resolve it.
    #[test]
    fn window_expiry_resolves_not_progressed() {
        let mut pending = PendingOutcome::new(9, "nonzero_exit", 3);
        assert_eq!(pending.observe(Some("other")), None);
        assert_eq!(pending.observe(Some("other")), None);
        assert_eq!(pending.observe(Some("other")), Some(false));
    }

    /// A run that ends with witnesses still open resolves them `false`: it ended without the
    /// success the rule asks for.
    #[test]
    fn a_run_ending_pending_resolves_not_progressed() {
        let pending = PendingOutcome::new(4, "nonzero_exit", 3);
        assert_eq!(
            pending.abandoned(),
            ChoiceOutcome {
                seq: 4,
                progressed: false
            }
        );
    }
}
