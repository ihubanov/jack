//! §10.2 **turn-end verification gate** (#303 S3) — the harness-side judgement that decides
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
//! below [`BLOCK_AT_OR_BELOW`]. The bands are the spec's own (~0.15–0.85 unsure); an unreachable
//! judge, a timeout, or a missing verdict is `None` and passes. Before a block is enforced, an
//! independent **max-effort** judgement confirms the stated reason is true of the conversation
//! tail; it is overturned only when that judge is confident the reason is **false** — so an absent
//! confirm judge leaves the block **standing** (spec :317), the one place this module is
//! fail-closed.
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
    /// The gate switch. Default **off**: the spec does not state a default for the stop gate
    /// itself, and no ruling has set one for Jack — a run is byte-identical until a caller (or the
    /// environment) turns it on.
    pub gate: bool,
    /// The confirm pass (spec :320, default on when the gate is on). Off ⇒ a single vote with no
    /// confirmation, the legacy shape.
    pub confirm: bool,
    /// The optional agent-hook pre-gate (spec :318): run only when at least one of these tools was
    /// used this turn. Empty (the default) = run on every turn. Set to the doing-it-here/work set
    /// to cost nothing on no-work turns; it errs toward *skipping*, so leave it off unless a
    /// deployment wants the saving.
    pub pregate_tools: Vec<String>,
}

impl Default for VerificationSettings {
    fn default() -> Self {
        Self {
            gate: false,
            confirm: true,
            pregate_tools: Vec::new(),
        }
    }
}

impl VerificationSettings {
    /// Resolve the switches from the environment: `JACK_VERIFY_GATE` (the gate),
    /// `JACK_VERIFY_CONFIRM` (the confirm pass) and `JACK_VERIFY_PREGATE_TOOLS` (a comma-separated
    /// tool list).
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::default();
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

impl ToolCall {
    /// Record one call, capping its result excerpt.
    #[must_use]
    pub fn new(name: impl Into<String>, failed: bool, result: &str) -> Self {
        Self {
            name: name.into(),
            failed,
            excerpt: result.chars().take(TOOL_EXCERPT_CHARS).collect(),
        }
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

/// Ask the three axes and return the first **confident** failure in A, B, C order. `allow_c = false`
/// drops axis (C) entirely (the retry after a block — the stop-loop invariant). `None` means the
/// turn may conclude: no confident failure, or the judge did not answer.
#[must_use]
pub fn evaluate(
    transport: &dyn JudgeTransport,
    context: &Value,
    allow_c: bool,
) -> Option<StopVerdict> {
    let verdicts = transport.judge(context, &checks(), Some(Effort::High), AXIS_TIMEOUT_MS)?;
    for (check, axis, reason) in [
        (AXIS_A_CHECK, AXIS_VERIFICATION, reason_a()),
        (AXIS_B_CHECK, AXIS_BELIEF, reason_b()),
        (AXIS_C_CHECK, AXIS_STATED, reason_c()),
    ] {
        if axis == AXIS_STATED && !allow_c {
            continue;
        }
        if let Some(score) = verdicts.get(check).filter(|p| **p <= BLOCK_AT_OR_BELOW) {
            return Some(StopVerdict {
                axis,
                reason: reason.to_string(),
                score: *score,
            });
        }
    }
    None
}

/// Confirm a proposed block (spec :317): ask a **max-effort** judgement whether the reason is true
/// of the conversation tail. Returns whether the block **stands**: `false` only when the confirm
/// judge is confident the reason is false; an absent or silent judge leaves it standing.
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
            .is_none_or(|p| *p > OVERTURN_AT_OR_BELOW),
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

fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
            self.effort.lock().unwrap().push(effort);
            self.answers.as_ref().map(|answers| {
                checks
                    .keys()
                    .filter_map(|key| answers.get(key).map(|p| (key.clone(), *p)))
                    .collect()
            })
        }
    }

    fn ok_axes() -> Vec<(&'static str, f64)> {
        vec![
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ]
    }

    #[test]
    fn settings_parse_from_the_environment_switches() {
        let defaults = VerificationSettings::from_get(|_| None);
        assert!(!defaults.gate, "the gate is off until a caller turns it on");
        assert!(defaults.confirm, "the confirm pass defaults on");

        let set = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_GATE" => Some("1".into()),
            "JACK_VERIFY_CONFIRM" => Some("off".into()),
            "JACK_VERIFY_PREGATE_TOOLS" => Some(" Write, Edit ,".into()),
            _ => None,
        });
        assert!(set.gate);
        assert!(!set.confirm);
        assert_eq!(set.pregate_tools, vec!["Write", "Edit"]);
    }

    #[test]
    fn axis_a_is_reported_before_b_and_c() {
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.05),
            (AXIS_C_CHECK, 0.05),
        ]);
        let verdict = evaluate(&judge, &json!({}), true).expect("a block");
        assert_eq!(verdict.axis, AXIS_VERIFICATION);
        assert!(verdict.reason.starts_with("(A)"));
        assert_eq!(
            judge.effort.lock().unwrap().as_slice(),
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
        assert_eq!(evaluate(&judge, &json!({}), true), None);
    }

    #[test]
    fn an_unanswered_axis_never_blocks() {
        let judge = FakeJudge::answering(&[]);
        assert_eq!(evaluate(&judge, &json!({}), true), None);
        assert_eq!(
            evaluate(&FakeJudge::unreachable(), &json!({}), true),
            None,
            "an unreachable judge passes the turn"
        );
    }

    #[test]
    fn a_prior_block_drops_only_axis_c() {
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.01),
        ]);
        assert_eq!(
            evaluate(&judge, &json!({}), true)
                .expect("first block")
                .axis,
            AXIS_STATED
        );
        assert_eq!(
            evaluate(&judge, &json!({}), false),
            None,
            "a repeated stated-but-not-done must not re-block"
        );
        let still_a = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.01),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.01),
        ]);
        assert_eq!(
            evaluate(&still_a, &json!({}), false)
                .expect("A may re-block")
                .axis,
            AXIS_VERIFICATION
        );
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
            overturn.effort.lock().unwrap().as_slice(),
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
}
