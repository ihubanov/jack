//! §11.5 **auto-dispatch** — the harness-side decision to hand a real request to a teammate.
//!
//! The harness never spawns programmatically. At turn start it decides whether the user's request
//! is work that belongs on a teammate, and if so it **arms** a directive injected into that turn's
//! system prompt; only the model — which read the conversation — can write a brief that stands on
//! its own (spec §11.5 :420).
//!
//! Two switches, deliberately separate (`#303`):
//!
//! * the **directive** (`JACK_AUTODISPATCH` = `off` | `always` | `judged`; default `always`) —
//!   what the model is told;
//! * the **enforcement gate** (`JACK_AUTODISPATCH_GATE=1`; default off) — what the harness refuses
//!   while the directive is armed and no hand-off has happened. The directive alone measured zero
//!   dispatches in ~13 h; the gate is the arm that makes hand-off a constraint. It is a counter,
//!   not a wall: after [`MAX_REFUSALS`] refusals it fails open and says so.
//!
//! Everything here is synchronous and fail-open. A judge that is unreachable leaves the directive
//! **armed** (spec :424) — an outage must not silently disable the feature.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};

/// Requests shorter than this are acknowledgements or steering, never work (spec :424).
pub const MIN_REQUEST_CHARS: usize = 25;
/// Spawn cap before `always` mode switches to "reuse an idle teammate" (spec :424).
pub const DEFAULT_WORKER_CAP: usize = 3;
/// The settable range for the worker cap (spec :424).
pub const MAX_WORKER_CAP: usize = 10;
/// A judged request is work at/above this probability (spec :422).
pub const JUDGE_BAR: f64 = 0.7;
/// Refusals before the gate fails open (spec :428).
pub const MAX_REFUSALS: usize = 3;
/// The judge check id for the work question.
pub const WORK_CHECK: &str = "real_work";

/// Which switch position the directive runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DispatchMode {
    /// No directive, no judge, no gate.
    Off,
    /// Hand every request to at least one teammate (spec's default).
    #[default]
    Always,
    /// Ask a yes/no judge first whether the request is real work.
    Judged,
}

impl DispatchMode {
    /// The trace spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Always => "always",
            Self::Judged => "judged",
        }
    }

    /// Parse the documented values; anything else is the default (`always`).
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" | "disabled" => Self::Off,
            "judged" | "judge" => Self::Judged,
            _ => Self::Always,
        }
    }
}

/// The plain (judge-free) part of the dispatch configuration. It lives in [`crate::AgentConfig`]
/// so it is cloned into children unchanged; the judge transport is armed separately on the agent
/// ([`crate::Agent::with_auto_dispatch_judge`]) because it is not `PartialEq`-comparable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSettings {
    /// The directive switch.
    pub mode: DispatchMode,
    /// The enforcement gate switch (spec :428; off by default).
    pub gate: bool,
    /// Spawn cap, clamped to `1..=MAX_WORKER_CAP`.
    pub worker_cap: usize,
    /// A headless run exits and kills its workers, so it never dispatches (spec :424).
    pub headless: bool,
    /// Plan mode is read-only reasoning, not execution (spec :424).
    pub plan_mode: bool,
}

impl Default for DispatchSettings {
    fn default() -> Self {
        Self {
            mode: DispatchMode::Always,
            gate: false,
            worker_cap: DEFAULT_WORKER_CAP,
            headless: false,
            plan_mode: false,
        }
    }
}

impl DispatchSettings {
    /// Resolve the switches from the environment.
    ///
    /// `JACK_AUTODISPATCH` selects the mode, `JACK_AUTODISPATCH_GATE` the enforcement gate, and
    /// `JACK_AUTODISPATCH_WORKERS` the cap. The headless and plan-mode skips are set by the caller
    /// that knows the run's shape — the harness cannot infer either one.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::default();
        if let Some(mode) = get("JACK_AUTODISPATCH") {
            settings.mode = DispatchMode::parse(&mode);
        }
        if let Some(gate) = get("JACK_AUTODISPATCH_GATE") {
            settings.gate = truthy(&gate);
        }
        if let Some(cap) = get("JACK_AUTODISPATCH_WORKERS") {
            if let Ok(cap) = cap.trim().parse::<usize>() {
                settings.worker_cap = cap.clamp(1, MAX_WORKER_CAP);
            }
        }
        settings
    }
}

