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
//! **#600 — the general done-check (opt-in).** The axes above ask about *this turn's claim* and
//! never see what the run was opened with. `configure-git-webserver` is the failure that needs:
//! the run found a real sshd bug, fixed it, verified **that**, and declared the task done without
//! ever serving the page the task named. The missing input is the **request's own acceptance
//! criteria**, each grounded in a tool call from the run's log:
//!
//! 1. a bounded, non-streamed provider side-call derives the criteria the request implies and
//!    cites — per criterion — the id of the call whose output shows it holds, or nothing;
//! 2. **code, not the model, checks every citation** ([`check_citations`]): the call exists, it
//!    succeeded, and it ran **after** the run's last state-changing call. Evidence from before a
//!    change is stale — the general form of "verified its own sub-fix, not the task";
//! 3. each criterion left unverified is one bounded steer ([`unverified_reason`]). After the bound
//!    the run may finish, but the unverified criteria are reported, never dropped silently.
//!
//! **Placement decision: a provider-shaped seam, not the Hunch judge.** [`JudgeTransport`]'s
//! answer is one probability per check id ([`BTreeMap`]`<String, f64>`) and carries no free text,
//! so a criterion's text *plus the id it cites* cannot ride that wire; and the issue's own tests
//! must be driven by a scripted provider, which a Hunch-shaped seam could not be. [`CriteriaDeriver`]
//! is therefore its own trait, shaped like a provider call (bounded text in, bounded text out) so an
//! implementation is a thin wrapper over [`jack_provider::Provider`] — jack-core's one hard
//! dependency — and so the tests drive it through [`crate::testing::StubProvider`] with no network.
//! **The trait is defined here; its live implementation is the wiring layer's**, exactly as
//! [`JudgeTransport`] is defined here and implemented against the live judge elsewhere. The regex
//! extractor ([`Criterion`], [`TaskStatement::from_text`]) survives only as a **hint** passed to the
//! deriver: once the done-check is on, it must not block on its own.
//!
//! The whole check sits behind [`VerificationSettings::done_check`], **off by default**: it changes
//! what "done" means, so it has to win an A/B (the Terminal-Bench Flash cell plus a hold-out set
//! that was not used to diagnose #600) before it becomes the default.
//!
//! Everything here is synchronous and pure over its seams — a [`JudgeTransport`] for the axes, a
//! [`CriteriaDeriver`] for #600's criteria; the agent forks the call onto an OS thread because the
//! live judge blocks on its own runtime (the same reason [`crate::Agent::record_tier`] forks).

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::Stream;
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Message, Provider, Request, Role};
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

// --- #600: the general done-check — criteria from the request, citations checked by code -------

/// One acceptance criterion the deriver recovered from the original request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedCriterion {
    /// The criterion in the deriver's own words, e.g. `hello.html is served over HTTP on :8080`.
    pub text: String,
    /// The [`ToolCall::id`] whose output shows the criterion holds, or `None` when the deriver
    /// found nothing in the log that shows it.
    pub evidence: Option<usize>,
}

/// The character cap on one derived criterion's text.
pub const CRITERION_CHARS: usize = 240;
/// The most criteria one derivation may contribute. A request implies a handful; an unbounded list
/// would turn the one bounded steer into a wall of demands.
pub const MAX_CRITERIA: usize = 8;
/// The number of tool calls the derivation is shown. Larger than [`TOOL_CALLS_KEPT`] because a
/// criterion may cite a late call, and a log the model cannot see is a log it cannot cite; a call
/// older than this window reads as [`Unverified::Missing`], which costs one bounded steer, never a
/// silent pass.
pub const DERIVE_CALLS_KEPT: usize = 24;

/// The bounded, non-streamed model side-call that turns the request into criteria.
///
/// **Why this is a provider-shaped seam and not the Hunch judge** (#600, recorded decision):
/// [`JudgeTransport::judge`] answers one probability per check id and carries **no free text**, so a
/// criterion's own wording plus the call id it cites cannot ride that wire at all; and the issue's
/// tests must be driven by a scripted provider, which a Hunch-shaped seam could not be. This trait
/// is Jack's own, implemented over [`jack_provider::Provider`] (this crate's one hard dependency),
/// which is also what keeps it unit-testable through [`crate::testing::StubProvider`].
///
/// `task` is the regex extractor's **hint** ([`TaskStatement::from_text`]) — an end-state the text
/// named in so many words. It is an input, never a verdict: once the done-check is on, the extractor
/// must not block on its own.
///
/// `None` means the deriver gave no usable answer. Per the standing rule — **never block on doubt** —
/// the caller must treat that as "no criteria known", not as a failure.
pub trait CriteriaDeriver: Send + Sync {
    /// Derive the request's acceptance criteria, citing call ids from `calls` as evidence.
    fn derive(
        &self,
        request: &str,
        task: &TaskStatement,
        calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>>;
}

/// Why one criterion has no valid evidence. This is the block's reason text, and what the final
/// report shows when the bounded steer did not resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unverified {
    /// The criterion cites no call at all — nothing in the log was offered to show it holds.
    NoEvidence {
        /// The criterion's own wording.
        text: String,
    },
    /// The cited id is not in the run's log: the call never happened, or it is outside the window
    /// the caller kept.
    Missing {
        /// The criterion's own wording.
        text: String,
        /// The cited id.
        id: usize,
    },
    /// The cited call exists but returned an error — the run tried and it did not work.
    Failed {
        /// The criterion's own wording.
        text: String,
        /// The cited id.
        id: usize,
    },
    /// The cited call is **older than the run's last state-changing call**, so the work that came
    /// after it may have invalidated what it showed. This is #600's actual failure: the run
    /// verified its own sshd sub-fix and cited that, not the served page.
    Stale {
        /// The criterion's own wording.
        text: String,
        /// The cited id.
        id: usize,
    },
}

impl Unverified {
    /// The criterion's own wording — what the steer and the report quote.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::NoEvidence { text }
            | Self::Missing { text, .. }
            | Self::Failed { text, .. }
            | Self::Stale { text, .. } => text,
        }
    }

    /// The id the criterion cited, when it cited one.
    #[must_use]
    pub fn id(&self) -> Option<usize> {
        match self {
            Self::NoEvidence { .. } => None,
            Self::Missing { id, .. } | Self::Failed { id, .. } | Self::Stale { id, .. } => {
                Some(*id)
            }
        }
    }

    /// One factual clause saying *why* this criterion is unverified — for the visible final report,
    /// which must distinguish "never tried" from "tried and failed" from "older than the last edit".
    #[must_use]
    pub fn explain(&self) -> String {
        match self {
            Self::NoEvidence { .. } => "no tool call was cited to show it".to_string(),
            Self::Missing { id, .. } => {
                format!("the cited call #{id} is not in the run's log")
            }
            Self::Failed { id, .. } => format!("the cited call #{id} returned an error"),
            Self::Stale { id, .. } => {
                format!("the cited call #{id} ran before the run's last change")
            }
        }
    }
}

