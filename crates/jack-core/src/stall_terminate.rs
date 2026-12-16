//! #680: the **terminating** stall arm — stop a run that keeps working and never changes anything.
//!
//! ## Why this exists
//!
//! The agent loop's only exit is an assistant turn that carries no tool call (`agent.rs`, one
//! `break`). A model that keeps issuing tool calls therefore never reaches the exit on its own, and
//! the benchmark cell behind #680 shows exactly that shape: on the five most expensive tasks 92% of
//! `Bash` calls follow a *successful* preceding call. The run is not recovering from errors; it is
//! working, repeatedly, and getting nowhere.
//!
//! [#606](crate::planner)'s stagnation detector cannot catch that shape, for four independent
//! reasons:
//!
//! 1. its ruler is computed only inside `apply_planner_split`, which early-returns unless **both** a
//!    planner split and a graph journal are armed — so a run with no graph never computes it;
//! 2. [`crate::planner::StagnationSettings::install_default`] is **off**, so even when computed its
//!    signal never reaches a decision;
//! 3. it keys on *exact action identity* — `(name, args, failed, result)` — so N **distinct**
//!    commands are N distinct non-repeats and a run of 51 different commands never "repeats";
//! 4. and when it does fire it maps to [`crate::planner::Decision::Planner`] — *more model calls*,
//!    not a stop.
//!
//! This module closes those four gaps, and it is deliberately **separate** from [`crate::planner`]
//! rather than a change to it: a stall signal is not a planning decision, and making it one is how
//! #606 ended up unable to stop anything. Nothing here needs a graph, a planner, or a model call.
//!
//! ## The ruler: absence of *effect*, never absence of novelty
//!
//! The measure is **did the round change anything**, not *was the action new*. That is the
//! distinction the identity ruler gets wrong: a task that re-reads the same tree with 51 differently
//! spelled commands has done a great deal of *new* work and no *progressful* work, and only the
//! second fact is a stall.
//!
//! "Changed" is judged by **effect**, and the caller classifies a call into three values rather than
//! two (see `ShellEffect` in `agent.rs`): a call that certainly writes files is `Change`, a call
//! whose whole job is to read is `Read`, and a call whose effect cannot be known from its spelling —
//! an unknown binary, an interpreter running a script — is `Unknown`. Only `Change` is progress
//! here. The first version of this arm inherited the loop's #600 classifier, which maps `Unknown` to
//! "wrote", and so counted `Bash` calls to a training script as progress: a run could thrash forever
//! and the arm would never see it. That fallback is what this revision fixes.
//!
//! ## The engagement guard: a run must show intent before it can be judged stalled
//!
//! Counting bare "rounds without a write" would be a disaster on a legitimate investigation: three
//! file reads across three turns change nothing and are entirely correct work. The arm therefore
//! stays **disengaged** until the run has shown it means to change state — any round that tried a
//! state-changing call, succeeded or not. Only then does an unprogressful run start counting.
//!
//! This is not a softening of the signal; it is what makes it describe the event it is named for.
//! The run the cell shows thrashing is one that was *editing and then stopped making headway*, and a
//! run that never attempted a change is a different thing that this arm must not touch. A run whose
//! writes all FAIL still engages: it declared intent and produced nothing, which is the clearest
//! stall there is.
//!
//! ## The four brakes the A/B added
//!
//! The first version measured only *rounds*. An A/B on the 41-task cell showed what that costs: it
//! fired in 10 runs, produced zero attributable wins, and **killed 5 runs the control arm passed**.
//! Each cause has a brake here:
//!
//! - **A round count is not a duration.** The arm ended a run at 11.6 s that the control arm needed
//!   675 s to pass. [`DEFAULT_MIN_STREAK`] (300 s) requires the no-progress streak to have *lasted*
//!   before any decision, so three fast rounds can never end a run.
//! - **A silent stop is unrecoverable.** The model was terminated mid-thought with no chance to
//!   change course. [`StallArm::Warn`] now comes first, carrying [`STALL_WARN_LINE`] to the model
//!   through the same in-band seam #640's [`crate::reasoning::recovery_steer`] uses; only a warning
//!   *ignored* for another full window reaches [`StallArm::Terminating`].
//! - **A long call is work, not a stall.** A round containing a call of [`LONG_CALL`] or more
//!   measured something real — a build, a training run, a model load, a service starting up — and
//!   was slow for a reason. Such a round does not advance the streak.
//! - **A capped or text-less turn is not evidence of anything.** A `max_tokens` stop says the model
//!   ran out of output budget, not that the work stalled; those rounds are skipped entirely.
//!
//! ## Off by default, and why that is not timidity
//!
//! [`TerminateSettings::install_default`] is **`false`**. This arm ends runs, and ending a run that
//! would have finished loses a pass — the one outcome #680's pre-registered read-out calls
//! disqualifying. So it ships inert, behind [`STALL_TERMINATE_SWITCH`], and the A/B that arms it on
//! the 41-task cell is what decides whether it lands on. **A switch off is not "a feature nobody
//! turned on" — it is the control arm**, and [`ProgressRuler::observe_round`] returns
//! [`StallArm::Progressing`] forever when it is off, for every input.

