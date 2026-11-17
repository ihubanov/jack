//! §10.2 **turn-end verification gate** (#303 S3) — Jack's own turn-end judgement that decides
//! whether a tool-free turn is safe to conclude (spec `docs/AGENTIC_HARNESS_SPEC.md` §10.2 :307-320).
//!
//! Three axes, asked of the same judge in one call:
//!
//! * **(A) verification** — if the turn changed files or claimed a fix/feature complete, was it
//!   actually checked against ground truth, or is the gap honestly stated?
//! * **(B) belief revision** — did this turn's evidence contradict a stated/relied-on hypothesis
//!   without the agent acknowledging and revising it?
//! * **(C) stated-but-not-done** — does the final message announce an action the agent itself was
//!   about to take while the turn ends with no corresponding tool call?
//!
//! **Never block on doubt** (spec :297): a block needs a confident "not met" — a probability at or
//! below [`BLOCK_AT_OR_BELOW`]. The bands are the spec's own (~0.15–0.85 unsure): a confident
//! "met" (and an honest "no work to verify") passes.
//!
//! **An unusable answer is not a pass** (#445). When the gate is on, an unreachable judge, a
//! timeout, a missing verdict, or an answer whose probabilities are absent/non-finite/out of range
//! is [`Evaluation::Unavailable`]. The caller treats that like a block (one correction turn, then
//! `TurnOutcome::StopGatePrevented`) and names the off switch in the message. This is a deliberate
//! change from the original fail-open floor: a turn that was never judged cannot be called
//! verified, and silently recording it as verified is exactly the non-enforcement #445 exists to
//! remove. Before a *content* block is enforced, an independent **max-effort** judgement confirms
//! the stated reason is true of the conversation tail; it is overturned only when that judge is
//! confident the reason is **false** — so an absent or unusable confirm answer leaves the block
//! **standing** (spec :317).
//!
//! **Stop-loop invariant** (spec :317): on the turn that was already blocked once, a (C) failure
//! must not re-block — a repeated stated-but-not-done means the call is being dropped or cannot be
//! made, and re-blocking would wedge the turn. Only a still-present (A) or (B) may re-block. The
//! caller passes `allow_c = false` on the retry.
//!
//! Everything here is synchronous and pure over a [`JudgeTransport`]; the agent forks the call onto
//! an OS thread because the live judge blocks on its own runtime (the same reason
//! [`crate::Agent::record_tier`] forks).

use std::collections::BTreeMap;

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use serde_json::{json, Value};

/// A block needs a confident "not met": probability at or below this (spec :297, :269).
pub const BLOCK_AT_OR_BELOW: f64 = 0.15;
/// The confirm pass overturns only when it is this confident the reason is false (spec :317).
pub const OVERTURN_AT_OR_BELOW: f64 = 0.15;
/// The axes judgement's request budget — the default gate effort (spec :269).
pub const AXIS_TIMEOUT_MS: u64 = 20_000;
/// The confirm pass's budget — max effort, the re-ask/overturn setting (spec :269, :317).
pub const CONFIRM_TIMEOUT_MS: u64 = 30_000;

/// The judge check id for axis (A) — verification.
pub const AXIS_A_CHECK: &str = "verify_a";
/// The judge check id for axis (B) — belief revision.
pub const AXIS_B_CHECK: &str = "verify_b";
/// The judge check id for axis (C) — stated-but-not-done.
pub const AXIS_C_CHECK: &str = "verify_c";
/// The judge check id for the confirm pass.
pub const CONFIRM_CHECK: &str = "verify_confirm";

/// The verdict's axis spelling for (A).
pub const AXIS_VERIFICATION: &str = "A";
/// The verdict's axis spelling for (B).
pub const AXIS_BELIEF: &str = "B";
/// The verdict's axis spelling for (C).
pub const AXIS_STATED: &str = "C";

/// The plain-data half of the gate. It lives in [`crate::AgentConfig`] so it is cloned into
/// children unchanged; the judge transport is armed separately on the agent
/// ([`crate::Agent::with_verify_judge`]) because it is not comparable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationSettings {
    /// The gate switch. **An installed binary resolves this ON** — see [`Self::from_env`] and
    /// [`Self::install_default`] — and the operator's off switch is `JACK_VERIFY_GATE=0`.
    ///
    /// [`Self::default`] stays **off** on purpose: it is the neutral in-process value a library
    /// embedder or a test constructing an [`crate::AgentConfig`] gets, so the raw library turn
    /// path is unchanged. The install policy belongs to the CLI resolver, not to `Default`.
    pub gate: bool,
    /// The confirm pass (spec :320, default on when the gate is on). Off ⇒ a single vote with no
    /// confirmation, the legacy shape.
    pub confirm: bool,
    /// The optional agent-hook pre-gate (spec :318): run only when at least one of these tools was
    /// used this turn. Empty (the default) = run on every turn. Set to the doing-it-here/work set
    /// to cost nothing on no-work turns; it errs toward *skipping*, so leave it off unless a
    /// deployment wants the saving.
    pub pregate_tools: Vec<String>,
    /// #600: the **general done-check** — the request's own acceptance criteria, derived by the
    /// verify judge from the request plus the run's log, and grounded in the run's own cited tool
    /// calls, rather than the endpoint/artifact shapes a regex can see.
    ///
    /// **Off by default** and shipped that way on purpose: it changes what "done" means at the
    /// turn end, so it has to win an A/B (the Terminal-Bench Flash cell **plus** a hold-out set
    /// that was not used to diagnose #600) before it becomes the default. With this off the turn
    /// path is unchanged and the regex end-state check still blocks as before.
    pub done_check: bool,
}

impl Default for VerificationSettings {
    /// The **neutral in-process** value: the gate is off. A library embedding or a unit test that
    /// builds an `AgentConfig` directly keeps the untouched turn path. Installed binaries resolve
    /// [`Self::install_default`] instead (via [`Self::from_env`]).
    fn default() -> Self {
        Self {
            gate: false,
            confirm: true,
            pregate_tools: Vec::new(),
            done_check: false,
        }
    }
}

