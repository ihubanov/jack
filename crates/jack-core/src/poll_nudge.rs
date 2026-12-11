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
//! off with no route out. Reusing it also inherits its `# jack:allow-shell` decision for free, so
//! the two agree there too: a tagged LOOP is still refused (and so still nudged), while a tagged
//! bare one-shot sleep is admitted by the floor — and therefore not converted or nudged either.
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
pub const POLL_NUDGE_NOTE: &str = "this call waits the turn instead of ending it: a hand-written \
    poll loop's `grep` set only catches the failures you predicted, and a bare sleep has nothing to \
    read at all. `WatchOutput` watches the job for you — state the goal in words and it wakes you \
    only when something needs you, so an unpredicted failure is not missed. For a pure time wait use \
    `Schedule`; for a condition with no output, `Monitor`; for a child that notifies you at exit, \
    `Bash` with `run_in_background`.";

/// #868 slice 2: the switch that turns the refusal into a **conversion**.
///
/// Separate from [`POLL_NUDGE_SWITCH`] because the two do different things to a run: the nudge
/// annotates a call that ran, the conversion ends the run. Arming one without the other is a real
/// experiment (does ending the turn help, without also changing what the model is told?), so an A/B
/// can move them independently. OFF on install, like its sibling.
pub const WAIT_CONVERT_SWITCH: &str = "JACK_WAIT_CONVERT";

/// How long a converted watcher may run before it is stopped with a message.
///
/// Sized against the waits the floor refuses a *turn* for: comfortably under the 300 s short-sleep
/// line only in the sense that the turn is freed instantly, and long enough that a real CI job
/// finishes first. A wait still unresolved after this expires as `stopped` — which delivers a
/// wake carrying the reason, so the session is never silently left waiting.
pub const CONVERTED_DEADLINE_SECS: u64 = 2400;

/// The pace a converted watcher re-checks at when the model's own wait did not set one.
pub const CONVERTED_INTERVAL_SECS: u64 = 30;

/// The floor of a converted watcher's stall window — the `WatchOutput` default, named here.
///
/// A converted wait is BY CONSTRUCTION one that prints nothing until it is over: that is exactly
/// why the turn could not hold it. The tool's stall tier calls silence past its window `stalled`,
/// so that window must never be shorter than the silence being expected — otherwise a bare
/// `sleep 590` wakes the session as `stalled` at 180 s, on a nap nothing was ever going to break,
/// and does it again on every look because the silence only grows.
pub const CONVERTED_STALL_SECS: u64 = 180;

/// The env key the session id is handed to a watched command under.
///
/// A converted command runs with no tool context, so this is how one that needs the session (the
/// CI watcher reads the pipeline of `jack_session_id`) still finds it.
pub const SESSION_ENV_KEY: &str = "jack_session_id";

/// What a refused wait should be converted INTO.
///
/// `None` from [`Convertibility::for_command`] means the shape was refused but is not worth arming
/// a watcher for, and the ordinary denial stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Convertibility {
    /// The command already re-checks in a loop. It is armed as written: its own pauses are its own
    /// clock, and rewriting a loop the model wrote risks changing what it measures.
    Loop,
    /// A check followed by a trailing nap — the shape from the incident
    /// (`sleep 590; glab api .../jobs`). The nap is stripped and the check re-runs on our pace.
    TailNap {
        /// The command with its trailing sleep removed.
        check: String,
    },
    /// Nothing but the sleep. `sleep 590` blocks exactly as hard as a loop, but there is nothing to
    /// re-read, so the watcher only has to report when the nap is over.
    BareNap {
        /// The nap, in seconds.
        seconds: u64,
    },
}

impl Convertibility {
    /// Classify a command the permission floor refused as a wait.
    ///
    /// Asks [`jack_perm::refused_rule`] rather than re-deriving the shapes, so this can never
    /// disagree with the floor about what was refused — including the `# jack:allow-shell` marker,
    /// which the floor honours and which therefore yields nothing here.
    #[must_use]
    pub fn for_command(command: &str) -> Option<Self> {
        match jack_perm::refused_rule(command)? {
            // A loop already re-checks; it is exactly the shape a watcher runs.
            jack_perm::RedirectRule::SleepPoll => Some(Self::Loop),
            // A headless browser is refused for what it DRIVES, not for how long it takes, so
            // there is no wait here to convert — the denial's own advice is the right answer.
            jack_perm::RedirectRule::Browser => None,
            jack_perm::RedirectRule::BareSleepWait => {
                // Split on the top-level separators and look at the tail. Approximate by design: a
                // nested `;` (inside `$()` or a quoted string) can only make the split finer, never
                // wrong, and an operand is never separated from its `sleep` by a top-level one.
                let segments: Vec<&str> = command
                    .split([';', '\n'])
                    .map(str::trim)
                    .filter(|segment| !segment.is_empty())
                    .collect();
                let (last, head) = segments.split_last()?;
                let seconds = sleep_operand(last)?;
                let check = head.join("; ");
                if check.is_empty() {
                    Some(Self::BareNap { seconds })
                } else {
                    Some(Self::TailNap { check })
                }
            }
        }
    }