/// The shape of the turn being judged. Pure input: every hard skip is decided here, so the
/// decision is testable without an agent or a network.
#[derive(Debug, Clone, Copy)]
pub struct DispatchTurn<'a> {
    /// The user's request text (the turn's last non-meta user message).
    pub text: &'a str,
    /// A machine-delivered turn — a peer/teammate message or a task notification. Never judged,
    /// never dispatched (spec :430): the single most dangerous input is a worker's own report.
    pub machine_delivered: bool,
    /// This agent **is** a teammate/worker; only the lead dispatches (spec :424).
    pub is_worker: bool,
    /// Teammates already live, for the cap rule.
    pub workers: usize,
}

/// Why the turn did or did not arm the directive. The spelling is what the trace line carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchReason {
    /// The switch is off.
    Disabled,
    /// Inside a worker loop.
    WorkerLoop,
    /// Headless: workers would die with the process.
    Headless,
    /// Plan mode.
    PlanMode,
    /// A machine-delivered turn (peer message, task notification).
    MachineTurn,
    /// A slash command.
    Slash,
    /// A pure acknowledgement or steering message.
    Ack,
    /// Under 25 characters.
    Short,
    /// The request already asks for a team.
    AsksTeam,
    /// `always` mode, no exemption.
    Always,
    /// The judge said real work.
    Judged,
    /// The judge was unreachable — fail open, stay armed.
    JudgeUnavailable,
    /// The judge said this is not real work.
    JudgeNo,
}

impl DispatchReason {
    /// The trace spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::WorkerLoop => "worker-loop",
            Self::Headless => "headless",
            Self::PlanMode => "plan-mode",
            Self::MachineTurn => "machine-turn",
            Self::Slash => "slash",
            Self::Ack => "ack",
            Self::Short => "short",
            Self::AsksTeam => "asks-team",
            Self::Always => "always",
            Self::Judged => "judged",
            Self::JudgeUnavailable => "judge-unavailable",
            Self::JudgeNo => "judge-no",
        }
    }
}

/// The turn-start verdict.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DispatchDecision {
    /// Whether the directive should be armed for this turn.
    pub dispatch: bool,
    /// The mode the decision ran under.
    pub mode: DispatchMode,
    /// The judge's `p_yes`, when a judge was asked.
    pub score: Option<f64>,
    /// Why.
    pub reason: DispatchReason,
    /// `always` mode already has the configured number of live teammates: the directive asks for
    /// an idle teammate instead of a new spawn (spec :424).
    pub at_cap: bool,
}

impl DispatchDecision {
    fn skip(mode: DispatchMode, reason: DispatchReason) -> Self {
        Self {
            dispatch: false,
            mode,
            score: None,
            reason,
            at_cap: false,
        }
    }

    fn arm(mode: DispatchMode, score: Option<f64>, reason: DispatchReason) -> Self {
        Self {
            dispatch: true,
            mode,
            score,
            reason,
            at_cap: false,
        }
    }
}