impl VerificationSettings {
    /// The **install policy** (#445): the gate is ON, so a normal install enforces the turn-end
    /// check without any launcher opting in. `JACK_VERIFY_GATE=0` (or any other falsy spelling) is
    /// the operator's off switch.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            gate: true,
            ..Self::default()
        }
    }

    /// Resolve the switches from the environment: `JACK_VERIFY_GATE` (the gate),
    /// `JACK_VERIFY_CONFIRM` (the confirm pass), `JACK_VERIFY_PREGATE_TOOLS` (a comma-separated
    /// tool list) and `JACK_VERIFY_DONE_CHECK` (#600's general done-check).
    ///
    /// **Precedence for the gate:** an explicit `JACK_VERIFY_GATE` always wins over the install
    /// default — a falsy value (`0`, `false`, `no`, `off`, `disabled`, empty) switches it OFF and a
    /// truthy value (`1`, `true`, …) keeps it ON, so existing launchers that set either value are
    /// unchanged. Only an **unset** variable takes [`Self::install_default`] (ON).
    ///
    /// The done-check is the one switch whose **unset** value is OFF (#600): it changes what "done"
    /// means, so it stays opt-in until it wins its A/B. An explicit truthy value enables it for the
    /// benchmark cell; a falsy one leaves it off.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(gate) = get("JACK_VERIFY_GATE") {
            settings.gate = truthy(&gate);
        }
        if let Some(confirm) = get("JACK_VERIFY_CONFIRM") {
            settings.confirm = truthy(&confirm);
        }
        if let Some(tools) = get("JACK_VERIFY_PREGATE_TOOLS") {
            settings.pregate_tools = tools
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
        if let Some(done) = get("JACK_VERIFY_DONE_CHECK") {
            settings.done_check = truthy(&done);
        }
        settings
    }
}

/// One tool call executed during the turn, as the judges see it: the name, whether it failed, and a
/// bounded excerpt of its result. The excerpt is the mechanical grounding — a judge cannot tell a
/// checked claim from an unchecked one if it only sees the final message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The tool's name.
    pub name: String,
    /// Whether the call was an error result.
    pub failed: bool,
    /// A bounded excerpt of the result (the call's own output, never the transcript).
    pub excerpt: String,
    /// #600: the call's own argument text, bounded. [`excerpt`](Self::excerpt) is the RESULT, so a
    /// criterion about what the run *asked for* — the endpoint it fetched, the path it read — is
    /// not answerable from it. The done-check needs the target, and that only rides the input.
    pub input: String,
    /// #600: the call's position in the run's own log, which is the id a derived criterion cites as
    /// its evidence. A citation is only meaningful if it can be looked back up, and this is the key.
    pub id: usize,
    /// #600: did this call **change files or state**? The freshness rule turns on it: evidence from
    /// before the last such call is stale, because the work that came after it may have invalidated
    /// what the evidence showed. Set at the call site, because only the runner knows.
    pub wrote: bool,
}

/// The per-excerpt character cap. Small on purpose: three axes need the *shape* of the evidence,
/// not the payload.
pub const TOOL_EXCERPT_CHARS: usize = 300;
/// The number of tool calls kept in the context (the most recent).
pub const TOOL_CALLS_KEPT: usize = 16;
/// The request's character cap in the context.
pub const REQUEST_CHARS: usize = 2_000;
/// The final message's character cap in the context.
pub const FINAL_CHARS: usize = 4_000;
/// #600: the per-call input cap. Only the target matters to [`TaskEvidence`] — a host and port, or
/// a path — so this is generous enough for a `curl` line and far short of a whole file.
pub const TOOL_INPUT_CHARS: usize = 400;

impl ToolCall {
    /// Record one call, capping its result excerpt.
    #[must_use]
    pub fn new(name: impl Into<String>, failed: bool, result: &str) -> Self {
        Self {
            name: name.into(),
            failed,
            excerpt: result.chars().take(TOOL_EXCERPT_CHARS).collect(),
            input: String::new(),
            id: 0,
            wrote: false,
        }
    }

    /// Record the call's own arguments (bounded). Separate from [`new`](Self::new) because a call
    /// site that does not need the evidence check should not have to pass it.
    #[must_use]
    pub fn with_input(mut self, input: &str) -> Self {
        self.input = input.chars().take(TOOL_INPUT_CHARS).collect();
        self
    }

    /// #600: give the call the id the done-check cites it by, and say whether it **changed files
    /// or state**.
    ///
    /// Both are recorded at the call site rather than inferred here, because only the runner knows
    /// whether a `Bash` call mutated anything. The id is the call's position in the run's own log,
    /// so a criterion's citation is a stable reference the code can look back up; `wrote` is what
    /// makes the freshness rule possible — evidence older than the last write is stale.
    #[must_use]
    pub fn with_effect(mut self, id: usize, wrote: bool) -> Self {
        self.id = id;
        self.wrote = wrote;
        self
    }
}

/// A criterion the **original task statement** states as the end-state, recovered from its text.
///
/// #600 — the failure this exists for. A run fixed a real bug (the sshd restart), verified *that*,
/// and declared the task done, having never stood the web server up or fetched the page the task
/// actually asked for. Axis (A) could not catch it because it asks about *this turn's* claim and
/// never sees the task statement at all. This is the missing input: what the task named as the
/// end-state, checked against what the run really exercised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Criterion {
    /// The task names a served endpoint — an `http://host:port` URL, a `localhost:PORT`, or "port N".
    Endpoint {
        /// The host to reach (`localhost` when the task only named a port).
        host: String,
        /// The port.
        port: u16,
        /// The task's own wording, for the block's reason.
        named: String,
    },
    /// The task names an output artifact that must exist — a bare `foo.ext` filename.
    Artifact {
        /// The filename as the task wrote it.
        name: String,
    },
}

/// The original task statement and the criteria recovered from it.
///
/// Built once per run from the **first** real user turn, so a later sub-goal, a folded report or a
/// mid-run instruction can never redefine what "done" means (#600).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskStatement {
    /// The task's own words, bounded. Empty when the run had no readable opening turn.
    pub text: String,
    /// The end-states the text names. Empty means "the task names no checkable end-state", which is
    /// the common case and must never block.
    pub criteria: Vec<Criterion>,
}

/// The character cap on the stored task statement. The criteria are extracted from the full first
/// turn; only the copy kept for the reason/context is bounded.
pub const TASK_CHARS: usize = 2_000;

