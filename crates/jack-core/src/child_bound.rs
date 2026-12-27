//! #441: the **child progress bound** — the outer wall around every sub-agent run.
//!
//! A child can survey for hours and produce nothing: the reported incident ran 9408 s / 1094 tool
//! calls with no edit, no commit, and no diff, and the lead saw a healthy-looking status row the
//! whole time. The #373/#378 read budget does not catch that shape, and is not meant to: it
//! **exempts a read-only child** (`read_budget_refusal` returns early when the child holds no write
//! tool), and it counts only reads, so a `git reset`/`fetch`/fast-forward loop never advances its
//! window either. This module is the outer bound that does.
//!
//! Three judge-free hard caps, evaluated together at every tool-round boundary (before the next
//! model request), **first boundary at which any holds wins** — no semantic judgement of "progress"
//! is involved:
//!
//! | Axis | Predicate | Default |
//! |---|---|---|
//! | **A — wall clock** | `now - spawned_at >= MAX_WALL_SECS` | 2700 s (45 min) |
//! | **B — total tool calls** | `tool_uses(transcript) >= MAX_TOOL_CALLS` | 600 calls |
//! | **C — model requests** (#782) | `requests >= MAX_MODEL_REQUESTS` | 60 requests |
//!
//! Every `ToolUse` block counts, whatever the tool ([`crate::read_budget::tool_uses`], the same
//! unit as the #390 verification budget) — so a child reading through `Bash` (`cat`, `sed -n`,
//! `grep`, `rg`) is bounded exactly like one reading through `Read` (#459). Wall clock and call
//! count are co-equal and neither subsumes the other: a slow model spends hours in few calls, a
//! tight loop burns calls quickly. On the incident's own numbers (≈8.6 s per call) the wall clock
//! trips first, at ~call 314; the call cap alone would trip ~41 min later.
//!
//! Axis C is #782's, and it is the axis the measured graph stall needed: that run spent ~210
//! provider requests before the main thread could start a two-step serial job, and requests are
//! invisible to the call axis — a request that answers with text and no tool call spends a whole
//! round and counts zero calls, so a chatty child can run for tens of minutes with every other ruler
//! reading healthy.
//!
//! The bound applies to **every** child ([`crate::AgentConfig::agent_id`] is `Some`) — including a
//! read-only `Explore`/`Plan` child — and never to the lead, whose wide reading is its job.
//!
//! On trip the child's registry token is fired (so an in-flight tool or model call is dropped rather
//! than waited out), the loop gives the child **exactly one** write-up turn with no tool definitions
//! ([`Trip::meta_instruction`]), and the run ends with [`crate::TurnOutcome::ChildBound`] carrying
//! [`Trip::bound`] so the lead reads the report as **PARTIAL** rather than as completion.
//!
//! #782 also adds [`SubtaskBudget`]: the caps used to be reachable only through the process
//! environment, so every subtask of every graph got the same numbers and a planner had no way to
//! bound one slice. A caller now pins them per subtask ([`Caps::with_budget`], [`caps_for`]).
//!
//! The design source is `docs/AGENTIC_HARNESS_SPEC.md` §12.1 (register item H-15, gap `B13`),
//! pinned by `docs/spec/agents/child-progress-bound.md`. The sub-agent execution of the external
//! oracle was never captured, so this is Jack's own bound: nothing here is attributed to it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use jack_provider::{ContentBlock, Message, Origin, Role};

/// How long a child may run before the wall-clock cap stops it. The compile-time **default**; the
/// live value comes from [`caps`], which honours the operator override `JACK_CHILD_MAX_WALL_SECS`.
pub(crate) const MAX_WALL_SECS: u64 = 2700;

/// How many tool calls a child may make before the call cap stops it. The compile-time **default**;
/// the live value comes from [`caps`], which honours `JACK_CHILD_MAX_TOOL_CALLS`.
pub(crate) const MAX_TOOL_CALLS: usize = 600;

/// The environment variable an operator sets to override [`MAX_WALL_SECS`] for a run.
pub(crate) const MAX_WALL_ENV: &str = "JACK_CHILD_MAX_WALL_SECS";

/// The environment variable an operator sets to override [`MAX_TOOL_CALLS`] for a run.
pub(crate) const MAX_TOOL_CALLS_ENV: &str = "JACK_CHILD_MAX_TOOL_CALLS";

