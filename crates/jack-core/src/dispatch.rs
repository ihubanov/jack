//! §11.5 **auto-dispatch** — Jack's own decision to hand a real request to a teammate.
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
//! #390: the gate also resolves from the trial **settings file** (`autoDispatchGate`), so a
//! deployment that writes its trial config does not depend on every launcher exporting the env
//! var; explicit settings outrank the environment ([`DispatchSettings::resolve`]). And the
//! directive, plus a retarget refusal on a generic `Agent` call with a read-only brief, names the
//! **specialist**: `Explore` for read-only investigation, `Plan` for multi-step implementation
//! ([`classify_specialist`]). The type is the harness's choice, because leaving it to the model
//! measured `general-purpose` 4 of 4 for read-only investigation.
//!
//! Everything here is synchronous and fail-open. A judge that is unreachable leaves the directive
//! **armed** (spec :424) — an outage must not silently disable the feature.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};

use crate::MutexExt;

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
/// The delegation tool whose `subagent_type` the specialist rule reads (#390).
pub const AGENT_TOOL_NAME: &str = "Agent";

/// The specialist a hand-off should name (#390).
///
/// The model chooses `subagent_type` when the directive does not, and the measured run chose
/// `general-purpose` 4 of 4 for read-only investigation. The harness now names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Specialist {
    /// Read-only investigation: find/where/how/investigate/measure/audit/check.
    #[default]
    Explore,
    /// Multi-step implementation: implement/add/fix/refactor/build.
    Plan,
}

impl Specialist {
    /// The `subagent_type` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explore => "Explore",
            Self::Plan => "Plan",
        }
    }
}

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

    /// Resolve the switches with the trial **settings file** able to pin the gate (#390).
    ///
    /// `settings_gate` is the resolved `autoDispatchGate` value from the settings layers (CLI
    /// side); `None` means no layer names it. Precedence for this switch: **explicit settings >
    /// environment > default (`false`)**. The library default stays off (spec §11.5); a trial
    /// deployment opts in by its config file, and does not depend on every launcher exporting
    /// `JACK_AUTODISPATCH_GATE` — the measured run had the gate unreachable for exactly that
    /// reason. Mode and cap keep the env/default resolution.
    #[must_use]
    pub fn resolve(settings_gate: Option<bool>, get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::from_get(get);
        if let Some(gate) = settings_gate {
            settings.gate = gate;
        }
        settings
    }
}

/// Infer the specialist a hand-off should name, from the request text (#390).
///
/// Deterministic and synchronous: no judge call, no second model call.
///
/// The classifier used to scan for the **first** matching verb and fall back to
/// [`Specialist::Explore`] when none matched. On `a310ae9d` that handed a real supervisor brief —
/// "… Next: gap 2 from your ranked list on #295, again one MR with a snapshot gate." — to Explore,
/// a read-only specialist that can neither edit nor push. Three rules now keep an implementation
/// brief off Explore:
///
/// 1. a request for an implementation **deliverable** (`one MR`, `merge request`, `commit`,
///    `push`, `snapshot gate`, …) is [`Specialist::Plan`] even when the brief names no verb;
/// 2. an **ordered** implementation verb — the bare stem or its `-ing` form — is Plan even when a
///    read verb comes first, so "check the code and fix it" is not exploration;
/// 3. otherwise the first matching verb decides, as before: "find where X is implemented" is
///    read-only because `implemented` is the passive form, not an order.
///
/// No verb and no deliverable still fails open to Explore, the non-destructive specialist: a
/// wrongly explored read costs a report, a wrongly planned edit can change the tree.
#[must_use]
pub fn classify_specialist(text: &str) -> Specialist {
    const IMPLEMENTATION: &[&str] = &["implement", "add", "fix", "refactor", "build"];
    const READ_ONLY: &[&str] = &[
        "find",
        "where",
        "how",
        "investigate",
        "measure",
        "audit",
        "check",
    ];
    let text_words: Vec<String> = words(text).collect();
    // #390 follow-up: the reproduced brief asked for the deliverable ("one MR with a snapshot
    // gate") and named no verb at all, so verb order alone could never reach Plan.
    if asks_for_deliverable(&text_words) {
        return Specialist::Plan;
    }
    // An imperative implementation verb outranks a read verb wherever it appears. The inflected
    // forms stay in the ordered scan below, so a descriptive "…is implemented" does not flip a
    // "find where" brief.
    if text_words
        .iter()
        .any(|word| ordered_verb_matches(word, IMPLEMENTATION))
    {
        return Specialist::Plan;
    }
    for word in &text_words {
        if verb_matches(word, IMPLEMENTATION) {
            return Specialist::Plan;
        }
        if verb_matches(word, READ_ONLY) {
            return Specialist::Explore;
        }
    }
    Specialist::Explore
}

/// Whether the brief asks for an implementation **deliverable**, which is an implementation brief
/// even when no verb names it (#390 follow-up: "one MR with a snapshot gate").
fn asks_for_deliverable(text_words: &[String]) -> bool {
    const WORDS: &[&str] = &[
        "mr", "commit", "push", "branch", "rebase", "patch", "by-jack",
    ];
    const PHRASES: &[&[&str]] = &[&["merge", "request"], &["snapshot", "gate"]];
    if text_words.iter().any(|word| WORDS.contains(&word.as_str())) {
        return true;
    }
    PHRASES.iter().any(|phrase| {
        text_words.windows(phrase.len()).any(|window| {
            window
                .iter()
                .zip(*phrase)
                .all(|(word, stem)| word.as_str() == *stem)
        })
    })
}

/// Whether `word` is an **ordered** implementation verb: the bare stem ("fix it") or its `-ing`
/// form ("fixing the pty test"). The inflections are left to [`verb_matches`], so a passive
/// "implemented" cannot outrank the read verb that a "find where …" brief actually asks for.
pub(crate) fn ordered_verb_matches(word: &str, stems: &[&str]) -> bool {
    stems
        .iter()
        .any(|stem| word == *stem || word.strip_prefix(*stem).is_some_and(|rest| rest == "ing"))
}

/// Whether `word` is `stem` or a common inflection of it (`-s`, `-es`, `-ed`, `-ing`, `-d`).
fn verb_matches(word: &str, stems: &[&str]) -> bool {
    stems.iter().any(|stem| {
        word == *stem
            || word
                .strip_prefix(*stem)
                .is_some_and(|rest| matches!(rest, "s" | "es" | "ed" | "ing" | "d"))
    })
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
    /// The user's own message explicitly told Jack to do it personally (`#383`). The user's
    /// instruction outranks the harness directive, so the turn is never armed.
    SelfDoing,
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
            Self::SelfDoing => "self-doing",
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
    /// The specialist the directive names and a generic `Agent` call is retargeted to (#390).
    pub specialist: Specialist,
}

impl DispatchDecision {
    fn skip(mode: DispatchMode, reason: DispatchReason) -> Self {
        Self {
            dispatch: false,
            mode,
            score: None,
            reason,
            at_cap: false,
            specialist: Specialist::Explore,
        }
    }

    fn arm(mode: DispatchMode, score: Option<f64>, reason: DispatchReason) -> Self {
        Self {
            dispatch: true,
            mode,
            score,
            reason,
            at_cap: false,
            specialist: Specialist::Explore,
        }
    }