/// Decide whether this turn hands off (spec §11.5 turn-start sequence, :424).
///
/// Order matters: every hard skip is checked **before** a judge call, so a plan-mode turn or a
/// worker's report never costs a judgement. `judge` is consulted only by `judged` mode and by a
/// "do it here" phrase in `always` mode.
#[must_use]
pub fn decide(
    settings: &DispatchSettings,
    turn: &DispatchTurn<'_>,
    judge: Option<&dyn JudgeTransport>,
) -> DispatchDecision {
    let mode = settings.mode;
    if mode == DispatchMode::Off {
        return DispatchDecision::skip(mode, DispatchReason::Disabled);
    }
    if turn.is_worker {
        return DispatchDecision::skip(mode, DispatchReason::WorkerLoop);
    }
    if settings.headless {
        return DispatchDecision::skip(mode, DispatchReason::Headless);
    }
    if settings.plan_mode {
        return DispatchDecision::skip(mode, DispatchReason::PlanMode);
    }
    if turn.machine_delivered {
        return DispatchDecision::skip(mode, DispatchReason::MachineTurn);
    }
    let text = turn.text.trim();
    if text.starts_with('/') {
        return DispatchDecision::skip(mode, DispatchReason::Slash);
    }
    if is_ack(text) {
        return DispatchDecision::skip(mode, DispatchReason::Ack);
    }
    if text.chars().count() < MIN_REQUEST_CHARS {
        return DispatchDecision::skip(mode, DispatchReason::Short);
    }
    if asks_for_team(text) {
        return DispatchDecision::skip(mode, DispatchReason::AsksTeam);
    }

    match mode {
        DispatchMode::Off => unreachable!("handled above"),
        DispatchMode::Always => {
            // At the cap, "always" switches from spawning to reusing an idle teammate.
            let at_cap = turn.workers >= settings.worker_cap.clamp(1, MAX_WORKER_CAP);
            if do_it_here(text) {
                // A "do it here" phrase buys ONE judge call; it does not exempt the turn.
                // A null verdict keeps dispatch armed — an outage must not disable the feature.
                return match ask_judge(judge, text) {
                    Some(score) if score < JUDGE_BAR => {
                        DispatchDecision::skip(mode, DispatchReason::JudgeNo).with_score(score)
                    }
                    Some(score) => DispatchDecision::arm(mode, Some(score), DispatchReason::Always)
                        .with_at_cap(at_cap),
                    None => DispatchDecision::arm(mode, None, DispatchReason::JudgeUnavailable)
                        .with_at_cap(at_cap),
                };
            }
            DispatchDecision::arm(mode, None, DispatchReason::Always).with_at_cap(at_cap)
        }
        DispatchMode::Judged => match ask_judge(judge, text) {
            Some(score) if score >= JUDGE_BAR => {
                DispatchDecision::arm(mode, Some(score), DispatchReason::Judged)
            }
            Some(score) => DispatchDecision::skip(mode, DispatchReason::JudgeNo).with_score(score),
            None => DispatchDecision::arm(mode, None, DispatchReason::JudgeUnavailable),
        },
    }
}

impl DispatchDecision {
    fn with_score(mut self, score: f64) -> Self {
        self.score = Some(score);
        self
    }

    fn with_at_cap(mut self, at_cap: bool) -> Self {
        self.at_cap = at_cap;
        self
    }
}

/// Ask the shared judge transport the one work question. `None` means the judgement did not
/// happen (unreachable, non-2xx, timeout, unreadable shape).
fn ask_judge(judge: Option<&dyn JudgeTransport>, request: &str) -> Option<f64> {
    let judge = judge?;
    let mut checks = BTreeMap::new();
    checks.insert(
        WORK_CHECK.to_string(),
        YesNoCheck::new(
            "Is this request real work that should be handed to a teammate?",
            "asks for something to be built, changed, investigated, or fixed — in the codebase, \
             on this machine, or in a connected system",
            "a question that only needs an answer in this conversation, a greeting, or a \
             restatement/acknowledgement — even when phrased as a question or when it uses the \
             words team, swarm, parallel, or delegate",
        ),
    );
    let context = serde_json::json!({ "request": request });
    judge
        .judge(&context, &checks, None::<Effort>, 5_000)
        .and_then(|mut verdicts| verdicts.remove(WORK_CHECK))
}

/// Whether the text is a pure acknowledgement or steering message (spec :424).
#[must_use]
pub fn is_ack(text: &str) -> bool {
    let normalized = text
        .trim()
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "ok" | "okay"
            | "k"
            | "yes"
            | "y"
            | "yeah"
            | "no"
            | "n"
            | "nope"
            | "thanks"
            | "thank you"
            | "ty"
            | "continue"
            | "go on"
            | "go ahead"
            | "proceed"
            | "keep going"
            | "carry on"
            | "stop"
            | "wait"
            | "hold"
            | "hold on"
            | "do it"
            | "do that"
            | "sounds good"
            | "looks good"
            | "great"
            | "nice"
            | "perfect"
            | "got it"
            | "understood"
            | "yes please"
            | "no thanks"
            | "please do"
            | "why"
            | "what"
    )
}