    /// The command a watcher would run for this shape.
    ///
    /// A tail nap becomes a re-check loop on the watcher's pace; a bare nap is followed by a marker
    /// line, so the exit tier reports the nap as OVER instead of the stall tier reporting
    /// unexplained silence.
    #[must_use]
    pub fn watch_command(&self) -> String {
        match self {
            Self::Loop => String::new(),
            Self::TailNap { check } => {
                format!("while true; do {check}; sleep {CONVERTED_INTERVAL_SECS}; done")
            }
            Self::BareNap { seconds } => format!("sleep {seconds}; echo waited"),
        }
    }

    /// The command the watcher's label and goal are phrased from — the model's own words, so the
    /// wake reports the wait the model wrote rather than the harness's rewording of it.
    #[must_use]
    pub fn phrased_from<'a>(&self, command: &'a str) -> &'a str {
        match self {
            Self::BareNap { .. } => "sleep",
            _ => command.trim(),
        }
    }
}

/// A whole sleep operand — `sleep 30`, or `sleep 30s` — as seconds.
fn sleep_operand(segment: &str) -> Option<u64> {
    let mut words = segment.split_whitespace();
    if words.next()? != "sleep" {
        return None;
    }
    words.next()?.trim_end_matches('s').parse().ok()
}

/// What a refused wait is converted into: the command to watch and the goal in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitConversion {
    /// The command to run under the watcher.
    pub command: String,
    /// The goal, in words, for the judge that reads the output.
    pub goal: String,
    /// Who is waited on, named from the command — the watcher's own label.
    pub what: String,
    /// The pace the watcher re-checks at. Carried so a test can arm a fast one; production uses
    /// [`CONVERTED_INTERVAL_SECS`].
    pub interval_secs: u64,
    /// The stall window handed to the watcher: how long a SILENCE is still expected.
    ///
    /// Not the tool default, because a converted wait is precisely one that prints nothing until it
    /// is over. Sized to the wait itself so the expected silence is not reported as a stall.
    pub stall_secs: u64,
    /// How long the whole wait may run before the watcher expires.
    ///
    /// The "a job that never changes expires" case. A condition that neither resolves nor prints is
    /// exactly what the bare `sleep` would have held the turn for, so the watcher must end itself
    /// rather than become the same forever-wait one layer down — and it must end with a MESSAGE,
    /// which is what `stop` gives and a spent look budget (silent, `stalled`) does not.
    pub deadline_secs: u64,
}