    fn with_specialist(mut self, specialist: Specialist) -> Self {
        self.specialist = specialist;
        self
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
    // #383: the person who asked for the work outranks the harness. An explicit "do it yourself"
    // is a hard skip in every mode, before any judge call — there is nothing to classify once the
    // user has named Jack as the doer.
    if explicit_self_doing(text) {
        return DispatchDecision::skip(mode, DispatchReason::SelfDoing);
    }

    let decision = match mode {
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
    };
    // #390: the specialist is a pure function of the request text; it rides the decision so the
    // directive and the retarget refusal name the same type.
    decision.with_specialist(classify_specialist(text))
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

/// Whether the turn is a **status question** — a read of current state, not a piece of work
/// (#837).
///
/// The measured defect: "Where are we now?" in a long session was split into a four-subtask graph
/// and took 22 minutes, when the operator wanted an answer from the conversation in seconds. A
/// status question is answered by reading, so it must not buy a planner split, a worker pool, or a
/// graph.
///
/// Two directions, both deliberate:
///
/// - **Whole-word, lowercased, and anchored on the status noun or the question shape.** A bare
///   "where" or "how" matches half of all requests, so every arm below names something that can
///   only be about progress: a status noun (`status`, `progress`, `state`) or an interrogative
///   *about the run* (`where are we`, `what happened`, `how far`).
/// - **A work verb still wins.** "Where are we on the flaky test — fix it" is work; the caller
///   checks this AFTER the explicit self-doing and team arms, and [`STATUS_WORK_WORDS`] refuses the
///   asks a reader would expect to change something.
#[must_use]
pub fn is_status_question(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim();
    if trimmed.is_empty() {
        return false;
    }
    // A slash command is its own thing, and a greeting is `is_ack`'s.
    if trimmed.starts_with('/') {
        return false;
    }
    // "where are we now", "what happened while I was out", "how far did it get", "any progress"
    const SHAPES: &[&str] = &[
        "where are we",
        "where is this",
        "where did we",
        "where do we stand",
        "what happened",
        "whats happening",
        "what's happening",
        "what is happening",
        "how far",
        "how is it going",
        "how's it going",
        "how are we",
        "status check",
        "any update",
        "any progress",
        "what is the status",
        "what's the status",
        "whats the status",
        "current status",
    ];
    if SHAPES.iter().any(|shape| trimmed.contains(shape)) {
        return !has_work_verb(trimmed);
    }
    // A status noun on its own is enough when the turn is shaped like a question — otherwise
    // "update the status command" (work) would match its own noun.
    const NOUNS: &[&str] = &["status", "progress", "state", "update"];
    if !NOUNS.iter().any(|noun| words(trimmed).any(|w| w == *noun)) {
        return false;
    }
    let asks = trimmed.ends_with('?')
        || trimmed.split_whitespace().next().is_some_and(|first| {
            matches!(
                first.trim_end_matches(|c: char| !c.is_alphanumeric()),
                "where" | "what" | "how" | "when" | "any" | "is" | "are" | "did" | "does"
            )
        });
    asks && !has_work_verb(trimmed)
}

/// The verbs that make a status-shaped turn **work** rather than a read (#837): a reader saying
/// "status" but asking for something to change. Word-bounded, so "restarted" does not match
/// "start".
fn has_work_verb(lower: &str) -> bool {
    const WORK: &[&str] = &[
        "fix",
        "fixes",
        "fixed",
        "build",
        "rebuild",
        "implement",
        "add",
        "create",
        "write",
        "refactor",
        "migrate",
        "bump",
        "remove",
        "delete",
        "drop",
        "rename",
        "deploy",
        "ship",
        "merge",
        "rebase",
        "start",
        "restart",
        "run",
        "rerun",
        "install",
        "upgrade",
        // `update` is deliberately ABSENT: it is the status NOUN in "any update", so listing it as
        // a work verb made that shape cancel itself and the test caught it. "Update the status
        // command to take a flag" still stays work — it is neither shape-matched nor question-
        // shaped, so it never reaches this list.
    ];
    let tokens: Vec<String> = words(lower).collect();
    WORK.iter().any(|verb| tokens.iter().any(|t| t == verb))
        // An imperative "go on then" continues an announced step; it is not a status read.
        || lower.contains("go ahead")
        || lower.contains("carry on")
        || lower.contains("continue")
}

/// Whether the user asked for the work to stay local. Such a turn still buys one judge call
/// (spec :424) — the model's phrasing is not the decision.
///
/// `#383(b)`: this is the **soft** signal. It also matches "do it yourself", which used to mean
/// nothing more than "buy a judge call"; the hard, user-outranks-the-harness signal is
/// [`explicit_self_doing`], which is checked in [`decide`] before any judge call.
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
        "no workers",
        // #383: the PLURAL is the line above (`#409`). This entry adds the SINGULAR — "no worker
        // should be spawned" does not contain "no workers", and `asks_for_team` does not know the
        // word "workers", so such a turn reaches this matcher; with no entry it matched nothing
        // and the turn armed with no judge call at all.
        "no worker",
        "without a team",
        // `#409`: the `one`-insertion family the hard table gained in `#383(b)`. Without these the
        // live sentence "Do this one yourself, no workers" matched neither matcher, so the turn
        // bought no judge call and fell straight through to the default delegate directive.
        "do this one yourself",
        "do that one yourself",
        "handle this one yourself",
        "handle that one yourself",
        "implement this one yourself",
        "implement that one yourself",
        "fix this one yourself",
        "fix that one yourself",
    ];
    let lower = text.to_ascii_lowercase();
    PHRASES.iter().any(|phrase| lower.contains(phrase))
}

/// Whether the user **explicitly told Jack to do the work personally** (`#383`).
///
/// This is deliberately narrower than [`do_it_here`]. `do_it_here` also matches softer phrasing
/// ("don't delegate", "handle it here", "without a team") which buys a single judge call so the
/// model can still decide it is real work. Here the user has named Jack as the doer — "do this
/// yourself", "you do it" — and per `#383` that outranks the harness directive in every mode.
///
/// Kept narrow on purpose (spec §11.5: real work must still be handed off). Every phrase below
/// puts the imperative on *yourself* / *you*; generic requests ("can you fix the build", "please
/// look into the flaky test") are deliberately NOT matched.
#[must_use]
pub fn explicit_self_doing(text: &str) -> bool {
    // Unambiguous: the reflexive "… it yourself/personally" family.
    const PHRASES: &[&str] = &[
        "do this yourself",
        "do it yourself",
        "do this personally",
        "do it personally",
        "handle it yourself",
        "handle this yourself",
        "implement it yourself",
        "implement this yourself",
        "fix it yourself",
        "fix this yourself",
        "take it yourself",
        "work on it yourself",
        // #383(b): the same orders with `one` inserted after the demonstrative. A live turn
        // worded "Do this one yourself, no workers" (`f1b2e1dd`, lane J2) matched nothing in
        // this table, so the guard never fired and the turn dispatched anyway.
        "do this one yourself",
        "do that one yourself",
        "handle this one yourself",
        "handle that one yourself",
        "implement this one yourself",
        "implement that one yourself",
        "fix this one yourself",
        "fix that one yourself",
        // #924: where the work goes, said as a PLACE rather than reflexively. "do this in the main
        // thread" names Jack as the doer as plainly as "do it yourself" does but matched nothing
        // here, so a request asking for the main thread still pooled its rows (the #797 case).
        "in the main thread",
        "in the main session",
        "in this thread",
    ];
    // Equally explicit, but as bare substrings these also occur in ordinary requests
    // ("can you do it?" / "could you fix it?"), which must still hand off.
    const ASSIGNING: &[&str] = &[
        "you do it",
        "you handle it",
        "you fix it",
        "you implement it",
        "you take it",
        // The demonstrative `one` forms; `NOT_AN_ORDER` still vetoes the questions
        // ("can you do this one for me"), which must keep handing off.
        "you do this one",
        "you do that one",
        "you handle this one",
        "you handle that one",
        "you implement this one",
        "you implement that one",
        "you fix this one",
        "you fix that one",
    ];
    // Words that make the phrase a question, a condition, or a prohibition rather than an order:
    // "can you do it", "if you do it", "do not do it yourself". Anywhere in the three words before
    // the phrase is enough — the modal is not always adjacent ("could you please do it yourself").
    const NOT_AN_ORDER: &[&str] = &[
        "can", "could", "would", "will", "shall", "should", "may", "might", "if", "whether", "not",
        "don't", "won't",
    ];
    let lower = text.to_ascii_lowercase();
    PHRASES.iter().chain(ASSIGNING).any(|phrase| {
        lower.match_indices(phrase).any(|(at, _)| {
            // Only the words in the same clause may veto the phrase. Without this, "we don't
            // need a team for this. do it yourself" would be missed because `not` sits in the
            // previous sentence; an order after a full stop is still an order.
            let clause_start = lower[..at]
                .rfind(['.', ',', ';', '!', '?', ':', '\n'])
                .map_or(0, |boundary| boundary + 1);
            !lower[clause_start..at]
                .split(|c: char| !(c.is_alphanumeric() || c == '\''))
                .filter(|word| !word.is_empty())
                .rev()
                .take(3)
                .any(|word| NOT_AN_ORDER.contains(&word))
        })
    }) || asks_in_bulgarian(text)
}