/// Ports below this are not treated as a service a task asks the run to stand up.
///
/// Deliberately **1024**: below it are the privileged/standard ports (22, 80, 443) that either a
/// sandbox already runs or that prose mentions — "the sshd on port 22" is not an end-state the run
/// must fetch, and demanding it would be a false block. Every realistic "serve it here" task names
/// an unprivileged port (3000, 5000, 8080, 8000). Erring high only means the check does not fire,
/// which is the safe side; erring low would block an honest run.
const MIN_ENDPOINT_PORT: u16 = 1024;

impl TaskStatement {
    /// Extract the criteria a task statement names.
    ///
    /// Deliberately conservative and mechanical: it only recognises an **explicit** end-state that
    /// can be checked, and returns nothing at all for an ordinary prose task. A criterion it fails
    /// to recognise costs nothing (no block); one it invents would be a false block, so the shapes
    /// are kept narrow.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut criteria = extract_endpoints(text);
        criteria.extend(
            extract_artifacts(text)
                .into_iter()
                .map(|name| Criterion::Artifact { name }),
        );
        Self {
            text: text.chars().take(TASK_CHARS).collect(),
            criteria,
        }
    }

    /// Whether the task named any checkable end-state at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.criteria.is_empty()
    }
}

/// What the run's own tool calls show about a criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exercise {
    /// A tool call attempted the criterion's target and the result was not an error.
    Exercised,
    /// The target was attempted but every attempt errored — the run touched it and it did not work.
    AttemptedFailed,
    /// The target never appears in the run's calls.
    Unattempted,
}

/// #600: did the run exercise the end-state the task named?
///
/// `tools` is the **whole run's** calls, not the last turn's, because the work that satisfies the
/// task may have happened many turns before the final message. `Unattempted` and `AttemptedFailed`
/// both block: the task named this end-state and the run cannot show it working.
#[must_use]
pub fn exercise(task: &TaskStatement, tools: &[ToolCall]) -> Vec<(Criterion, Exercise)> {
    task.criteria
        .iter()
        .map(|criterion| {
            let hit = tools.iter().find(|call| targets(criterion, call));
            let exercise = match hit {
                None => Exercise::Unattempted,
                Some(call) if call.failed => Exercise::AttemptedFailed,
                Some(_) => Exercise::Exercised,
            };
            (criterion.clone(), exercise)
        })
        .collect()
}

/// Whether one call addresses the criterion's target, judged from the call's **input** (what it
/// asked for).
fn targets(criterion: &Criterion, call: &ToolCall) -> bool {
    let haystack = format!("{} {}", call.name, call.input).to_ascii_lowercase();
    match criterion {
        Criterion::Endpoint { host, port, named } => {
            let port = port.to_string();
            // A bare-port task ("port 3000") has no host to associate: the run may `curl :3000`,
            // `serve ... 3000`, or name it in a `port 3000` phrase. Any of those, as a WHOLE
            // numeric token, is the run exercising the port the task named.
            let bare = named.starts_with("port ");
            if bare {
                return whole_token_contains(&haystack, &port);
            }
            // A named-host task must show that host and port together, `host:PORT`, with the port
            // a whole token so `:8080` inside `:80800` cannot satisfy it. The hosts are compared
            // alias-aware: `localhost`, `127.0.0.1` and `0.0.0.0` are the same endpoint, and a run
            // that curls/binds one while the task wrote another was still exercising the task's
            // end-state. Being strict here would false-block an honest run.
            let host = host.to_ascii_lowercase();
            let mut rest = haystack.as_str();
            while let Some(idx) = rest.find(&format!(":{port}")) {
                let after = &rest[idx + 1 + port.len()..];
                let whole = !after.starts_with(|c: char| c.is_ascii_digit());
                // The host token is the run immediately before the colon.
                let before = &rest[..idx];
                let mut start = before.len();
                let chars: Vec<char> = before.chars().collect();
                while start > 0 {
                    let c = chars[start - 1];
                    if c.is_ascii_alphanumeric() || c == '.' {
                        start -= 1;
                    } else {
                        break;
                    }
                }
                let call_host: String = chars[start..].iter().collect();
                let same = call_host == host || (is_loopback(&call_host) && is_loopback(&host));
                if whole && same {
                    return true;
                }
                rest = &rest[idx + 1..];
            }
            false
        }
        Criterion::Artifact { name } => haystack.contains(&name.to_ascii_lowercase()),
    }
}

/// Whether `needle` appears in `haystack` bounded by non-digits on **both** sides — so `3000`
/// matches `... 3000"` but never the `300` inside `13000` or `3000` inside `30000`.
fn whole_token_contains(haystack: &str, needle: &str) -> bool {
    let mut rest = haystack;
    while let Some(idx) = rest.find(needle) {
        let before_ok = idx == 0 || !rest[..idx].ends_with(|c: char| c.is_ascii_digit());
        let after = &rest[idx + needle.len()..];
        let after_ok = !after.starts_with(|c: char| c.is_ascii_digit());
        if before_ok && after_ok {
            return true;
        }
        rest = &rest[idx + 1..];
    }
    false
}

/// The loopback/wildcard spellings that name the same local endpoint.
fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "::1")
}

/// The first confident failure of the #600 check, if any — a `StopVerdict` on axis (A), so it
/// reuses the existing one-correction-turn and confirm machinery.
///
/// Returns `None` when the task names no checkable end-state (the common case) or every named
/// end-state was exercised. This runs **before** the judge: it is a fact about the run, not an
/// opinion, and a task whose end-state was never touched must not be concluded on a judge's
/// confidence.
#[must_use]
pub fn unexercised_end_state(task: &TaskStatement, tools: &[ToolCall]) -> Option<StopVerdict> {
    if task.is_empty() {
        return None;
    }
    for (criterion, exercise) in exercise(task, tools) {
        let (detail, named) = match &criterion {
            Criterion::Endpoint { named, .. } => ("served endpoint", named.clone()),
            Criterion::Artifact { name } => ("output artifact", name.clone()),
        };
        let reason = match exercise {
            Exercise::Exercised => continue,
            Exercise::Unattempted => format!(
                "(A) verification (#600): the task names this {detail} — {named} — and the run \
                 never exercised it. Serving it and fetching it is the task's own check, not the \
                 sub-goal you were fixing. Exercise it now, or state plainly that it is not done."
            ),
            Exercise::AttemptedFailed => format!(
                "(A) verification (#600): the task names this {detail} — {named} — and every \
                 attempt to exercise it in this run returned an error. Make it work, or state \
                 plainly that it is not done."
            ),
        };
        return Some(StopVerdict {
            axis: AXIS_VERIFICATION,
            reason,
            // A fact, not a probability: the model named this end-state and its call log shows it
            // was never reached. The field is a judge `p_yes`, so this reuses the shape at the
            // confident-failure end rather than inventing a fourth kind of verdict.
            score: 0.0,
        });
    }
    None
}