use std::time::{Duration, Instant};

/// The operator's switch for the terminating stall arm.
///
/// **Unset is OFF** — the same discipline as [`crate::planner::StagnationSettings`], and load-bearing
/// here for a stronger reason: this arm *ends runs*, and a run it ends that would have finished is a
/// lost pass. Falsy (`0`, `false`, `no`, `off`, `disabled`, empty) leaves it off.
pub const STALL_TERMINATE_SWITCH: &str = "JACK_STALL_TERMINATE";

/// How many consecutive unprogressful rounds must accumulate before the run is **warned**.
///
/// **`3` is inherited as a design value, not measured here.** It is the same reasoning #606 recorded
/// for [`crate::planner::STAGNATION_REPEATS`]: a count of 2 is indistinguishable from an honest
/// retry — #680's own corpus carries provider faults where re-running a call after an infrastructure
/// error is *correct* — and the third observation is the earliest point at which "this run is not
/// progressing" describes the run rather than one unlucky round. It is a *separate* constant from
/// `STAGNATION_REPEATS` on purpose: the two answer different questions ("the same action again" vs
/// "another round that changed nothing"), and a shared number would make tuning one silently move
/// the other.
///
/// This is the **warning** threshold, not the stopping one: reaching it costs the model a steer it
/// can act on, and nothing more.
pub const WARN_AT_ROUNDS: usize = 3;

/// How many consecutive unprogressful rounds, counted *after the warning reset*, end the run.
///
/// Deliberately double [`WARN_AT_ROUNDS`]: the warning is a genuine second chance, so a run that
/// hears it gets a full window to change course — not the remainder of the window that produced it.
pub const STOP_AT_ROUNDS: usize = 6;

/// The floor on how long a no-progress streak must have **lasted** before it may be acted on.
///
/// The A/B's cheapest false positive was a termination at 11.6 s: three fast rounds of a slow task
/// look exactly like a thrash, and wall-clock is the only thing that tells them apart. 300 s sits
/// above the round latency of the cell's real work (reads and short `Bash` calls run in seconds) and
/// far below the 675 s the control arm needed for the task it killed.
pub const DEFAULT_MIN_STREAK: Duration = Duration::from_secs(300);

/// A single call at or above this duration is **work**, and its round does not advance the streak.
///
/// A build, a training run, a model load, a download or a service starting up all look like "nothing
/// is progressing" from the round's shape alone; the call's own duration is the evidence that they
/// are not. 20 s is the point past which a call is doing something rather than merely being slow.
pub const LONG_CALL: Duration = Duration::from_secs(20);

/// The steer handed to the model at [`StallArm::Warn`].
///
/// Shaped like #640's [`crate::reasoning::recovery_steer`] — the same seam, the same `[recovery]`
/// prefix, the same "hard instruction, not a suggestion" register — because the two are the same
/// conversation move: the harness noticed a pattern the model cannot see from inside its own turn,
/// and tells it, in-band, what to change. It is a *static* line rather than a function of a
/// `ChoiceRecord` because the stall has no failed call to project a lesson from, so there is no
/// closed list of options to choose between.
pub const STALL_WARN_LINE: &str = "[recovery] The last several rounds changed nothing in the \
     workspace: no file was written and no check that used to fail now passes. Choose a different \
     approach now — narrow the scope, take a different path to the goal, or stop and report what is \
     complete. This is a hard instruction, not a suggestion. The run ends if the next rounds change \
     nothing either.";

/// Whether the arm is armed, and how long a streak must last before it acts.
///
/// A sibling struct rather than a field on [`crate::planner::StagnationSettings`] on purpose: that
/// struct is built as a literal at ~10 test sites, and adding a field there breaks every one of them
/// to express a decision that is not the planner's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminateSettings {
    /// Whether a run that stops progressing may be **warned** and then **ended**.
    pub terminate: bool,
    /// The floor on how long a no-progress streak must have lasted.
    /// [`DEFAULT_MIN_STREAK`] in production; a test drives the loop with [`Duration::ZERO`].
    pub min_streak: Duration,
}

impl Default for TerminateSettings {
    fn default() -> Self {
        Self::install_default()
    }
}