/// Whether a request written in **Bulgarian** asks for the work in the main thread (#924).
///
/// The operator writes both languages, so each order is matched in both. One table, beside the
/// English ones, so the two can never disagree about what "do it yourself" means.
///
/// `сам`/`сама`/`сами` are matched as WORDS, not substrings: `сам` is a prefix of `само`
/// ("only"), which is far too common to read as an order. The `без …` ("without …") forms are
/// matched as phrases, because that is how they occur.
///
/// #924 review (5): `сам` also stands in ordinary sentences — "той сам каза" ("he said it himself")
/// is not an order to Jack — so the bare word is no longer enough by itself. It counts only when the
/// message is aimed at Jack: beside an imperative ("направи го сам", "оправи го сам, без агенти") or
/// inside one of the fixed `сам` phrases. `сама`/`сами`/`самостоятелно` are rarer and stay bare words.
///
/// Only the main-thread family is here, not every English synonym: these are the words the
/// operator actually writes ("сам", "без агенти", "без помощници").
#[must_use]
pub fn asks_in_bulgarian(text: &str) -> bool {
    const ORDERS: &[&str] = &["сама", "сами", "самостоятелно"];
    /// The forms that make a bare `сам` an order whatever sits beside it.
    const WITH_SAM: &[&str] = &["направи го сам", "сам го направи", "сам, без"];
    /// The imperatives the operator actually writes at Jack. Adjacency to one is what tells
    /// "оправи го сам" (an order) from "той сам каза" (a report).
    const IMPERATIVES: &[&str] = &[
        "направи",
        "оправи",
        "поправи",
        "напиши",
        "свърши",
        "изпълни",
        "провери",
    ];
    const WITHOUT: &[&str] = &[
        "без агенти",
        "без агент",
        "без помощници",
        "без помощник",
        "без подизпълнители",
        "без субагенти",
    ];
    let lower = text.to_lowercase();
    let tokens: Vec<String> = words(&lower).collect();
    // Within one word either side: "направи го сам" has the verb two back (`го` between), so the
    // window is two before and one after, which covers both word orders the operator uses.
    let sam_is_an_order = tokens.iter().enumerate().any(|(at, word)| {
        word == "сам"
            && ((at > 0 && IMPERATIVES.contains(&tokens[at - 1].as_str()))
                || (at > 1 && IMPERATIVES.contains(&tokens[at - 2].as_str()))
                || (at + 1 < tokens.len() && IMPERATIVES.contains(&tokens[at + 1].as_str())))
    });
    sam_is_an_order
        || tokens.iter().any(|word| ORDERS.contains(&word.as_str()))
        || WITH_SAM.iter().any(|phrase| lower.contains(phrase))
        || WITHOUT.iter().any(|phrase| lower.contains(phrase))
}

/// Split into lowercase alphanumeric words, treating every non-alphanumeric as a separator.
pub(crate) fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '-'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Whether the turn whose ask is `message.content[ask_block]` was delivered by a machine rather
/// than typed by the operator (spec :430).
///
/// **#702 row 6: the answer is typed state the producer set, never the ask's opening bytes.**
/// It used to be a prefix test over the ask's text (`<peer-message`, `<cross-session-message`,
/// `<task-notification`, `<teammate-message`, `<agent-report`, `<background-report`), which let
/// untrusted text decide its own provenance both ways: an operator turn opening by quoting one of
/// those envelopes was read as a machine turn (no auto-dispatch arming, the route arm
/// early-returned), and a folded background report whose text opens with none of them was read as
/// the operator's ask. The producers answer for it instead:
///
/// * `fold_peer_inbox` and the peer wake push their turn with `Message::is_meta`, the role flag
///   every harness-injected turn carries; and
/// * `fold_background_reports` writes the report text and then one `TranscriptEvent::Reported`
///   record per report it folded, so the block directly followed by
///   such a record is the harness's (`crate::agent::is_harness_report_block`, the same boundary
///   #702 row 3 reads). The claim is **positional**: it covers the block the record follows, so an
///   operator ask in a message that also carries a folded report beside it stays the operator's.
#[must_use]
pub fn is_machine_delivered(message: &jack_provider::Message, ask_block: usize) -> bool {
    message.is_meta || crate::agent::is_harness_report_block(message, ask_block)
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
        "\n- While this directive is armed, tools that do the work here — edits and work-running \
         shell — are REFUSED. Read-only inspection (Read/Grep/Glob, read-only shell) is allowed \
         for writing the brief. Delegation, board, memory, and to-do tools stay open."
    } else {
        ""
    };
    let specialist = decision.specialist;
    let specialist_reason = match specialist {
        Specialist::Explore => "read-only investigation",
        Specialist::Plan => "multi-step implementation",
    };
    Some(format!(
        "# Auto-dispatch armed\n\
         This request is work. Hand it off — do NOT start it yourself.\n\
         {first}\n\
         - Pass `subagent_type=\"{kind}\"` on the Agent call: this request is {specialist_reason}, \
         so the {kind} specialist is the one to use. Do not leave the type generic \
         (`general-purpose`) and do not invent another.\n\
         - Do not start the work. You may read just enough to write a brief that stands on its \
         own: the goal, the paths, and the check that proves it done. A worker inherits none of \
         this conversation.\n\
         - Tell each teammate to verify its own work and to state how it verified.\n\
         - Put one board entry per teammate, and paste that entry's id into the teammate's brief.\n\
         - Then tell the user in one line who is doing what, and END THE TURN. Do not start, \
         verify, wait, or re-verify the work.{gate}",
        kind = specialist.as_str(),
    ))
}

/// Tools a lead needs to manage the teammates it has already spawned: **never refused** by the
/// gate (#399).
///
/// `SendMessage` needs no entry because it is a hand-off tool already. Stopping one worker is not
/// the work to hand off, and while the directive is armed the lead has no other way to reach a
/// single child — the CLI's stop gesture cancels every child at once. `StopWorker` takes one
/// worker name, resolves it in the task registry and cancels only that entry (#399).
const WORKER_CONTROL_TOOLS: &[&str] = &["StopWorker"];

/// Whether a tool call is a **hand-off** — using it stands the directive down permanently.
#[must_use]
pub fn is_handoff_tool(name: &str) -> bool {
    matches!(name, "Agent" | "SendMessage" | "Task")
}

/// Whether a tool call belongs to the known doing-it-here set (spec :428). Edits and work-running
/// shell are refused; read-only inspection is in this set for historical reasons but is exempted
/// by [`tool_is_refused`] (`#383`), because a status check is not work to delegate. Unknown tools
/// are allowed: the gate refuses the known set rather than turning into a universal deny.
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

/// The shell tools whose command may still be a status read (#383).
const STATUS_SHELL_TOOLS: &[&str] = &["Bash", "bash", "shell", "sh", "exec", "run_command"];