impl WaitConversion {
    /// The change key: identical waits in one session share it, so a repeat arms nothing.
    ///
    /// Whitespace-normalised rather than hashed: the key is read in the debug log next to the
    /// command, and two commands that differ only in spacing are the same wait.
    #[must_use]
    pub fn key(&self) -> String {
        self.command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The look ceiling that makes the deadline an EXPIRY rather than a forever-wait.
    ///
    /// A spent ceiling is a `stalled` verdict carrying "the look ceiling of N is reached and nothing
    /// was concluded" — news, so it wakes, and it says why. That reuses the tool's own expiry
    /// instead of a watchdog thread counting the same seconds a second time.
    #[must_use]
    pub fn max_looks(&self) -> u32 {
        u32::try_from(self.deadline_secs / self.interval_secs.max(1))
            .unwrap_or(u32::MAX)
            .max(1)
    }

    /// The conversion for a refused command, or `None` when it is not a convertible wait.
    #[must_use]
    pub fn for_command(command: &str) -> Option<Self> {
        let shape = Convertibility::for_command(command)?;
        let phrased = shape.phrased_from(command).to_string();
        // The silence this wait normally shows, so the stall window can be sized to it rather than
        // left at the tool's default: the nap for a bare one, the re-check pace otherwise.
        let expected_silence = match &shape {
            Convertibility::BareNap { seconds } => *seconds,
            _ => CONVERTED_INTERVAL_SECS,
        };
        Some(Self {
            goal: conversion_goal(&phrased),
            what: waited_on(&phrased),
            command: match shape {
                Convertibility::Loop => command.trim().to_string(),
                _ => shape.watch_command(),
            },
            interval_secs: CONVERTED_INTERVAL_SECS,
            stall_secs: expected_silence.max(CONVERTED_STALL_SECS),
            deadline_secs: CONVERTED_DEADLINE_SECS,
        })
    }
}

/// The session's way to arm a watcher, so `jack-core` needs no `jack-tools` dependency.
///
/// The session owns the registry, the wake, the panel row and the judge; this crate only decides
/// THAT a wait should become one. `Err` is the reason it could not be armed — a conversion the
/// session cannot perform degrades to the old behaviour (the call runs), never to a promise.
pub trait WaitArmer: Send + Sync {
    /// Arm a watcher for `conversion`. `Ok(id)` means the wait is now backed by a watcher.
    ///
    /// Sync rather than async: the tool's own `arm` never awaits anything real, and a `dyn Tool`'s
    /// opaque call future is not provably `Send`, so a boxed async future here would fight the
    /// compiler for nothing. The armer runs the call to completion with `block_on` — the same
    /// idiom the live judge uses on its own thread, and microseconds in practice.
    fn arm(&self, conversion: &WaitConversion) -> Result<String, String>;
}

/// The goal handed to a converted watcher, phrased from the wait itself.
///
/// Written once here so the armed watcher, the note the model reads and the debug witness cannot
/// describe three different things.
#[must_use]
pub fn conversion_goal(command: &str) -> String {
    format!(
        "the wait `{}` finishes, or fails — and only then, since the turn ended to watch it",
        command.trim()
    )
}

/// The name of the thing waited on, for the watcher's label and the report line.
///
/// The command's first word, which is what an operator would say it waits on (`gh`, `git`,
/// `glab`). A path is reduced to its last segment so `/usr/bin/foo` does not label itself with the
/// directory.
#[must_use]
pub fn waited_on(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or_default();
    let first = first.rsplit('/').next().unwrap_or(first);
    if first.is_empty() {
        "the wait".to_string()
    } else {
        first.to_string()
    }
}

/// Whether the poll nudge is armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PollNudgeSettings {
    /// Whether a poll loop in a `Bash` call gets the note at all.
    pub nudge: bool,
    /// #868 slice 2: whether a refused wait is CONVERTED — armed as a watcher and the turn ended —
    /// instead of handed back to the model as a denial.
    pub convert: bool,
}

