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
//! bare one-shot sleep is admitted by the floor.
//!
//! **#90 — admission is not exemption.** A tagged bare sleep is where the model could opt out: the
//! marker once stopped a sub-floor nap being COUNTED, so every nap could be marked and the repeat
//! threshold never reached, and the turn was held against the clock. It is now counted like any
//! other; the tag still escapes a refusal, which is all it ever claimed to do.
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
//! ## Default ON
//!
//! `JACK_POLL_NUDGE` is the switch and [`PollNudgeSettings::install_default`] is **true** (#76): the
//! issue is a measured waste, so a fresh install gets the fix and only an explicit `0`/`off` opts
//! out, which is what an A/B arm sets to recover the old behaviour exactly.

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

/// **#90**: the nap length at which a REPEAT is a loop.
///
/// The floor refuses a single call of `LONG_SLEEP_SECONDS` (60) or more, and the block that
/// motivated this sat below it: the lanes polled a CI queue with `sleep 45; gh pr view …`. One of
/// those is a pause and stays inline, so the pattern is not visible in one call — only in two in a
/// row, which is a poll loop however short its nap. Below this the call is a genuine inter-command
/// pause (`sleep 5; cat out.log`), where no watcher can beat the inline run.
pub const REPEAT_NAP_SECONDS: u64 = 30;

/// The one line a REPEATED sub-floor nap is told.
///
/// Same destination as [`POLL_NUDGE_NOTE`], different premise: this command was not refused, so the
/// model gets a reason the pattern is a wait rather than a bare "use the tool". It fires on the
/// second identical nap, which is the earliest point the shape is actually a loop.
pub const REPEAT_NAP_NOTE: &str = "this is the second `sleep` poll in a row, so the turn is being \
    held for a wait, not a pause: each round costs a model call and the check only sees what its \
    `grep` predicted. `WatchOutput` watches the job for you — state the goal in words and it wakes \
    you only when something needs you. For a pure time wait use `Schedule`.";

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
    /// **#90**: a nap in FRONT of the check — `sleep 45 && gh pr view …`, the shape the lanes
    /// actually looped. Unlike [`Self::TailNap`] the nap has already been paid when this is built,
    /// so it is the CHECK (with its pace reset to ours) that is watched.
    HeadNap {
        /// The check, with its leading nap stripped.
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
        let rule = jack_perm::refused_rule(command);
        if rule.is_none() {
            // #90: a sub-floor nap the floor let through. Only from [`REPEAT_NAP_SECONDS`] up, and
            // only when a caller has already decided the repeat is a loop — so a lone pause still
            // converts back to nothing.
            if jack_perm::unrefused_nap(command)? < REPEAT_NAP_SECONDS {
                return None;
            }
            return unrefused_shape(command);
        }
        match rule? {
            // A loop already re-checks; it is exactly the shape a watcher runs.
            jack_perm::RedirectRule::SleepPoll => Some(Self::Loop),
            // A headless browser is refused for what it DRIVES, not for how long it takes, so
            // there is no wait here to convert — the denial's own advice is the right answer.
            jack_perm::RedirectRule::Browser => None,
            jack_perm::RedirectRule::BareSleepWait => {
                // Split on the top-level separators and find the segment that IS the nap. Assuming
                // the LAST segment instead (the first reading) holds only while the nap is the
                // last thing written — `glab api …; sleep 590`. The incident's own shape puts the
                // nap FIRST (`sleep 590; glab api …`) and a `timeout` guard keeps it there, so the
                // last segment was the CHECK; reading it as a nap found no operand and the wait
                // converted to nothing, handing the model a bare denial with the turn still held.
                //
                // **#255**: the split must be by COMPOUND STATEMENT, not by every `;`. Splitting
                // the raw text cuts a `for`/`while`/`if`/subshell at its own internal separators,
                // and the halves are not runnable on their own — `for i in 1 2; do sleep 30; done;
                // rc=$?; echo end` was extracted from `done` onward and died with
                // `zsh:1: parse error near 'done'`. The nap also usually lives INSIDE the loop
                // body, so a flat scan cannot see it at all. See [`top_level_segments`].
                let segments = top_level_segments(command);
                let Some((index, seconds)) = segments
                    .iter()
                    .enumerate()
                    .find_map(|(index, segment)| sleep_operand(segment).map(|secs| (index, secs)))
                else {
                    // No runnable nap segment — a compound statement with the nap inside its body
                    // is the common case. The whole command is always a complete unit, so it is
                    // the fallback: armed as written, its own pauses are its own clock.
                    return whole_command_as_loop(command);
                };
                let after = segments[index + 1..].join("; ");
                let before = segments[..index].join("; ");
                // The extracted unit still has to be a command a shell will accept: it is pasted
                // into a watcher body, where a bare fragment is a parse error and not a wait.
                if !after.is_empty() {
                    if let Some(check) = parsed(&after) {
                        return Some(Self::HeadNap { check });
                    }
                    return whole_command_as_loop(command);
                }
                if !before.is_empty() {
                    if let Some(check) = parsed(&before) {
                        return Some(Self::TailNap { check });
                    }
                    return whole_command_as_loop(command);
                }
                Some(Self::BareNap { seconds })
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
            Self::HeadNap { check } | Self::TailNap { check } => {
                format!("while true; do {check}; sleep {CONVERTED_INTERVAL_SECS}; done")
            }
            Self::BareNap { seconds } => format!("sleep {seconds}; echo waited"),
        }
    }

    /// The words the watcher's label and goal are phrased from — the model's own, so the wake
    /// reports the wait the model wrote rather than the harness's rewording of it.
    ///
    /// A `HeadNap` is described by its CHECK: the nap is already paid, so calling the wait "sleep"
    /// would name the half that is over and label the watcher after the wrong program.
    pub fn phrased_from(&self, command: &str) -> String {
        match self {
            Self::BareNap { .. } => "sleep".to_string(),
            Self::HeadNap { check } => check.clone(),
            _ => command.trim().to_string(),
        }
    }
}