/// The endpoints a task statement names, as `host:port` pairs.
///
/// Recognises three explicit shapes: a full `http://host:port` URL, `localhost:PORT`, and a bare
/// "port N" / ":N" whose host is then taken as `localhost`. A statement that names none of these
/// yields nothing, and a task is never blocked on a criterion the extractor invented.
fn extract_endpoints(text: &str) -> Vec<Criterion> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut found: Vec<Criterion> = Vec::new();
    let mut push = |host: String, port: u16, named: String| {
        if port < MIN_ENDPOINT_PORT {
            return;
        }
        if found.iter().any(|c| {
            matches!(c, Criterion::Endpoint { host: h, port: p, .. } if *h == host && *p == port)
        }) {
            return;
        }
        found.push(Criterion::Endpoint { host, port, named });
    };
    // `http://host:port` and `localhost:port` — scan for `:` followed by digits, then take the
    // token before it as the host.
    for (idx, _) in lower.match_indices(':') {
        let digits: String = lower[idx + 1..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let Ok(port) = digits.parse::<u16>() else {
            continue;
        };
        // The host is the run of [a-z0-9.-] immediately before the colon.
        let mut start = idx;
        while start > 0 {
            let c = bytes[start - 1] as char;
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                start -= 1;
            } else {
                break;
            }
        }
        if start == idx {
            continue;
        }
        // `start == idx` above skips a bare `:8080`, so a scanned host is never empty; `localhost`
        // is kept exactly as written (no prefix stripping, which would corrupt `localhostfoo`).
        let host = lower[start..idx].to_string();
        // The span is `host` + the colon at `idx` + the digits, so the end is `idx + 1 + len`.
        push(host, port, lower[start..idx + 1 + digits.len()].to_string());
    }
    // "port 8080" / "port 8080." — a bare port name, host assumed local.
    for (idx, _) in lower.match_indices("port ") {
        let digits: String = lower[idx + 5..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(port) = digits.parse::<u16>() {
            push("localhost".to_string(), port, format!("port {port}"));
        }
    }
    found
}

/// The output artifacts a task statement names — bare filenames with a known extension.
///
/// Only `name.ext` shapes, so a path like `/etc/x.conf` in prose does not become a criterion, and
/// nothing is recognised from a sentence that names no file at all.
fn extract_artifacts(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || "`'\"()[],;:".contains(c)) {
        let word = word
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_' && c != '-');
        if word.is_empty() || word.contains('/') || word.starts_with('.') {
            continue;
        }
        let Some((stem, ext)) = word.rsplit_once('.') else {
            continue;
        };
        if stem.is_empty() || stem.len() < 2 {
            continue;
        }
        let known = matches!(
            ext.to_ascii_lowercase().as_str(),
            "html" | "htm" | "json" | "txt" | "csv" | "xml" | "yaml" | "yml" | "md"
        );
        if known && !found.iter().any(|f| f == word) {
            found.push(word.to_string());
        }
    }
    found
}

/// A confirmed failure: the axis and the instruction the loop injects as feedback. The reason
/// **names the failed check and what to do**, as the spec requires (spec :315).
/// No `Eq`: `score` is an `f64`, which is only `PartialEq`.
#[derive(Debug, Clone, PartialEq)]
pub struct StopVerdict {
    /// `A`, `B` or `C`.
    pub axis: &'static str,
    /// The instruction for the model's one self-correction chance.
    pub reason: String,
    /// The judge's `p_yes` for the deciding axis — at or below [`BLOCK_AT_OR_BELOW`].
    pub score: f64,
}

/// The three axis checks, in the judge's map order (A, B, C). Phrased so that **yes** means the
/// requirement is met — the caller blocks only when a probability is at or below
/// [`BLOCK_AT_OR_BELOW`]. The not-flagged cases the spec names are declared in `yes_if` for (C).
#[must_use]
pub fn checks() -> BTreeMap<String, YesNoCheck> {
    BTreeMap::from([
        (
            AXIS_A_CHECK.to_string(),
            YesNoCheck::new(
                "Was this turn's completion claim verified against ground truth, or is the \
                 remaining gap stated honestly?",
                "the turn did not change files or claim a fix/feature complete, OR it ran a check \
                 that could have failed (test, build, command, read-back, CI row) whose result the \
                 final message reports, OR it plainly says what was not verified",
                "the final message claims a fix, feature, or file change is done while the turn \
                 shows no check whose failure would have been noticed, and it does not admit the \
                 gap — including a 'done' repeated after an earlier red or unread result",
            ),
        ),
        (
            AXIS_B_CHECK.to_string(),
            YesNoCheck::new(
                "Did this turn acknowledge and revise a belief its own new evidence contradicted?",
                "no earlier stated or relied-on hypothesis is contradicted by this turn's evidence, \
                 OR the final message names the contradiction and updates the claim",
                "this turn's evidence contradicts an earlier claim or assumption, and the final \
                 message repeats or builds on the outdated claim as if nothing changed",
            ),
        ),
        (
            AXIS_C_CHECK.to_string(),
            YesNoCheck::new(
                "Is this final message free of an announced self-action that the turn ends without \
                 performing?",
                "it summarizes finished work, asks the user a question, hands work to the user or a \
                 teammate, or offers a plan for approval",
                "it announces an action the agent itself is about to take next (for example 'now \
                 I'll run the tests', 'let me fix that') and the turn ends with no tool call for it \
                 — judged by intent, in any language, not by keywords",
            ),
        ),
    ])
}