/// #782 axis C: how many model **requests** one child may make. The compile-time **default**; the
/// live value comes from [`caps`], which honours `JACK_CHILD_MAX_MODEL_REQUESTS`.
///
/// New with #782, and the axis the measured stall needed most: that graph spent ~210 provider
/// requests before the main thread could start a two-step serial job, and
/// [`crate::read_budget::tool_uses`] cannot see them — a request that answers with text and no tool
/// call spends a whole round and counts **zero** calls, so the call axis alone lets a chatty child
/// run for tens of minutes while every ruler reads healthy.
///
/// 120 is set against the *other* bound rather than the incident's number: the read budget spends one
/// request per executed read and one per refusal, so a child that legitimately runs its full
/// [`crate::read_budget::READ_ONLY_BUDGET`] + refusal limit to the report needs ~81 requests and must
/// not be cut short by this axis (the read-forever tests pin exactly that). At 120 it still roughly
/// halves the ~210 the measured stall spent, so it bounds the chatty child it exists for without
/// pre-empting the read budget's own, better-targeted stop.
pub(crate) const MAX_MODEL_REQUESTS: u32 = 120;

/// The environment variable an operator sets to override [`MAX_MODEL_REQUESTS`] for a run.
pub(crate) const MAX_MODEL_REQUESTS_ENV: &str = "JACK_CHILD_MAX_MODEL_REQUESTS";

/// #106: how many times one child may be **continued** past its bound.
///
/// The operator rule is that a budget never stops the job, so a cap is a checkpoint: a child that
/// reaches one while still changing the workspace is handed a fresh window and carries on, instead
/// of being stopped mid-task with nothing written. This count bounds that, because "still changing
/// the workspace" is not the same claim as "still converging" — a child that keeps churning is
/// continued a few times and then stopped with a PARTIAL report, which is the shape the lead's
/// #923 continuation nudge handles. Two renewals put the ceilings at tripling the shipped caps
/// (1800 calls), far past the incident's 1094, so a child doing real work is never cut short by it.
pub(crate) const MAX_RENEWALS: u32 = 2;

/// #782: a per-subtask budget a **caller** supplies, rather than only the process environment.
///
/// Until #782 the caps were reachable only through `JACK_CHILD_MAX_*`, which is process-global:
/// every subtask of every graph in every session got the same 600 calls / 45 min, and a graph
/// planner had no way to say "this step is small". Every field is an `Option`, so a caller can pin
/// one axis and keep the shipped value on the others, and `None` falls back to the live [`caps`]
/// rather than disabling the bound — the same rule [`caps_from_with`] already applies to a bad env
/// value, because a budget that silently disarms is worse than one that is merely wrong.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubtaskBudget {
    /// Biggest total tool calls this subtask may make.
    pub max_tool_calls: Option<usize>,
    /// Biggest number of model requests this subtask may make.
    pub max_model_requests: Option<u32>,
    /// Longest this subtask may run.
    pub max_wall: Option<Duration>,
}

impl SubtaskBudget {
    /// The graph-pool default (#782): what one slice of a decomposed ask is allowed.
    ///
    /// Taken from the measured graph rather than from round numbers: 355 calls / ~210 requests /
    /// 54 min for the WHOLE ask, so a single subtask needing more than 90 calls or 40 requests is
    /// not doing one slice of the work any more. 900 s is a third of the ask's observed total —
    /// long enough for a real read-and-edit cycle, short enough that a wedged subtask cannot eat
    /// the graph's budget before the main thread starts its own work.
    pub const POOL: Self = Self {
        max_tool_calls: Some(90),
        max_model_requests: Some(40),
        max_wall: Some(Duration::from_secs(900)),
    };

    /// Whether this budget pins nothing. An empty budget leaves the live caps alone, so a run that
    /// pins none is byte-identical to the pre-#782 path.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.max_tool_calls.is_none()
            && self.max_model_requests.is_none()
            && self.max_wall.is_none()
    }
}

/// The three caps one child run is bounded by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Axis B: the total tool calls a child may make.
    pub(crate) max_tool_calls: usize,
    /// Axis C (#782): the model requests a child may make.
    pub(crate) max_model_requests: u32,
    /// Axis A: the wall-clock lifetime a child may reach.
    pub(crate) max_wall: Duration,
}

impl Caps {
    /// The shipped defaults: the §12.1 pair (600 calls / 45 min) plus #782's request cap.
    pub(crate) const DEFAULT: Self = Self {
        max_tool_calls: MAX_TOOL_CALLS,
        max_model_requests: MAX_MODEL_REQUESTS,
        max_wall: Duration::from_secs(MAX_WALL_SECS),
    };