/// Whether the request already asks for a team (spec :424). Whole words only, so "teamwork" in a
/// sentence about something else is not a match.
#[must_use]
pub fn asks_for_team(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "team",
        "teams",
        "swarm",
        "swarms",
        "parallel",
        "parallelize",
        "delegate",
        "delegation",
        "fanout",
        "teammate",
        "teammates",
        "subagent",
        "subagents",
        "sub-agent",
        "sub-agents",
    ];
    words(text).any(|word| WORDS.contains(&word.as_str()))
}

/// Whether the user asked for the work to stay local. Such a turn still buys one judge call
/// (spec :424) — the model's phrasing is not the decision.
#[must_use]
pub fn do_it_here(text: &str) -> bool {
    const PHRASES: &[&str] = &[
        "do it here",
        "handle it here",
        "do it yourself",
        "do this yourself",
        "do it directly",
        "work on it directly",
        "don't delegate",
        "dont delegate",
        "don't spawn",
        "dont spawn",
        "no subagents",
        "no sub-agent",
        "no teammates",
        "without a team",
    ];
    let lower = text.to_ascii_lowercase();
    PHRASES.iter().any(|phrase| lower.contains(phrase))
}

/// Split into lowercase alphanumeric words, treating every non-alphanumeric as a separator.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '-'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Whether a user turn was delivered by a machine rather than typed by the user (spec :430).
///
/// Machine frames are recognised by their opening tag. This is intentionally a **prefix** test:
/// the dangerous case is a worker report delivered as a fresh user turn, and every such record
/// starts with its envelope.
#[must_use]
pub fn is_machine_delivered(text: &str) -> bool {
    let head = text.trim_start();
    [
        "<peer-message",
        "<cross-session-message",
        "<task-notification",
        "<teammate-message",
        "<agent-report",
        "<background-report",
    ]
    .iter()
    .any(|marker| head.starts_with(marker))
}

/// The directive injected into the armed turn's system prompt (spec :426).
///
/// [`DispatchDecision::at_cap`] says the spawn cap is already reached, so the first bullet asks
/// for an idle teammate instead of a new one.
#[must_use]
pub fn directive(settings: &DispatchSettings, decision: &DispatchDecision) -> Option<String> {
    if !decision.dispatch {
        return None;
    }
    let cap = settings.worker_cap.clamp(1, MAX_WORKER_CAP);
    // At the cap the directive asks for an idle teammate instead of a new spawn (spec :424).
    let first = if decision.at_cap {
        format!(
            "- The teammate cap ({cap}) is reached: message an idle teammate with the SendMessage \
             tool instead of spawning a new one."
        )
    } else {
        format!(
            "- Spawn 1..{cap} teammates (one per separable piece) with the Agent tool. If a \
             teammate is already idle, message it instead of spawning past the cap of {cap}."
        )
    };
    let gate = if settings.gate {
        "\n- While this directive is armed, tools that do the work here — reads, searches, shell, \
         edits — are REFUSED. Delegation, board, memory, and to-do tools stay open."
    } else {
        ""
    };
    Some(format!(
        "# Auto-dispatch armed\n\
         This request is work. Hand it off — do NOT start it yourself.\n\
         {first}\n\
         - Do not investigate first. Write a brief that stands on its own: the goal, the paths, \
         and the check that proves it done. A worker inherits none of this conversation.\n\
         - Tell each teammate to verify its own work and to state how it verified.\n\
         - Put one board entry per teammate, and paste that entry's id into the teammate's brief.\n\
         - Then tell the user in one line who is doing what, and END THE TURN. Do not start, \
         verify, wait, or re-verify the work.{gate}"
    ))
}

/// Whether a tool call is a **hand-off** — using it stands the directive down permanently.
#[must_use]
pub fn is_handoff_tool(name: &str) -> bool {
    matches!(name, "Agent" | "SendMessage" | "Task")
}