/// The `(program, area, verb)` triples that only read CI/MR/job state. A named set, not a
/// pattern: anything absent here is still refused while the directive is armed.
const STATUS_COMMANDS: &[(&str, &str, &[&str])] = &[
    ("glab", "ci", &["status", "list", "view", "get"]),
    ("glab", "mr", &["view", "list", "status", "checks"]),
    ("glab", "pipeline", &["list", "view", "status"]),
    ("glab", "job", &["list", "view", "trace", "log"]),
    ("gh", "pr", &["view", "list", "status", "checks"]),
    ("gh", "run", &["view", "list", "status"]),
    ("gh", "workflow", &["view", "list"]),
];

/// The URL fragments that make a bare `curl` a status read. A URL without one is not a status
/// check, so it stays refused.
const STATUS_URL_FRAGMENTS: &[&str] = &[
    "/api/v4/projects/",
    "/merge_requests/",
    "/pipelines",
    "/jobs/",
];

/// The `curl` flags that only shape a read. Any other flag refuses the command.
const SAFE_CURL_FLAGS: &[&str] = &[
    "-s",
    "--silent",
    "-i",
    "--include",
    "--head",
    "-l",
    "--location",
    "--fail",
    "--show-error",
];

/// The single-letter `curl` flags that only shape a read. A combined short flag (`-si`) is
/// allowed only when **every** letter is here, so `-sX` or `-sd` still refuses. The value-taking
/// letters (`H`, `u`, `m`) are absent on purpose: they must stand alone, so a value can never be
/// smuggled past the check inside a cluster.
const SAFE_CURL_LETTERS: &[char] = &['s', 'S', 'i', 'l', 'f', 'L', 'g', 'k'];

/// The tokens that turn a status-shaped command into a write: a method override, a request body,
/// an output file, or a write verb. One of these anywhere refuses the whole command.
const WRITE_MARKERS: &[&str] = &[
    "-x",
    "--request",
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "-f",
    "--field",
    "--raw-field",
    "--form",
    "-t",
    "--upload-file",
    "-o",
    "--output",
    "--output-dir",
    "--method",
    "merge",
    "push",
    "create",
    "close",
    "reopen",
    "delete",
    "edit",
    "update",
    "approve",
    "unapprove",
    "cancel",
    "retry",
    "trigger",
    "post",
    "put",
    "patch",
    "comment",
    "note",
    "rebase",
    "fork",
    "checkout",
    "switch",
];

/// The `git` subcommands that only *report* state (#837). `checkout`, `switch`, `push` and `reset`
/// are absent, and a write flag on a read subcommand (`git branch -d`) is caught by
/// [`WRITE_MARKERS`], so the read is narrow in both directions.
const GIT_STATUS_VERBS: &[&str] = &["status", "log", "diff", "branch", "show", "rev-parse"];

/// Whether a shell call is a **read-only status check** — reading a CI job, a pipeline or an MR's
/// state (#383). Exempting it keeps §11.5's purpose intact: looking at a job is not the work, so it
/// is not a hand-off. The set is deliberately narrow: one command, a named `(program, area, verb)`
/// triple or a status-shaped `curl`, and no write marker anywhere. A POST, a merge or a push
/// through the same tool therefore still reaches the refusal.
///
/// `pub(crate)` because the route miss guard asks the *same* question (#837): a read-only probe is
/// looking at state, not re-implementing a skill's action, so the two sites must agree on what
/// "read-only status" means rather than keeping two lists that can drift apart.
pub(crate) fn is_status_check(name: &str, input: &serde_json::Value) -> bool {
    if !STATUS_SHELL_TOOLS.contains(&name) {
        return false;
    }
    let Some(command) = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    // One command only, and no channel that can run a second one or write a file.
    if command.contains('>') || command.contains('`') || command.contains("$(") {
        return false;
    }
    let segments: Vec<&str> = command
        .split(['|', '&', ';', '\n'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    matches!(segments.as_slice(), [only] if status_segment(only))
}

fn status_segment(segment: &str) -> bool {
    let tokens: Vec<String> = segment
        .split_whitespace()
        .map(|token| {
            token
                .chars()
                .filter(|c| !matches!(c, '\'' | '"' | '\\'))
                .collect::<String>()
        })
        .filter(|token| !token.is_empty())
        .collect();
    let Some(program) = tokens.first() else {
        return false;
    };
    // A path-qualified program (`/usr/bin/glab`) or a leading assignment proves nothing.
    if program.contains('/') || program.contains('=') {
        return false;
    }
    if tokens.iter().any(|t| listed(WRITE_MARKERS, t)) {
        return false;
    }
    if program.eq_ignore_ascii_case("curl") {
        return is_status_curl(&tokens[1..]);
    }
    // #837: `git status|log|diff|branch` is looking at state, the same fact the CI/MR triples
    // below encode. Checked as its own arm because `git` takes no `area` token, so the
    // `(program, area, verb)` shape would read `status` as the area and the first option as the
    // verb. `git switch`/`checkout`/`push` still refuse — they are in [`WRITE_MARKERS`].
    if program.eq_ignore_ascii_case("git") {
        let [_, verb, ..] = tokens.as_slice() else {
            return false;
        };
        return GIT_STATUS_VERBS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(verb));
    }
    let [_, area, verb, ..] = tokens.as_slice() else {
        return false;
    };
    STATUS_COMMANDS.iter().any(|&(p, a, verbs)| {
        p.eq_ignore_ascii_case(program)
            && a.eq_ignore_ascii_case(area)
            && verbs.iter().any(|v| v.eq_ignore_ascii_case(verb))
    })
}

/// Case-insensitive membership, so `-X`/`-x` and `POST`/`post` are both caught.
fn listed(list: &[&str], token: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(token))
}

/// A `curl` that only reads: safe flags, exactly one URL, and that URL a status path. The
/// value-taking flags are skipped rather than parsed, so a credential (`-H "PRIVATE-TOKEN: …"`,
/// `-u user:token`) is neither mistaken for a URL nor for a verb — but a flag off the safe list
/// (`-d`, `-X`, `-o`) refuses the command, and [`WRITE_MARKERS`] has already caught them.
fn is_status_curl(args: &[String]) -> bool {
    let mut skip_value = false;
    let mut urls = 0usize;
    let mut status_url = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if arg.starts_with('-') {
            if listed(
                &[
                    "-H",
                    "--header",
                    "-u",
                    "--user",
                    "--connect-timeout",
                    "-m",
                    "--max-time",
                    "--retry",
                ],
                arg,
            ) {
                skip_value = true;
            } else if arg.starts_with("--") || arg.chars().count() <= 2 {
                if !listed(SAFE_CURL_FLAGS, arg) {
                    return false;
                }
            } else if !arg.chars().skip(1).all(|c| SAFE_CURL_LETTERS.contains(&c)) {
                // A combined short flag (`-si`): every letter must be read-only on its own.
                return false;
            }
            continue;
        }
        if arg.starts_with("http://") || arg.starts_with("https://") {
            urls += 1;
            if STATUS_URL_FRAGMENTS
                .iter()
                .any(|fragment| arg.contains(fragment))
            {
                status_url = true;
            }
        }
    }
    urls == 1 && status_url
}

/// The harness's own refusal reason, in plain language the model can act on.
#[must_use]
pub fn refusal_reason(count: usize) -> String {
    format!(
        "auto-dispatch is armed for this turn, so this tool was refused ({count} of \
         {MAX_REFUSALS}): edits and work-running shell ARE the work you were asked to hand off. \
         Delegate now with the Agent tool (or message an idle teammate), then end your turn. \
         Read-only inspection, board, memory, and to-do tools remain available."
    )
}

/// The `subagent_type` values that count as "generic" — the model declined to pick a specialist.
const GENERIC_SUBAGENT_TYPES: &[&str] = &[
    "",
    "general-purpose",
    "general_purpose",
    "default",
    "generic",
];