    /// These caps with `budget`'s pins applied over them.
    ///
    /// Bounds, never lifts: a pin can only tighten the run. The caller is narrowing work that was
    /// already bounded, and a per-node pin *above* the shipped cap would read as "this child is
    /// special", which a per-node limit is not.
    #[must_use]
    pub(crate) fn with_budget(self, budget: SubtaskBudget) -> Self {
        Self {
            max_tool_calls: budget
                .max_tool_calls
                .map_or(self.max_tool_calls, |n| n.min(self.max_tool_calls)),
            max_model_requests: budget
                .max_model_requests
                .map_or(self.max_model_requests, |n| n.min(self.max_model_requests)),
            max_wall: budget
                .max_wall
                .map_or(self.max_wall, |d| d.min(self.max_wall)),
        }
    }

    /// #106: these caps with one more window on every axis — the "continue, do not stop" move.
    ///
    /// The new window is the one **in force**, not the shipped default: an operator override or a
    /// tightened subtask budget is the size the child is actually working in, and adding the default
    /// instead would renew a 3-call cap to 603 (so it could never trip again) while barely moving a
    /// 900-call one. Windows therefore double, so the ceiling is at most `2^MAX_RENEWALS ×` the cap
    /// the run started with — bounded, and proportional to the cap the caller chose.
    ///
    /// Every axis, not only the one that tripped: a child that tripped the wall clock has usually
    /// spent most of its call budget too, so renewing the clock alone would trip the call axis at
    /// the very next boundary and burn the second renewal a second later.
    #[must_use]
    pub(crate) fn renewed(self) -> Self {
        Self {
            max_tool_calls: self.max_tool_calls.saturating_mul(2),
            max_model_requests: self.max_model_requests.saturating_mul(2),
            max_wall: self.max_wall.saturating_mul(2),
        }
    }
}

/// Which cap tripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    /// Axis A: the child's wall-clock lifetime.
    WallClock,
    /// Axis B: the child's total tool calls.
    ToolCalls,
    /// Axis C (#782): the child's model requests.
    ModelRequests,
}

impl Axis {
    /// The stable, greppable machine tag (`docs/spec/agents/child-progress-bound.md` §3.3).
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Axis::WallClock => "child-bound:wall-clock",
            Axis::ToolCalls => "child-bound:tool-calls",
            // Its own tag (#782): the lead and the re-plan must be able to tell a child that talked
            // too much from one that ran too long, because the remedies differ — one wants a
            // tighter brief, the other a smaller slice.
            Axis::ModelRequests => "child-bound:model-requests",
        }
    }

    /// Which budget expired, in the words the lead compares against its own brief (#782 item 2).
    ///
    /// The returned evidence has to NAME the budget so the lead can tell "send a tighter brief"
    /// from "split the node again". Kept beside [`Self::tag`] so the two spellings cannot drift.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Axis::WallClock => "wall-time",
            Axis::ToolCalls => "tool-call",
            Axis::ModelRequests => "model-request",
        }
    }
}

/// What became of the partial text, so the lead-facing note names the artifact's location instead of
/// leaving the lead to guess where the rest of the findings are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Partial {
    /// A foreground spawn: the partial text **is** the tool result the lead receives.
    ThisResult,
    /// A background spawn: the partial text rides the report this spawn delivers.
    Report,
    /// A background spawn whose task owns an output file: the partial text is on disk, here.
    File(PathBuf),
}

impl Partial {
    /// The note's closing sentence, naming where the partial text is.
    fn sentence(&self) -> String {
        match self {
            Partial::ThisResult => "The partial text is this result.".to_string(),
            Partial::Report => "The partial text is in this report.".to_string(),
            Partial::File(path) => format!("The partial text is saved at {}.", path.display()),
        }
    }
}

/// A bound that tripped, carrying the counters **at the boundary that tripped it** (not the final
/// transcript totals).
///
/// This is the **public** half of [`Trip`]: the agent's terminal [`crate::TurnOutcome::ChildBound`]
/// carries it, so the layer that assembles the lead-facing report can append [`Self::note`] without
/// knowing the internal cap arithmetic. The counters are plain values on purpose — the caps in force
/// stay private, so adding one can never break a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    /// The stable machine tag of the tripped axis (`child-bound:tool-calls`).
    pub tag: &'static str,
    /// Which budget expired, as a noun phrase (`tool-call`) — #782 item 2's carrying half.
    pub budget: &'static str,
    /// The human reason, worded exactly as `docs/spec/agents/child-progress-bound.md` §3.3 pins it.
    pub reason: String,
    /// Tool calls in the child's transcript at the tripping boundary.
    pub calls: usize,
    /// Model requests the child had made at the tripping boundary (#782).
    pub requests: u32,
    /// Wall-clock seconds elapsed at the tripping boundary.
    pub elapsed_secs: u64,
    /// The limit that tripped, spelled for the reader (`600` for calls, `2700s` for the wall clock).
    pub limit: String,
}

