//! #441: the **child progress bound** — the outer wall around every sub-agent run.
//!
//! A child can survey for hours and produce nothing: the reported incident ran 9408 s / 1094 tool
//! calls with no edit, no commit, and no diff, and the lead saw a healthy-looking status row the
//! whole time. The #373/#378 read budget does not catch that shape, and is not meant to: it
//! **exempts a read-only child** (`read_budget_refusal` returns early when the child holds no write
//! tool), and it counts only reads, so a `git reset`/`fetch`/fast-forward loop never advances its
//! window either. This module is the outer bound that does.
//!
//! Two judge-free hard caps, evaluated together at every tool-round boundary (before the next model
//! request), **first boundary at which either holds wins** — no semantic judgement of "progress" is
//! involved:
//!
//! | Axis | Predicate | Default |
//! |---|---|---|
//! | **A — wall clock** | `now - spawned_at >= MAX_WALL_SECS` | 2700 s (45 min) |
//! | **B — total tool calls** | `tool_uses(transcript) >= MAX_TOOL_CALLS` | 600 calls |
//!
//! Every `ToolUse` block counts, whatever the tool ([`crate::read_budget::tool_uses`], the same
//! unit as the #390 verification budget) — so a child reading through `Bash` (`cat`, `sed -n`,
//! `grep`, `rg`) is bounded exactly like one reading through `Read` (#459). Wall clock and call
//! count are co-equal and neither subsumes the other: a slow model spends hours in few calls, a
//! tight loop burns calls quickly. On the incident's own numbers (≈8.6 s per call) the wall clock
//! trips first, at ~call 314; the call cap alone would trip ~41 min later.
//!
//! The bound applies to **every** child ([`crate::AgentConfig::agent_id`] is `Some`) — including a
//! read-only `Explore`/`Plan` child — and never to the lead, whose wide reading is its job.
//!
//! On trip the agent loop gives the child **exactly one** write-up turn with no tool definitions
//! ([`Trip::meta_instruction`]) and ends the run with [`crate::TurnOutcome::ChildBound`], carrying
//! [`Trip::note`] so the lead reads the report as **PARTIAL** rather than as completion.
//!
//! The design source is `docs/AGENTIC_HARNESS_SPEC.md` §12.1 (register item H-15, gap `B13`),
//! pinned by `docs/spec/agents/child-progress-bound.md`. The sub-agent execution of the external
//! oracle was never captured, so this is Jack's own bound: nothing here is attributed to it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use jack_provider::{ContentBlock, Message, Role};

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

/// The two caps one child run is bounded by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Axis B: the total tool calls a child may make.
    pub(crate) max_tool_calls: usize,
    /// Axis A: the wall-clock lifetime a child may reach.
    pub(crate) max_wall: Duration,
}

impl Caps {
    /// The shipped §12.1 values (600 calls / 45 min).
    pub(crate) const DEFAULT: Self = Self {
        max_tool_calls: MAX_TOOL_CALLS,
        max_wall: Duration::from_secs(MAX_WALL_SECS),
    };
}

/// Which cap tripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    /// Axis A: the child's wall-clock lifetime.
    WallClock,
    /// Axis B: the child's total tool calls.
    ToolCalls,
}

impl Axis {
    /// The stable, greppable machine tag (`docs/spec/agents/child-progress-bound.md` §3.1).
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Axis::WallClock => "child-bound:wall-clock",
            Axis::ToolCalls => "child-bound:tool-calls",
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
    /// The human reason, worded exactly as `docs/spec/agents/child-progress-bound.md` §3.1 pins it.
    pub reason: String,
    /// Tool calls in the child's transcript at the tripping boundary.
    pub calls: usize,
    /// Wall-clock seconds elapsed at the tripping boundary.
    pub elapsed_secs: u64,
    /// The limit that tripped, spelled for the reader (`600` for calls, `2700s` for the wall clock).
    pub limit: String,
}