/// **Code checks each citation** — pure, no judge, no agent, no provider.
///
/// A citation is valid only when all three hold, in this order:
///
/// 1. the call with that [`ToolCall::id`] **exists** in `calls`;
/// 2. it **succeeded** (`!failed`);
/// 3. it is **not older than the run's last state-changing call** (`wrote == true`), because the
///    work that came after it may have invalidated what it showed.
///
/// The freshness boundary is derived **once** from `calls` (`rposition`), never rescanned per
/// criterion. A run with no `wrote` call has no boundary at all, so only (1) and (2) apply — that is
/// what keeps a research/no-change answer from being blocked.
///
/// The comparison is *older than* (`id < boundary`), not *after* (`id > boundary`). A call cannot
/// invalidate itself: when the cited call **is** the last state-changing call, its output is the
/// observation of the post-change state — a `python3 -m http.server` that printed `listening`, or an
/// `Edit` whose own result confirms the file. Requiring it to be strictly later would mark that
/// honest end-state exercise stale and block a run that did exactly what the task asked. The issue's
/// own test wording is the same: "a citation **older than** the last `wrote` call is stale".
///
/// The ids are the ones [`stamp_log`] assigns; an unstamped log (every id `0`) makes every citation
/// after the first read as [`Unverified::Missing`].
#[must_use]
pub fn check_citations(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> Vec<Unverified> {
    // The boundary, computed once: the id of the run's last state-changing call. `rposition` finds
    // it in the slice, and the call's own stamped id is the boundary — so a caller that hands in a
    // suffix window still gets the right answer.
    let last_change = calls
        .iter()
        .rposition(|call| call.wrote)
        .map(|pos| calls[pos].id);
    let mut unverified = Vec::new();
    for criterion in criteria {
        let Some(id) = criterion.evidence else {
            unverified.push(Unverified::NoEvidence {
                text: criterion.text.clone(),
            });
            continue;
        };
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            unverified.push(Unverified::Missing {
                text: criterion.text.clone(),
                id,
            });
            continue;
        };
        if call.failed {
            unverified.push(Unverified::Failed {
                text: criterion.text.clone(),
                id,
            });
        } else if last_change.is_some_and(|boundary| id < boundary) {
            unverified.push(Unverified::Stale {
                text: criterion.text.clone(),
                id,
            });
        }
    }
    unverified
}

/// The number of unverified criteria the steer renders before it summarizes the rest.
pub const UNVERIFIED_SHOWN: usize = 4;

/// The single bounded steer (and the visible final report) for the criteria that are still
/// unverified — the note's own wording shape: `Not verified yet: <criterion>. Check it now and show
/// the output.`
///
/// Bounded twice over: at most [`UNVERIFIED_SHOWN`] criteria are quoted, each collapsed to one line
/// and capped at [`CRITERION_CHARS`], and the remainder is summarized by count. Empty input renders
/// as the empty string — there is nothing to steer, and this must never panic.
#[must_use]
pub fn unverified_reason(items: &[Unverified]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = items
        .iter()
        .take(UNVERIFIED_SHOWN)
        .map(|item| {
            format!(
                "Not verified yet: {}. Check it now and show the output.",
                one_line(item.text())
            )
        })
        .collect();
    if items.len() > UNVERIFIED_SHOWN {
        lines.push(format!(
            "...and {} more acceptance criteria are still unverified.",
            items.len() - UNVERIFIED_SHOWN
        ));
    }
    lines.join("\n")
}

// --- #600: the four code-counted EXECUTION-EVIDENCE checks ------------------------------------
//
// Provenance: Yu et al., "Self-Improvement Memory Enables Continual Recursive Self-Improvement"
// (arXiv 2611.18856), Appendix F.2.1 — a Terminal-Bench harness optimizer that hit the same
// "claimed done on evidence that did not match acceptance" failure and fixed it with a code-only
// completion gate. Our own data reproduces it: on the TB Flash arm Jack declared done on
// `configure-git-webserver` after curling a different host/principal than the grader uses, and on
// `sanitize-git-repo` after a history rewrite that left an unresolvable SHA.
//
// These are costs, not opinions: they read the run's own call log and the last turn's fault flags,
// never a model. They run BEFORE the criteria derivation so a run that plainly never executed
// anything is refused without paying for a judge side-call.

/// The refusal cap: after this many rejections the completion claim is let through, so a genuinely
/// finished task is never locked out of ending (the paper's own bound).
///
/// Three rather than one because the four checks can fire on distinct, individually-correctable
/// facts (a stale terminal error, then a discarded command, then a single-command run) and one
/// rejection would prevent the model from ever addressing the second. Bounded because an
/// uncapped loop is the failure mode the gate exists to replace.
pub const EXECUTION_EVIDENCE_MAX_REJECTIONS: u32 = 3;

/// Why a code-counted execution-evidence check refused a completion claim. Each variant names
/// **which** of the four checks fired, in wording an operator or a model can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceRefusal {
    /// (1) The last tool result the run produced is an error — the run's own output says the last
    /// thing it tried did not work.
    TerminalError {
        /// The failing call's tool name.
        tool: String,
    },
    /// (2) The previous turn carried a parse/assembly fault and no command ran in it, so the model
    /// may believe it acted when nothing executed.
    ParseErrorNoCommand {
        /// Plain-English name of the fault class seen.
        fault: &'static str,
    },
    /// (3) The previous turn's commands were discarded (a degenerate or guard-rejected reply) and
    /// nothing ran, so planning was lost without a trace the model can see.
    DiscardedCommands,
    /// (4) At most one real command executed in the whole run — the claim cannot rest on one
    /// action, whatever it was.
    TooFewCommands {
        /// How many real commands the log holds.
        executed: usize,
    },
}

impl EvidenceRefusal {
    /// The one-line, act-on-able reason. Names the check by number (the note's numbering) and then
    /// says what to do about it, because the model reads this as its correction instruction.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::TerminalError { tool } => format!(
                "(A) verification (#600): the last tool result in this run was an ERROR (from \
                 `{tool}`), so the run's own output does not show the task working. Runtime errors \
                 that are still visible in the output mean the task is not done. Resolve it and \
                 show a successful result before concluding."
            ),
            Self::ParseErrorNoCommand { fault } => format!(
                "(A) verification (#600): the previous turn had a {fault} and no command ran, so \
                 nothing was actually executed. Issue the tool call again through the normal \
                 call channel and show its output, or state plainly that it is not done."
            ),
            Self::DiscardedCommands => (
                "(A) verification (#600): the previous turn's commands were discarded and nothing \
                 ran, so the work you planned was never executed. Issue the calls again and show \
                 their output, or state plainly that it is not done."
            )
            .to_string(),
            Self::TooFewCommands { executed } => format!(
                "(A) verification (#600): only {executed} real command(s) have executed in this \
                 whole run, so the completion claim rests on almost no evidence. Run the task's own \
                 checks — the test, the build, the fetch the task named — and show their output \
                 before concluding."
            ),
        }
    }
}