impl Bound {
    /// The bracketed note appended to the lead-facing report (§4). It always carries the
    /// `child-bound:` tag, the budget that expired, the counters at trip, the limit, the pinned
    /// PARTIAL phrase, and where the partial text is.
    #[must_use]
    pub fn note(&self, partial: &Partial) -> String {
        format!(
            "[child bound reached — {} ({} budget, limit {}); {} tool calls, {} model requests, {}s \
             elapsed. Treat the text above as PARTIAL findings: this is what the child established \
             before it was stopped. {}]",
            self.tag,
            self.budget,
            self.limit,
            self.calls,
            self.requests,
            self.elapsed_secs,
            partial.sentence()
        )
    }

    /// The one-line shape the lead reads on a subtask's failure row (#782 item 2): the budget that
    /// expired, then what had been produced. [`Self::note`] is the long form.
    #[must_use]
    pub fn expiry_line(&self) -> String {
        format!(
            "{} budget expired (limit {}); {} calls, {} requests, {}s in — partial result kept",
            self.budget, self.limit, self.calls, self.requests, self.elapsed_secs
        )
    }
}

/// A bound that has tripped, with the caps it tripped against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Trip {
    /// Which cap tripped.
    pub(crate) axis: Axis,
    /// Tool calls in the child's transcript at that boundary.
    pub(crate) calls: usize,
    /// Model requests at that boundary (#782 axis C).
    pub(crate) requests: u32,
    /// Wall-clock elapsed at that boundary.
    pub(crate) elapsed: Duration,
    /// The caps in force at that boundary.
    pub(crate) caps: Caps,
}

impl Trip {
    /// The axis's stable machine tag.
    pub(crate) fn tag(&self) -> &'static str {
        self.axis.tag()
    }

    /// The limit that tripped, spelled for the reader (`2700s` for the wall clock, `600` for calls).
    fn limit(&self) -> String {
        match self.axis {
            Axis::WallClock => format!("{}s", self.caps.max_wall.as_secs()),
            Axis::ToolCalls => self.caps.max_tool_calls.to_string(),
            Axis::ModelRequests => self.caps.max_model_requests.to_string(),
        }
    }

    /// The child-facing and lead-facing reason, worded exactly as
    /// `docs/spec/agents/child-progress-bound.md` §3.3 pins it.
    pub(crate) fn reason(&self) -> String {
        match self.axis {
            Axis::WallClock => format!(
                "wall-clock limit reached: {}s elapsed (limit {}s)",
                self.elapsed.as_secs(),
                self.caps.max_wall.as_secs()
            ),
            Axis::ToolCalls => format!(
                "tool-call limit reached: {} tool calls (limit {})",
                self.calls, self.caps.max_tool_calls
            ),
            Axis::ModelRequests => format!(
                "model-request limit reached: {} requests (limit {})",
                self.requests, self.caps.max_model_requests
            ),
        }
    }

    /// The public, carrier half: what the run outcome carries so the report can name the stop.
    pub(crate) fn bound(&self) -> Bound {
        Bound {
            tag: self.tag(),
            budget: self.axis.label(),
            reason: self.reason(),
            calls: self.calls,
            requests: self.requests,
            elapsed_secs: self.elapsed.as_secs(),
            limit: self.limit(),
        }
    }

    /// The one meta instruction the child receives on its single write-up turn. The request it rides
    /// offers **no tool definitions**, so the only possible answer is the write-up.
    ///
    /// `<reason>` carries **both** halves of §3.3: the stable machine tag (which §3 names as the
    /// reason) and the human sentence (which §3.3 lists as child-facing). One without the other
    /// would satisfy one reading of the spec and violate the other, so both ride the same line.
    pub(crate) fn meta_instruction(&self) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!(
                    "<child-bound>\n\
                     You are being stopped because {} — {}. Write up what you actually established — \
                     concrete findings with paths, lines, and values — then what is unknown. Do not \
                     plan further or claim anything you did not see.\n\
                     </child-bound>",
                    self.tag(),
                    self.reason()
                ),
            }],
            // Harness feedback, not the child's ask: never a cue or a pin (#228).
            is_meta: true,
        origin: Origin::Harness,
        }
    }

    /// The tool result a call emitted in the write-up turn carries: the call did not run, and the
    /// run is already over, so the answer is an explanation rather than an invitation to retry.
    pub(crate) fn not_run_text(&self, tool: &str) -> String {
        format!(
            "<child-bound>\n\
             The child progress bound stopped this run ({}), so this `{tool}` call was NOT run and \
             no further call will be. Only the write-up is owed.\n\
             </child-bound>",
            self.reason()
        )
    }

    /// #106: the instruction the child receives when it is **continued** past its bound instead of
    /// being stopped — the same event as [`Self::meta_instruction`], answered the other way. It
    /// rides with the tools back, so the child reads the window and the work as one message.
    ///
    /// It carries the counters at the trip and the axis's tag, so the child can size what is left
    /// rather than repeat the same shape blindly: a model-request trip wants fewer, denser rounds;
    /// a tool-call trip wants fewer, larger calls; a wall-clock trip wants no more surveying.
    pub(crate) fn continue_instruction(&self, renewals: u32) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!(
                    "<child-bound>\n\
                     The {} was reached ({} at the trip) but the task is NOT finished, so you are \
                     being CONTINUED rather than stopped — the budget has been raised and your \
                     tools are back (continuation {} of {}). Carry on with the work now. Spend the \
                     new window differently from the old one: a budget that expires twice the same \
                     way stops the run.\n\
                     </child-bound>",
                    self.axis.label(),
                    self.reason(),
                    renewals,
                    MAX_RENEWALS,
                ),
            }],
            // Harness feedback, not the child's ask: never a cue or a pin (#228).
            is_meta: true,
            origin: Origin::Harness,
        }
    }
}