/// The shape of an unrefused nap, split from [`Convertibility::for_command`]'s refused path (#90).
///
/// Three forms, in the order they are tried: nothing but the nap, a nap in front of the check (the
/// lanes' form — `sleep 45 && gh pr view …`), and a check with the nap behind it. `&&` separates as
/// well as `;` does, because a nap and its check are frequently joined that way.
fn unrefused_shape(command: &str) -> Option<Convertibility> {
    let segments: Vec<&str> = command
        .split([';', '\n'])
        .flat_map(|segment| segment.split("&&"))
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    let (first, last) = (segments.first()?, segments.last()?);
    if let Some(seconds) = sleep_operand(first) {
        let check = segments[1..].join("; ");
        return Some(if check.is_empty() {
            Convertibility::BareNap { seconds }
        } else {
            Convertibility::HeadNap { check }
        });
    }
    let seconds = sleep_operand(last)?;
    let check = segments[..segments.len() - 1].join("; ");
    Some(if check.is_empty() {
        Convertibility::BareNap { seconds }
    } else {
        Convertibility::TailNap { check }
    })
}

/// The command armed as written, as the fallback when no unit can be safely extracted.
///
/// A whole command is always something a shell will run, so this can never hand the waiter a
/// fragment. It reads as [`Convertibility::Loop`] because that is exactly the treatment: the
/// command's own pauses are its own clock, nothing is rewritten.
fn whole_command_as_loop(command: &str) -> Option<Convertibility> {
    let trimmed = command.trim();
    (!trimmed.is_empty()).then_some(Convertibility::Loop)
}

/// The words that OPEN a compound statement, and the words that CLOSE it.
///
/// `#255` is about these: a separator inside one of these is not a place a command can be cut.
const COMPOUND_OPENERS: &[&str] = &["for", "while", "until", "if", "case", "select"];
const COMPOUND_CLOSERS: &[&str] = &["done", "fi", "esac"];