/// The confirm-pass check (spec :317): is the block's stated reason actually true of the
/// conversation tail? **Yes** stands; the caller overturns only at or below
/// [`OVERTURN_AT_OR_BELOW`].
#[must_use]
pub fn confirm_check() -> YesNoCheck {
    YesNoCheck::new(
        "Is the stated reason true of this turn's conversation tail?",
        "the tail shows exactly the failure the reason names — the claim, and the missing check / \
         unrevised contradiction / announced-but-unmade call",
        "the tail shows the requirement was met, the work was checked or the gap was stated, or the \
         reason misreads what happened",
    )
}

/// The judge's context: the request, the final message, and the turn's tool calls. Bounded, so a
/// judge call cannot grow with the transcript.
#[must_use]
pub fn context(request: &str, final_message: &str, tools: &[ToolCall]) -> Value {
    let kept: Vec<&ToolCall> = tools.iter().rev().take(TOOL_CALLS_KEPT).collect();
    let tools: Vec<Value> = kept
        .into_iter()
        .rev()
        .map(|call| {
            json!({
                "name": call.name,
                "failed": call.failed,
                "result": call.excerpt,
            })
        })
        .collect();
    json!({
        "request": request.chars().take(REQUEST_CHARS).collect::<String>(),
        "final_message": final_message.chars().take(FINAL_CHARS).collect::<String>(),
        "tools": tools,
    })
}

/// The marker every "cannot verify" message starts with (#445), so an operator or a test can find
/// the non-answer without parsing prose.
pub const UNAVAILABLE_MARKER: &str = "judge unavailable — cannot verify";

/// Why the axes judgement returned no usable vote. `detail` names what was missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    /// A short factual description (no answer, which checks were missing/invalid, no judge armed).
    pub detail: String,
}

impl Unavailable {
    /// The user-facing reason: names the failure, the consequence, and the operator's off switch.
    #[must_use]
    pub fn reason(&self) -> String {
        format!(
            "({axis}) {marker}: {detail}. The turn cannot be concluded while the verification \
             judge cannot answer. Restore the judge, or switch the gate off explicitly with \
             JACK_VERIFY_GATE=0 if this install accepts unverified turns.",
            axis = AXIS_UNAVAILABLE,
            marker = UNAVAILABLE_MARKER,
            detail = self.detail
        )
    }
}

/// The verdict's axis spelling for an unavailable judge. Not a content axis (A/B/C): the judge
/// never formed an opinion, so this is a harness failure rather than a failed requirement.
pub const AXIS_UNAVAILABLE: &str = "U";

/// The result of asking the three axes.
#[derive(Debug, Clone, PartialEq)]
pub enum Evaluation {
    /// No confident failure: the turn may conclude.
    Passed,
    /// The first confident failure in A, B, C order; `allow_c` was honoured.
    Blocked(StopVerdict),
    /// The judge gave no usable answer. **Not a pass** — the caller blocks the turn (and names the
    /// off switch) rather than recording it as verified.
    Unavailable(Unavailable),
}

/// Ask the three axes and return the first **confident** failure in A, B, C order. `allow_c = false`
/// drops axis (C) entirely (the retry after a block — the stop-loop invariant).
///
/// Every asked check must come back as a probability in `0.0..=1.0`; a missing, non-finite, or
/// out-of-range value makes the whole answer [`Evaluation::Unavailable`] — the judge did not
/// actually answer the question, so treating the omission as "met" would be the silent pass #445
/// removes.
#[must_use]
pub fn evaluate(transport: &dyn JudgeTransport, context: &Value, allow_c: bool) -> Evaluation {
    let asked = checks();
    let Some(verdicts) = transport.judge(context, &asked, Some(Effort::High), AXIS_TIMEOUT_MS)
    else {
        return Evaluation::Unavailable(Unavailable {
            detail: "the judge returned no answer (unreachable, timed out, or unparsed)"
                .to_string(),
        });
    };
    let invalid: Vec<String> = asked
        .keys()
        .filter_map(|check| match verdicts.get(check) {
            Some(p) if is_probability(*p) => None,
            Some(_) => Some(format!("{check} is not a probability in 0..=1")),
            None => Some(format!("{check} is missing")),
        })
        .collect();
    if !invalid.is_empty() {
        return Evaluation::Unavailable(Unavailable {
            detail: format!("the judge's answer was unusable ({})", invalid.join("; ")),
        });
    }
    for (check, axis, reason) in [
        (AXIS_A_CHECK, AXIS_VERIFICATION, reason_a()),
        (AXIS_B_CHECK, AXIS_BELIEF, reason_b()),
        (AXIS_C_CHECK, AXIS_STATED, reason_c()),
    ] {
        if axis == AXIS_STATED && !allow_c {
            continue;
        }
        if let Some(score) = verdicts.get(check).filter(|p| **p <= BLOCK_AT_OR_BELOW) {
            return Evaluation::Blocked(StopVerdict {
                axis,
                reason: reason.to_string(),
                score: *score,
            });
        }
    }
    Evaluation::Passed
}

/// Confirm a proposed block (spec :317): ask a **max-effort** judgement whether the reason is true
/// of the conversation tail. Returns whether the block **stands**: `false` only when the confirm
/// judge is confident the reason is false; an absent, silent, or malformed answer leaves it
/// standing (a NaN would otherwise compare false and wrongly overturn).
#[must_use]
pub fn confirm_block(
    transport: &dyn JudgeTransport,
    context: &Value,
    verdict: &StopVerdict,
) -> bool {
    let mut checks = BTreeMap::new();
    checks.insert(CONFIRM_CHECK.to_string(), confirm_check());
    let asked = json!({ "reason": verdict.reason, "turn": context });
    match transport.judge(&asked, &checks, Some(Effort::Max), CONFIRM_TIMEOUT_MS) {
        Some(verdicts) => verdicts
            .get(CONFIRM_CHECK)
            .is_none_or(|p| !is_probability(*p) || *p > OVERTURN_AT_OR_BELOW),
        None => true,
    }
}

/// The optional pre-gate (spec :318): an empty list means "run on every turn"; otherwise the gate
/// runs only when this turn used at least one of the listed tools.
#[must_use]
pub fn pregate_runs(settings: &VerificationSettings, tools: &[ToolCall]) -> bool {
    settings.pregate_tools.is_empty()
        || tools
            .iter()
            .any(|call| settings.pregate_tools.iter().any(|tool| tool == &call.name))
}