/// Whether an `Agent` call is misrouted: a generic/absent `subagent_type` on a **read-only**
/// brief, while the directive is armed (#390).
///
/// Mirrors [`tool_is_refused`]'s shape and uses the **same** per-turn refusal counter and
/// fail-open path — a second, parallel policy engine was explicitly not wanted. A brief that
/// classifies as implementation ([`Specialist::Plan`]) is not retargeted: the model's generic
/// choice is allowed to stand there.
#[must_use]
pub fn agent_is_misrouted(
    state: &DispatchState,
    gate: bool,
    name: &str,
    input: &serde_json::Value,
) -> bool {
    if !gate || !state.is_armed() || name != AGENT_TOOL_NAME || state.refusals() >= MAX_REFUSALS {
        return false;
    }
    let generic = match input
        .get("subagent_type")
        .and_then(serde_json::Value::as_str)
    {
        None => true,
        Some(kind) => GENERIC_SUBAGENT_TYPES
            .iter()
            .any(|generic| kind.trim().eq_ignore_ascii_case(generic)),
    };
    if !generic {
        return false;
    }
    let Some(brief) = input.get("prompt").and_then(serde_json::Value::as_str) else {
        // No brief to classify: fail open rather than refuse a call we cannot read.
        return false;
    };
    classify_specialist(brief) == Specialist::Explore
}

/// The corrective the model receives for a misrouted `Agent` call (#390), naming the type to use.
#[must_use]
pub fn retarget_reason(count: usize) -> String {
    format!(
        "auto-dispatch is armed for this turn: this Agent call was refused ({count} of \
         {MAX_REFUSALS}) because it named no specialist (or `general-purpose`) while its brief is \
         read-only investigation. Re-issue the SAME brief with `subagent_type=\"Explore\"` — \
         read-only work belongs on the Explore specialist, not general-purpose. After \
         {MAX_REFUSALS} refusals the gate fails open and a call left generic will run as-is."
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
        *self.directive.lock_ok() = None;
        *self.mode.lock_ok() = None;
        *self.score.lock_ok() = None;
    }

    /// Arm the directive for this turn.
    pub fn arm(&self, mode: &str, score: Option<f64>, directive: Option<String>) {
        *self.directive.lock_ok() = directive;
        *self.mode.lock_ok() = Some(mode.to_string());
        *self.score.lock_ok() = score;
        self.armed.store(true, Ordering::SeqCst);
    }

    /// A hand-off happened: stand down **permanently** for the rest of the turn.
    pub fn stand_down(&self) {
        self.handed_off.store(true, Ordering::SeqCst);
        self.armed.store(false, Ordering::SeqCst);
        *self.directive.lock_ok() = None;
    }

    /// After [`MAX_REFUSALS`]: let the local work happen, directive gone.
    pub fn fail_open(&self) {
        self.armed.store(false, Ordering::SeqCst);
        *self.directive.lock_ok() = None;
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
        self.directive.lock_ok().clone()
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
        self.mode.lock_ok().clone()
    }

    /// This turn's dispatch **outcome**, for the turn-end trace line (#303).
    ///
    /// The turn-start line says only that the turn was *asked* to hand off; this says whether it
    /// did. Without it "armed" and "handed off" are indistinguishable in a session log, which is
    /// how this issue's "zero dispatches" stood for thirteen hours while being unmeasurable.
    ///
    /// `None` when the turn was never armed, so a purely conversational turn adds no line.
    ///
    /// * `handed-off` — a hand-off tool ran and stood the directive down.
    /// * `fail-open` — the enforcement gate spent [`MAX_REFUSALS`] and let the work happen here.
    /// * `local` — **armed, never handed off, and the work was done here anyway.** This is the
    ///   residual case that matters: under `gate == false` (the documented default, spec :428) no
    ///   refusal can occur, so this is the honest reading of a directive that did not hold.
    #[must_use]
    pub fn outcome(&self) -> Option<&'static str> {
        // A turn that never armed has no mode: `?` returns `None`, adding no line.
        self.mode()?;
        if self.handed_off() {
            return Some("handed-off");
        }
        if self.refusals() >= MAX_REFUSALS {
            return Some("fail-open");
        }
        Some("local")
    }

    /// The judge's score, when one was asked.
    #[must_use]
    pub fn score(&self) -> Option<f64> {
        *self.score.lock_ok()
    }
}