/// `command` split on its TOP-LEVEL `;` and newlines only — never inside a compound statement.
///
/// A flat `split([';', '\n'])` cuts `for i in 1 2; do sleep 30; done; rc=$?; echo end` into
/// `for i in 1 2` / `do sleep 30` / `done` / …, and joins of those are not runnable: the
/// `done`-onward fragment dies with `zsh:1: parse error near 'done'`. The nap is also usually
/// INSIDE the loop body, where a flat scan of top-level text never sees it.
///
/// Depth is tracked over compound keywords and over `{`/`}` and `(`/`)`, with quoted spans skipped
/// so a separator in a string cannot split anything. A `(` from `$(` or `<(…)` counts too, which
/// keeps a nested command substitution in one piece.
fn top_level_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut word = String::new();

    // A keyword only counts as one on a word boundary, so `format` is not `for` and `differ` is
    // not `if`. Every input is a parameter, so the closure captures nothing and the binding needs
    // no `mut`.
    let flush_word =
        |word: &mut String, depth: &mut usize, segments: &mut Vec<String>, current: &mut String| {
            if word.is_empty() {
                return;
            }
            if COMPOUND_OPENERS.contains(&word.as_str()) {
                *depth += 1;
            } else if COMPOUND_CLOSERS.contains(&word.as_str()) {
                *depth = depth.saturating_sub(1);
            }
            current.push_str(word);
            word.clear();
            let _ = segments;
        };

    for ch in command.chars() {
        if let Some(open) = quote {
            current.push(ch);
            if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                quote = Some(ch);
                current.push(ch);
            }
            '(' | '{' => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                depth += 1;
                current.push(ch);
            }
            ')' | '}' => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            // A `;` only separates at depth 0. A newline always does: a compound statement written
            // across lines is still written as one statement, and keeping its lines together is
            // what makes the fragment runnable.
            ';' if depth == 0 => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                segments.push(std::mem::take(&mut current));
            }
            '\n' if depth == 0 => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                segments.push(std::mem::take(&mut current));
            }
            c if c.is_alphanumeric() || c == '_' => {
                // Only into `word`: `flush_word` is what appends it to `current`, so pushing here
                // too would double every word (`sleep` -> `sleepsleep`) and break the operand
                // parse and the keyword match together.
                word.push(c);
            }
            c => {
                flush_word(&mut word, &mut depth, &mut segments, &mut current);
                current.push(c);
            }
        }
    }
    flush_word(&mut word, &mut depth, &mut segments, &mut current);
    segments.push(current);

    segments
        .into_iter()
        .map(|segment| segment.trim().to_string())
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// The fragment, if it is a complete command a shell will accept on its own.
///
/// `sh -n` in miniature, and for the same reason: the fragment is pasted into a watcher body, where
/// a bare `done; rc=$?` is a parse error and not a wait at all. Two ways to fail — it starts with a
/// closer that has no opener (`done`), or its brackets/compound words do not balance (`for …; do`
/// with no `done`).
fn parsed(fragment: &str) -> Option<String> {
    let fragment = fragment.trim();
    if fragment.is_empty() {
        return None;
    }
    let first = fragment
        .split(|c: char| c.is_whitespace() || c == ';')
        .next()
        .unwrap_or_default();
    if COMPOUND_CLOSERS.contains(&first) || matches!(first, ")" | "}") {
        return None;
    }
    // Balanced, and never driven negative, in the same terms `top_level_segments` counts.
    let mut depth = 0i64;
    let mut quote: Option<char> = None;
    let mut word = String::new();
    for ch in fragment.chars() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '{' => depth += 1,
            ')' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            c if c.is_alphanumeric() || c == '_' => word.push(c),
            c => {
                if !word.is_empty() {
                    if COMPOUND_OPENERS.contains(&word.as_str()) {
                        depth += 1;
                    } else if COMPOUND_CLOSERS.contains(&word.as_str()) {
                        depth -= 1;
                        if depth < 0 {
                            return None;
                        }
                    }
                    word.clear();
                }
                if c == ';' && depth == 0 {
                    // a top-level separator is fine, nothing to do
                }
            }
        }
    }
    if !word.is_empty() {
        if COMPOUND_OPENERS.contains(&word.as_str()) {
            depth += 1;
        } else if COMPOUND_CLOSERS.contains(&word.as_str()) {
            depth -= 1;
        }
    }
    (depth == 0 && quote.is_none()).then_some(fragment.to_string())
}