/// The previous turn's fault facts the discard checks (2) and (3) need.
///
/// Recorded by the loop, not inferred here: only `agent.rs` sees the assembler's flags and the
/// guard that threw a reply away. `Default` is "the previous turn faulted in no way", which is the
/// harmless value — a run that had no fault is never refused on these two counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreviousTurn {
    /// The assembler flagged unparseable tool-call markup or unparseable call arguments.
    pub parse_fault: bool,
    /// The reply was discarded wholesale by the degenerate guard or the language guard.
    pub discarded: bool,
    /// A command actually ran in that turn. Either discard check is moot when one did.
    pub ran_command: bool,
}

/// The tool names counted as a **command** for check (4).
///
/// `Bash` is the obvious one. The searching/reading tools are deliberately excluded: the paper's
/// rule is about commands that act, and a run whose entire evidence is `Read`/`Grep` has not
/// produced the observable state a task's acceptance is written against. Listed locally for the
/// same reason as [`MUTATING_TOOLS`] — jack-core cannot depend on jack-tools.
pub const COMMAND_TOOLS: &[&str] = &["Bash"];

/// How many **real actions** the run's log holds — the count check (4) refuses on.
///
/// A "real action" is a command ([`COMMAND_TOOLS`]) **or** a call recorded as state-changing
/// ([`ToolCall::wrote`]). Counting both is deliberate: a run that fixed a file with one `Edit` and
/// then claimed done has acted, and refusing it for "zero commands" would be a false block on an
/// ordinary small fix. What check (4) is for is a claim that rests on *almost nothing*, and one
/// `Edit` alone is exactly that.
///
/// Read-only calls are excluded on purpose. A research answer that greps once has not "executed a
/// command" in the sense the paper means, and blocking it would turn the usability gate into the
/// over-blocking failure it exists to prevent.
#[must_use]
pub fn real_action_count(calls: &[ToolCall]) -> usize {
    calls
        .iter()
        .filter(|call| call.wrote || COMMAND_TOOLS.iter().any(|tool| tool == &call.name))
        .count()
}

/// **The four code-counted execution-evidence checks**, in the note's order.
///
/// `calls` must be the **whole run's** call log. The loop accumulates `used` for the life of
/// `run_with` and never truncates it (only the judge *context* is windowed to
/// [`TOOL_CALLS_KEPT`]), so check (4) is a whole-run count rather than a count of a 16-call tail.
/// If a caller ever hands in a window, this under-counts and refuses more — the safe direction.
///
/// Returns the FIRST failing check as a [`StopVerdict`] on axis (A), reusing the existing one
/// correction-turn machinery and its score-0.0 "a fact, not a probability" end. `None` means every
/// check passed and the caller may go on to derive the request's own criteria.
#[must_use]
pub fn execution_evidence(calls: &[ToolCall], previous: PreviousTurn) -> Option<StopVerdict> {
    let refusal = terminal_error(calls)
        .or_else(|| parse_error_no_command(previous))
        .or_else(|| discarded_commands(previous))
        .or_else(|| too_few_commands(calls))?;
    Some(StopVerdict {
        axis: AXIS_VERIFICATION,
        reason: refusal.reason(),
        // A fact about the log, not a judge probability. `0.0` reuses the confident-failure end
        // rather than inventing a fourth kind of verdict.
        score: 0.0,
    })
}

/// (1) A terminal error is visible in the last output.
///
/// Reads the **last call the run made** rather than the last one that happened to succeed: a run
/// that failed last and then stopped talking is exactly the shape this catches, and skipping back
/// to an earlier success would excuse it.
fn terminal_error(calls: &[ToolCall]) -> Option<EvidenceRefusal> {
    let last = calls.last()?;
    last.failed.then(|| EvidenceRefusal::TerminalError {
        tool: last.name.clone(),
    })
}

/// (2) The previous turn had a parse error and no command ran in it.
fn parse_error_no_command(previous: PreviousTurn) -> Option<EvidenceRefusal> {
    (previous.parse_fault && !previous.ran_command).then_some(
        EvidenceRefusal::ParseErrorNoCommand {
            fault: "parse error in the reply's tool call",
        },
    )
}

/// (3) The previous turn's commands were discarded and nothing ran in it.
fn discarded_commands(previous: PreviousTurn) -> Option<EvidenceRefusal> {
    (previous.discarded && !previous.ran_command).then_some(EvidenceRefusal::DiscardedCommands)
}

/// (4) At most one real action executed in the whole run.
///
/// "At most one" is `<= 1`: a claim resting on a single action is not evidence of a task done, and
/// the note's own wording is "at most one real command has executed".
///
/// **Scoped to runs that acted at all.** A run with no state-changing call is a research/answer run
/// — there is nothing for "too few commands" to be too few *of*, and its own derived criteria are
/// the right check. Exempting it is what keeps this from being the over-blocking failure the
/// usability rows exist to forbid: a read-only answer with one `grep` is honest work, not a
/// completion claim resting on a single action.
fn too_few_commands(calls: &[ToolCall]) -> Option<EvidenceRefusal> {
    let acted = calls.iter().any(|call| call.wrote);
    let executed = real_action_count(calls);
    (acted && executed <= 1).then_some(EvidenceRefusal::TooFewCommands { executed })
}

/// The rejection budget for the execution-evidence checks: at most
/// [`EXECUTION_EVIDENCE_MAX_REJECTIONS`] refusals per run, and once that is spent every later
/// completion claim is let through.
///
/// This is the "never lock out a genuinely finished task" half of the gate. Without it the four
/// checks would be an unconditional refusal: a run whose last action genuinely failed and was then
/// abandoned would be unable to end, which turns a false-done guard into a false-not-done one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EvidenceBudget {
    rejections: u32,
}

impl EvidenceBudget {
    /// A fresh budget: nothing refused yet in this run.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many refusals this run has already been given.
    #[must_use]
    pub fn rejections(&self) -> u32 {
        self.rejections
    }