impl PollNudgeSettings {
    /// The install policy: **OFF**, so an install that sets nothing behaves exactly as before.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            nudge: false,
            convert: false,
        }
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
        if let Some(value) = get(WAIT_CONVERT_SWITCH) {
            settings.convert = truthy(&value);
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
        // #868: BOTH wait shapes are the nudge's business. The module doc's one-detector rule cuts
        // the other way here — the floor gained a rule, so an equality test on `SleepPoll` alone
        // would leave the nudge silent on exactly the bare `sleep 590` shape the issue reports.
        if !matches!(
            jack_perm::refused_rule(command),
            Some(jack_perm::RedirectRule::SleepPoll | jack_perm::RedirectRule::BareSleepWait)
        ) {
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

    #[test]
    fn a_poll_loop_is_converted_as_a_loop_and_armed_as_written() {
        let conversion = WaitConversion::for_command(LOOP).expect("the loop is a wait");
        // Armed as written: the model's own pauses are its own clock.
        assert_eq!(conversion.command, LOOP.trim());
        assert_eq!(conversion.what, "for");
        assert!(conversion.goal.contains("finishes"));
    }

    #[test]
    fn a_check_with_a_tail_nap_loses_the_nap_and_re_checks_on_our_pace() {
        let conversion = WaitConversion::for_command("glab api projects/1/pipelines/2; sleep 590")
            .expect("a tail nap is a wait");
        // The nap is GONE and the check is put on the watcher's interval instead; a watcher that
        // kept the nap would look once per 590s and call a fat job stalled.
        assert!(!conversion.command.contains("sleep 590"));
        assert!(conversion
            .command
            .contains("glab api projects/1/pipelines/2"));
        assert!(conversion
            .command
            .contains(&format!("sleep {CONVERTED_INTERVAL_SECS}")));
        // Labelled from the MODEL's words, not the harness's rewording of them.
        assert_eq!(conversion.what, "glab");
    }

    #[test]
    fn a_bare_nap_watches_the_nap_and_prints_a_marker_when_it_is_over() {
        let conversion = WaitConversion::for_command("sleep 590").expect("a bare nap is a wait");
        // The marker is what turns "nothing appeared" into "the nap is OVER" — without it the
        // stall tier reports silence and the wake says the wait was unexplained.
        assert_eq!(conversion.command, "sleep 590; echo waited");
        assert_eq!(conversion.what, "sleep");
    }

    #[test]
    fn the_change_key_ignores_spacing() {
        let one = WaitConversion::for_command("glab api x; sleep 590").expect("a wait");
        let two = WaitConversion::for_command("  glab   api x;\n sleep    590  ").expect("a wait");
        assert_eq!(one.key(), two.key());
    }

    #[test]
    fn a_short_sleep_is_not_a_wait_and_the_marker_now_excuses_a_long_one() {
        assert!(WaitConversion::for_command("sleep 5").is_none());
        assert!(WaitConversion::for_command("sleep 590").is_some());
        // #915: the marker still escapes the one-shot sleep rule, so the floor ADMITS a tagged
        // sleep — there is nothing left to convert, because the caller chose to hold the turn.
        assert!(WaitConversion::for_command("sleep 590 # jack:allow-shell").is_none());
    }

    /// The marker does NOT excuse a LOOP, so the exact shape a lane sat 24 minutes in is still
    /// converted (and still nudged). This is the line the split draws.
    #[test]
    fn the_marker_does_not_excuse_a_loop() {
        let command = format!("{LOOP} # jack:allow-shell");
        let conversion =
            WaitConversion::for_command(&command).expect("a tagged loop is still a wait");
        // A loop is armed as written — its own pauses are its own clock — so the converted command
        // is the model's own loop, tag included, not a rewritten nap.
        assert_eq!(conversion.command, command.trim());
    }

    #[test]
    fn a_wait_that_never_resolves_expires_at_its_deadline() {
        let conversion = WaitConversion::for_command("sleep 590").expect("a wait");
        // `max` is the deadline expressed in looks, so the tool's own ceiling fires at roughly
        // `deadline_secs` and reports "the look ceiling of N is reached and nothing was concluded"
        // — a wake that says why, rather than a watcher that becomes the forever-wait it replaced.
        assert_eq!(
            conversion.max_looks(),
            (conversion.deadline_secs / conversion.interval_secs) as u32
        );
        assert!(conversion.max_looks() >= 2, "an expiry, not a single look");
        // Never zero, even for a silly pair — a `max` of 0 would expire immediately.
        let tiny = WaitConversion {
            interval_secs: 10_000,
            deadline_secs: 5,
            ..conversion
        };
        assert_eq!(tiny.max_looks(), 1);
    }

    #[test]
    fn the_switch_is_off_by_default_and_reads_its_own_key() {
        assert!(!PollNudgeSettings::default().convert);
        let settings = PollNudgeSettings::from_get(|key| match key {
            WAIT_CONVERT_SWITCH => Some("1".to_string()),
            _ => None,
        });
        assert!(settings.convert);
        // The two switches are independent: arming one must not arm the other.
        assert!(!settings.nudge);
    }

    fn armed() -> PollNudge {
        PollNudge::new(PollNudgeSettings {
            nudge: true,
            convert: false,
        })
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
        // #868 review: the note is shared with the bare-sleep shape, so it must also carry the
        // routes that fit a shape with no output to watch. A note that named only WatchOutput read
        // wrongly against a bare `sleep 590`, which has no grep set at all.
        for route in ["`Schedule`", "`Monitor`", "`run_in_background`"] {
            assert!(
                POLL_NUDGE_NOTE.contains(route),
                "the note must name {route} for the bare-sleep shape: {POLL_NUDGE_NOTE}"
            );
        }
    }

    /// #868: the bare long sleep earns the same note. It is the shape that held two turns for hours,
    /// and with the floor disarmed it is `sleep 590` that runs, not a loop.
    #[test]
    fn a_bare_long_sleep_earns_the_note_too() {
        assert_eq!(
            armed().observe(
                "Bash",
                &json!({"command": "sleep 590; glab api pipelines/9/jobs"}),
                false
            ),
            Some(POLL_NUDGE_NOTE)
        );
        // A short sleep is still not worth a sentence.
        assert_eq!(
            armed().observe("Bash", &json!({"command": "sleep 5; ls"}), false),
            None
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
    fn the_marker_no_longer_suppresses_it() {
        // `refused_rule` is reused, so this detector inherits the rule's marker decision. #915 kept
        // the tag off the POLL rule: a `# jack:allow-shell` loop still holds the turn open, so it is
        // still refused and still nudged.
        let command = format!("{LOOP} # jack:allow-shell");
        assert!(armed()
            .observe("Bash", &json!({"command": command}), false)
            .is_some());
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