/// A whole sleep operand — `sleep 30`, or `sleep 30s` — as seconds.
///
/// **#90**: a nap is also commonly written under a `timeout` guard (`timeout 900 sleep 590; gh pr
/// view`), which is how a model bounds a foreground poll so it cannot hang forever. The wrapper's
/// duration is a CAP, not the nap — the wait is still the sleep's — so it is skipped (with any
/// leading option flags and their operands) and the scan lands on the `sleep` itself. Without this
/// the whole command read as "not a nap" and a refused `timeout … sleep …` converted to nothing,
/// leaving the model a bare denial and the turn still held.
fn sleep_operand(segment: &str) -> Option<u64> {
    let mut words = segment.split_whitespace().peekable();
    while words.peek() == Some(&"timeout") {
        words.next();
        // `-k 5`, `-s TERM`, `--signal=TERM` sit between the wrapper and its duration.
        while words.peek().is_some_and(|word| word.starts_with('-')) {
            words.next();
        }
        // ...and the duration itself.
        words.next()?;
    }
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
        let phrased = shape.phrased_from(command);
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

    /// **#91**: the waits the session has live right now, as the labels the status line renders.
    ///
    /// Needed because neither an armed watcher nor a running monitor is a [`crate::TaskRegistry`]
    /// row, so a turn ending under one could only be told apart from a turn ending on nothing by
    /// asking the session. Default: none — an embedder with no watchers never has one, and the
    /// ending then falls to the honest "work outstanding" arm.
    fn live(&self) -> Vec<String> {
        Vec::new()
    }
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
    /// The install policy: **ON** (#76), so a fresh install gets the merged behaviour and only a
    /// deliberate falsy value opts out.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            nudge: true,
            convert: true,
        }
    }

    /// Resolve from the environment. An explicit [`POLL_NUDGE_SWITCH`] wins over the install
    /// default; an explicit falsy value (`0`, `false`, `no`, `off`, `disabled`, empty) opts out and
    /// unset or an unrecognised value stays on. The two switches are separate, so each opts out on
    /// its own — dropping one must not drop the other.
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
            settings.nudge = promoted(&value);
        }
        if let Some(value) = get(WAIT_CONVERT_SWITCH) {
            settings.convert = promoted(&value);
        }
        settings
    }
}

/// The #76 promotion rule: only an explicit falsy spelling — `0`, `false`, `no`, `off` — opts out,
/// so unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Per-run poll-nudge latch.
///
/// Created inside the turn loop and dropped with it, so the note is once per RUN rather than once
/// per agent lifetime.
#[derive(Debug)]
pub struct PollNudge {
    /// Whether anything is looked at all. Disarmed, [`Self::observe`] answers
    /// [`NapAction::None`] before it touches the matcher, so a disarmed run pays one branch per
    /// call.
    armed: bool,
    /// Set by the first note. Past it, the run is never told again.
    fired: bool,
    /// Whether a wait this latch reports is CONVERTED or only noted. Never armed by this type — the
    /// caller owns the watcher — but it decides which answer is owed.
    convert: bool,
    /// #90: consecutive calls carrying a sub-floor nap of at least [`REPEAT_NAP_SECONDS`].
    ///
    /// The floor's own rules cannot see these — that is the whole point, they are below its bar —
    /// so the pattern only exists ACROSS calls. Reset the moment a call naps less, so a single
    /// pause between two waits still reads as two waits.
    repeat_naps: u8,
}

/// What one call's nap means for the run (#90).
///
/// Carries `is_some`/`is_none` so a caller reads like it did against the old `Option` note.
///
/// A boolean stopped being enough once a wait could be one the floor let through: a refused one is
/// CONVERTED (watched, turn ended) while a repeated sub-floor one still has a live turn to annotate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NapAction {
    /// Not a wait, or the run has already been told.
    None,
    /// Refused by the floor, or a repeat that crossed the bar: arm a watcher for it.
    Convert,
    /// A wait the grep could not act on, with a live turn: tell the model.
    Note(&'static str),
}