/// The live caps: the shipped defaults unless an operator override holds a positive integer.
///
/// Read per boundary rather than cached, so an in-process caller that changes the variable between
/// runs sees its value — the same shape as [`crate::read_budget::budget`].
pub(crate) fn caps() -> Caps {
    // A test that mutates the process environment owns it for the duration of its window (see
    // [`test_env`]); every other thread keeps the shipped defaults while that window is open, so a
    // test's low cap cannot quietly shorten an unrelated child's run.
    #[cfg(test)]
    {
        test_env::read(env_caps)
    }
    #[cfg(not(test))]
    {
        env_caps()
    }
}

/// [`caps`] with a caller's [`SubtaskBudget`] applied over it (#782).
///
/// What a spawn seam calls when a subtask carries a budget: the environment's numbers are the floor
/// and the budget can only tighten them. An empty budget returns [`caps`] untouched, so a subtask
/// without one is bounded exactly as every child was before #782.
pub(crate) fn caps_for(budget: Option<SubtaskBudget>) -> Caps {
    let live = caps();
    match budget {
        Some(budget) if !budget.is_empty() => live.with_budget(budget),
        _ => live,
    }
}

/// The caps the process environment currently asks for.
fn env_caps() -> Caps {
    caps_from_with(
        std::env::var(MAX_TOOL_CALLS_ENV).ok().as_deref(),
        std::env::var(MAX_WALL_ENV).ok().as_deref(),
        std::env::var(MAX_MODEL_REQUESTS_ENV).ok().as_deref(),
    )
}

/// The pure half of [`caps`], so the fallback rules are testable without touching the process
/// environment. Unset, unparseable and zero all keep the default — a bad override must never disarm
/// the bound, and a zero cap would stop the child's very first round.
///
/// One function for all three axes rather than a two-argument shim plus a request-aware sibling:
/// only the tests call it, so a shim would be a second name for nothing.
#[must_use]
pub(crate) fn caps_from_with(
    tool_calls: Option<&str>,
    wall_secs: Option<&str>,
    model_requests: Option<&str>,
) -> Caps {
    let default = Caps::DEFAULT;
    Caps {
        max_tool_calls: positive(tool_calls.map(str::trim)).unwrap_or(default.max_tool_calls),
        max_model_requests: positive_u64(model_requests.map(str::trim))
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(default.max_model_requests),
        max_wall: Duration::from_secs(
            positive_u64(wall_secs).unwrap_or(default.max_wall.as_secs()),
        ),
    }
}

/// A positive `usize` in `raw`; `None` for unset, unparseable, or zero.
fn positive(raw: Option<&str>) -> Option<usize> {
    raw.and_then(|s| s.parse::<usize>().ok()).filter(|n| *n > 0)
}

/// A positive `u64` in `raw`; `None` for unset, unparseable, or zero.
fn positive_u64(raw: Option<&str>) -> Option<u64> {
    raw.map(str::trim)
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
}

