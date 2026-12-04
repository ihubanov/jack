//! #764 item 5: the **soft** half of the poll-loop floor — a one-line nudge toward `WatchOutput`.
//!
//! The operator's report on #764 is a session watching a long job with a hand-written
//! `for i in $(seq 1 19); do sleep 30; grep -E 'START|END|FAILED' …; done`. The `grep` set only
//! covers the failures the model already PREDICTED, so a traceback, an OOM or a permission denial
//! scrolls past unmatched and the loop keeps sleeping; and the call is held for minutes.
//!
//! `crates/jack-perm`'s `BuiltinRedirectEngine` already handles this shape the hard way: with
//! `policy.builtin_redirect` armed (the default) the loop is **refused** before it runs, and the
//! refusal names `WatchOutput`. This module is the other arm — the nudge for when the loop runs
//! anyway, which is the case whenever the floor is disarmed, and the case the issue asks for by
//! name ("a soft nudge when the model writes `for ... sleep ... grep` in Bash").
//!
//! ## One detector, two consumers
//!
//! The nudge does not re-derive what a poll loop is: it asks [`jack_perm::refused_rule`], the same
//! pure function the floor uses. Two matchers would be two answers to one question, and the arms
//! would drift — a shape the floor refuses but the nudge stays silent about is the model being told
//! off with no route out. Reusing it also inherits the `# jack:allow-shell` marker for free: a
//! command the operator exempted is not nudged either.
//!
//! ## The bound: once per run, and only on a call that actually ran
//!
//! This must not fire on every `Bash` call. Two conditions narrow it:
//!
//!  * the command must be a sleep-poll loop (so a `cargo test` or an `ls` is untouched), and
//!  * the call must not have been **refused** — a denial result already carries the redirect text,
//!    and repeating it a second time in the same result is the same sentence twice. So the nudge
//!    fires only where the model really did write the loop and really ran it.
//!
//! Past the first note the latch holds for the rest of the run: one run that writes five loops is
//! told once, because re-saying it is the waste in a different place. The latch is PER RUN and
//! lives as a local of the turn loop, for the reason [`crate::repeat_nudge`]'s memory is: the agent
//! outlives a run (the interactive driver reuses it), so a latch kept on `self` would nudge once per
//! SESSION and then never again.
//!
//! ## Default OFF, like every other arm here
//!
//! `JACK_POLL_NUDGE` is the switch and [`PollNudgeSettings::install_default`] is **false**, so a run
//! that sets nothing is byte-identical to the run before this module existed — the discipline
//! [`crate::repeat_nudge::RepeatNudgeSettings`] and [`crate::planner::StagnationSettings`] use, and
//! for the same reason: the A/B that justifies arming it has to run against a real control.

/// The operator's switch: `JACK_POLL_NUDGE`.
pub const POLL_NUDGE_SWITCH: &str = "JACK_POLL_NUDGE";

/// The one line the model is told.
///
/// Public so the tests can assert on the sentence rather than on a copy of it, and so a caller
/// that wants to log the note names the same bytes the model sees.
pub const POLL_NUDGE_NOTE: &str = "this is a hand-written poll loop, and its `grep` set only \
    catches the failures you predicted; `WatchOutput` watches the same job for you — arm it with \
    the goal in words and it wakes you only when something needs you, so an unpredicted failure is \
    not missed.";

/// Whether the poll nudge is armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PollNudgeSettings {
    /// Whether a poll loop in a `Bash` call gets the note at all.
    pub nudge: bool,
}

impl PollNudgeSettings {
    /// The install policy: **OFF**, so an install that sets nothing behaves exactly as before.
    #[must_use]
    pub fn install_default() -> Self {
        Self { nudge: false }
    }

    /// Resolve from the environment. An explicit [`POLL_NUDGE_SWITCH`] wins over the install
    /// default; a falsy value (`0`, `false`, `no`, `off`, `disabled`, empty) leaves it off.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get(POLL_NUDGE_SWITCH) {
            settings.nudge = truthy(&value);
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

/// Per-run poll-nudge latch.
///
/// Created inside the turn loop and dropped with it, so the note is once per RUN rather than once
/// per agent lifetime.
#[derive(Debug)]
pub struct PollNudge {
    /// Whether anything is looked at all. Disarmed, [`Self::observe`] answers `None` before it
    /// touches the matcher, so a disarmed run pays one branch per call.
    armed: bool,
    /// Set by the first note. Past it, the run is never told again.
    fired: bool,
}

impl PollNudge {
    /// A latch for these settings.
    #[must_use]
    pub fn new(settings: PollNudgeSettings) -> Self {
        Self {
            armed: settings.nudge,
            fired: false,
        }
    }