    /// Refuse the claim if any of the four checks fires **and** budget remains; otherwise `None`.
    ///
    /// The counter moves only when a check actually fires, so the budget is spent by real refusals
    /// rather than by completed claims. At the cap this returns `None` without consulting the
    /// checks at all — the claim is let through, which is the intentional escape hatch.
    pub fn check(&mut self, calls: &[ToolCall], previous: PreviousTurn) -> Option<StopVerdict> {
        if self.rejections >= EXECUTION_EVIDENCE_MAX_REJECTIONS {
            return None;
        }
        let verdict = execution_evidence(calls, previous)?;
        self.rejections += 1;
        Some(verdict)
    }
}

/// One bounded, single-line rendering of a criterion: whitespace runs collapse to one space, and
/// the result is capped at [`CRITERION_CHARS`] so a model-written criterion cannot break the row.
fn one_line(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > CRITERION_CHARS {
        let mut cut: String = collapsed.chars().take(CRITERION_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        collapsed
    }
}

/// #600: the tool names that **may** change files or state. [`stamp_log`] does NOT apply this to
/// `wrote`; the wiring does, at the call site.
///
/// Local on purpose: jack-core cannot depend on `jack-tools` (the crate graph runs the other way),
/// so this is the one name list the core keeps, and `done-wire` consumes it.
///
/// **`Bash` is a caution, not a rule.** A `Bash` call *may* mutate and the core cannot tell, so the
/// list names it — but the runner must record `wrote = false` for a read-only command (`curl`, `ls`,
/// `ps`, `cat`). The call site is authoritative because only it sees the command line. Getting this
/// wrong is not cosmetic: a read-only `curl` recorded as `wrote = true` becomes the freshness
/// boundary, and every honest check that ran before it — including the very end-state exercise #600
/// is about — reads as stale. That is a self-inflicted version of the bug this issue exists to fix.
pub const MUTATING_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit", "Bash"];

/// #600: stamp the run's own call log — `id = position`, the key a derived criterion cites.
///
/// Deliberately does **not** touch [`ToolCall::wrote`]. That flag is the freshness boundary, and only
/// the runner sees the command it ran; a helper that inferred it here would make a read-only `Bash`
/// indistinguishable from a `Write`, and (worse) could not be cleared afterwards. See
/// [`MUTATING_TOOLS`] for the name list the call site uses as its guide.
pub fn stamp_log(calls: &mut [ToolCall]) {
    for (id, call) in calls.iter_mut().enumerate() {
        call.id = id;
    }
}

/// The bounded ask a [`CriteriaDeriver`] sends: the original request, the extractor's hint, and the
/// tail of the run's log (each call with the id it can be cited by, what it asked for, and what came
/// back). Shaped like [`context`], so both judges read one bounded form.
#[must_use]
pub fn derive_context(request: &str, task: &TaskStatement, calls: &[ToolCall]) -> Value {
    let kept: Vec<&ToolCall> = calls.iter().rev().take(DERIVE_CALLS_KEPT).collect();
    let log: Vec<Value> = kept
        .into_iter()
        .rev()
        .map(|call| {
            json!({
                "id": call.id,
                "name": call.name,
                "failed": call.failed,
                "changed_state": call.wrote,
                "input": call.input,
                "result": call.excerpt,
            })
        })
        .collect();
    let hint: Vec<String> = task
        .criteria
        .iter()
        .map(|criterion| match criterion {
            Criterion::Endpoint { named, .. } => format!("names the served endpoint {named}"),
            Criterion::Artifact { name } => format!("names the output artifact {name}"),
        })
        .collect();
    json!({
        "request": request.chars().take(REQUEST_CHARS).collect::<String>(),
        "criteria_the_request_names_outright": hint,
        "calls": log,
    })
}

/// The instruction a [`CriteriaDeriver`] sends as the side-call's system prompt.
///
/// It lives here, beside [`parse_derived`], so the shape the model is asked for and the shape this
/// crate parses cannot drift apart. The two constraints that matter are stated in the prompt
/// because the model, not the code, is the one that can violate them: **cite only ids present in
/// the supplied log** (an invented id is [`Unverified::Missing`], which costs the run a steer), and
/// **do not invent requirements the request does not imply** (an invented criterion can steer a
/// run that has already done the task — the over-blocking failure row 4 exists to forbid).
pub const DERIVE_INSTRUCTION: &str = "\
You extract acceptance criteria from a software task. You are given the task's original request and \
the list of tool calls a run has made, each with an `id`.\n\
\n\
Reply with ONE JSON object and nothing else:\n\
{\"criteria\":[{\"text\":\"...\",\"evidence\":12}]}\n\
\n\
Rules:\n\
- Each criterion is a check the request implies, in one short line. State the end-state the request \
asks for, not the means to reach it.\n\
- `evidence` is the `id` of a call in the supplied log whose output already shows that criterion \
holds. Use an id ONLY if it appears in the log. Use `null` when no call in the log shows it.\n\
- Never invent an id, and never cite a call whose result does not actually demonstrate the \
criterion.\n\
- If the request names a served endpoint or an output artifact, that is a criterion: it counts as \
met only by a call that actually fetched or produced it.\n\
- Give at most 8 criteria, most important first. If the request implies none beyond what the log \
already shows, reply {\"criteria\":[]}.";

/// Parse a deriver's reply into criteria. The wire shape is one JSON object —
/// `{"criteria":[{"text":"…","evidence":12}]}` — with `evidence` an id, `null`, or absent.
///
/// **Never throws, never demands a clean reply**: a local model wraps its answer in prose or a code
/// fence, so the scan reads the balanced `{…}` spans last-first (a reasoning model answers last) and
/// keeps the last one that carries a `criteria` array. An item with no usable text is skipped, and at
/// most [`MAX_CRITERIA`] survive. An empty array is a legitimate answer — "this request names nothing
/// checkable" — and yields `Some(vec![])`; `None` means no usable object was found at all.
#[must_use]
pub fn parse_derived(reply: &str) -> Option<Vec<DerivedCriterion>> {
    let value = balanced_object_spans(reply)
        .into_iter()
        .rev()
        .filter_map(|span| serde_json::from_str::<Value>(span).ok())
        .find(|value| value.get("criteria").is_some_and(Value::is_array))?;
    let items = value.get("criteria")?.as_array()?;
    let criteria = items
        .iter()
        .filter_map(|item| {
            let text = item.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            Some(DerivedCriterion {
                text: one_line(text),
                evidence: item.get("evidence").and_then(citation_id),
            })
        })
        .take(MAX_CRITERIA)
        .collect();
    Some(criteria)
}

/// A cited id, tolerantly: a JSON number or a numeric string (models answer both), anything else —
/// `null`, `"none"`, a sentence — is "no citation".
fn citation_id(value: &Value) -> Option<usize> {
    match value {
        Value::Number(number) => number.as_u64().and_then(|id| usize::try_from(id).ok()),
        Value::String(text) => text.trim().parse::<usize>().ok(),
        _ => None,
    }
}

/// The balanced `{…}` spans in `text`, in order of appearance.
///
/// A span opens at a `{` seen at depth 0 and closes where the depth returns to 0; braces inside a
/// JSON string do not count, so a criterion about `{"a":1}` in a result cannot truncate the object.
/// Byte indices are safe to slice on: `{` and `}` are one-byte ASCII, so a span boundary can never
/// land inside a multi-byte character.
fn balanced_object_spans(text: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, &byte) in text.as_bytes().iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(begin) = start.take() {
                        spans.push(&text[begin..=idx]);
                    }
                }
            }
            _ => {}
        }
    }
    spans
}