/// Whether the bound holds at this tool-round boundary, and on which axis.
///
/// The caps are co-equal and evaluated together; when more than one holds at the same boundary the
/// wall-clock axis is reported (it is the axis the first incident would have met first), then calls,
/// then requests. The caps are explicit rather than read here: a run snapshots them ONCE at its
/// start, so a variable changed mid-run cannot move the limit the lead was told about.
pub(crate) fn trip_with(
    caps: Caps,
    messages: &[Message],
    requests: u32,
    spawned_at: Instant,
    now: Instant,
) -> Option<Trip> {
    let calls = crate::read_budget::tool_uses(messages);
    let elapsed = now.saturating_duration_since(spawned_at);
    let axis = if elapsed >= caps.max_wall {
        Axis::WallClock
    } else if calls >= caps.max_tool_calls {
        Axis::ToolCalls
    } else if requests >= caps.max_model_requests {
        // #782: last, so the axes that already shipped keep their precedence and an existing
        // session's first trip reads on the same axis it always did.
        Axis::ModelRequests
    } else {
        return None;
    };
    Some(Trip {
        axis,
        calls,
        requests,
        elapsed,
        caps,
    })
}

/// The test-only env window.
///
/// The process environment is global, and the parallel test harness has no isolation: a test that
/// sets `JACK_CHILD_MAX_TOOL_CALLS=5` would otherwise bound every child another test runs at the
/// same moment. A test that sets one of this module's variables opens a window ([`open`]) and closes
/// it ([`close`]) around the run; [`read`] gives the holder its own value and every other thread the
/// shipped defaults.
///
/// Race-free by construction: the variables are only written while [`LOCK`] is held, and a
/// non-holder reads them only while it holds the same lock, so the environment cannot change under
/// a reader. The alternative — reading and then checking — has a window in which a value set
/// microseconds earlier is seen by the wrong thread.
#[cfg(test)]
pub(crate) mod test_env {
    use std::cell::Cell;
    use std::sync::{Mutex, MutexGuard};

    use super::Caps;
    use crate::MutexExt;

    thread_local! {
        /// Whether THIS thread opened the open window (it reads the environment it set).
        static HOLDER: Cell<bool> = const { Cell::new(false) };
    }

    /// The process-wide env window. Exclusive while a window is open.
    static LOCK: Mutex<()> = Mutex::new(());