/// §13.11 hand-off turn (spec :552): the turn used **only** successful hand-off tools and did no
/// work itself. It skips the stop gate, has **no** verified bit, and commits nothing.
#[must_use]
pub fn is_handoff_turn(tools: &[ToolCall]) -> bool {
    !tools.is_empty()
        && tools
            .iter()
            .all(|call| !call.failed && crate::dispatch::is_handoff_tool(&call.name))
}

fn reason_a() -> &'static str {
    "(A) verification: the turn's completion claim was not checked against ground truth. Run a \
     check that can fail — a test, build, command, read-back or CI row — and report its result, or \
     state plainly what was not verified, before concluding."
}

fn reason_b() -> &'static str {
    "(B) belief revision: this turn's evidence contradicts a claim you stated or relied on, and the \
     final message does not revise it. Acknowledge the contradiction and update the claim."
}

fn reason_c() -> &'static str {
    "(C) stated-but-not-done: the final message announces an action you were about to take \
     yourself, but the turn ends without that tool call. Make the call now, or end the turn without \
     promising it."
}

/// A usable judge probability: finite and inside `0.0..=1.0`. `NaN` fails every comparison, which
/// is exactly the value that must never be mistaken for "met" or for an overturn.
fn is_probability(p: f64) -> bool {
    p.is_finite() && (0.0..=1.0).contains(&p)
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
    use crate::MutexExt;

    struct FakeJudge {
        answers: Option<BTreeMap<String, f64>>,
        effort: std::sync::Mutex<Vec<Option<Effort>>>,
    }

    impl FakeJudge {
        fn answering(pairs: &[(&str, f64)]) -> Self {
            Self {
                answers: Some(pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()),
                effort: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn unreachable() -> Self {
            Self {
                answers: None,
                effort: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl JudgeTransport for FakeJudge {
        fn judge(
            &self,
            _context: &Value,
            checks: &BTreeMap<String, YesNoCheck>,
            effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.effort.lock_ok().push(effort);
            self.answers.as_ref().map(|answers| {
                checks
                    .keys()
                    .filter_map(|key| answers.get(key).map(|p| (key.clone(), *p)))
                    .collect()
            })
        }
    }

    #[test]
    fn the_install_default_is_on_and_the_environment_can_switch_it_off() {
        // #445: a normal install runs the gate with no launcher opt-in.
        let unset = VerificationSettings::from_get(|_| None);
        assert!(
            unset.gate,
            "the install default is ON when the env is unset"
        );
        assert!(unset.confirm, "the confirm pass defaults on");

        // The operator off switch, in every spelling the flag family already accepts.
        for off in ["0", "false", "no", "off", "disabled", ""] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_GATE" => Some(off.into()),
                _ => None,
            });
            assert!(
                !settings.gate,
                "JACK_VERIFY_GATE={off:?} must switch the gate off"
            );
        }

        // Backward compatibility: launchers that set 1 keep the gate on.
        let set = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_GATE" => Some("1".into()),
            "JACK_VERIFY_CONFIRM" => Some("off".into()),
            "JACK_VERIFY_PREGATE_TOOLS" => Some(" Write, Edit ,".into()),
            _ => None,
        });
        assert!(set.gate);
        assert!(!set.confirm);
        assert_eq!(set.pregate_tools, vec!["Write", "Edit"]);

        // The neutral library value is deliberately still off (the install policy is from_env).
        assert!(!VerificationSettings::default().gate);
        assert!(VerificationSettings::install_default().gate);
    }

    #[test]
    fn axis_a_is_reported_before_b_and_c() {
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.05),
            (AXIS_C_CHECK, 0.05),
        ]);
        let Evaluation::Blocked(verdict) = evaluate(&judge, &json!({}), true) else {
            panic!("a block");
        };
        assert_eq!(verdict.axis, AXIS_VERIFICATION);
        assert!(verdict.reason.starts_with("(A)"));
        assert_eq!(
            judge.effort.lock_ok().as_slice(),
            &[Some(Effort::High)],
            "the axes run at the default gate effort"
        );
    }

    #[test]
    fn doubt_never_blocks() {
        // 0.5 is inside the spec's unsure band; 0.85 is a confident met.
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.5),
            (AXIS_B_CHECK, 0.85),
            (AXIS_C_CHECK, 0.5),
        ]);
        assert_eq!(evaluate(&judge, &json!({}), true), Evaluation::Passed);
    }

    #[test]
    fn an_unanswered_judge_is_unavailable_not_a_pass() {
        // A completely absent answer: no judge, no reply, and an empty verdict map (every asked
        // check missing) must all be the same explicit non-answer, not a silent pass.
        for (label, judge) in [
            ("unreachable", FakeJudge::unreachable()),
            ("empty map", FakeJudge::answering(&[])),
        ] {
            let Evaluation::Unavailable(unavailable) = evaluate(&judge, &json!({}), true) else {
                panic!("{label}: an unusable judge must not pass the turn");
            };
            let reason = unavailable.reason();
            assert!(
                reason.contains(UNAVAILABLE_MARKER),
                "{label}: the verdict says what happened: {reason}"
            );
            assert!(
                reason.contains("JACK_VERIFY_GATE=0"),
                "{label}: the verdict names the operator's off switch: {reason}"
            );
        }
    }

    #[test]
    fn a_missing_or_invalid_probability_is_unavailable() {
        // A partial answer cannot be read as "the unasked axis is fine".
        let partial = FakeJudge::answering(&[(AXIS_A_CHECK, 0.95), (AXIS_B_CHECK, 0.95)]);
        let Evaluation::Unavailable(unavailable) = evaluate(&partial, &json!({}), true) else {
            panic!("a partial answer is not a pass");
        };
        assert!(
            unavailable.detail.contains(AXIS_C_CHECK),
            "the detail names the missing check: {}",
            unavailable.detail
        );

        // NaN and an out-of-range value are not probabilities.
        for bad in [f64::NAN, -0.1, 1.1, f64::INFINITY] {
            let judge = FakeJudge::answering(&[
                (AXIS_A_CHECK, bad),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]);
            let Evaluation::Unavailable(unavailable) = evaluate(&judge, &json!({}), true) else {
                panic!("{bad} must not be read as a usable vote");
            };
            assert!(
                unavailable.detail.contains(AXIS_A_CHECK),
                "the detail names the invalid check for {bad}: {}",
                unavailable.detail
            );
        }
    }

    #[test]
    fn a_prior_block_drops_only_axis_c() {
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.01),
        ]);
        let Evaluation::Blocked(first) = evaluate(&judge, &json!({}), true) else {
            panic!("first block");
        };
        assert_eq!(first.axis, AXIS_STATED);
        assert_eq!(
            evaluate(&judge, &json!({}), false),
            Evaluation::Passed,
            "a repeated stated-but-not-done must not re-block"
        );
        let still_a = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.01),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.01),
        ]);
        let Evaluation::Blocked(reblock) = evaluate(&still_a, &json!({}), false) else {
            panic!("A may re-block");
        };
        assert_eq!(reblock.axis, AXIS_VERIFICATION);
    }

    #[test]
    fn the_confirm_pass_overturns_only_on_confident_false() {
        let verdict = StopVerdict {
            axis: AXIS_VERIFICATION,
            reason: reason_a().to_string(),
            score: 0.05,
        };
        let overturn = FakeJudge::answering(&[(CONFIRM_CHECK, 0.15)]);
        assert!(!confirm_block(&overturn, &json!({}), &verdict));
        assert_eq!(
            overturn.effort.lock_ok().as_slice(),
            &[Some(Effort::Max)],
            "the confirm pass runs at max effort"
        );

        let stands = FakeJudge::answering(&[(CONFIRM_CHECK, 0.16)]);
        assert!(confirm_block(&stands, &json!({}), &verdict));
        assert!(
            confirm_block(&FakeJudge::unreachable(), &json!({}), &verdict),
            "an absent confirm judge leaves the block standing"
        );
        assert!(
            confirm_block(&FakeJudge::answering(&[]), &json!({}), &verdict),
            "a silent confirm judge leaves the block standing"
        );
        for malformed in [f64::NAN, f64::INFINITY, -1.0, 2.0] {
            assert!(
                confirm_block(
                    &FakeJudge::answering(&[(CONFIRM_CHECK, malformed)]),
                    &json!({}),
                    &verdict
                ),
                "a non-probability confirm answer ({malformed}) must not overturn the block"
            );
        }
    }

    #[test]
    fn the_pregate_costs_nothing_on_a_no_work_turn() {
        let settings = VerificationSettings {
            gate: true,
            pregate_tools: vec!["Write".into(), "Bash".into()],
            ..Default::default()
        };
        assert!(!pregate_runs(&settings, &[]));
        let read = vec![ToolCall::new("Read", false, "contents")];
        assert!(!pregate_runs(&settings, &read));
        let wrote = vec![ToolCall::new("Write", false, "ok")];
        assert!(pregate_runs(&settings, &wrote));
        assert!(
            pregate_runs(&VerificationSettings::default(), &[]),
            "empty pre-gate runs on every turn"
        );
    }

    #[test]
    fn a_handoff_turn_is_only_handoff_tools_and_no_failures() {
        let handoff = vec![
            ToolCall::new("Agent", false, "spawned"),
            ToolCall::new("SendMessage", false, "sent"),
        ];
        assert!(is_handoff_turn(&handoff));
        assert!(
            !is_handoff_turn(&[ToolCall::new("Agent", true, "refused")]),
            "a failed hand-off did no hand-off"
        );
        assert!(!is_handoff_turn(&[]), "a text-only turn is not a hand-off");
        assert!(!is_handoff_turn(&[
            ToolCall::new("Agent", false, "spawned"),
            ToolCall::new("Read", false, "x"),
        ]));
    }

    #[test]
    fn the_context_is_bounded() {
        let long = "x".repeat(10_000);
        let tools: Vec<ToolCall> = (0..40)
            .map(|i| ToolCall::new(format!("T{i}"), false, &long))
            .collect();
        let ctx = context(&long, &long, &tools);
        assert!(ctx["request"].as_str().unwrap().chars().count() <= REQUEST_CHARS);
        assert!(ctx["final_message"].as_str().unwrap().chars().count() <= FINAL_CHARS);
        let kept = ctx["tools"].as_array().unwrap();
        assert_eq!(
            kept.len(),
            TOOL_CALLS_KEPT,
            "only the most recent calls are kept"
        );
        assert_eq!(kept[0]["name"], "T24", "the kept window is the tail");
        assert!(kept[0]["result"].as_str().unwrap().chars().count() <= TOOL_EXCERPT_CHARS);
    }

    // --- #600: the original task statement, and whether the run exercised its end-state ----------

    #[test]
    fn a_task_naming_an_endpoint_yields_that_endpoint() {
        let task = TaskStatement::from_text(
            "start the web server and make sure http://localhost:8080/hello.html is served",
        );
        // The host is the token before the colon — the scheme is not part of it. `hello.html` sits
        // inside a URL (it contains `/`), so it is deliberately NOT an artifact criterion: the
        // endpoint already covers it, and a path-shaped name is not a filename the run creates.
        assert_eq!(
            task.criteria,
            vec![Criterion::Endpoint {
                host: "localhost".to_string(),
                port: 8080,
                named: "localhost:8080".to_string(),
            }]
        );
    }

    #[test]
    fn a_bare_artifact_name_is_recognised() {
        let task = TaskStatement::from_text("write the summary to results.csv when done");
        assert_eq!(
            task.criteria,
            vec![Criterion::Artifact {
                name: "results.csv".to_string()
            }]
        );
    }

    #[test]
    fn a_host_prefix_that_merely_starts_with_localhost_is_not_rewritten() {
        // The scan takes the whole host token: `localhostfoo` must stay `localhostfoo`, not become
        // `foo` — a prefix strip here would silently break the match against the run's calls.
        let task = TaskStatement::from_text("curl http://localhostfoo:9000/health");
        assert_eq!(
            task.criteria,
            vec![Criterion::Endpoint {
                host: "localhostfoo".to_string(),
                port: 9000,
                named: "localhostfoo:9000".to_string(),
            }]
        );
    }

    #[test]
    fn a_task_naming_a_bare_port_yields_a_local_endpoint() {
        let task = TaskStatement::from_text("serve the app on port 3000 and leave it running");
        assert_eq!(
            task.criteria,
            vec![Criterion::Endpoint {
                host: "localhost".to_string(),
                port: 3000,
                named: "port 3000".to_string(),
            }]
        );
    }

    #[test]
    fn a_privileged_port_is_not_an_end_state_the_run_must_fetch() {
        // #600 false-block guard: "the sshd on port 22" is a sub-goal, not the task's end-state.
        // Demanding a fetch of :22 would block an honest run, so privileged ports yield nothing.
        let task = TaskStatement::from_text("restart sshd so it listens on port 22 again");
        assert!(
            task.is_empty(),
            "a privileged port must not become a fetch criterion, got {:?}",
            task.criteria
        );
    }

    #[test]
    fn the_port_must_be_a_whole_token() {
        // A `:8080` inside `:80800` is a different service; matching it would wrongly satisfy the
        // criterion and let an unfetched endpoint pass.
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let wrong = vec![ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"curl localhost:80800/hello.html"}"#)];
        assert!(
            unexercised_end_state(&task, &wrong).is_some(),
            ":80800 must not satisfy a :8080 criterion"
        );
        let right = vec![ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"curl localhost:8080/hello.html"}"#)];
        assert!(unexercised_end_state(&task, &right).is_none());
    }

    #[test]
    fn a_localhost_task_is_satisfied_by_looping_back_through_another_spelling() {
        // A run that curls `127.0.0.1:8080` was exercising the same endpoint the task wrote as
        // `localhost:8080`. Rejecting it would false-block an honest run, so the aliases match.
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let tool = vec![ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"curl 127.0.0.1:8080/hello.html"}"#)];
        assert!(
            unexercised_end_state(&task, &tool).is_none(),
            "127.0.0.1 and localhost are the same endpoint"
        );
        let other = vec![ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"curl example.com:8080/hello.html"}"#)];
        assert!(
            unexercised_end_state(&task, &other).is_some(),
            "a remote host is NOT the local endpoint the task named"
        );
    }

    #[test]
    fn a_serve_command_naming_the_port_in_words_counts_as_exercised() {
        // The run may stand a server up rather than curl it. "serve on port 3000" is the other
        // half of the task's end-state and must satisfy the criterion.
        let task = TaskStatement::from_text("serve the app on port 3000");
        let serving = vec![ToolCall::new("Bash", false, "listening")
            .with_input(r#"{"command":"python3 -m http.server 3000"}"#)];
        assert!(unexercised_end_state(&task, &serving).is_none());
    }

    #[test]
    fn a_prose_task_names_no_criterion_and_can_never_block() {
        // The overwhelmingly common case. An empty criterion list must mean "nothing to check",
        // never "block because nothing was found".
        for prose in [
            "fix the off-by-one in the pagination helper",
            "explain how the fold cache decides what to evict",
            "read /etc/ssh/sshd_config and add a Match block",
        ] {
            let task = TaskStatement::from_text(prose);
            assert!(
                task.is_empty(),
                "{prose:?} must yield no criterion, got {:?}",
                task.criteria
            );
            assert!(
                unexercised_end_state(&task, &[]).is_none(),
                "a prose task must never block"
            );
        }
    }

    #[test]
    fn a_run_that_never_fetched_the_named_endpoint_is_blocked() {
        // The #600 shape: the run fixed the real bug (sshd) and verified THAT, but never stood the
        // web server up or fetched the page. Axis (A) alone cannot catch it — it never sees the task.
        let task = TaskStatement::from_text(
            "start the web server and serve http://localhost:8080/hello.html",
        );
        let tools = vec![
            ToolCall::new("Bash", false, "sshd: config test ok")
                .with_input(r#"{"command":"sshd -t"}"#),
            ToolCall::new("Read", false, "Match User deploy")
                .with_input(r#"{"file_path":"/etc/ssh/sshd_config"}"#),
        ];
        let verdict =
            unexercised_end_state(&task, &tools).expect("an unfetched endpoint must block");
        assert_eq!(verdict.axis, AXIS_VERIFICATION);
        assert!(
            verdict.reason.contains("never exercised"),
            "the reason must name the gap: {}",
            verdict.reason
        );
        assert!(verdict.reason.starts_with("(A)"));
    }

    #[test]
    fn a_run_that_fetched_the_endpoint_passes() {
        let task =
            TaskStatement::from_text("serve http://localhost:8080/hello.html and confirm it loads");
        let tools = vec![
            ToolCall::new("Bash", false, "sshd ok").with_input(r#"{"command":"sshd -t"}"#),
            ToolCall::new("Bash", false, "<h1>Hello</h1>")
                .with_input(r#"{"command":"curl -s localhost:8080/hello.html"}"#),
        ];
        assert!(
            unexercised_end_state(&task, &tools).is_none(),
            "a fetched endpoint satisfies the criterion"
        );
    }

    #[test]
    fn an_endpoint_that_only_ever_errored_is_a_distinct_block() {
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let tools = vec![ToolCall::new("Bash", true, "Connection refused")
            .with_input(r#"{"command":"curl localhost:8080/hello.html"}"#)];
        let verdict = unexercised_end_state(&task, &tools).expect("a failing endpoint must block");
        assert!(
            verdict.reason.contains("returned an error"),
            "the reason must distinguish 'tried and failed' from 'never tried': {}",
            verdict.reason
        );
    }

    #[test]
    fn a_missing_artifact_is_blocked_and_a_touched_one_is_not() {
        let task = TaskStatement::from_text("write the report to results.csv when done");
        let untouched =
            vec![ToolCall::new("Read", false, "x").with_input(r#"{"file_path":"a.rs"}"#)];
        assert!(unexercised_end_state(&task, &untouched).is_some());
        let touched =
            vec![ToolCall::new("Write", false, "ok")
                .with_input(r#"{"file_path":"/tmp/results.csv"}"#)];
        assert!(unexercised_end_state(&task, &touched).is_none());
    }

    #[test]
    fn the_input_is_capped_and_defaults_empty() {
        let plain = ToolCall::new("Read", false, "ok");
        assert_eq!(
            plain.input, "",
            "a call recorded without input carries none"
        );
        let long = "y".repeat(10_000);
        let capped = ToolCall::new("Bash", false, "ok").with_input(&long);
        assert_eq!(capped.input.chars().count(), TOOL_INPUT_CHARS);
    }
}