impl Bound {
    /// The bracketed note appended to the lead-facing report (§4). It always carries the
    /// `child-bound:` tag, the counters at trip, the limit, the pinned PARTIAL phrase, and where the
    /// partial text is.
    #[must_use]
    pub fn note(&self, partial: &Partial) -> String {
        format!(
            "[child bound reached — {} (limit {}); {} tool calls, {}s elapsed. Treat the text above \
             as PARTIAL findings: this is what the child established before it was stopped. {}]",
            self.tag,
            self.limit,
            self.calls,
            self.elapsed_secs,
            partial.sentence()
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
        }
    }

    /// The child-facing and lead-facing reason, worded exactly as
    /// `docs/spec/agents/child-progress-bound.md` §3.1 pins it.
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
        }
    }

    /// The public, carrier half: what the run outcome carries so the report can name the stop.
    pub(crate) fn bound(&self) -> Bound {
        Bound {
            tag: self.tag(),
            reason: self.reason(),
            calls: self.calls,
            elapsed_secs: self.elapsed.as_secs(),
            limit: self.limit(),
        }
    }

    /// The one meta instruction the child receives on its single write-up turn. The request it rides
    /// offers **no tool definitions**, so the only possible answer is the write-up.
    ///
    /// `<reason>` carries **both** halves of §3.1: the stable machine tag (which §3 names as the
    /// reason) and the human sentence (which §3.1 lists as child-facing). One without the other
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

/// The caps the process environment currently asks for.
fn env_caps() -> Caps {
    caps_from(
        std::env::var(MAX_TOOL_CALLS_ENV).ok().as_deref(),
        std::env::var(MAX_WALL_ENV).ok().as_deref(),
    )
}