impl TerminateSettings {
    /// The install policy: **OFF**, so an install that sets nothing behaves exactly as before this
    /// arm existed. The floor carries its production value even when off, so turning the switch on
    /// cannot silently get a zero floor.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            terminate: false,
            min_streak: DEFAULT_MIN_STREAK,
        }
    }

    /// The same settings with the floor replaced — the seam a test needs, because a real 300 s wait
    /// is not something a test may spend.
    #[must_use]
    pub fn with_min_streak(mut self, min_streak: Duration) -> Self {
        self.min_streak = min_streak;
        self
    }

    /// Resolve from the environment. An explicit [`STALL_TERMINATE_SWITCH`] wins over the install
    /// default; a falsy value leaves it off.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get(STALL_TERMINATE_SWITCH) {
            settings.terminate = truthy(&value);
        }
        settings
    }
}

/// The same falsy set [`crate::planner`] uses, so two switches in one product cannot disagree about
/// whether `"off"` means off.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

/// What one completed round did, as the loop observed it.
///
/// `tried_change` is the **engagement** signal (this run means to alter the workspace), `changed` is
/// the **progress** signal (it actually did), and the flags that follow are the brakes: a round that
/// is not evidence of a stall at all, and a round that is evidence of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoundFacts {
    /// The round made at least one call that is *capable* of changing state (a `Change` or an
    /// `Unknown` effect), whether or not it succeeded. A failed write counts — intent was declared.
    pub tried_change: bool,
    /// The round made at least one call that **succeeded** and certainly changed state. An
    /// `Unknown` call is NOT progress: the arm judges real effect, not command spelling.
    pub changed: bool,
    /// The round moved a **verification predicate**: a `(tool, args)` command that FAILED earlier
    /// in this run succeeded now. This is the second progress key the arm is specified on, and it
    /// is what keeps the arm from punishing the ordinary "fix it, then run the tests" shape: after
    /// the edit, three read-only test rounds would otherwise look exactly like a stall, even though
    /// the run is converging. Only a genuine fail -> pass transition counts; re-running a command
    /// that already passed is static, so a loop that runs the same green command forever still
    /// stalls (which is the case the arm exists for).
    pub predicate_moved: bool,
    /// The round contained a single call that took at least [`LONG_CALL`]. Such a round is work —
    /// a build, a training run, a model load — and must not advance the streak. It does not *reset*
    /// it either: a run alternating one long call with empty rounds is still not progressing, and
    /// resetting would let it hold the arm off forever.
    pub had_long_call: bool,
    /// The turn was capped (`max_tokens`) or carried no text. That says the model ran out of output
    /// budget, not that the work stalled, so the round is not evidence in either direction and is
    /// skipped whole.
    pub no_text: bool,
}

impl RoundFacts {
    /// A round that only read: no effect on the ruler except that, if the run is already engaged,
    /// it is a round without progress.
    #[must_use]
    pub fn read_only() -> Self {
        Self::default()
    }

    /// A round that changed the workspace successfully: progress, and engagement.
    #[must_use]
    pub fn progressed() -> Self {
        Self {
            tried_change: true,
            changed: true,
            ..Self::default()
        }
    }

    /// A round that attempted a change and did not make one — a failed write, or a command that ran
    /// and left the tree untouched. Engages the ruler; does not reset it.
    #[must_use]
    pub fn attempted() -> Self {
        Self {
            tried_change: true,
            ..Self::default()
        }
    }

    /// A round that moved a verification predicate — a command that failed earlier now succeeded.
    #[must_use]
    pub fn verification_progressed() -> Self {
        Self {
            tried_change: true,
            predicate_moved: true,
            ..Self::default()
        }
    }

    /// A read-only round whose one call took [`LONG_CALL`] or more: work, so it does not count.
    #[must_use]
    pub fn long_read_only() -> Self {
        Self {
            had_long_call: true,
            ..Self::read_only()
        }
    }

    /// A read-only round whose turn was capped or carried no text: not evidence of anything.
    #[must_use]
    pub fn capped_read_only() -> Self {
        Self {
            no_text: true,
            ..Self::read_only()
        }
    }
}

/// What the ruler says about the run so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallArm {
    /// The run is progressing, the arm is off, the run has not engaged, or the streak has not
    /// reached a threshold (or lasted long enough) yet: keep looping.
    Progressing,
    /// The streak reached [`WARN_AT_ROUNDS`] **and** lasted [`TerminateSettings::min_streak`]: hand
    /// [`STALL_WARN_LINE`] to the model. The count and the clock reset, so this is a second chance
    /// rather than a step towards the exit.
    Warn,
    /// The run ignored the warning and spent [`STOP_AT_ROUNDS`] further consecutive rounds changing
    /// nothing, over another full floor: **end the run** and say why.
    Terminating,
}