/// Whether a tool call constitutes "doing it here" (spec :428). **Investigation is the work**, so
/// reads and searches are refused alongside edits and shell. Unknown tools are allowed: the gate
/// refuses the known doing-it-here set rather than turning into a universal deny.
#[must_use]
pub fn is_doing_it_here(name: &str) -> bool {
    matches!(
        name,
        "Read"
            | "Write"
            | "Edit"
            | "MultiEdit"
            | "NotebookEdit"
            | "NotebookRead"
            | "Bash"
            | "BashOutput"
            | "KillShell"
            | "KillBash"
            | "Grep"
            | "Glob"
            | "DeepExplore"
            | "WebFetch"
            | "WebSearch"
    ) || name.starts_with("mcp__rea__")
        || name.starts_with("mcp__appium-mcp__")
        || name.starts_with("mcp__plugin_squire_squire__")
        || name.starts_with("mcp__claude-code-explorer__")
}

/// The harness's own refusal reason, in plain language the model can act on.
#[must_use]
pub fn refusal_reason(count: usize) -> String {
    format!(
        "auto-dispatch is armed for this turn, so this tool was refused ({count} of \
         {MAX_REFUSALS}): investigation and edits ARE the work you were asked to hand off. \
         Delegate now with the Agent tool (or message an idle teammate), then end your turn. \
         Board, memory, and to-do tools remain available."
    )
}

/// The plain-language notice after the gate fails open (spec :428).
#[must_use]
pub fn fail_open_notice() -> String {
    format!(
        "auto-dispatch: refused {MAX_REFUSALS} local tool calls, so it is standing down and \
         letting this turn work locally. No teammate was spawned."
    )
}

/// Per-turn mutable dispatch state. Lives on the [`crate::Agent`] so the directive can be
/// re-injected into every model call of the turn (the amendment: not one-shot) without rebuilding
/// the agent.
#[derive(Debug, Default)]
pub struct DispatchState {
    armed: AtomicBool,
    handed_off: AtomicBool,
    refusals: AtomicUsize,
    directive: Mutex<Option<String>>,
    mode: Mutex<Option<String>>,
    score: Mutex<Option<f64>>,
}

impl DispatchState {
    /// Set-or-clear at turn start: the previous turn's directive never leaks forward.
    pub fn reset(&self) {
        self.armed.store(false, Ordering::SeqCst);
        self.handed_off.store(false, Ordering::SeqCst);
        self.refusals.store(0, Ordering::SeqCst);
        *self.directive.lock().unwrap() = None;
        *self.mode.lock().unwrap() = None;
        *self.score.lock().unwrap() = None;
    }

    /// Arm the directive for this turn.
    pub fn arm(&self, mode: &str, score: Option<f64>, directive: Option<String>) {
        *self.directive.lock().unwrap() = directive;
        *self.mode.lock().unwrap() = Some(mode.to_string());
        *self.score.lock().unwrap() = score;
        self.armed.store(true, Ordering::SeqCst);
    }

    /// A hand-off happened: stand down **permanently** for the rest of the turn.
    pub fn stand_down(&self) {
        self.handed_off.store(true, Ordering::SeqCst);
        self.armed.store(false, Ordering::SeqCst);
        *self.directive.lock().unwrap() = None;
    }

    /// After [`MAX_REFUSALS`]: let the local work happen, directive gone.
    pub fn fail_open(&self) {
        self.armed.store(false, Ordering::SeqCst);
        *self.directive.lock().unwrap() = None;
    }

    /// Whether the directive is currently injected.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Whether a hand-off happened this turn.
    #[must_use]
    pub fn handed_off(&self) -> bool {
        self.handed_off.load(Ordering::SeqCst)
    }

    /// The directive to append to the system prompt, if armed.
    #[must_use]
    pub fn directive(&self) -> Option<String> {
        self.directive.lock().unwrap().clone()
    }

    /// Count one refusal; returns the running total.
    pub fn note_refusal(&self) -> usize {
        self.refusals.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Refusals so far this turn.
    #[must_use]
    pub fn refusals(&self) -> usize {
        self.refusals.load(Ordering::SeqCst)
    }

    /// The armed mode's trace spelling.
    #[must_use]
    pub fn mode(&self) -> Option<String> {
        self.mode.lock().unwrap().clone()
    }

    /// The judge's score, when one was asked.
    #[must_use]
    pub fn score(&self) -> Option<f64> {
        *self.score.lock().unwrap()
    }
}

/// Should this tool call be refused right now? `Some(reason)` = refuse; `None` = execute.
///
/// The gate is inert unless it is enabled and the directive is armed. A hand-off tool is never
/// refused; once the refusal budget is spent the gate is already failed open and every call runs.
#[must_use]
pub fn tool_is_refused(state: &DispatchState, gate: bool, name: &str) -> Option<String> {
    if !gate || !state.is_armed() || is_handoff_tool(name) || !is_doing_it_here(name) {
        return None;
    }
    if state.refusals() >= MAX_REFUSALS {
        return None;
    }
    Some(refusal_reason(state.refusals() + 1))
}

fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeJudge(Option<f64>);