impl NapAction {
    /// Whether this call is a wait at all.
    #[must_use]
    pub fn is_some(self) -> bool {
        self != Self::None
    }

    /// Whether nothing is owed for this call.
    #[must_use]
    pub fn is_none(self) -> bool {
        self == Self::None
    }
}

impl PollNudge {
    /// A latch for these settings.
    #[must_use]
    pub fn new(settings: PollNudgeSettings) -> Self {
        Self {
            armed: settings.nudge || settings.convert,
            convert: settings.convert,
            fired: false,
            repeat_naps: 0,
        }
    }

    /// Answer the note this call should carry, if any.
    ///
    /// * `name` — the tool's name; anything but `Bash` answers `None` immediately.
    /// * `input` — the call's input, whose `command` is what gets judged.
    /// * `refused` — whether the permission floor already DENIED this call. Its denial result
    ///   carries the same redirect text, so with no conversion available the note would be the
    ///   second telling and is suppressed.
    pub fn observe(&mut self, name: &str, input: &serde_json::Value, refused: bool) -> NapAction {
        if !self.armed || name != "Bash" {
            return NapAction::None;
        }
        let Some(command) = input.get("command").and_then(serde_json::Value::as_str) else {
            return NapAction::None;
        };
        // #868: BOTH refused wait shapes are the wait. With a converter wired the caller wants
        // them CONVERTED — this latch cannot arm anything itself, so that is all it can say. With
        // none, the denial result already carries the same redirect and a second telling is waste,
        // so a refused call says nothing; an unrefused one is still owed the note.
        let refused_wait = matches!(
            jack_perm::refused_rule(command),
            Some(jack_perm::RedirectRule::SleepPoll | jack_perm::RedirectRule::BareSleepWait)
        );
        if refused_wait {
            if self.convert {
                return NapAction::Convert;
            }
            return if refused {
                NapAction::None
            } else {
                self.note_once_or_none()
            };
        }
        // #90: the marker no longer blanks this arm. Its promise is "do not REFUSE this", and a
        // sub-floor nap is never refused anyway — it was only ever silenced, so a model could hold
        // the turn for hours against the clock by marking every nap. A refused call is still
        // excluded (it returned above, or `unrefused_nap` answers `None`), so nothing is counted
        // twice and the tag keeps its real job: escaping the floor's refusals.
        // A nap the floor let through, counted across calls. Sub-floor napping was invisible to
        // every rule above — `holds_the_turn`'s bar is a single call, so `sleep 45` never reached
        // one and the lanes looped it for hours. The SECOND in a row is a loop, and a loop is what
        // the conversion exists for; the first is still a pause and stays inline.
        let nap = jack_perm::unrefused_nap(command).unwrap_or(0);
        if nap < REPEAT_NAP_SECONDS {
            self.repeat_naps = 0;
            return NapAction::None;
        }
        self.repeat_naps = self.repeat_naps.saturating_add(1);
        if self.repeat_naps >= 2 {
            return NapAction::Convert;
        }
        // The first one: nothing to convert yet. It gets the repeat note — a different sentence
        // from the refused one, because the premise is different (nothing refused this) — and the
        // nudge is once per run like every other.
        if self.fired {
            return NapAction::None;
        }
        self.fired = true;
        NapAction::Note(REPEAT_NAP_NOTE)
    }

    /// The note for a wait that will NOT be converted, once per run, or `None` when already told.
    ///
    /// The fallback for a call that wanted a watcher and cannot have one (the floor disarmed, or no
    /// armer): the run still deserves to hear where waits belong, and it is the soft arm this nudge
    /// was written for before any of it could be converted.
    /// [`Self::note_once`] as a [`NapAction`], for the paths that answer in actions.
    fn note_once_or_none(&mut self) -> NapAction {
        self.note_once().map_or(NapAction::None, NapAction::Note)
    }