/// Counts consecutive unprogressful rounds among rounds of an **engaged** run, and reports when that
/// run is long enough to warn about, or to end over.
///
/// Deliberately **not** a function of the action: two runs reaching this ruler with identical
/// commands can and should get different answers, because what separates them is the workspace, not
/// the text of the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressRuler {
    settings: TerminateSettings,
    consecutive: usize,
    /// Whether the run has shown it means to change state. Nothing counts before this holds.
    engaged: bool,
    /// When the **current** no-progress streak began — the first unprogressful round of the run of
    /// them. `None` while the run is progressing. The floor is measured from here, which is what
    /// makes it a floor on the *stall*, not on the run: a two-hour run that begins thrashing has to
    /// thrash for the full window like any other.
    streak_started: Option<Instant>,
    /// Latched once [`StallArm::Warn`] has been reported for this streak, so the model hears the
    /// steer once. A run that heeds it resets the streak and can be warned again later, because a
    /// second, genuinely new stall is a new event.
    warned: bool,
    /// Latched once [`StallArm::Terminating`] has been reported, so a caller that keeps observing
    /// after the decision does not read "terminate" as news on every later round.
    fired: bool,
}

impl ProgressRuler {
    /// A ruler for one **run**. The caller owns it for the run's lifetime and drops it at the end:
    /// the count is per-run, and a stale count carried into the next prompt would end the next run
    /// over the previous one's work.
    #[must_use]
    pub fn new(settings: TerminateSettings) -> Self {
        Self {
            settings,
            consecutive: 0,
            engaged: false,
            streak_started: None,
            warned: false,
            fired: false,
        }
    }