    /// Open a window on this thread. The guard must outlive every read that should see the
    /// variables this thread sets.
    pub(crate) fn open() -> MutexGuard<'static, ()> {
        let guard = LOCK.lock_ok();
        HOLDER.with(|slot| slot.set(true));
        guard
    }

    /// Close the window opened by [`open`] on this thread. Call it before dropping the guard.
    pub(crate) fn close() {
        HOLDER.with(|slot| slot.set(false));
    }

    /// Whether THIS thread holds an open window — read before a run moves to another thread, so the
    /// window can be reinstalled there (#921: a run no longer runs on the lead's thread).
    pub(crate) fn held() -> bool {
        HOLDER.with(Cell::get)
    }

    /// Reinstall a window captured with [`held`] on the thread the run moved to.
    pub(crate) fn mark_held() -> bool {
        HOLDER.with(|slot| slot.set(true));
        true
    }

    /// Read the environment, unless another thread holds a window — in which case its override is
    /// not ours to honour and the shipped defaults stand.
    pub(crate) fn read(read_env: fn() -> Caps) -> Caps {
        if HOLDER.with(Cell::get) {
            return read_env();
        }
        // The guard is held THROUGH the read: releasing it first would open the window in which a
        // holder sets the very variable this thread is about to read.
        match LOCK.try_lock() {
            Ok(_exclusive) => read_env(),
            Err(_) => Caps::DEFAULT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One assistant message carrying a single tool call.
    fn call(name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: name.into(),
                input: serde_json::json!({}),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    fn calls(n: usize) -> Vec<Message> {
        (0..n).map(|_| call("Read")).collect()
    }

    fn text_of(message: &Message) -> String {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    // The override rules are exercised through [`caps_from_with`], the pure half, not by setting the
    // variables — the same discipline `read_budget::budget_from` follows.
    #[test]
    fn the_caps_default_when_the_variables_are_unset() {
        assert_eq!(caps_from_with(None, None, None), Caps::DEFAULT);
        assert_eq!(Caps::DEFAULT.max_tool_calls, MAX_TOOL_CALLS);
        assert_eq!(Caps::DEFAULT.max_model_requests, MAX_MODEL_REQUESTS);
        assert_eq!(Caps::DEFAULT.max_wall, Duration::from_secs(MAX_WALL_SECS));
    }

    #[test]
    fn a_positive_override_replaces_each_default() {
        assert_eq!(caps_from_with(Some("5"), None, None).max_tool_calls, 5);
        assert_eq!(
            caps_from_with(Some(" 120 "), None, None).max_tool_calls,
            120,
            "surrounding space is trimmed"
        );
        assert_eq!(
            caps_from_with(None, Some("12"), None).max_wall,
            Duration::from_secs(12)
        );
        assert_eq!(
            caps_from_with(None, None, Some("9")).max_model_requests,
            9,
            "the #782 request cap is overrideable on its own"
        );
        assert_eq!(
            caps_from_with(Some("1"), Some("1"), None),
            Caps {
                max_tool_calls: 1,
                max_wall: Duration::from_secs(1),
                ..Caps::DEFAULT
            },
            "each axis is independent, and one is honoured"
        );
    }

    #[test]
    fn garbage_zero_and_unparseable_keep_the_default() {
        // A bad override must never disarm the bound, and zero would stop the child's first round.
        for raw in ["", "  ", "zero", "600x", "-5", "0", "0.5"] {
            assert_eq!(
                caps_from_with(Some(raw), Some(raw), None),
                Caps::DEFAULT,
                "`{raw}` keeps both defaults"
            );
            assert_eq!(
                caps_from_with(None, None, Some(raw)),
                Caps::DEFAULT,
                "`{raw}` keeps the request default too"
            );
        }
        // One axis bad must not disturb the other.
        let caps = caps_from_with(Some("7"), Some("nope"), None);
        assert_eq!(caps.max_tool_calls, 7);
        assert_eq!(caps.max_wall, Duration::from_secs(MAX_WALL_SECS));
    }

    #[test]
    fn no_cap_holds_before_its_boundary() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_model_requests: 10,
            max_wall: Duration::from_secs(60),
        };
        assert_eq!(
            trip_with(caps, &calls(9), 9, now - Duration::from_secs(59), now),
            None
        );
    }

    #[test]
    fn the_call_cap_trips_at_its_threshold() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_model_requests: 10,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(10), 0, now - Duration::from_secs(1), now)
            .expect("ten calls is the cap");
        assert_eq!(tripped.axis, Axis::ToolCalls);
        assert_eq!(tripped.calls, 10);
        assert_eq!(tripped.tag(), "child-bound:tool-calls");
        assert_eq!(
            tripped.reason(),
            "tool-call limit reached: 10 tool calls (limit 10)"
        );
    }

    /// #782 axis C: requests alone stop a child that never calls a tool, and the evidence names the
    /// budget so the lead knows the remedy is a tighter brief rather than a louder one.
    #[test]
    fn the_request_cap_trips_without_any_tool_calls() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_model_requests: 3,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &[], 3, now - Duration::from_secs(1), now)
            .expect("three requests is the cap");
        assert_eq!(tripped.axis, Axis::ModelRequests);
        assert_eq!(tripped.requests, 3);
        assert_eq!(tripped.tag(), "child-bound:model-requests");
        assert_eq!(
            tripped.reason(),
            "model-request limit reached: 3 requests (limit 3)"
        );
        let bound = tripped.bound();
        assert_eq!(bound.budget, "model-request");
        let line = bound.expiry_line();
        assert!(line.starts_with("model-request budget expired"), "{line}");
    }

    #[test]
    fn the_wall_clock_cap_trips_at_its_threshold() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_model_requests: 10,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(1), 0, now - Duration::from_secs(60), now)
            .expect("sixty seconds is the cap");
        assert_eq!(tripped.axis, Axis::WallClock);
        assert_eq!(tripped.elapsed, Duration::from_secs(60));
        assert_eq!(tripped.tag(), "child-bound:wall-clock");
        assert_eq!(
            tripped.reason(),
            "wall-clock limit reached: 60s elapsed (limit 60s)"
        );
    }

    /// Both caps are past at this one boundary: the report names the wall clock, and the counters
    /// it carries are the boundary's values, not a later transcript total.
    #[test]
    fn the_first_boundary_wins_and_the_wall_clock_is_named_when_both_hold() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_model_requests: 10,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(20), 0, now - Duration::from_secs(90), now)
            .expect("both caps are past");
        assert_eq!(tripped.axis, Axis::WallClock);
        assert_eq!(tripped.calls, 20);
    }

    #[test]
    fn the_write_up_instruction_carries_the_tag_and_forbids_more_calls() {
        let now = Instant::now();
        let tripped =
            trip_with(Caps::DEFAULT, &calls(MAX_TOOL_CALLS), 0, now, now).expect("at the cap");
        let message = tripped.meta_instruction();
        assert!(message.is_meta, "harness feedback is never a cue");
        assert_eq!(message.role, Role::User, "the wire has no system block");
        let text = text_of(&message);
        assert!(text.contains("<child-bound>"), "{text}");
        assert!(text.contains("</child-bound>"), "{text}");
        assert!(text.contains("You are being stopped because"), "{text}");
        // Both halves of §3.3.s reason ride the instruction: the tag (§3 calls it the reason) and
        // the human sentence (§3.3 calls it child-facing).
        assert!(text.contains(tripped.tag()), "{text}");
        assert!(text.contains(tripped.reason().as_str()), "{text}");
        assert!(text.contains("Do not plan further"), "{text}");
    }

    /// The lead-facing note is the observable the spec pins: tag, counters at trip, limit, the
    /// PARTIAL phrase, and the partial artifact's location.
    #[test]
    fn the_note_names_the_axis_counters_limit_and_where_the_partial_text_is() {
        let now = Instant::now();
        let tripped = trip_with(
            Caps::DEFAULT,
            &calls(MAX_TOOL_CALLS),
            4,
            now - Duration::from_secs(61),
            now,
        )
        .expect("at the cap");
        let note = tripped.bound().note(&Partial::ThisResult);
        assert!(
            note.starts_with("[child bound reached — child-bound:tool-calls (tool-call budget"),
            "{note}"
        );
        assert!(
            note.contains("600 tool calls, 4 model requests, 61s elapsed"),
            "{note}"
        );
        assert!(
            note.contains("Treat the text above as PARTIAL findings"),
            "{note}"
        );
        assert!(note.contains("The partial text is this result."), "{note}");
        assert!(note.ends_with(']'), "{note}");

        let named = tripped
            .bound()
            .note(&Partial::File(PathBuf::from("/tmp/child.log")));
        assert!(named.contains("/tmp/child.log"), "{named}");
        assert!(
            tripped
                .bound()
                .note(&Partial::Report)
                .contains("in this report"),
            "a background spawn's partial text rides its report"
        );
    }

    #[test]
    fn a_call_emitted_in_the_write_up_turn_is_answered_unexecuted() {
        let tripped = trip_with(Caps::DEFAULT, &[], 0, Instant::now(), Instant::now());
        assert!(tripped.is_none(), "no transcript traffic cannot trip");
        let tripped = trip_with(
            Caps::DEFAULT,
            &calls(MAX_TOOL_CALLS),
            0,
            Instant::now(),
            Instant::now(),
        )
        .expect("at the cap");
        let text = tripped.not_run_text("Bash");
        assert!(text.contains("was NOT run"), "{text}");
        assert!(text.contains(tripped.reason().as_str()), "{text}");
    }

    /// #782: a subtask budget only ever TIGHTENS the caps in force, and an empty one changes
    /// nothing — so a spawn with no budget is bounded exactly as it was before this feature.
    #[test]
    fn a_subtask_budget_bounds_and_never_lifts() {
        let live = Caps::DEFAULT;
        assert_eq!(live.with_budget(SubtaskBudget::default()), live);

        let pinned = live.with_budget(SubtaskBudget::POOL);
        assert_eq!(pinned.max_tool_calls, 90);
        assert_eq!(pinned.max_model_requests, 40);
        assert_eq!(pinned.max_wall, Duration::from_secs(900));

        // A pin above the shipped cap cannot lift it.
        let loose = live.with_budget(SubtaskBudget {
            max_tool_calls: Some(MAX_TOOL_CALLS * 10),
            max_model_requests: Some(MAX_MODEL_REQUESTS * 10),
            max_wall: Some(Duration::from_secs(MAX_WALL_SECS * 10)),
        });
        assert_eq!(loose, live, "a budget bounds, it does not lift");
    }

    /// An empty pin on one axis leaves that axis at the shipped value while a real pin on another
    /// still applies — the `Option` fields are independent.
    #[test]
    fn a_partial_budget_pins_only_what_it_states() {
        let caps = Caps::DEFAULT.with_budget(SubtaskBudget {
            max_model_requests: Some(5),
            ..SubtaskBudget::default()
        });
        assert_eq!(caps.max_model_requests, 5);
        assert_eq!(caps.max_tool_calls, MAX_TOOL_CALLS);
        assert_eq!(caps.max_wall, Duration::from_secs(MAX_WALL_SECS));
    }

    #[test]
    fn an_empty_budget_reports_itself_empty() {
        assert!(SubtaskBudget::default().is_empty());
        assert!(!SubtaskBudget::POOL.is_empty());
    }

    /// The window is load-bearing: the holder sees its own override, another thread does not.
    #[test]
    fn an_env_window_applies_only_to_the_thread_that_opened_it() {
        let guard = test_env::open();
        std::env::set_var(MAX_TOOL_CALLS_ENV, "3");
        assert_eq!(caps().max_tool_calls, 3, "the holder reads what it set");
        let foreign = std::thread::spawn(caps).join().expect("the reader runs");
        std::env::remove_var(MAX_TOOL_CALLS_ENV);
        test_env::close();
        drop(guard);
        assert_eq!(
            foreign.max_tool_calls, MAX_TOOL_CALLS,
            "a child on another thread keeps the shipped default"
        );
    }
}