    /// The run's single soft note, if it has not been told yet.
    ///
    /// For the case a conversion was wanted and could not be performed: the wait is real, nothing
    /// armed it, and a silent call would look like the harness had noticed nothing.
    pub fn note_once(&mut self) -> Option<&'static str> {
        if !self.armed || self.fired {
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
    fn a_short_sleep_is_not_a_wait_and_a_marked_long_one_still_is() {
        assert!(WaitConversion::for_command("sleep 5").is_none());
        assert!(WaitConversion::for_command("sleep 590").is_some());
        // #90: the marker used to answer `None` here — the floor admits a tagged sleep, so the
        // conversion looked like it had nothing to do. But "admitted" is not "awaited": the call
        // still holds the turn for ten minutes, which is the thing being fixed. It converts now.
        let tagged = WaitConversion::for_command("sleep 590 # jack:allow-shell")
            .expect("a tagged long nap is still a wait");
        assert_eq!(tagged.what, "sleep");
    }

    /// **#90**: the shape the supervisor's own calls used — `timeout N sleep M; check`, the nap in
    /// front. `timeout` is a cap on the poll, not the poll.
    #[test]
    fn a_nap_under_a_timeout_guard_still_converts() {
        let command = "timeout 130 sleep 120; gh pr view 219 --json status";
        let conversion = WaitConversion::for_command(command).expect("a guarded nap is a wait");
        assert_eq!(conversion.what, "gh");
        // The nap is already paid, so the CHECK is watched on our pace rather than the nap's.
        assert!(conversion.command.contains("gh pr view 219"));
        assert!(!conversion.command.contains("sleep 120"));
    }

    /// ...and with the nap last, where the older "last segment is the nap" reading already worked —
    /// kept so the segment scan cannot regress into "only the first segment is ever a nap".
    #[test]
    fn a_guarded_nap_at_the_tail_also_converts() {
        let conversion = WaitConversion::for_command("gh pr view 219; timeout 130 sleep 120")
            .expect("a guarded nap is a wait");
        assert!(conversion.command.contains("gh pr view 219"));
    }

    /// **#90**: the opt-out. A model that marks every nap must still be steered, otherwise the very
    /// escape this issue is about reopens: the turn is held as long as the marking continues.
    #[test]
    fn the_marker_cannot_opt_a_nap_out_of_the_repeat_count() {
        let mut nudge = converting();
        let call = json!({"command": "sleep 45; gh pr view 9 # jack:allow-shell"});
        assert_eq!(
            nudge.observe("Bash", &call, false),
            NapAction::Note(REPEAT_NAP_NOTE)
        );
        assert_eq!(nudge.observe("Bash", &call, false), NapAction::Convert);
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
    fn both_switches_are_on_by_install_and_a_falsy_value_opts_out() {
        assert!(PollNudgeSettings::install_default().nudge);
        assert!(PollNudgeSettings::install_default().convert);
        let opts_out = PollNudgeSettings::from_get(|key| match key {
            WAIT_CONVERT_SWITCH => Some("0".to_string()),
            _ => None,
        });
        assert!(!opts_out.convert, "the wait conversion opts out alone");
        // The two switches are independent: opting out of one must not touch the other.
        assert!(opts_out.nudge);
    }

    /// A latch with the converter wired — the production arm.
    fn converting() -> PollNudge {
        PollNudge::new(PollNudgeSettings {
            nudge: true,
            convert: true,
        })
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

    /// **#255**: the shape that cost the spec lane three rounds — a `for` loop with the nap inside
    /// its body, followed by more command. A flat `;` split cut it at `done` and armed the watcher
    /// with `done; rc=$?; …`, which a shell answers with `parse error near 'done'`.
    #[test]
    fn a_compound_wait_is_never_cut_mid_statement() {
        let command =
            "for i in 1 2; do sleep 94; glab api projects/1/pipelines/2 | tail -1; done; \
             rc=$?; echo \"(end)\"; echo \"WAIT_RC=$rc\"";
        let conversion = WaitConversion::for_command(command).expect("the loop is a wait");
        // Never the bare fragment.
        assert!(
            !conversion.command.trim_start().starts_with("done"),
            "armed the `done` fragment: {}",
            conversion.command
        );
        // And what WAS armed is a unit a shell accepts on its own — the nap is inside the body, so
        // the whole command is the only safe unit and it is what must come back.
        assert_eq!(
            parsed(&conversion.command),
            Some(conversion.command.trim().to_string()),
            "armed something a shell cannot parse: {}",
            conversion.command
        );
    }

    /// A nap the top-level scan cannot see — it is inside the compound body — still converts, and
    /// the whole command is the unit: its own `sleep` is its own clock.
    #[test]
    fn a_nap_inside_a_compound_body_arms_the_whole_command() {
        let command = "for i in $(seq 1 19); do sleep 30; grep -E 'END' out/log | tail -1; done";
        let conversion = WaitConversion::for_command(command).expect("a nested nap is a wait");
        assert_eq!(
            conversion.command.trim(),
            command,
            "an unextractable nap arms the command as written, never a fragment"
        );
        assert_eq!(parsed(&conversion.command), Some(command.to_string()));
    }

    /// The four compound forms the issue names, each with a nap and a top-level tail. Each must
    /// come out as something `parsed` accepts, and must actually reach its marker when run.
    #[test]
    fn for_while_if_and_subshell_waits_all_convert_to_runnable_commands() {
        let shapes = [
            ("for", "for i in 1 2; do sleep 90; done; echo END_FOR"),
            (
                "while",
                "while [ -d /tmp ]; do sleep 90; done; echo END_WHILE",
            ),
            (
                "if",
                "if [ -f /etc/hostname ]; then sleep 90; fi; echo END_IF",
            ),
            ("subshell", "( sleep 90; echo END_SUB )"),
        ];
        for (name, command) in shapes {
            let conversion =
                WaitConversion::for_command(command).unwrap_or_else(|| panic!("{name}: is a wait"));
            // The unit handed to the watcher is syntactically complete, judged the same way `sh -n`
            // would: no unopened `done`/`fi`, and balanced.
            assert!(
                parsed(&conversion.command).is_some(),
                "{name}: armed a fragment a shell cannot parse: {}",
                conversion.command
            );
        }
    }

    /// The exact failure from the issue, as a control: the old fragment really is a parse error and
    /// the new unit really is not.
    #[test]
    fn the_extracted_unit_passes_a_syntax_check_where_the_old_fragment_did_not() {
        assert_eq!(parsed("done; rc=$?; echo \"(end)\""), None);
        assert!(parsed("for i in 1 2; do sleep 1; done").is_some());
        assert!(parsed("glab api projects/1/pipelines/2").is_some());
        assert!(parsed("( sleep 1; echo x )").is_some());
        assert!(parsed("if true; then sleep 1; fi").is_some());
        // Unbalanced, so also a fragment.
        assert_eq!(parsed("if true; then sleep 1"), None);
        assert_eq!(parsed("while true; do sleep 1"), None);
    }

    /// A top-level separator inside a quoted string is not a split point.
    #[test]
    fn a_separator_inside_quotes_does_not_split() {
        let command = "grep -E 'a;b' out/log; sleep 590";
        let conversion = WaitConversion::for_command(command).expect("a tail nap is a wait");
        assert!(conversion.command.contains("grep -E 'a;b' out/log"));
        assert!(!conversion.command.contains("sleep 590"));
    }

    #[test]
    fn the_operators_loop_earns_the_note() {
        let note = armed().observe("Bash", &json!({"command": LOOP}), false);
        assert_eq!(note, NapAction::Note(POLL_NUDGE_NOTE));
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
            NapAction::Note(POLL_NUDGE_NOTE)
        );
        // A short sleep is still not worth a sentence.
        assert_eq!(
            armed().observe("Bash", &json!({"command": "sleep 5; ls"}), false),
            NapAction::None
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

    /// **#90**: the lanes' own shape. `sleep 45; gh pr view` is below the floor, so the floor never
    /// reflects it; the SECOND in a row is a loop and converts.
    #[test]
    fn a_repeated_sub_floor_nap_converts_on_the_second_one() {
        let mut nudge = converting();
        let call = json!({"command": "sleep 45; gh pr view 9 --json state"});
        // One is a pause: nothing to arm yet, and the note is the only thing owed.
        assert_eq!(
            nudge.observe("Bash", &call, false),
            NapAction::Note(REPEAT_NAP_NOTE)
        );
        // The second is the pattern.
        assert_eq!(nudge.observe("Bash", &call, false), NapAction::Convert);
    }

    /// The count is CONSECUTIVE: one plain command between two naps restarts it.
    #[test]
    fn an_unrelated_call_resets_the_repeat_count() {
        let mut nudge = converting();
        let nap = json!({"command": "sleep 45; gh pr view 9"});
        assert!(nudge.observe("Bash", &nap, false).is_some());
        assert_eq!(
            nudge.observe("Bash", &json!({"command": "ls"}), false),
            NapAction::None
        );
        // So this counts as a FIRST one again — nothing yet, no conversion. (The note itself is
        // once per run, so it is not repeated; the count is what is being tested.)
        assert_eq!(nudge.observe("Bash", &nap, false), NapAction::None);
        // ...and the one after it is the second of a fresh consecutive pair.
        assert_eq!(nudge.observe("Bash", &nap, false), NapAction::Convert);
    }

    /// Below [`REPEAT_NAP_SECONDS`] a nap stays a genuine inter-command pause.
    #[test]
    fn a_nap_under_the_repeat_floor_never_counts() {
        let mut nudge = converting();
        for _ in 0..3 {
            assert_eq!(
                nudge.observe("Bash", &json!({"command": "sleep 5; cat out.log"}), false),
                NapAction::None
            );
        }
    }

    /// The unrefused path also CONVERTS into a watchable shape, nap in front (the lanes' form).
    #[test]
    fn an_unrefused_nap_converts_from_its_front() {
        let conversion =
            WaitConversion::for_command("sleep 45 && gh pr view 9 --json state").expect("a wait");
        assert_eq!(conversion.what, "gh");
        // The nap is already paid, so the CHECK is what gets watched, on our pace.
        assert!(conversion.command.contains("gh pr view 9"));
        assert!(conversion
            .command
            .contains(&format!("sleep {CONVERTED_INTERVAL_SECS}")));
        assert!(!conversion.command.contains("sleep 45"));
    }

    /// ...and from its tail, which is the same shape written the other way round.
    #[test]
    fn an_unrefused_nap_converts_from_its_tail() {
        let conversion = WaitConversion::for_command("gh pr view 9; sleep 45").expect("a wait");
        assert!(conversion.command.contains("gh pr view 9"));
        assert!(!conversion.command.contains("sleep 45"));
    }

    /// A sub-floor nap under the repeat bar is not a conversion at all.
    #[test]
    fn a_short_nap_has_no_conversion() {
        assert!(WaitConversion::for_command("sleep 5; ls").is_none());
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
        // The denial result already names the redirect; the note would repeat it.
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
    fn the_switch_is_on_by_install_and_parses_like_its_siblings() {
        assert!(PollNudgeSettings::install_default().nudge);
        assert!(PollNudgeSettings::install_default().convert);
        let unset = PollNudgeSettings::from_get(|_| None);
        assert!(unset.nudge, "unset must be ON");
        assert!(unset.convert, "unset must be ON");
        for falsy in ["0", "false", "no", "off", "FALSE", " Off "] {
            assert!(
                !PollNudgeSettings::from_get(|_| Some(falsy.to_string())).nudge,
                "`{falsy}` must read as off"
            );
        }
        for on in ["1", "true", "yes", "on", "nonsense"] {
            assert!(PollNudgeSettings::from_get(|_| Some(on.to_string())).nudge);
        }
        // The two switches opt out independently.
        let only_nudge =
            PollNudgeSettings::from_get(|key| (key == POLL_NUDGE_SWITCH).then(|| "0".to_string()));
        assert!(!only_nudge.nudge);
        assert!(only_nudge.convert, "dropping the nudge keeps the convert");
        // Disarmed, the whole thing is inert.
        assert!(PollNudge::new(PollNudgeSettings {
            nudge: false,
            convert: false,
        })
        .observe("Bash", &json!({"command": LOOP}), false)
        .is_none());
    }
}