    /// Whether the arm is armed. A caller about to pay for a workspace diff should ask this first:
    /// when it is `false` there is nothing to measure, and the whole arm must cost nothing.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.settings.terminate
    }

    /// The count so far, for the debug line and the tests.
    #[must_use]
    pub fn consecutive_no_progress(&self) -> usize {
        self.consecutive
    }

    /// Whether the run has engaged (see the module docs). For the debug line and the tests.
    #[must_use]
    pub fn is_engaged(&self) -> bool {
        self.engaged
    }

    /// Whether this streak has already been warned. For the debug line and the tests.
    #[must_use]
    pub fn has_warned(&self) -> bool {
        self.warned
    }

    /// The floor in force, for the debug line.
    #[must_use]
    pub fn min_streak(&self) -> Duration {
        self.settings.min_streak
    }

    /// Observe one completed round at the caller's clock.
    ///
    /// The caller measures the workspace and hands the facts over; this ruler only decides. Taking
    /// `now` from the caller rather than reading a clock here is what makes the floor testable: a
    /// test can drive three rounds a second apart and three rounds five minutes apart through the
    /// identical code path.
    ///
    /// A round that **changed** something resets the streak: progress is not scored cumulatively,
    /// because a run that alternates one real change with two empty rounds is making progress,
    /// however slowly.
    pub fn observe_round(&mut self, facts: RoundFacts, now: Instant) -> StallArm {
        if !self.settings.terminate {
            // The control arm: returns before counting, so "switch off is zero behaviour change"
            // holds by construction rather than by inspection.
            return StallArm::Progressing;
        }
        if facts.no_text {
            // A capped or text-less turn is the model's output budget, not the run's progress. It
            // is not evidence in either direction: it neither advances nor clears the streak.
            return StallArm::Progressing;
        }
        if facts.tried_change {
            self.engaged = true;
        }
        if facts.changed || facts.predicate_moved {
            // The two progress keys the arm is specified on: the workspace changed, or a
            // verification predicate moved. Either one resets the count.
            self.engaged = true;
            self.consecutive = 0;
            self.streak_started = None;
            // A run that progressed has heeded any earlier warning; a later, separate stall earns
            // its own. Without this, one warning would exhaust the arm for the rest of the run.
            self.warned = false;
            return StallArm::Progressing;
        }
        if !self.engaged {
            // A run that has not declared intent to change state — an investigation reading files
            // — is not stalled, however many rounds it spends reading. Terminating here is the
            // false positive this guard exists to prevent.
            return StallArm::Progressing;
        }
        if facts.had_long_call {
            // A round that spent [`LONG_CALL`] inside one call measured something real: a build, a
            // training run, a model load. It is not a stall. It does not reset the streak either —
            // only real progress does that — so an alternating run still accumulates.
            return StallArm::Progressing;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        // The streak starts at its FIRST round, not at engagement: the floor is on how long the
        // run has been failing to progress, which is the thing being judged.
        let started = *self.streak_started.get_or_insert(now);
        let streak = now.saturating_duration_since(started);
        // `self.warned` is part of the condition, not decoration. A slow streak can reach
        // STOP_AT_ROUNDS before the floor was met at WARN_AT_ROUNDS; without this gate such a run
        // would be ended having never been warned, which is the silent kill the redesign removes.
        // "Stop only if the warning was ignored" is therefore structural, not a convention.
        if self.consecutive >= STOP_AT_ROUNDS
            && self.warned
            && streak >= self.settings.min_streak
            && !self.fired
        {
            self.fired = true;
            return StallArm::Terminating;
        }
        if self.consecutive >= WARN_AT_ROUNDS && streak >= self.settings.min_streak && !self.warned
        {
            self.warned = true;
            // The warning is a genuine second chance: the count AND the clock restart, so the next
            // decision needs a full window of its own rather than the tail of this one.
            self.consecutive = 0;
            self.streak_started = None;
            return StallArm::Warn;
        }
        StallArm::Progressing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An armed ruler with the floor removed, so a unit test can drive the round counts without
    /// waiting. The floor itself is exercised by its own tests below.
    fn armed() -> ProgressRuler {
        ProgressRuler::new(
            TerminateSettings {
                terminate: true,
                ..TerminateSettings::install_default()
            }
            .with_min_streak(Duration::ZERO),
        )
    }

    /// An armed ruler at the PRODUCTION floor, for the tests that must prove the floor holds.
    fn armed_with_floor() -> ProgressRuler {
        ProgressRuler::new(TerminateSettings {
            terminate: true,
            ..TerminateSettings::install_default()
        })
    }

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    /// Round `n` of a thrash that started at `base`, spaced `gap` seconds apart.
    fn thrash_round(ruler: &mut ProgressRuler, base: Instant, n: u64, gap: u64) -> StallArm {
        ruler.observe_round(RoundFacts::read_only(), at(base, n * gap))
    }

    /// Drive a run through its warning and then past its stop, returning the stopping outcome.
    ///
    /// Only for a ruler that has NOT been warned yet: the first non-`Progressing` outcome is the
    /// warning, and the second is the stop. A caller that already asserted the warning must use
    /// [`run_to_stop`] instead, because re-entering here would consume the stop as its "warning"
    /// and then spin to the bound.
    fn run_through_warning(ruler: &mut ProgressRuler, base: Instant, gap: u64) -> StallArm {
        let mut n = 1;
        while matches!(thrash_round(ruler, base, n, gap), StallArm::Progressing) {
            n += 1;
            assert!(n < 500, "the run never warned");
        }
        run_to_stop(ruler, base, gap, n)
    }

    /// Drive an ALREADY-warned ruler to its stop, starting after round `after`.
    fn run_to_stop(ruler: &mut ProgressRuler, base: Instant, gap: u64, after: u64) -> StallArm {
        let mut n = after;
        loop {
            n += 1;
            let outcome = thrash_round(ruler, base, n, gap);
            if outcome != StallArm::Progressing {
                return outcome;
            }
            assert!(n < 1000, "the run never stopped after its warning");
        }
    }

    /// The witness the approval names: a run that engaged and then produced rounds that change
    /// nothing is warned, and — if the warning is ignored — ended. The rounds are **distinct**
    /// `Bash` commands; distinctness is the point, because the #606 identity ruler never fires on
    /// this shape: 51 different commands are 51 different keys.
    #[test]
    fn an_engaged_run_that_stops_progressing_is_warned_then_terminated() {
        let mut ruler = armed();
        let base = Instant::now();
        // The run edits something: it is now engaged.
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        // Then it thrashes — new commands, no change.
        assert_eq!(thrash_round(&mut ruler, base, 1, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 2, 1), StallArm::Progressing);
        assert_eq!(
            thrash_round(&mut ruler, base, 3, 1),
            StallArm::Warn,
            "the third consecutive unprogressful round warns; it does not stop the run"
        );
        assert_eq!(
            run_to_stop(&mut ruler, base, 1, 3),
            StallArm::Terminating,
            "a warning ignored for a full window ends the run"
        );
    }

    /// The floor the A/B demanded: the SAME three rounds, run back to back, must not act. The arm
    /// killed a run at 11.6 s that the control arm needed 675 s to pass; a round count alone cannot
    /// tell those apart, and wall-clock can.
    #[test]
    fn a_fast_streak_is_held_off_by_the_time_floor() {
        let mut ruler = armed_with_floor();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        // Three rounds, one second apart: the shape that killed the run, at the speed it ran at.
        for n in 1..=WARN_AT_ROUNDS as u64 {
            assert_eq!(
                ruler.observe_round(RoundFacts::read_only(), at(base, n)),
                StallArm::Progressing,
                "a streak younger than the floor may not be acted on, however many rounds it has"
            );
        }
        assert!(!ruler.has_warned());
        // And a long run of fast rounds still never acts: the count keeps climbing, the floor
        // holds.
        for n in 10..60 {
            assert_eq!(
                ruler.observe_round(RoundFacts::read_only(), at(base, n)),
                StallArm::Progressing
            );
        }
        assert!(
            ruler.consecutive_no_progress() >= STOP_AT_ROUNDS,
            "the count did climb — the floor, not the count, is what held it off"
        );
    }

    /// The control for the test above: the same rounds, spaced past the floor, do act. The floor is
    /// a floor, not an off switch.
    #[test]
    fn the_same_streak_acts_once_it_has_lasted_the_floor() {
        let mut ruler = armed_with_floor();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        // The streak starts at its FIRST round, so N rounds span `(N-1) * gap`: the gap must be
        // a full floor divided by the gaps between the rounds, not by the rounds themselves. At
        // `/ WARN_AT_ROUNDS` the third round spans only 200 s of a 300 s floor and never acts.
        let gap = DEFAULT_MIN_STREAK.as_secs() / (WARN_AT_ROUNDS as u64 - 1);
        let mut outcome = StallArm::Progressing;
        for n in 1..=WARN_AT_ROUNDS as u64 {
            outcome = thrash_round(&mut ruler, base, n, gap);
        }
        assert_eq!(
            outcome,
            StallArm::Warn,
            "the same rounds, spaced past the floor, warn"
        );
    }

    /// The floor is measured from the START of the streak, so a long healthy run does not get a
    /// free pass: after an hour of progress, a thrash still has to last the full window.
    #[test]
    fn the_floor_is_measured_from_the_streak_not_from_the_run() {
        let mut ruler = armed_with_floor();
        let base = Instant::now();
        // An hour of real progress.
        for n in 0..60 {
            assert_eq!(
                ruler.observe_round(RoundFacts::progressed(), at(base, n * 60)),
                StallArm::Progressing
            );
        }
        // The thrash begins here. Fast rounds must not act, even though the RUN is an hour old.
        for n in 0..WARN_AT_ROUNDS as u64 {
            assert_eq!(
                thrash_round(&mut ruler, base, 3600 + n, 1),
                StallArm::Progressing,
                "the floor is on the streak, not on the run"
            );
        }
    }

    /// A round whose single call took [`LONG_CALL`] is work — a build, a training run, a model load
    /// — and must not advance the streak, however many of them there are.
    #[test]
    fn a_round_with_a_long_call_does_not_advance_the_streak() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        for n in 1..40 {
            assert_eq!(
                ruler.observe_round(RoundFacts::long_read_only(), at(base, n * 60)),
                StallArm::Progressing,
                "a long call is evidence of work, not of a stall"
            );
        }
        assert_eq!(ruler.consecutive_no_progress(), 0);
    }

    /// A long call does not *reset* a streak either: a run alternating a long call with empty
    /// rounds is still not progressing, and letting it reset would hold the arm off forever.
    #[test]
    fn a_long_call_does_not_reset_an_existing_streak() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        assert_eq!(thrash_round(&mut ruler, base, 1, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 2, 1), StallArm::Progressing);
        assert_eq!(ruler.consecutive_no_progress(), 2);
        assert_eq!(
            ruler.observe_round(RoundFacts::long_read_only(), at(base, 3)),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.consecutive_no_progress(),
            2,
            "the long round neither advanced the streak nor cleared it"
        );
    }

    /// A capped (`max_tokens`) or text-less round is not evidence of a stall. A model that hits its
    /// output ceiling repeatedly may be working hard; the arm must never count those rounds.
    #[test]
    fn a_capped_or_textless_round_is_never_a_stall() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        for n in 1..40 {
            assert_eq!(
                ruler.observe_round(RoundFacts::capped_read_only(), at(base, n * 60)),
                StallArm::Progressing,
                "a max_tokens turn is the output budget, not a stall"
            );
        }
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "a capped round does not even advance the count"
        );
        assert!(!ruler.has_warned());
    }

    /// The replay the approval asks for: the hf-model-inference shape. That run was engaged, then
    /// spent three rounds running the same kind of thing — a model load and an inference, each well
    /// past [`LONG_CALL`] — with nothing written. The old arm ended it; the same three rounds must
    /// now NOT trip, because each round measured real, slow work.
    #[test]
    fn the_hf_model_inference_shape_does_not_trip() {
        let mut ruler = armed();
        let base = Instant::now();
        // The run engaged by WRITING the eval script — real progress, so the streak starts at
        // zero. `attempted()` would engage it too, but an attempt that changed nothing is itself
        // the first unprogressful round, and the assertion below is about the three that follow.
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        // Three rounds of a model load plus inference: minutes each, no workspace change.
        assert_eq!(
            ruler.observe_round(RoundFacts::long_read_only(), at(base, 240)),
            StallArm::Progressing,
            "round 1: the model load is work, not a stall"
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::long_read_only(), at(base, 480)),
            StallArm::Progressing,
            "round 2: the inference is work, not a stall"
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::long_read_only(), at(base, 720)),
            StallArm::Progressing,
            "round 3: three slow rounds is exactly the shape the old arm killed"
        );
        assert_eq!(ruler.consecutive_no_progress(), 0);
        assert!(!ruler.has_warned());
    }

    /// And the same cadence with the long calls stripped — plain fast reads — *after* the full
    /// floor still reaches the warning and, ignored, the stop. The arm is not simply disabled.
    #[test]
    fn the_same_rounds_without_long_calls_do_act() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), base),
            StallArm::Progressing
        );
        assert_eq!(
            run_through_warning(&mut ruler, base, 240),
            StallArm::Terminating,
            "without the long calls, the same cadence is a genuine stall"
        );
    }

    /// The false positive this arm must not commit: a read-only investigation. Three file reads in
    /// three turns change nothing and are correct work, so the run is never engaged and never acted
    /// on. The sticky detail — a `Bash` command that *looks* like a write but changes nothing — is
    /// covered by `attempted`, not here.
    #[test]
    fn a_read_only_run_is_never_terminated() {
        let mut ruler = armed();
        let base = Instant::now();
        for n in 0..50 {
            assert_eq!(
                ruler.observe_round(RoundFacts::read_only(), at(base, n * 400)),
                StallArm::Progressing,
                "a run that never tried to change anything is not stalled"
            );
        }
        assert!(
            !ruler.is_engaged(),
            "reading alone must not engage the ruler"
        );
    }

    /// A run whose writes all FAIL is engaged and never progressing: the clearest stall there is,
    /// and it must warn. This is why `tried_change` engages rather than `changed`.
    #[test]
    fn a_run_whose_writes_all_fail_is_warned() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), base),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), at(base, 1)),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), at(base, 2)),
            StallArm::Warn,
            "three failed writes is a stall, and it warns first"
        );
    }

    /// A run that keeps changing the workspace is never acted on, however long it runs.
    #[test]
    fn a_progressing_run_never_terminates() {
        let mut ruler = armed();
        let base = Instant::now();
        for n in 0..50 {
            assert_eq!(
                ruler.observe_round(RoundFacts::progressed(), at(base, n * 400)),
                StallArm::Progressing,
                "a run that keeps changing the workspace is never ended by this arm"
            );
        }
        assert_eq!(ruler.consecutive_no_progress(), 0);
    }

    /// Progress **resets** rather than merely pausing: empty rounds broken by one real change must
    /// not accumulate across the break — and a run that heeds its warning earns a fresh one later.
    #[test]
    fn progress_resets_the_count_rather_than_pausing_it() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        assert_eq!(thrash_round(&mut ruler, base, 1, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 2, 1), StallArm::Progressing);
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), at(base, 3)),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "an intervening change resets the run of empty rounds"
        );
        assert!(!ruler.has_warned(), "progress clears the warning latch");
        // Two more empty rounds must NOT act: the count restarted.
        assert_eq!(thrash_round(&mut ruler, base, 4, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 5, 1), StallArm::Progressing);
    }

    /// The second progress key (#680): a run that fixes something and then spends rounds running
    /// the tests is CONVERGING, not stalling — the command that failed now passes, so the run must
    /// not be ended even though none of those rounds changed the workspace. Without this key the
    /// ordinary "edit, then verify" shape would be terminated, which is the false positive that
    /// makes the arm unusable.
    #[test]
    fn a_moving_verification_predicate_prevents_termination() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        assert_eq!(thrash_round(&mut ruler, base, 1, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 2, 1), StallArm::Progressing);
        assert_eq!(
            ruler.observe_round(RoundFacts::verification_progressed(), at(base, 3)),
            StallArm::Progressing,
            "a predicate moving is progress, not a stall"
        );
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "the fail -> pass transition resets the count"
        );
        assert_eq!(thrash_round(&mut ruler, base, 4, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 5, 1), StallArm::Progressing);
    }

    /// Re-running a command that ALREADY passed is static, and must not hold a stalled run open
    /// forever: only a fail -> pass transition is `predicate_moved`, so this loop still acts.
    #[test]
    fn rerunning_a_green_command_does_not_stave_off_termination() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed(), base),
            StallArm::Progressing
        );
        assert_eq!(thrash_round(&mut ruler, base, 1, 1), StallArm::Progressing);
        assert_eq!(thrash_round(&mut ruler, base, 2, 1), StallArm::Progressing);
        assert_eq!(
            thrash_round(&mut ruler, base, 3, 1),
            StallArm::Warn,
            "a loop re-running a static green command is exactly the thrash this arm catches"
        );
    }

    /// The third witness: switch off is zero behaviour change. The exact stream that acts when
    /// armed must never act when unarmed — including the round that would have fired.
    #[test]
    fn the_arm_off_changes_nothing() {
        let days = [
            RoundFacts::progressed(),
            RoundFacts::read_only(),
            RoundFacts::attempted(),
            RoundFacts::long_read_only(),
            RoundFacts::capped_read_only(),
        ];
        // The install default, floor and all: unarmed means unarmed whatever the floor.
        let mut ruler = ProgressRuler::new(TerminateSettings::install_default());
        let base = Instant::now();
        assert!(!ruler.is_armed());
        for i in 0..(STOP_AT_ROUNDS * 10) {
            assert_eq!(
                ruler.observe_round(days[i % days.len()], at(base, (i as u64) * 900)),
                StallArm::Progressing,
                "the unarmed arm may not act, whatever the rounds look like"
            );
        }
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "unarmed means it does not even count"
        );
    }

    /// The decision is reported **once**. A caller that keeps observing after being told to
    /// terminate is buggy, but the ruler must not make "terminate" a signal that reads as news
    /// forever.
    #[test]
    fn the_terminating_decision_is_latched_and_reported_once() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), base),
            StallArm::Progressing
        );
        assert_eq!(
            run_through_warning(&mut ruler, base, 1),
            StallArm::Terminating
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), at(base, 5000)),
            StallArm::Progressing,
            "the decision is reported once, not on every later round"
        );
    }

    /// The warning is reported once per streak too: a run that ignores it must not be re-warned
    /// every third round, or the steer becomes noise the model learns to skip.
    #[test]
    fn the_warning_is_reported_once_per_streak() {
        let mut ruler = armed();
        let base = Instant::now();
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), base),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), at(base, 1)),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted(), at(base, 2)),
            StallArm::Warn
        );
        // The window is the STOP_AT_ROUNDS rounds the stop needs, MINUS the warning round itself:
        // running one further would reach the stop, and `Terminating` here would be the arm
        // working, not a second warning.
        for n in 3..(2 + STOP_AT_ROUNDS as u64) {
            assert_eq!(
                ruler.observe_round(RoundFacts::attempted(), at(base, n)),
                StallArm::Progressing,
                "no second warning inside the same streak"
            );
        }
    }

    /// Unset is OFF, and every falsy spelling is OFF — the same set the planner switch accepts. The
    /// floor keeps its production value whether or not the arm is on.
    #[test]
    fn the_switch_is_off_unless_explicitly_armed() {
        assert!(!TerminateSettings::install_default().terminate);
        assert!(!TerminateSettings::from_get(|_| None).terminate);
        assert_eq!(
            TerminateSettings::from_get(|_| None).min_streak,
            DEFAULT_MIN_STREAK,
            "turning the switch on must not be able to inherit a zero floor"
        );
        for value in ["0", "false", "no", "off", "disabled", "", "  "] {
            let settings = TerminateSettings::from_get(|_| Some(value.to_string()));
            assert!(!settings.terminate, "{value:?} must leave the arm off");
        }
        for value in ["1", "true", "on", "yes"] {
            let settings = TerminateSettings::from_get(|_| Some(value.to_string()));
            assert!(settings.terminate, "{value:?} must arm the arm");
            assert_eq!(settings.min_streak, DEFAULT_MIN_STREAK);
        }
    }

    /// The two switches must agree about falsy strings, or an operator setting `JACK_STAGNATION=off`
    /// would reasonably expect the same word to work here.
    ///
    /// #76 split them on everything else: the planner switch is promoted (default ON, so empty and
    /// unrecognised values stay on) while this run-ending switch stays opt-in (default OFF), so only
    /// the four explicit falsy spellings are shared.
    #[test]
    fn falsy_parsing_agrees_with_the_planner_switch() {
        for value in ["0", "false", "no", "off"] {
            assert_eq!(
                truthy(value),
                crate::planner::StagnationSettings::from_get(|_| Some(value.to_string()))
                    .stagnation,
                "{value:?} must parse the same way in both switches"
            );
        }
        // `disabled` and empty are the old rule's falsy words; promoted, the planner switch keeps
        // them ON while this run-ending switch stays OFF — that is the gap, not a disagreement.
        for value in ["disabled", ""] {
            assert!(
                meanwhile_off_here_but_on_there(value),
                "{value:?}: this switch stays opt-in, the planner switch is promoted"
            );
        }
    }

    /// `false` here and `true` there — the promotion gap between the two switches, pinned so a
    /// later change to either rule has to face it.
    fn meanwhile_off_here_but_on_there(value: &str) -> bool {
        !truthy(value)
            && crate::planner::StagnationSettings::from_get(|_| Some(value.to_string())).stagnation
    }
}