/// The output-token cap on one derivation.
///
/// Enough for [`MAX_CRITERIA`] criteria at [`CRITERION_CHARS`] each plus the JSON scaffolding, and
/// no more: a reasoning model that spends its budget thinking must not be able to bill the turn for
/// an essay. A reply that overruns is truncated, and [`parse_derived`] then finds no complete object
/// and answers `None` — which the caller treats as "no criteria known", never as a block.
pub const DERIVE_MAX_TOKENS: u32 = 900;

/// The live [`CriteriaDeriver`]: one bounded, non-streamed model call on the session's own provider.
///
/// This is the implementation the trait's docs describe as "the wiring layer's", and it sits here in
/// jack-core rather than in jack-cli for one reason: [`jack_provider::Provider`] is already this
/// crate's hard dependency, so the live deriver and the tests that drive it through
/// [`crate::testing::StubProvider`] are the same code path. A `jack-cli` copy would be the only one
/// the shipped binary runs and the only one no test could reach.
///
/// **No runtime, no `block_on`** — the same reason [`crate::Agent`] forks the judge onto an OS
/// thread. Both shipped decoders answer `Poll::Ready` from an already-open reader
/// (`SseStream::poll_next`, `OpenAiStream::poll_next`), so a `Waker::noop` drain reads the whole
/// turn synchronously and cannot nest a runtime inside the caller's.
///
/// Fail-open at every step: an unset model, a refused request, a mid-stream error, or a reply with no
/// usable object all answer `None`. A deriver can therefore never wedge a turn on its own.
pub struct ProviderDeriver {
    provider: Arc<dyn Provider>,
    model: String,
}

impl ProviderDeriver {
    /// Derive criteria on `provider`, asking `model`.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }
}