    impl JudgeTransport for FakeJudge {
        fn judge(
            &self,
            _context: &serde_json::Value,
            _checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.0
                .map(|score| BTreeMap::from([(WORK_CHECK.to_string(), score)]))
        }
    }

    fn turn(text: &str) -> DispatchTurn<'_> {
        DispatchTurn {
            text,
            machine_delivered: false,
            is_worker: false,
            workers: 0,
        }
    }

    fn settings(mode: DispatchMode) -> DispatchSettings {
        DispatchSettings {
            mode,
            ..DispatchSettings::default()
        }
    }

    #[test]
    fn short_ack_and_slash_are_never_dispatched() {
        let s = settings(DispatchMode::Always);
        assert_eq!(
            decide(&s, &turn("/commit"), None).reason,
            DispatchReason::Slash
        );
        assert_eq!(
            decide(&s, &turn("thanks"), None).reason,
            DispatchReason::Ack
        );
        assert_eq!(
            decide(&s, &turn("look at the"), None).reason,
            DispatchReason::Short
        );
        assert_eq!(
            decide(&s, &turn("spawn a team to fix the build"), None).reason,
            DispatchReason::AsksTeam
        );
    }

    #[test]
    fn hard_skips_precede_the_judge() {
        let s = settings(DispatchMode::Judged);
        let judged = FakeJudge(Some(0.99));
        let mut t = turn("refactor the session store and run the tests");
        t.is_worker = true;
        assert_eq!(
            decide(&s, &t, Some(&judged)).reason,
            DispatchReason::WorkerLoop
        );
        let mut t = turn("refactor the session store and run the tests");
        t.machine_delivered = true;
        assert_eq!(
            decide(&s, &t, Some(&judged)).reason,
            DispatchReason::MachineTurn
        );
        assert_eq!(
            decide(
                &DispatchSettings {
                    headless: true,
                    ..s.clone()
                },
                &turn("refactor the session store and run the tests"),
                Some(&judged)
            )
            .reason,
            DispatchReason::Headless
        );
        assert_eq!(
            decide(
                &DispatchSettings {
                    plan_mode: true,
                    ..s.clone()
                },
                &turn("refactor the session store and run the tests"),
                Some(&judged)
            )
            .reason,
            DispatchReason::PlanMode
        );
    }

    #[test]
    fn judged_mode_uses_the_bar_and_fails_open() {
        let s = settings(DispatchMode::Judged);
        let text = "refactor the session store and run the tests";
        let yes = decide(&s, &turn(text), Some(&FakeJudge(Some(0.9))));
        assert!(yes.dispatch);
        assert_eq!(yes.score, Some(0.9));
        let no = decide(&s, &turn(text), Some(&FakeJudge(Some(0.2))));
        assert!(!no.dispatch);
        assert_eq!(no.reason, DispatchReason::JudgeNo);
        // Unreachable judge: stay armed.
        let outage = decide(&s, &turn(text), Some(&FakeJudge(None)));
        assert!(outage.dispatch);
        assert_eq!(outage.reason, DispatchReason::JudgeUnavailable);
    }

    #[test]
    fn do_it_here_buys_one_judge_call() {
        let s = settings(DispatchMode::Always);
        let text = "please do it here and fix the failing pty test yourself";
        assert!(do_it_here(text));
        assert!(decide(&s, &turn(text), Some(&FakeJudge(Some(0.9)))).dispatch);
        assert!(!decide(&s, &turn(text), Some(&FakeJudge(Some(0.1)))).dispatch);
        // A null verdict keeps dispatch armed.
        assert!(decide(&s, &turn(text), Some(&FakeJudge(None))).dispatch);
    }

    #[test]
    fn directive_names_handoff_and_never_reads_first() {
        let s = DispatchSettings {
            gate: true,
            ..DispatchSettings::default()
        };
        let d = directive(
            &s,
            &decide(&s, &turn("refactor the session store and run tests"), None),
        )
        .expect("armed");
        assert!(d.contains("Hand it off"));
        assert!(d.contains("Do not investigate first"));
        assert!(d.contains("agent tools are open") || d.contains("stay open"));
        assert!(d.contains("REFUSED"));
    }

    #[test]
    fn the_spawn_cap_switches_the_directive_to_reuse() {
        let s = settings(DispatchMode::Always);
        let mut capped = turn("refactor the session store and run the tests");
        capped.workers = DEFAULT_WORKER_CAP;
        let decision = decide(&s, &capped, None);
        assert!(decision.dispatch);
        assert!(decision.at_cap);
        let text = directive(&s, &decision).expect("armed");
        assert!(text.contains("cap (3) is reached"), "{text}");
        assert!(text.contains("message an idle teammate"), "{text}");

        // One below the cap still asks for a spawn: the switch is the count, not the mode.
        let mut below = turn("refactor the session store and run the tests");
        below.workers = DEFAULT_WORKER_CAP - 1;
        let decision = decide(&s, &below, None);
        assert!(!decision.at_cap);
        assert!(directive(&s, &decision).unwrap().contains("Spawn 1..3"));
    }

    #[test]
    fn gate_refuses_reading_but_not_delegation_and_fails_open() {
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));
        assert!(tool_is_refused(&state, true, "Read").is_some());
        assert!(tool_is_refused(&state, true, "Grep").is_some());
        assert!(tool_is_refused(&state, true, "Agent").is_none());
        assert!(tool_is_refused(&state, true, "SendMessage").is_none());
        assert!(tool_is_refused(&state, true, "TaskCreate").is_none());
        assert!(tool_is_refused(&state, true, "remember_fact").is_none());
        assert!(tool_is_refused(&state, true, "some_future_tool").is_none());
        assert!(tool_is_refused(&state, false, "Read").is_none());
        assert!(tool_is_refused(&DispatchState::default(), true, "Read").is_none());

        for _ in 0..MAX_REFUSALS {
            assert!(tool_is_refused(&state, true, "Read").is_some());
            state.note_refusal();
        }
        // Budget spent: the next call executes (fail open) and the directive is not armed.
        assert!(tool_is_refused(&state, true, "Read").is_none());
        state.fail_open();
        assert!(!state.is_armed());
        assert!(state.directive().is_none());
    }

    #[test]
    fn handoff_stands_down_permanently_and_reset_clears() {
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));
        state.stand_down();
        assert!(!state.is_armed());
        assert!(state.handed_off());
        assert!(state.directive().is_none());
        assert!(tool_is_refused(&state, true, "Read").is_none());
        state.reset();
        assert!(!state.handed_off());
    }

    #[test]
    fn machine_frames_are_recognised_by_envelope() {
        assert!(is_machine_delivered(
            "<peer-message from=\"x\" identity=\"unverified\">\nfix the build\n</peer-message>"
        ));
        assert!(is_machine_delivered(
            "<task-notification>done</task-notification>"
        ));
        assert!(!is_machine_delivered("fix the build, it is failing"));
    }

    #[test]
    fn env_parsing_is_injected_and_clamped() {
        let s = DispatchSettings::from_get(|key| match key {
            "JACK_AUTODISPATCH" => Some("judged".into()),
            "JACK_AUTODISPATCH_GATE" => Some("1".into()),
            "JACK_AUTODISPATCH_WORKERS" => Some("99".into()),
            _ => None,
        });
        assert_eq!(s.mode, DispatchMode::Judged);
        assert!(s.gate);
        assert_eq!(s.worker_cap, MAX_WORKER_CAP);
        let off = DispatchSettings::from_get(|key| {
            (key == "JACK_AUTODISPATCH").then(|| "off".to_string())
        });
        assert_eq!(off.mode, DispatchMode::Off);
    }
}