/// Should this tool call be refused right now? `Some(reason)` = refuse; `None` = execute.
///
/// The gate is inert unless it is enabled and the directive is armed. A hand-off tool and a
/// worker-control tool ([`WORKER_CONTROL_TOOLS`], #399) are never refused; once the refusal
/// budget is spent the gate is already failed open and every call runs.
#[must_use]
pub fn tool_is_refused(
    state: &DispatchState,
    gate: bool,
    name: &str,
    input: &serde_json::Value,
) -> Option<String> {
    if !gate
        || !state.is_armed()
        || is_handoff_tool(name)
        || WORKER_CONTROL_TOOLS.contains(&name)
        || !is_doing_it_here(name)
    {
        return None;
    }
    // #383(a): a short read-only status check is not work to delegate. Reuse the read-budget
    // classifier rather than a hand-rolled list: it already rejects redirections, command
    // substitutions and write-capable `find` predicates, so while the directive is armed the
    // lead may still *look* (Read/Grep/Glob, read-only shell) before it hands the work off.
    // Anything that can write is still refused and still counts toward fail-open, so §11.5's
    // purpose — real work gets handed off — is intact.
    if crate::read_budget::is_read_only_call(name, input) {
        return None;
    }
    // #383: a short CI/MR status check is not work to delegate either. The read-budget
    // classifier only knows local inspection, so a `glab ci status` or a status `curl` would
    // otherwise reach the refusal below. [`is_status_check`] names the read-only forms and
    // refuses any write marker, so a POST, a merge or a push through the same tool is still
    // refused and still counts toward fail-open.
    if is_status_check(name, input) {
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
    use jack_provider::Origin;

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
    fn soft_matcher_covers_the_one_insertion_and_no_workers() {
        // #409 (landed before this branch): the plural needle and its `Always`-arm behaviour are
        // asserted here. The singular delta this branch carries is the next test.
        // #409: the soft table was blind to the same sentence the hard table missed. It must now
        // match, so the turn is at least classified by the judge instead of falling through to
        // the default delegate directive.
        let s = settings(DispatchMode::Always);
        assert!(do_it_here("Do this one yourself, no workers"));
        assert!(do_it_here("handle that one yourself"));
        assert!(do_it_here("do this yourself, no workers"));
        assert!(do_it_here("no workers on this one"));
        // Still soft, never an override: `no workers` alone buys one judge call and nothing more.
        let text = "no workers, please fix the failing pty test";
        assert!(!decide(&s, &turn(text), Some(&FakeJudge(Some(0.1)))).dispatch);
        assert!(decide(&s, &turn(text), Some(&FakeJudge(None))).dispatch);
        // ...and plain question phrasing stays false, so the soft path does not creep outward.
        assert!(!do_it_here("can you do this one for me"));
    }

    #[test]
    fn singular_no_worker_is_a_do_it_here_phrase() {
        // #383: the PLURAL is `#409`'s entry (asserted above). `do_it_here` is a substring match,
        // so what this branch adds is the singular — "no worker should be spawned" contains no
        // "no workers". `asks_for_team` does not know the word "workers", so such a turn reaches
        // this matcher; with no entry it matched nothing and armed with no judge call at all.
        // Long enough to clear MIN_REQUEST_CHARS and free of any reflexive, so no earlier guard
        // fires.
        let text = "no worker should be spawned, fix the flaky pty test";
        assert!(do_it_here(text));

        // The discriminator is the `Always` arm: the only site that consults `do_it_here`
        // (`Judged` never calls it, so a `Judged` assertion could not fail).
        let always = settings(DispatchMode::Always);
        let no = decide(&always, &turn(text), Some(&FakeJudge(Some(0.1))));
        assert!(
            !no.dispatch,
            "a low judge verdict must be able to stop the turn"
        );
        assert_eq!(no.reason, DispatchReason::JudgeNo);

        // A null verdict still arms — assert the reason word, not `dispatch`, because the
        // pre-change arm also had `dispatch == true` with a different reason.
        let outage = decide(&always, &turn(text), Some(&FakeJudge(None)));
        assert!(outage.dispatch);
        assert_eq!(outage.reason, DispatchReason::JudgeUnavailable);

        // Negative control on the matcher itself: the entry is "no worker", not "worker".
        // ("the workers reported back" is exactly MIN_REQUEST_CHARS, so asserting it through
        // `decide` would sit on the `Short` boundary instead of testing the phrase.)
        assert!(!do_it_here("the workers reported back"));
    }

    #[test]
    fn explicit_self_doing_overrides_the_directive_in_every_mode() {
        // #383(b): when the user's own message names Jack as the doer, the harness does not get
        // to hand the work off — in `always` mode, and even when the judge would call it work.
        let text = "please do it yourself this time and fix the failing pty test";
        assert!(explicit_self_doing(text));
        let always = decide(&settings(DispatchMode::Always), &turn(text), None);
        assert!(!always.dispatch);
        assert_eq!(always.reason, DispatchReason::SelfDoing);
        let judged = decide(
            &settings(DispatchMode::Judged),
            &turn(text),
            Some(&FakeJudge(Some(0.99))),
        );
        assert!(!judged.dispatch, "a 0.99 judge must not beat the user");
        assert_eq!(judged.reason, DispatchReason::SelfDoing);
        assert_eq!(
            judged.score, None,
            "the judge is not consulted once the user named the doer"
        );
    }

    #[test]
    fn explicit_self_doing_is_narrow() {
        // The soft "do it here" family must not become an override: only phrasing that puts the
        // imperative on Jack himself counts, so a polite question still hands off.
        assert!(!explicit_self_doing(
            "can you do it and fix the failing test"
        ));
        assert!(!explicit_self_doing(
            "please fix the flaky test and report back"
        ));
        assert!(explicit_self_doing("you do it, no team this time please"));
        assert!(explicit_self_doing(
            "implement this yourself and report the diff"
        ));
        // #383(b): the `one`-insertion family is an order, not a question.
        assert!(explicit_self_doing("do this one yourself, no workers"));
        assert!(explicit_self_doing(
            "do that one yourself and report the diff"
        ));
        assert!(explicit_self_doing("you do this one, no team this time"));
        // ...and the same words as a question still hand off.
        assert!(!explicit_self_doing("can you do this one for me"));
        assert!(!explicit_self_doing("could you fix this one yourself"));
    }

    /// #924 (3): the operator writes Bulgarian as well, so the main-thread order is matched there
    /// too — and "сам" must be a WORD, because it is a prefix of "само" ("only").
    #[test]
    fn the_main_thread_order_is_read_in_bulgarian_too() {
        // The bare pronoun: the operator's own wording.
        assert!(explicit_self_doing("оправи го сам, без агенти"));
        assert!(explicit_self_doing("направи го сама"));
        assert!(explicit_self_doing("направете го сами"));
        // The `без …` family.
        assert!(explicit_self_doing("поправи теста без помощници"));
        assert!(explicit_self_doing("направи го без агенти"));
        assert!(explicit_self_doing("пусни тестовете без подизпълнители"));
        // No order: "само" is not "сам", and an English-only request stays as it was.
        assert!(!explicit_self_doing("само да питам какво става"));
        assert!(!explicit_self_doing("поправи падащия тест"));
        // A word boundary is what keeps `само` out even where `сам` is embedded.
        assert!(!asks_in_bulgarian("само да питам"));
        assert!(asks_in_bulgarian("направи го сам"));
    }

    /// #924 review (5): `сам` also stands in ORDINARY sentences — "той сам каза" ("he said it
    /// himself") — so the bare word is not enough. Three wordings where it IS the operator ordering
    /// Jack, and three where it is only the pronoun in a report.
    #[test]
    fn sam_is_an_order_only_when_it_is_aimed_at_jack() {
        // For: beside an imperative, before one, and in the `сам, без …` form.
        assert!(asks_in_bulgarian("оправи го сам"));
        assert!(asks_in_bulgarian("направи го сам, моля"));
        assert!(asks_in_bulgarian("сам го направи"));
        assert!(asks_in_bulgarian("провери сам, без агенти"));
        // Against: the pronoun in a report, in a question, and a bare `сам` with no imperative.
        assert!(!asks_in_bulgarian("той сам каза да поправим"));
        assert!(!asks_in_bulgarian("знаеш ли кой го е направил сам"));
        assert!(!asks_in_bulgarian("той сам"));
    }

    #[test]
    fn the_live_do_this_one_yourself_turn_no_longer_dispatches() {
        // The wording the operator actually used (`f1b2e1dd`, lane J2, 14:45Z). Every phrase in
        // the table had the plain `this`/`it` form, so `one` broke the match and the turn was
        // dispatched anyway. This pins #383(b)'s live witness: the guard now fires in `always`.
        let text = "Do this one yourself, no workers";
        assert!(explicit_self_doing(text));
        let always = decide(&settings(DispatchMode::Always), &turn(text), None);
        assert!(!always.dispatch);
        assert_eq!(always.reason, DispatchReason::SelfDoing);
    }

    #[test]
    fn plain_work_still_hands_off() {
        // #383 must not neuter auto-dispatch: absent an explicit self-doing instruction, a real
        // work request arms the directive exactly as before.
        let text = "refactor the session store and run the failing tests";
        let always = decide(&settings(DispatchMode::Always), &turn(text), None);
        assert!(always.dispatch);
        assert_eq!(always.reason, DispatchReason::Always);
        let judged = decide(
            &settings(DispatchMode::Judged),
            &turn(text),
            Some(&FakeJudge(Some(0.9))),
        );
        assert!(judged.dispatch);
        assert_eq!(judged.reason, DispatchReason::Judged);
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
        assert!(d.contains("Do not start the work"));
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
    fn read_only_inspection_stays_open_while_armed() {
        // #383(a): a short status check is not work to delegate. The lead may still look while
        // the directive is armed — named read tools and read-only shell — because it cannot
        // change anything, so §11.5's purpose (real work is handed off) is intact.
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));
        let empty = serde_json::json!({});
        for name in ["Read", "Grep", "Glob", "LS", "NotebookRead"] {
            assert!(
                tool_is_refused(&state, true, name, &empty).is_none(),
                "{name} is read-only and must stay open while armed"
            );
        }
        let ls = serde_json::json!({"command": "ls crates/jack-core/src"});
        assert!(tool_is_refused(&state, true, "Bash", &ls).is_none());
        let status = serde_json::json!({"command": "git status --short"});
        assert!(tool_is_refused(&state, true, "Bash", &status).is_none());
        // Looking is not a hand-off, and it does not spend the refusal budget.
        assert!(state.is_armed());
        assert_eq!(state.refusals(), 0);
    }

    #[test]
    fn status_check_is_open_but_a_write_through_the_same_tool_is_refused() {
        // #383: a short CI/MR status read is not work to delegate, but the *same* tool writing
        // through it still is. Both directions are asserted so the exemption cannot quietly
        // widen into a hole in §11.5.
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));

        for command in [
            "glab ci status",
            "glab mr view 123",
            "glab pipeline list",
            "glab job trace 456",
            "curl -s https://gitlab.example.com/api/v4/projects/1/pipelines",
            "curl -si https://gitlab.example.com/api/v4/projects/1/pipelines/7",
            concat!(
                "curl --header 'PRIVATE-TOKEN: x' ",
                "https://gitlab.example.com/api/v4/projects/1/merge_requests/9"
            ),
        ] {
            let input = serde_json::json!({ "command": command });
            assert!(
                tool_is_refused(&state, true, "Bash", &input).is_none(),
                "{command} only reads CI/MR state and must stay open while armed"
            );
        }
        // Reading CI state is looking, not working: it does not spend the refusal budget.
        assert!(state.is_armed());
        assert_eq!(state.refusals(), 0);

        // The other way: the same tool, aimed at a write, is still refused.
        for command in [
            "glab mr merge 123",
            "glab mr create",
            "glab ci retry 99",
            "curl -X POST https://gitlab.example.com/api/v4/projects/1/merge_requests/9/merge",
            concat!(
                r#"curl -d '{"state":"merged"}' "#,
                "https://gitlab.example.com/api/v4/projects/1/pipelines"
            ),
            "git push origin jack-dev/j2-383",
        ] {
            let input = serde_json::json!({ "command": command });
            assert!(
                tool_is_refused(&state, true, "Bash", &input).is_some(),
                "{command} writes and must still be refused while armed"
            );
        }
    }

    #[test]
    fn real_work_is_still_refused_and_the_gate_fails_open() {
        // #383 must not neuter auto-dispatch: an edit, a work-running shell command, or any
        // write channel hidden in a read-shaped command is still refused.
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));
        let empty = serde_json::json!({});
        assert!(tool_is_refused(&state, true, "Write", &empty).is_some());
        assert!(tool_is_refused(&state, true, "Edit", &empty).is_some());
        let test = serde_json::json!({"command": "cargo test -p jack-core"});
        assert!(tool_is_refused(&state, true, "Bash", &test).is_some());
        // A redirection is not a read, even when the leading command is read-shaped.
        let redirect = serde_json::json!({"command": "cat a > b"});
        assert!(tool_is_refused(&state, true, "Bash", &redirect).is_some());

        // Hand-off tools and unknown tools stay open: the gate refuses doing-it-here only.
        assert!(tool_is_refused(&state, true, "Agent", &empty).is_none());
        assert!(tool_is_refused(&state, true, "SendMessage", &empty).is_none());
        assert!(tool_is_refused(&state, true, "TaskCreate", &empty).is_none());
        assert!(tool_is_refused(&state, true, "remember_fact", &empty).is_none());
        assert!(tool_is_refused(&state, true, "StopWorker", &empty).is_none());
        assert!(tool_is_refused(&state, true, "some_future_tool", &empty).is_none());
        assert!(tool_is_refused(&state, false, "Write", &empty).is_none());
        assert!(tool_is_refused(&DispatchState::default(), true, "Write", &empty).is_none());

        for _ in 0..MAX_REFUSALS {
            assert!(tool_is_refused(&state, true, "Write", &empty).is_some());
            state.note_refusal();
        }
        // Budget spent: the next call executes (fail open) and the directive stands down.
        assert!(tool_is_refused(&state, true, "Write", &empty).is_none());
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
        assert!(tool_is_refused(&state, true, "Read", &serde_json::json!({})).is_none());
        state.reset();
        assert!(!state.handed_off());
    }

    /// #303: the turn-start line records that a hand-off was ASKED for; this records whether one
    /// happened. The three readings must stay distinct — reporting a refused-and-failed-open turn
    /// as `local` would hide the gate working, and reporting a hand-off as `local` would hide the
    /// feature working. A turn that never armed adds no line at all.
    #[test]
    fn the_outcome_names_what_became_of_an_armed_turn() {
        let state = DispatchState::default();
        assert_eq!(state.outcome(), None, "an unarmed turn reports nothing");

        // Armed, and the turn ends with the work still here (gate off: no refusal is possible).
        state.arm("always", None, Some("directive".into()));
        assert_eq!(state.outcome(), Some("local"));

        // A hand-off outranks the refusal count: the model delegated after being refused.
        for _ in 0..MAX_REFUSALS {
            state.note_refusal();
        }
        state.stand_down();
        assert_eq!(state.outcome(), Some("handed-off"));

        // The gate spent its budget and let the work happen here.
        state.reset();
        state.arm("always", None, Some("directive".into()));
        for _ in 0..MAX_REFUSALS {
            state.note_refusal();
        }
        state.fail_open();
        assert_eq!(state.outcome(), Some("fail-open"));
    }

    #[test]
    fn machine_delivery_is_typed_not_read_from_the_text() {
        use jack_provider::{ContentBlock, Message, Role, TranscriptEvent};

        let user_turn = |blocks: Vec<ContentBlock>, is_meta: bool| Message {
            origin: Origin::Legacy,
            role: Role::User,
            content: blocks,
            is_meta,
        };
        let text = |s: &str| ContentBlock::Text {
            text: s.to_string(),
        };

        // #702 row 6: an operator turn whose first block QUOTES a peer envelope is still the
        // operator's own ask — the text prefix used to read it as a machine turn.
        let quoted = user_turn(
            vec![text(
                "<peer-message from=\"x\" identity=\"unverified\">\nfix the build\n</peer-message>",
            )],
            false,
        );
        assert!(!is_machine_delivered(&quoted, 0));

        // #702 row 6: a folded background report carries no marker any prefix test knew, and its
        // `Reported` record is what claims it — the fold's own `[Text, Reported × N]` shape.
        let folded = user_turn(
            vec![
                text("[background subagent spawn-7 (\"find the bug\") completed]\ndone"),
                ContentBlock::Event(TranscriptEvent::Reported {
                    id: "spawn-7".to_string(),
                    block_index: Some(0),
                }),
            ],
            false,
        );
        assert!(is_machine_delivered(&folded, 0));

        // The claim is positional: the operator's ask beside a folded report stays the operator's.
        let ask_beside = user_turn(
            vec![
                text("run the eight workers"),
                text("[background subagent spawn-7 (\"find the bug\") completed]\ndone"),
                ContentBlock::Event(TranscriptEvent::Reported {
                    id: "spawn-7".to_string(),
                    block_index: Some(1),
                }),
            ],
            false,
        );
        assert!(!is_machine_delivered(&ask_beside, 0));

        // `is_meta` is the role flag every harness-injected turn carries, whatever its text says.
        let meta = user_turn(vec![text("fix the build, it is failing")], true);
        assert!(is_machine_delivered(&meta, 0));

        // Positive control: ordinary operator prose is an operator ask.
        let ordinary = user_turn(vec![text("fix the build, it is failing")], false);
        assert!(!is_machine_delivered(&ordinary, 0));
    }

    #[test]
    fn the_specialist_is_classified_from_the_request_text() {
        // The measured run's own briefs: read-only investigation must stay Explore.
        assert_eq!(
            classify_specialist("Measure main-thread CPU while the helper is stopped"),
            Specialist::Explore
        );
        assert_eq!(
            classify_specialist("find where the release gate is implemented"),
            Specialist::Explore,
            "the read verb comes first; the noun 'implemented' must not flip it to Plan"
        );
        assert_eq!(
            classify_specialist("investigate why the archive gate rejects us"),
            Specialist::Explore
        );
        assert_eq!(
            classify_specialist("refactor the session store and run the failing tests"),
            Specialist::Plan
        );
        assert_eq!(
            classify_specialist("implement a retry and check it works"),
            Specialist::Plan
        );
        assert_eq!(
            classify_specialist("fixing the pty test"),
            Specialist::Plan,
            "inflections of the implementation verbs count"
        );
        // No verb at all fails open to Explore (the non-destructive specialist).
        assert_eq!(
            classify_specialist("Acceptance: Ctrl-K stops helper"),
            Specialist::Explore
        );
    }

    /// #390 follow-up: the exact brief J1 reproduced on `a310ae9d`.
    ///
    /// J1's note on issue #390 carries the trace and the misroute:
    /// `auto-dispatch mode=always armed=true gate=false specialist=Explore judge=- reason=always`.
    /// The message is verbatim from the session record (`a8a5fe1a…`, turn at 18:13:25Z): it names
    /// an implementation deliverable — "one MR with a snapshot gate" — and no verb at all, so the
    /// old first-matching-verb scan fell through to Explore, which can neither edit nor push.
    #[test]
    fn the_reproduced_implementation_brief_is_never_explore() {
        const BRIEF: &str = "Supervisor: !1181 (#295 gap 1: prompt tokens on the live row) merged \
                             after review. Next: gap 2 from your ranked list on #295, again one MR \
                             with a snapshot gate.";
        assert_eq!(
            classify_specialist(BRIEF),
            Specialist::Plan,
            "a brief asking for an MR and a CI gate must not select the read-only specialist"
        );

        // Pin the same verdict at the seam the directive and trace line read, not only in the
        // helper: the specialist rides the decision and the injected directive must name Plan.
        let s = settings(DispatchMode::Always);
        let decision = decide(&s, &turn(BRIEF), None);
        assert_eq!(decision.specialist, Specialist::Plan);
        let injected = directive(&s, &decision).expect("armed");
        assert!(
            injected.contains("subagent_type=\"Plan\""),
            "the directive must name Plan for the reproduced brief: {injected}"
        );
        assert!(
            !injected.contains("subagent_type=\"Explore\""),
            "Explore must not be named for an implementation brief: {injected}"
        );
    }

    /// #390 follow-up: an imperative implementation verb outranks an earlier read verb, so a brief
    /// that asks to look first and then change the tree is still implementation.
    #[test]
    fn an_ordered_implementation_verb_outranks_a_read_verb() {
        assert_eq!(
            classify_specialist("investigate why the pty test flakes and fix it"),
            Specialist::Plan
        );
        assert_eq!(
            classify_specialist("check the status row, then add the input counter"),
            Specialist::Plan
        );
        // The passive form is description, not an order: the pinned "find where … implemented"
        // case above must stay Explore, and so must this read-verb-first brief.
        assert_eq!(
            classify_specialist("find where the retry is implemented in the session store"),
            Specialist::Explore
        );
    }

    #[test]
    fn the_directive_names_the_specialist() {
        let s = settings(DispatchMode::Always);
        let explore = directive(
            &s,
            &decide(
                &s,
                &turn("find where the archive gate lives and report the paths"),
                None,
            ),
        )
        .expect("armed");
        assert!(
            explore.contains("subagent_type=\"Explore\""),
            "the directive must name Explore for read-only investigation: {explore}"
        );
        let plan = directive(
            &s,
            &decide(&s, &turn("implement the retry and run the tests"), None),
        )
        .expect("armed");
        assert!(
            plan.contains("subagent_type=\"Plan\""),
            "the directive must name Plan for implementation: {plan}"
        );
        assert!(
            !plan.contains("subagent_type=\"Explore\""),
            "one specialist is named, not both: {plan}"
        );
    }

    #[test]
    fn the_trial_config_gate_outranks_the_environment() {
        // #390: precedence is explicit settings > env > default. This is the exact gap the
        // measured run hit: the trial config said on, the launcher exported nothing.
        let trial = DispatchSettings::resolve(Some(true), |key| {
            (key == "JACK_AUTODISPATCH_GATE").then(|| "0".to_string())
        });
        assert!(
            trial.gate,
            "explicit settings must beat an ambient JACK_AUTODISPATCH_GATE=0"
        );

        // No explicit setting: the env decides, both directions.
        assert!(
            DispatchSettings::resolve(None, |key| {
                (key == "JACK_AUTODISPATCH_GATE").then(|| "1".to_string())
            })
            .gate
        );
        assert!(
            !DispatchSettings::resolve(None, |key| {
                (key == "JACK_AUTODISPATCH_GATE").then(|| "0".to_string())
            })
            .gate
        );

        // Neither: the spec default, still off.
        assert!(!DispatchSettings::resolve(None, |_| None).gate);
        assert!(!DispatchSettings::default().gate);
    }

    #[test]
    fn a_generic_agent_call_on_a_read_only_brief_is_retargeted() {
        let state = DispatchState::default();
        state.arm("always", None, Some("directive".into()));
        let read_only = serde_json::json!({
            "description": "locate the gate",
            "prompt": "find where the archive gate lives and report the paths",
        });
        // Absent and generic both count.
        assert!(agent_is_misrouted(&state, true, "Agent", &read_only));
        let generic = serde_json::json!({
            "subagent_type": "general-purpose",
            "prompt": "find where the archive gate lives and report the paths",
        });
        assert!(agent_is_misrouted(&state, true, "Agent", &generic));

        // A named specialist is never retargeted — this is the correction the model makes.
        let named = serde_json::json!({
            "subagent_type": "Explore",
            "prompt": "find where the archive gate lives and report the paths",
        });
        assert!(!agent_is_misrouted(&state, true, "Agent", &named));

        // An implementation brief is allowed the model's generic choice.
        let implementation = serde_json::json!({
            "description": "fix it",
            "prompt": "implement the retry and run the tests",
        });
        assert!(!agent_is_misrouted(&state, true, "Agent", &implementation));

        // The gate is inert when off or unarmed, and another tool is never retargeted.
        assert!(!agent_is_misrouted(&state, false, "Agent", &read_only));
        assert!(!agent_is_misrouted(
            &DispatchState::default(),
            true,
            "Agent",
            &read_only
        ));
        assert!(!agent_is_misrouted(&state, true, "SendMessage", &read_only));

        // Same counter, same fail-open: after MAX_REFUSALS the call runs as-is.
        for _ in 0..MAX_REFUSALS {
            state.note_refusal();
        }
        assert!(!agent_is_misrouted(&state, true, "Agent", &read_only));

        let reason = retarget_reason(1);
        assert!(reason.contains("subagent_type=\"Explore\""), "{reason}");
        assert!(reason.contains("(1 of 3)"), "{reason}");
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

    // ---- #837: a status question is a read, not graph work ---------------------------------------

    #[test]
    fn every_status_question_shape_is_recognised() {
        for text in [
            "Where are we now?",
            "where are we on this",
            "what happened while I was out",
            "What's happening with the fleet?",
            "How far did it get?",
            "how is it going",
            "any progress?",
            "Any update",
            "what is the status",
            "status check",
            "Where do we stand on the runner",
            "The status?",
        ] {
            assert!(is_status_question(text), "must read as status: {text}");
        }
    }

    #[test]
    fn work_does_not_become_a_status_read() {
        // Each of these has a status noun but asks for something to CHANGE, so it stays work.
        for text in [
            "Where are we on the flaky test — fix it",
            "Update the status command to take a flag",
            "Implement a progress bar",
            "Bump the version and rebuild",
            "Restart the runner and rerun the suite",
            "Go ahead and merge it",
            "Where are we, then add a test for it",
        ] {
            assert!(!is_status_question(text), "must stay work: {text}");
        }
    }

    #[test]
    fn an_ordinary_request_is_not_a_status_question() {
        for text in [
            "Add a retry to the fetch path",
            "The build is red",
            "",
            "/status",
            "cool",
        ] {
            assert!(!is_status_question(text), "must not match: {text}");
        }
    }

    #[test]
    fn the_status_noun_alone_is_not_enough() {
        // The noun only counts when the turn is question-shaped, so a statement carrying "status"
        // does not slip through.
        assert!(is_status_question("status?"));
        assert!(!is_status_question("the status field is a string"));
        // ... whereas an interrogative opener plus the noun does.
        assert!(is_status_question("what is the current status"));
    }
}