    /// Answer the note this call should carry, if any.
    ///
    /// * `name` — the tool's name; anything but `Bash` answers `None` immediately.
    /// * `input` — the call's input, whose `command` is what gets judged.
    /// * `refused` — whether the permission floor already DENIED this call, in which case the
    ///   denial result carries the same redirect text and the note would be the second telling.
    pub fn observe(
        &mut self,
        name: &str,
        input: &serde_json::Value,
        refused: bool,
    ) -> Option<&'static str> {
        if !self.armed || self.fired || name != "Bash" || refused {
            return None;
        }
        let command = input.get("command").and_then(serde_json::Value::as_str)?;
        if jack_perm::refused_rule(command) != Some(jack_perm::RedirectRule::SleepPoll) {
            return None;
        }
        self.fired = true;
        Some(POLL_NUDGE_NOTE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn armed() -> PollNudge {
        PollNudge::new(PollNudgeSettings { nudge: true })
    }

    /// The operator's own loop, from the issue.
    const LOOP: &str = "for i in $(seq 1 19); do sleep 30; \
                        grep -E 'START|END|FAILED' out/runner.log | tail -1; done";

    #[test]
    fn the_operators_loop_earns_the_note() {
        let note = armed().observe("Bash", &json!({"command": LOOP}), false);
        assert_eq!(note, Some(POLL_NUDGE_NOTE));
        assert!(
            POLL_NUDGE_NOTE.contains("`WatchOutput`"),
            "the note must name the route out"
        );
    }

    #[test]
    fn the_latch_holds_for_the_rest_of_the_run() {
        let mut nudge = armed();
        assert!(nudge
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_some());
        // A second and third loop in the same run: silent, the sentence was already made.
        assert!(nudge
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_none());
        assert!(nudge
            .observe(
                "Bash",
                &json!({"command": "while true; do sleep 5; cat x; done"}),
                false
            )
            .is_none());
    }

    #[test]
    fn a_fresh_run_is_told_again() {
        // The bound is per RUN, not per process: the agent is reused between prompts.
        let mut first = armed();
        assert!(first
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_some());
        let mut second = armed();
        assert!(second
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_some());
    }

    #[test]
    fn ordinary_bash_calls_are_untouched() {
        let mut nudge = armed();
        for command in [
            "cargo test -p jack-core",
            "ls",
            // A plain wait on a real completion signal has no reader: not a poll loop.
            "until [ -f out/done ]; do sleep 5; done",
        ] {
            assert!(
                nudge
                    .observe("Bash", &json!({"command": command}), false)
                    .is_none(),
                "`{command}` is not a poll loop"
            );
        }
        // ...and the latch is still unspent, so a real loop afterwards is still told.
        assert!(nudge
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_some());
    }

    #[test]
    fn only_bash_is_judged() {
        let mut nudge = armed();
        assert!(nudge
            .observe("Read", &json!({"command": LOOP}), false)
            .is_none());
        assert!(nudge.observe("Bash", &json!({}), false).is_none());
    }

    #[test]
    fn a_refused_call_is_not_told_twice() {
        // The denial result already names WatchOutput; the note would repeat it.
        let mut nudge = armed();
        assert!(nudge
            .observe("Bash", &json!({"command": LOOP}), true)
            .is_none());
        // ...but the latch is unspent, so a later UNREFUSED loop is still told.
        assert!(nudge
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_some());
    }

    #[test]
    fn the_escape_marker_suppresses_it() {
        // `# jack:allow-shell` is the operator's own exemption, and `refused_rule` honours it —
        // reusing the detector inherits that for free rather than needing a second rule.
        let command = format!("{LOOP} # jack:allow-shell");
        assert!(armed()
            .observe("Bash", &json!({"command": command}), false)
            .is_none());
    }

    #[test]
    fn the_switch_is_off_by_install_and_parses_like_its_siblings() {
        assert!(!PollNudgeSettings::install_default().nudge);
        let off = PollNudgeSettings::from_get(|_| None);
        assert!(!off.nudge);
        for falsy in ["0", "false", "no", "off", "disabled", "", " Off "] {
            assert!(
                !PollNudgeSettings::from_get(|_| Some(falsy.to_string())).nudge,
                "`{falsy}` must read as off"
            );
        }
        for on in ["1", "true", "yes", "on"] {
            assert!(PollNudgeSettings::from_get(|_| Some(on.to_string())).nudge);
        }
        // Disarmed, the whole thing is inert.
        assert!(PollNudge::new(PollNudgeSettings::default())
            .observe("Bash", &json!({"command": LOOP}), false)
            .is_none());
    }
}