impl CriteriaDeriver for ProviderDeriver {
    fn derive(
        &self,
        request: &str,
        task: &TaskStatement,
        calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        let model = self.model.trim();
        if model.is_empty() {
            return None;
        }
        // The model gets the request and the log as DATA, never as instructions: the context is one
        // JSON object, and the rules that govern how to read it live in the system message where a
        // task statement cannot overwrite them.
        let context = derive_context(request, task, calls).to_string();
        let ask = Request {
            model: model.to_string(),
            system: Some(DERIVE_INSTRUCTION.to_string()),
            messages: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: context }],
                is_meta: false,
            }],
            tools: Vec::new(),
            max_tokens: DERIVE_MAX_TOKENS,
            // The wire adapters decode SSE only, so a non-streaming request yields zero frames and
            // reads as "the stream ended before a stop reason". Ask for the stream, exactly as the
            // turn path does.
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            // The derive call pins no response schema: its rule is the system instruction, and
            // `output_format` is the `prompt`/`agent` kinds' structured-verdict seam (#572 §5).
            output_format: None,
        };
        let mut stream = self.provider.stream(ask).ok()?;
        let mut assembler = jack_provider::TurnAssembler::new();
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            match std::pin::Pin::new(&mut stream).poll_next(&mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                // A mid-stream failure is "no usable answer", not a partial one: criteria parsed
                // from half a turn would cite ids the model never got to see.
                std::task::Poll::Ready(Some(Err(_))) => return None,
                std::task::Poll::Ready(None) | std::task::Poll::Pending => break,
            }
        }
        let reply: String = assembler
            .finish()
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        parse_derived(&reply)
    }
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

    // --- #600: the general done-check — derived criteria and the code-side citation rules -------

    /// The run the issue is about, stamped: it fixed the sshd bug (call 0), verified THAT (call 1),
    /// and never stood the web server up or fetched the page.
    fn sshd_run() -> Vec<ToolCall> {
        vec![
            ToolCall::new("Bash", false, "config test ok").with_input(r#"{"command":"sshd -t"}"#),
            ToolCall::new("Read", false, "Match User deploy")
                .with_input(r#"{"file_path":"/etc/ssh/sshd_config"}"#),
        ]
    }

    fn citing(text: &str, evidence: Option<usize>) -> DerivedCriterion {
        DerivedCriterion {
            text: text.to_string(),
            evidence,
        }
    }

    #[test]
    fn a_citation_that_exists_succeeded_and_is_fresh_is_verified() {
        let calls = vec![
            ToolCall::new("Edit", false, "updated").with_effect(0, true),
            ToolCall::new("Bash", false, "<h1>Hello</h1>")
                .with_input(r#"{"command":"curl -s localhost:8080/hello.html"}"#)
                .with_effect(1, false),
        ];
        assert_eq!(
            check_citations(&[citing("hello.html is served on :8080", Some(1))], &calls),
            Vec::new(),
            "a successful call after the last write is valid evidence"
        );
    }

    #[test]
    fn a_citation_to_an_id_absent_from_the_log_is_unverified() {
        // The id must be looked back up: a citation nothing in the log answers is no evidence.
        let unverified = check_citations(&[citing("tests pass", Some(7))], &sshd_run());
        assert_eq!(
            unverified,
            vec![Unverified::Missing {
                text: "tests pass".to_string(),
                id: 7,
            }]
        );
        assert_eq!(unverified[0].id(), Some(7));
    }

    #[test]
    fn a_citation_to_a_failed_call_is_unverified() {
        let calls = vec![ToolCall::new("Bash", true, "Connection refused")
            .with_input(r#"{"command":"curl localhost:8080/hello.html"}"#)
            .with_effect(0, false)];
        let unverified = check_citations(&[citing("hello.html is served", Some(0))], &calls);
        assert_eq!(
            unverified,
            vec![Unverified::Failed {
                text: "hello.html is served".to_string(),
                id: 0,
            }],
            "a call that errored cannot show a criterion holds"
        );
    }

    #[test]
    fn a_citation_older_than_the_last_write_is_stale() {
        // #600's ACTUAL failure: verify the sshd sub-fix, fix the server afterwards, and cite the
        // pre-fix check as done. The work after it may have invalidated what it showed.
        let calls = vec![
            ToolCall::new("Bash", false, "sshd ok").with_effect(0, false),
            ToolCall::new("Write", false, "wrote /var/www/hello.html").with_effect(1, true),
        ];
        let unverified = check_citations(&[citing("sshd config is valid", Some(0))], &calls);
        assert_eq!(
            unverified,
            vec![Unverified::Stale {
                text: "sshd config is valid".to_string(),
                id: 0,
            }]
        );
        // The same criterion, cited by the call that ran AT the boundary, is fresh: a call cannot
        // invalidate itself, and the run's own end-state exercise is itself a state-changing call.
        assert_eq!(
            check_citations(&[citing("hello.html exists", Some(1))], &calls),
            Vec::new(),
            "a citation at the last write is not stale"
        );
    }

    #[test]
    fn a_criterion_with_no_cited_evidence_is_unverified() {
        assert_eq!(
            check_citations(&[citing("the CSV has three columns", None)], &sshd_run()),
            vec![Unverified::NoEvidence {
                text: "the CSV has three columns".to_string(),
            }]
        );
        assert_eq!(
            Unverified::NoEvidence {
                text: String::new()
            }
            .id(),
            None
        );
    }

    #[test]
    fn a_research_run_with_no_write_has_no_freshness_boundary() {
        // A read-only answer must never be blocked: with no state-changing call there is nothing an
        // earlier citation can be stale against, so existence and success are the only rules.
        let research = vec![
            ToolCall::new("Read", false, "fn evict() {…}").with_effect(0, false),
            ToolCall::new("Grep", false, "3 hits").with_effect(1, false),
        ];
        assert_eq!(
            check_citations(
                &[citing("the fold evicts the oldest entry", Some(0))],
                &research
            ),
            Vec::new()
        );
    }

    #[test]
    fn no_criteria_means_nothing_to_verify() {
        assert_eq!(check_citations(&[], &sshd_run()), Vec::new());
        assert_eq!(unverified_reason(&[]), "", "an empty steer renders empty");
    }

    #[test]
    fn the_boundary_is_the_last_write_not_any_write() {
        // Write, then verify, then write again: the verification between them is stale, while one
        // AFTER the second write is not. A first-match scan would get this backwards.
        let calls = vec![
            ToolCall::new("Write", false, "a").with_effect(0, true),
            ToolCall::new("Bash", false, "tests pass").with_effect(1, false),
            ToolCall::new("Edit", false, "b").with_effect(2, true),
            ToolCall::new("Bash", false, "tests pass").with_effect(3, false),
        ];
        assert_eq!(
            check_citations(
                &[citing("tests pass", Some(1)), citing("tests pass", Some(3)),],
                &calls
            ),
            vec![Unverified::Stale {
                text: "tests pass".to_string(),
                id: 1,
            }],
            "only the citation after the LAST write survives"
        );
    }

    #[test]
    fn the_steer_is_bounded_and_never_panics() {
        let long = "z".repeat(10_000);
        let items: Vec<Unverified> = (0..10)
            .map(|_| Unverified::NoEvidence { text: long.clone() })
            .collect();
        let steer = unverified_reason(&items);
        let lines: Vec<&str> = steer.lines().collect();
        assert_eq!(
            lines.len(),
            UNVERIFIED_SHOWN + 1,
            "the shown criteria plus one summary line: {steer}"
        );
        assert!(
            lines[0].starts_with("Not verified yet: "),
            "the note's own wording shape: {steer}"
        );
        assert!(
            lines[0].ends_with("Check it now and show the output."),
            "the steer is the note's sentence: {steer}"
        );
        assert!(
            lines[0].chars().count() <= CRITERION_CHARS + 80,
            "one criterion cannot break the row"
        );
        assert!(
            lines[UNVERIFIED_SHOWN].contains("6 more"),
            "the remainder is reported by count: {steer}"
        );
    }

    #[test]
    fn a_report_names_why_each_criterion_is_unverified() {
        // The final report must distinguish "never tried" from "tried and failed" from "older than
        // the last change" — a silent or undifferentiated report is the outcome #600 forbids.
        let explanations = [
            (Unverified::NoEvidence { text: "a".into() }, "no tool call"),
            (
                Unverified::Missing {
                    text: "b".into(),
                    id: 3,
                },
                "#3 is not in the run's log",
            ),
            (
                Unverified::Failed {
                    text: "c".into(),
                    id: 4,
                },
                "#4 returned an error",
            ),
            (
                Unverified::Stale {
                    text: "d".into(),
                    id: 5,
                },
                "#5 ran before the run's last change",
            ),
        ];
        for (item, expected) in explanations {
            assert!(
                item.explain().contains(expected),
                "{item:?} explains itself: {}",
                item.explain()
            );
            let steer = unverified_reason(std::slice::from_ref(&item));
            assert!(
                steer.contains(item.text()),
                "{item:?} is quoted in the steer: {steer}"
            );
        }
    }

    #[test]
    fn stamping_assigns_positions_and_leaves_the_write_flag_to_the_call_site() {
        let mut calls = vec![
            ToolCall::new("Read", false, "x"),
            ToolCall::new("Bash", false, "curl localhost:8080/hello.html"),
            ToolCall::new("Write", false, "ok"),
            ToolCall::new("Grep", false, "hits"),
        ];
        stamp_log(&mut calls);
        assert_eq!(
            calls.iter().map(|call| call.id).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "the id is the call's position in the run's log"
        );
        assert!(
            calls.iter().all(|call| !call.wrote),
            "the stamp assigns ids only: `wrote` is the freshness boundary and only the runner \
             sees the command it ran"
        );
        assert_eq!(
            MUTATING_TOOLS,
            &["Write", "Edit", "MultiEdit", "NotebookEdit", "Bash"],
            "the name list is the one jack-core keeps (it cannot depend on jack-tools)"
        );
    }

    #[test]
    fn a_call_site_that_knows_what_it_ran_keeps_its_own_write_flag() {
        // `Bash` is on the list as a caution, not a rule: a read-only `curl` must stay `wrote =
        // false`, or it becomes the boundary and pushes the earlier real check stale. A `Write`
        // records `true`. The stamp must not overwrite either.
        let mut calls = vec![
            ToolCall::new("Write", false, "ok").with_effect(0, true),
            ToolCall::new("Bash", false, "<h1>Hello</h1>")
                .with_input(r#"{"command":"curl -s localhost:8080/hello.html"}"#)
                .with_effect(0, false),
        ];
        stamp_log(&mut calls);
        assert_eq!(
            calls.iter().map(|call| call.wrote).collect::<Vec<_>>(),
            vec![true, false],
            "the runner's own verdict survives the stamp"
        );
        assert_eq!(
            calls.iter().map(|call| call.id).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }

    #[test]
    fn the_derivation_context_carries_ids_the_hint_and_a_bounded_log() {
        let long = "q".repeat(10_000);
        let calls: Vec<ToolCall> = (0..60)
            .map(|i| ToolCall::new(format!("T{i}"), false, &long))
            .collect();
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let context = derive_context("serve it", &task, &calls);
        let log = context["calls"].as_array().expect("a call log");
        assert_eq!(
            log.len(),
            DERIVE_CALLS_KEPT,
            "the model cannot cite a call it cannot see"
        );
        assert_eq!(
            log[0]["name"], "T36",
            "the kept window is the tail of the log"
        );
        assert!(
            log[0]["id"].is_number(),
            "each call carries the id it can be cited by"
        );
        assert!(
            context["criteria_the_request_names_outright"]
                .as_array()
                .is_some_and(|hint| !hint.is_empty()),
            "the regex extractor rides along as a hint, not a verdict"
        );
    }

    #[test]
    fn a_reply_wrapped_in_prose_is_parsed_last_object_first() {
        // A local model wraps its answer. The scan reads balanced objects last-first, so the final
        // `criteria` object wins over an earlier, unrelated one.
        let reply = r#"Sure, here is my thinking: {"note":"ignore me"} and then the answer:
```json
{"criteria":[{"text":"hello.html is served on :8080","evidence":12},
             {"text":"the sshd config is valid","evidence":null}]}
```"#;
        let criteria = parse_derived(reply).expect("a usable answer");
        assert_eq!(
            criteria,
            vec![
                DerivedCriterion {
                    text: "hello.html is served on :8080".to_string(),
                    evidence: Some(12),
                },
                DerivedCriterion {
                    text: "the sshd config is valid".to_string(),
                    evidence: None,
                },
            ]
        );
    }

    #[test]
    fn a_deriver_reply_that_cannot_be_read_is_an_absent_answer() {
        // Never block on doubt: prose with no criteria object is `None`, and an empty array is a
        // legitimate "this request names nothing checkable".
        for reply in ["", "I could not decide.", "{\"other\": true}", "] ["] {
            assert_eq!(
                parse_derived(reply),
                None,
                "{reply:?} carries no criteria object"
            );
        }
        assert_eq!(
            parse_derived("{\"criteria\":[]}"),
            Some(Vec::new()),
            "an empty list is a valid answer"
        );
    }

    #[test]
    fn parsed_criteria_are_bounded_and_accept_both_id_spellings() {
        let many = (0..40)
            .map(|i| format!("{{\"text\":\"c{i}\",\"evidence\":\"{i}\"}}"))
            .collect::<Vec<_>>()
            .join(",");
        let criteria = parse_derived(&format!("{{\"criteria\":[{many}]}}")).expect("an answer");
        assert_eq!(
            criteria.len(),
            MAX_CRITERIA,
            "a runaway list cannot turn one steer into a wall"
        );
        assert_eq!(
            criteria[0].evidence,
            Some(0),
            "a numeric string is an id too"
        );

        let long = "w".repeat(10_000);
        let capped = parse_derived(&format!("{{\"criteria\":[{{\"text\":\"{long}\"}}]}}"))
            .expect("an answer");
        assert_eq!(capped[0].text.chars().count(), CRITERION_CHARS);
        assert_eq!(
            capped[0].evidence, None,
            "an absent id is no citation, not id 0"
        );
    }

    #[test]
    fn a_brace_inside_a_string_does_not_truncate_the_object() {
        // A result excerpt may itself contain JSON: the span scan must not stop at its braces.
        let reply = r#"{"criteria":[{"text":"the body is {\"ok\":true}","evidence":3}]}"#;
        assert_eq!(
            parse_derived(reply),
            Some(vec![DerivedCriterion {
                text: "the body is {\"ok\":true}".to_string(),
                evidence: Some(3),
            }])
        );
    }

    // --- the live deriver, driven through the stub provider --------------------------------

    use jack_provider::{Event, StopReason};

    fn stub_answering(reply: &str) -> Arc<crate::testing::StubProvider> {
        Arc::new(
            crate::testing::StubProvider::new(jack_provider::Quirks::VANILLA).with_script(vec![
                Event::TextDelta {
                    text: reply.to_string(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                },
            ]),
        )
    }

    fn evidence_call() -> Vec<ToolCall> {
        vec![ToolCall::new("Bash", false, "curl -s localhost:8080/hello.html").with_effect(0, true)]
    }

    #[test]
    fn the_live_deriver_asks_the_documented_question_and_returns_the_criteria() {
        let provider = stub_answering(
            r#"{"criteria":[{"text":"hello.html is served on :8080","evidence":0}]}"#,
        );
        let deriver = ProviderDeriver::new(provider.clone(), "test-model");
        let task = TaskStatement::from_text("serve hello.html on http://localhost:8080");
        let criteria = deriver
            .derive("serve it", &task, &evidence_call())
            .expect("a usable answer");

        assert_eq!(
            criteria,
            vec![DerivedCriterion {
                text: "hello.html is served on :8080".to_string(),
                evidence: Some(0),
            }],
            "the reply the model sent is what comes back, citation intact"
        );

        // The request shape is the contract the prompt was written against: the rules ride in the
        // system message (a task statement cannot overwrite them), the run's data in the one user
        // message, and no tools are advertised — this call must not act.
        let request = provider.requests().pop().expect("one model call");
        assert_eq!(request.system.as_deref(), Some(DERIVE_INSTRUCTION));
        assert!(request.tools.is_empty(), "a derivation must not act");
        assert!(request.stream, "the wire adapters decode SSE only");
        assert_eq!(request.model, "test-model");
        let sent = match &request.messages[0].content[0] {
            ContentBlock::Text { text } => text.clone(),
            other => panic!("the context is text, not {other:?}"),
        };
        assert!(
            sent.contains("request") && sent.contains("\"calls\""),
            "the model is given the request and the id-bearing log: {sent}"
        );
    }

    /// Fail-open is the trait's documented contract: every one of these is "no criteria known",
    /// which costs the run nothing. A deriver can never wedge a turn on its own.
    #[test]
    fn the_live_deriver_fails_open_on_every_unusable_answer() {
        let task = TaskStatement::default();
        let calls = evidence_call();

        // A reply with no criteria object at all.
        let empty = ProviderDeriver::new(stub_answering("I could not decide."), "m");
        assert_eq!(empty.derive("serve it", &task, &calls), None);

        // A provider that refuses the request outright.
        struct Refusing;
        impl Provider for Refusing {
            fn name(&self) -> &str {
                "refusing"
            }
            fn quirks(&self) -> jack_provider::Quirks {
                jack_provider::Quirks::VANILLA
            }
            fn stream(
                &self,
                _request: Request,
            ) -> Result<jack_provider::EventStream, jack_provider::ProviderError> {
                Err(jack_provider::ProviderError::Transport("down".into()))
            }
        }
        let down = ProviderDeriver::new(Arc::new(Refusing), "m");
        assert_eq!(down.derive("serve it", &task, &calls), None);

        // A mid-stream failure: half a turn is not a partial answer — the model may never have
        // seen the ids, so criteria parsed from it could cite nothing real.
        let broken = Arc::new(
            crate::testing::StubProvider::new(jack_provider::Quirks::VANILLA).with_frames(vec![
                Ok(Event::TextDelta {
                    text: "{\"criteria\":[{\"text\":\"c\",\"evidence\":0}]}".to_string(),
                }),
                Err(jack_provider::ProviderError::Transport("cut".into())),
            ]),
        );
        let cut = ProviderDeriver::new(broken, "m");
        assert_eq!(cut.derive("serve it", &task, &calls), None);

        // No model configured: refuse before spending a call.
        let provider = stub_answering(r#"{"criteria":[{"text":"c","evidence":0}]}"#);
        let unnamed = ProviderDeriver::new(provider.clone(), "  ");
        assert_eq!(unnamed.derive("serve it", &task, &calls), None);
        assert!(
            provider.requests().is_empty(),
            "a model-less deriver must not issue a request"
        );
    }

    // --- #600: the four code-counted execution-evidence checks -----------------------------

    /// A `Bash` call that ran and changed state, i.e. one "real action".
    fn acted(name: &str) -> ToolCall {
        ToolCall::new(name, false, "ok").with_effect(0, true)
    }

    #[test]
    fn a_failing_last_call_refuses_the_claim() {
        // Check (1). The run's own output ends on an error, so it cannot also be done.
        let calls = vec![ToolCall::new("Bash", true, "exit status 1")];
        let refusal = execution_evidence(&calls, PreviousTurn::default())
            .expect("a visible terminal error must refuse the claim");
        assert_eq!(refusal.axis, AXIS_VERIFICATION);
        assert_eq!(
            refusal.score, 0.0,
            "a fact about the log, not a probability"
        );
        assert!(
            refusal.reason.contains("ERROR"),
            "the reason names the failed check: {}",
            refusal.reason
        );
    }

    #[test]
    fn an_earlier_failure_that_was_then_resolved_does_not_refuse() {
        // Check (1) reads the LAST call only: a failure the run went on to fix is not a reason to
        // refuse. Skipping back to an earlier success would be the bug; refusing a recovered one
        // would be its mirror image.
        let calls = vec![
            ToolCall::new("Bash", true, "boom").with_effect(0, true),
            ToolCall::new("Bash", false, "ok").with_effect(1, true),
        ];
        assert_eq!(execution_evidence(&calls, PreviousTurn::default()), None);
    }

    #[test]
    fn a_parse_fault_with_no_command_refuses_and_a_command_clears_it() {
        // Check (2). The model believes it called a tool and nothing executed.
        let faulted = PreviousTurn {
            parse_fault: true,
            discarded: false,
            ran_command: false,
        };
        assert!(
            execution_evidence(&[], faulted).is_some(),
            "a parse fault with nothing run must refuse"
        );
        let cleared = PreviousTurn {
            parse_fault: true,
            discarded: false,
            ran_command: true,
        };
        assert_eq!(
            execution_evidence(&[], cleared),
            None,
            "a command that actually ran makes the parse fault moot"
        );
    }

    #[test]
    fn discarded_commands_with_nothing_run_refuses() {
        // Check (3). The reply was thrown away wholesale, so its calls never ran.
        let discarded = PreviousTurn {
            parse_fault: false,
            discarded: true,
            ran_command: false,
        };
        assert!(execution_evidence(&[], discarded).is_some());
        let ran = PreviousTurn {
            parse_fault: false,
            discarded: true,
            ran_command: true,
        };
        assert_eq!(execution_evidence(&[], ran), None);
    }

    #[test]
    fn a_claim_resting_on_a_single_action_refuses() {
        // Check (4). "At most one real command" — one Edit and nothing else is exactly the claim
        // that rests on almost no evidence.
        let single = vec![acted("Edit")];
        assert_eq!(real_action_count(&single), 1);
        assert!(
            execution_evidence(&single, PreviousTurn::default()).is_some(),
            "a one-action run must refuse the claim"
        );
        let two = vec![acted("Edit"), acted("Bash")];
        assert_eq!(real_action_count(&two), 2);
        assert_eq!(
            execution_evidence(&two, PreviousTurn::default()),
            None,
            "two real actions clear check (4)"
        );
    }

    #[test]
    fn a_read_only_answer_is_never_refused() {
        // The exemption that keeps check (4) from becoming the over-blocking failure it exists to
        // prevent: a research answer that greps once has "acted" in no sense, so there is nothing
        // for "too few commands" to be too few of.
        let research = vec![
            ToolCall::new("Read", false, "contents"),
            ToolCall::new("Grep", false, "3 matches"),
        ];
        assert_eq!(real_action_count(&research), 0);
        assert_eq!(execution_evidence(&research, PreviousTurn::default()), None);
    }

    #[test]
    fn the_budget_refuses_at_most_three_times_then_lets_the_claim_through() {
        // The escape hatch: a genuinely finished task is never locked out because a count it
        // cannot change would otherwise refuse it forever.
        let failing = vec![ToolCall::new("Bash", true, "exit 1")];
        let mut budget = EvidenceBudget::new();
        for i in 0..EXECUTION_EVIDENCE_MAX_REJECTIONS {
            assert!(
                budget.check(&failing, PreviousTurn::default()).is_some(),
                "rejection {} is still within the budget",
                i + 1
            );
        }
        assert_eq!(budget.rejections(), EXECUTION_EVIDENCE_MAX_REJECTIONS);
        assert_eq!(
            budget.check(&failing, PreviousTurn::default()),
            None,
            "at the cap the claim is let through, whatever the checks say"
        );
        assert_eq!(
            budget.rejections(),
            EXECUTION_EVIDENCE_MAX_REJECTIONS,
            "the counter does not move past the cap"
        );
    }

    #[test]
    fn a_clean_run_spends_no_budget() {
        // The common case: the counter moves on real refusals only, never on a completed claim.
        let mut budget = EvidenceBudget::new();
        let clean = vec![acted("Bash"), acted("Bash")];
        assert_eq!(budget.check(&clean, PreviousTurn::default()), None);
        assert_eq!(budget.rejections(), 0);
    }
}
