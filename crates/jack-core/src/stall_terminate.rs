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
//! ## The ruler: absence of *progress*, never absence of novelty
//!
//! The measure is **did the round change anything**, not *was the action new*. That is the
//! distinction the identity ruler gets wrong: a task that re-reads the same tree with 51 differently
//! spelled commands has done a great deal of *new* work and no *progressful* work, and only the
//! second fact is a stall.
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
//! ## Off by default, and why that is not timidity
//!
//! [`TerminateSettings::install_default`] is **`false`**. This arm ends runs, and ending a run that
//! would have finished loses a pass — the one outcome #680's pre-registered read-out calls
//! disqualifying. So it ships inert, behind [`STALL_TERMINATE_SWITCH`], and the A/B that arms it on
//! the 41-task cell is what decides whether it lands on. **A switch off is not "a feature nobody
//! turned on" — it is the control arm**, and [`ProgressRuler::observe_round`] returns
//! [`StallArm::Progressing`] forever when it is off, for every input.

/// The operator's switch for the terminating stall arm.
///
/// **Unset is OFF** — the same discipline as [`crate::planner::StagnationSettings`], and load-bearing
/// here for a stronger reason: this arm *ends runs*, and a run it ends that would have finished is a
/// lost pass. Falsy (`0`, `false`, `no`, `off`, `disabled`, empty) leaves it off.
pub const STALL_TERMINATE_SWITCH: &str = "JACK_STALL_TERMINATE";

/// How many consecutive unprogressful rounds must follow engagement before the run is ended.
///
/// **`3` is inherited as a design value, not measured here.** It is the same reasoning #606 recorded
/// for [`crate::planner::STAGNATION_REPEATS`]: a count of 2 is indistinguishable from an honest
/// retry — #680's own corpus carries provider faults where re-running a call after an infrastructure
/// error is *correct* — and the third observation is the earliest point at which "this run is not
/// progressing" describes the run rather than one unlucky round. It is a *separate* constant from
/// `STAGNATION_REPEATS` on purpose: the two answer different questions ("the same action again" vs
/// "another round that changed nothing"), and a shared number would make tuning one silently move
/// the other.
pub const NO_PROGRESS_ROUNDS: usize = 3;

/// Whether the arm is armed at all.
///
/// A sibling struct rather than a field on [`crate::planner::StagnationSettings`] on purpose: that
/// struct is built as a literal at ~10 test sites, and adding a field there breaks every one of them
/// to express a decision that is not the planner's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminateSettings {
    /// Whether a run that stops progressing may be **ended**.
    pub terminate: bool,
}

impl TerminateSettings {
    /// The install policy: **OFF**, so an install that sets nothing behaves exactly as before this
    /// arm existed.
    #[must_use]
    pub fn install_default() -> Self {
        Self { terminate: false }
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
/// Two facts rather than one because they answer different questions: `tried_change` is the
/// **engagement** signal (this run means to alter the workspace) and `changed` is the **progress**
/// signal (it actually did). A run whose writes all fail is engaged and not progressing, which is
/// precisely the stall to catch; a run that only reads is neither engaged nor stalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoundFacts {
    /// The round made at least one call that is *capable* of changing state, whether or not it
    /// succeeded. A failed write counts — intent was declared.
    pub tried_change: bool,
    /// The round made at least one call that **succeeded** and changed state.
    pub changed: bool,
    /// The round moved a **verification predicate**: a `(tool, args)` command that FAILED earlier
    /// in this run succeeded now. This is the second progress key the arm is specified on, and it
    /// is what keeps the arm from punishing the ordinary "fix it, then run the tests" shape: after
    /// the edit, three read-only test rounds would otherwise look exactly like a stall, even though
    /// the run is converging. Only a genuine fail -> pass transition counts; re-running a command
    /// that already passed is static, so a loop that runs the same green command forever still
    /// stalls (which is the case the arm exists for).
    pub predicate_moved: bool,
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
            predicate_moved: false,
        }
    }

    /// A round that attempted a change and did not make one — a failed write, or a command that ran
    /// and left the tree untouched. Engages the ruler; does not reset it.
    #[must_use]
    pub fn attempted() -> Self {
        Self {
            tried_change: true,
            changed: false,
            predicate_moved: false,
        }
    }

    /// A round that moved a verification predicate — a command that failed earlier now succeeded.
    #[must_use]
    pub fn verification_progressed() -> Self {
        Self {
            tried_change: true,
            changed: false,
            predicate_moved: true,
        }
    }
}