/// The pure half of [`caps`], so the fallback rules are testable without touching the process
/// environment. Unset, unparseable and zero all keep the default — a bad override must never disarm
/// the bound, and a zero cap would stop the child's very first round.
#[must_use]
pub(crate) fn caps_from(tool_calls: Option<&str>, wall_secs: Option<&str>) -> Caps {
    let default = Caps::DEFAULT;
    Caps {
        max_tool_calls: positive(tool_calls.map(str::trim)).unwrap_or(default.max_tool_calls),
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
/// The two caps are co-equal and evaluated together; when both hold at the same boundary the
/// wall-clock axis is reported (it is the axis the incident would have met first). The caps are
/// explicit rather than read here: a run snapshots them ONCE at its start, so a variable changed
/// mid-run cannot move the limit the lead was told about.
pub(crate) fn trip_with(
    caps: Caps,
    messages: &[Message],
    spawned_at: Instant,
    now: Instant,
) -> Option<Trip> {
    let calls = crate::read_budget::tool_uses(messages);
    let elapsed = now.saturating_duration_since(spawned_at);
    let axis = if elapsed >= caps.max_wall {
        Axis::WallClock
    } else if calls >= caps.max_tool_calls {
        Axis::ToolCalls
    } else {
        return None;
    };
    Some(Trip {
        axis,
        calls,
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

    // The override rules are exercised through [`caps_from`], the pure half, not by setting the
    // variables — the same discipline `read_budget::budget_from` follows.
    #[test]
    fn the_caps_default_when_the_variables_are_unset() {
        assert_eq!(caps_from(None, None), Caps::DEFAULT);
        assert_eq!(Caps::DEFAULT.max_tool_calls, MAX_TOOL_CALLS);
        assert_eq!(Caps::DEFAULT.max_wall, Duration::from_secs(MAX_WALL_SECS));
    }

    #[test]
    fn a_positive_override_replaces_each_default() {
        assert_eq!(caps_from(Some("5"), None).max_tool_calls, 5);
        assert_eq!(
            caps_from(Some(" 120 "), None).max_tool_calls,
            120,
            "surrounding space is trimmed"
        );
        assert_eq!(
            caps_from(None, Some("12")).max_wall,
            Duration::from_secs(12)
        );
        assert_eq!(
            caps_from(Some("1"), Some("1")),
            Caps {
                max_tool_calls: 1,
                max_wall: Duration::from_secs(1),
            },
            "each axis is independent, and one is honoured"
        );
    }

    #[test]
    fn garbage_zero_and_unparseable_keep_the_default() {
        // A bad override must never disarm the bound, and zero would stop the child's first round.
        for raw in ["", "  ", "zero", "600x", "-5", "0", "0.5"] {
            assert_eq!(
                caps_from(Some(raw), Some(raw)),
                Caps::DEFAULT,
                "`{raw}` keeps both defaults"
            );
        }
        // One axis bad must not disturb the other.
        let caps = caps_from(Some("7"), Some("nope"));
        assert_eq!(caps.max_tool_calls, 7);
        assert_eq!(caps.max_wall, Duration::from_secs(MAX_WALL_SECS));
    }

    #[test]
    fn no_cap_holds_before_its_boundary() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_wall: Duration::from_secs(60),
        };
        assert_eq!(
            trip_with(caps, &calls(9), now - Duration::from_secs(59), now),
            None
        );
    }

    #[test]
    fn the_call_cap_trips_at_its_threshold() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(10), now - Duration::from_secs(1), now)
            .expect("ten calls is the cap");
        assert_eq!(tripped.axis, Axis::ToolCalls);
        assert_eq!(tripped.calls, 10);
        assert_eq!(tripped.tag(), "child-bound:tool-calls");
        assert_eq!(
            tripped.reason(),
            "tool-call limit reached: 10 tool calls (limit 10)"
        );
    }

    #[test]
    fn the_wall_clock_cap_trips_at_its_threshold() {
        let now = Instant::now();
        let caps = Caps {
            max_tool_calls: 10,
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(1), now - Duration::from_secs(60), now)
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
            max_wall: Duration::from_secs(60),
        };
        let tripped = trip_with(caps, &calls(20), now - Duration::from_secs(90), now)
            .expect("both caps are past");
        assert_eq!(tripped.axis, Axis::WallClock);
        assert_eq!(tripped.calls, 20);
    }

    #[test]
    fn the_write_up_instruction_carries_the_tag_and_forbids_more_calls() {
        let now = Instant::now();
        let tripped =
            trip_with(Caps::DEFAULT, &calls(MAX_TOOL_CALLS), now, now).expect("at the cap");
        let message = tripped.meta_instruction();
        assert!(message.is_meta, "harness feedback is never a cue");
        assert_eq!(message.role, Role::User, "the wire has no system block");
        let text = text_of(&message);
        assert!(text.contains("<child-bound>"), "{text}");
        assert!(text.contains("</child-bound>"), "{text}");
        assert!(text.contains("You are being stopped because"), "{text}");
        // Both halves of §3.1's reason ride the instruction: the tag (§3 calls it the reason) and
        // the human sentence (§3.1 calls it child-facing).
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
            now - Duration::from_secs(61),
            now,
        )
        .expect("at the cap");
        let note = tripped.bound().note(&Partial::ThisResult);
        assert!(
            note.starts_with("[child bound reached — child-bound:tool-calls (limit 600)"),
            "{note}"
        );
        assert!(note.contains("600 tool calls, 61s elapsed"), "{note}");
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
        let tripped = trip_with(Caps::DEFAULT, &[], Instant::now(), Instant::now());
        assert!(tripped.is_none(), "no transcript traffic cannot trip");
        let tripped = trip_with(
            Caps::DEFAULT,
            &calls(MAX_TOOL_CALLS),
            Instant::now(),
            Instant::now(),
        )
        .expect("at the cap");
        let text = tripped.not_run_text("Bash");
        assert!(text.contains("was NOT run"), "{text}");
        assert!(text.contains(tripped.reason().as_str()), "{text}");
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