/// What the ruler says about the run so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallArm {
    /// The run is progressing, the arm is off, the run has not engaged, or the count has not reached
    /// [`NO_PROGRESS_ROUNDS`] yet: keep looping.
    Progressing,
    /// The run engaged and then spent [`NO_PROGRESS_ROUNDS`] consecutive rounds changing nothing:
    /// **end the run** and say why.
    Terminating,
}

/// Counts consecutive unprogressful rounds among rounds of an **engaged** run, and reports when that
/// run is long enough to end the run over.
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

    /// Observe one completed round.
    ///
    /// The caller measures the workspace and hands the two facts over; this ruler only decides. A
    /// round that **changed** something resets the count: progress is not scored cumulatively,
    /// because a run that alternates one real change with two empty rounds is making progress,
    /// however slowly.
    pub fn observe_round(&mut self, facts: RoundFacts) -> StallArm {
        if !self.settings.terminate {
            // The control arm: returns before counting, so "switch off is zero behaviour change"
            // holds by construction rather than by inspection.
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
            return StallArm::Progressing;
        }
        if !self.engaged {
            // A run that has not declared intent to change state — an investigation reading files
            // — is not stalled, however many rounds it spends reading. Terminating here is the
            // false positive this guard exists to prevent.
            return StallArm::Progressing;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive >= NO_PROGRESS_ROUNDS && !self.fired {
            self.fired = true;
            return StallArm::Terminating;
        }
        StallArm::Progressing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> ProgressRuler {
        ProgressRuler::new(TerminateSettings { terminate: true })
    }

    /// The witness the approval names: a run that engaged and then produced rounds that change
    /// nothing is ended. The rounds here are **distinct** `Bash` commands — distinctness is the
    /// point, because the #606 identity ruler never fires on this shape: 51 different commands are
    /// 51 different keys.
    #[test]
    fn an_engaged_run_that_stops_progressing_is_terminated() {
        let mut ruler = armed();
        // The run edits something: it is now engaged.
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed()),
            StallArm::Progressing
        );
        // Then it thrashes — new commands, no change.
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Terminating,
            "the third consecutive unprogressful round after engagement ends the run"
        );
    }

    /// The false positive this arm must not commit: a read-only investigation. Three file reads in
    /// three turns change nothing and are correct work, so the run is never engaged and never ended.
    /// The sticky detail — a `Bash` command that *looks* like a write but changes nothing — is
    /// covered by `attempted`, not here.
    #[test]
    fn a_read_only_run_is_never_terminated() {
        let mut ruler = armed();
        for _ in 0..50 {
            assert_eq!(
                ruler.observe_round(RoundFacts::read_only()),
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
    /// and it must trip. This is why `tried_change` engages rather than `changed`.
    #[test]
    fn a_run_whose_writes_all_fail_is_terminated() {
        let mut ruler = armed();
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Terminating,
            "three failed writes in a row is a stall, not a run in progress"
        );
    }

    /// A run that keeps changing the workspace is never ended by this arm, however long it runs.
    #[test]
    fn a_progressing_run_never_terminates() {
        let mut ruler = armed();
        for _ in 0..50 {
            assert_eq!(
                ruler.observe_round(RoundFacts::progressed()),
                StallArm::Progressing,
                "a run that keeps changing the workspace is never ended by this arm"
            );
        }
        assert_eq!(ruler.consecutive_no_progress(), 0);
    }

    /// Progress **resets** rather than merely pausing: three empty rounds broken by one real change
    /// must not accumulate across the break.
    #[test]
    fn progress_resets_the_count_rather_than_pausing_it() {
        let mut ruler = armed();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "an intervening change resets the run of empty rounds"
        );
        // Two more empty rounds must NOT end the run: the count restarted.
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
    }

    /// The second progress key (#680): a run that fixes something and then spends rounds running
    /// the tests is CONVERGING, not stalling — the command that failed now passes, so the run must
    /// not be ended even though none of those rounds changed the workspace. Without this key the
    /// ordinary "edit, then verify" shape would be terminated, which is the false positive that
    /// makes the arm unusable.
    #[test]
    fn a_moving_verification_predicate_prevents_termination() {
        let mut ruler = armed();
        // The edit: the run is engaged and progressing.
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed()),
            StallArm::Progressing
        );
        // Two read-only rounds, then the fix lands: the failing test now passes.
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::verification_progressed()),
            StallArm::Progressing,
            "a predicate moving is progress, not a stall"
        );
        assert_eq!(
            ruler.consecutive_no_progress(),
            0,
            "the fail -> pass transition resets the count"
        );
        // And it keeps the run alive through more read-only rounds.
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
    }

    /// Re-running a command that ALREADY passed is static, and must not hold a stalled run open
    /// forever: only a fail -> pass transition is `predicate_moved`, so this loop still trips.
    #[test]
    fn rerunning_a_green_command_does_not_stave_off_termination() {
        let mut ruler = armed();
        assert_eq!(
            ruler.observe_round(RoundFacts::progressed()),
            StallArm::Progressing
        );
        // A round that only re-runs an already-passing check makes no progress: it is `read_only`
        // to the ruler, and three of them end the run.
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::read_only()),
            StallArm::Terminating,
            "a loop re-running a static green command is exactly the thrash this arm catches"
        );
    }

    /// The third witness: switch off is zero behaviour change. The exact stream that terminates when
    /// armed must never terminate when unarmed — including the round that would have fired.
    #[test]
    fn the_arm_off_changes_nothing() {
        let days = [
            RoundFacts::progressed(),
            RoundFacts::read_only(),
            RoundFacts::attempted(),
        ];
        let mut ruler = ProgressRuler::new(TerminateSettings::install_default());
        assert!(!ruler.is_armed());
        for i in 0..(NO_PROGRESS_ROUNDS * 10) {
            assert_eq!(
                ruler.observe_round(days[i % days.len()]),
                StallArm::Progressing,
                "the unarmed arm may not end a run, whatever the rounds look like"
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
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Progressing
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Terminating
        );
        assert_eq!(
            ruler.observe_round(RoundFacts::attempted()),
            StallArm::Progressing,
            "the decision is reported once, not on every later round"
        );
    }

    /// Unset is OFF, and every falsy spelling is OFF — the same set the planner switch accepts.
    #[test]
    fn the_switch_is_off_unless_explicitly_armed() {
        assert!(!TerminateSettings::install_default().terminate);
        assert!(!TerminateSettings::from_get(|_| None).terminate);
        for value in ["0", "false", "no", "off", "disabled", "", "  "] {
            let settings = TerminateSettings::from_get(|_| Some(value.to_string()));
            assert!(!settings.terminate, "{value:?} must leave the arm off");
        }
        for value in ["1", "true", "on", "yes"] {
            let settings = TerminateSettings::from_get(|_| Some(value.to_string()));
            assert!(settings.terminate, "{value:?} must arm the arm");
        }
    }

    /// The two switches must agree about falsy strings, or an operator setting `JACK_STAGNATION=off`
    /// would reasonably expect the same word to work here.
    #[test]
    fn falsy_parsing_agrees_with_the_planner_switch() {
        for value in ["0", "false", "no", "off", "disabled", "", "TRUE", "Yes"] {
            assert_eq!(
                truthy(value),
                crate::planner::StagnationSettings::from_get(|_| Some(value.to_string()))
                    .stagnation,
                "{value:?} must parse the same way in both switches"
            );
        }
    }
}
