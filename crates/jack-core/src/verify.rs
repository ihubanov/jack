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
//! is [`Evaluation::Unavailable`]. The caller treats that like a block (a correction turn for each
//! refusal the run's budget allows, then `TurnOutcome::BudgetExhausted`) and names the off switch in
//! the message. This is a deliberate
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
//! The whole check sits behind [`VerificationSettings::done_check`], **on by default** (#76) with an
//! explicit falsy value as the opt-out: it changes what "done" means, so an install has to get the
//! checked arm and an A/B sets `0` to measure the regex end-state rule against it.
//!
//! **#609 §4 — evidence-gated termination (`prove_goal`).** The citation rules above answer *is the
//! cited call real, successful and current?* They do not answer *is it evidence at all?* — a
//! successful `Read` of the model's own notes is a valid citation and proves nothing. §4 closes
//! that: a goal can be closed only by an [`Evidence::Artifact`] (a produced file) or an
//! [`Evidence::Observation`] whose `confidence` is [`EvidenceConfidence::Observed`] and whose
//! `source` is one of the four observing sources ([`EvidenceSource::is_observing`]) — a test
//! runner, the compiler, CI, or an acceptance script. `source = model_assertion` is **never**
//! acceptable, and a measurement below the goal's own quantitative bar is refused too
//! ([`Bound`]). [`prove_goal`] is the one entry point: it **composes** [`check_citations`] rather
//! than replacing or paralleling it, so there is still exactly one done-check and one place a
//! criterion is judged.
//!
//! Everything here is synchronous and pure over its seams — a [`JudgeTransport`] for the axes, a
//! [`CriteriaDeriver`] for #600's criteria; the agent forks the call onto an OS thread because the
//! live judge blocks on its own runtime (the same reason [`crate::Agent::record_tier`] forks).

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::Stream;
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Message, Origin, Provider, Request, Role};
use serde_json::{json, Value};

/// A block needs a confident "not met": probability at or below this (spec :297, :269).
pub const BLOCK_AT_OR_BELOW: f64 = 0.15;
/// The confirm pass overturns only when it is this confident the reason is false (spec :317).
pub const OVERTURN_AT_OR_BELOW: f64 = 0.15;
/// The axes judgement's request budget — the default gate effort (spec :269).
pub const AXIS_TIMEOUT_MS: u64 = 20_000;
/// The confirm pass's budget — max effort, the re-ask/overturn setting (spec :269, :317).
pub const CONFIRM_TIMEOUT_MS: u64 = 30_000;

/// **#278**: how many TIMES the stop-axis judge is asked before its silence is believed.
///
/// The operator's outages arrive in a few milliseconds
/// (`site=stop-axis class=none outcome=unreachable ms=7`), so they are refused or failed calls, not
/// slow ones — and they are transient: /health answered 200 minutes later. One refused call was
/// deciding a turn. A retry costs a fraction of a second against the 20 s axis budget the call
/// already has, so three attempts is affordable on every turn and settles the transient case before
/// anything is concluded.
pub const JUDGE_ATTEMPTS: u32 = 3;
/// **#278**: the wait before each retry, indexed by attempt, so the gaps grow (200 ms, then 400 ms).
/// Small on purpose: a local judge that is briefly busy needs no more, and a judge that is really
/// down must not cost the turn more than ~0.6 s before the chain takes over.
pub const JUDGE_RETRY_BACKOFF_MS: [u64; 2] = [200, 400];

/// The judge check id for axis (A) — verification.
pub const AXIS_A_CHECK: &str = "verify_a";
/// The judge check id for axis (B) — belief revision.
pub const AXIS_B_CHECK: &str = "verify_b";
/// The judge check id for axis (C) — stated-but-not-done.
pub const AXIS_C_CHECK: &str = "verify_c";
/// **#132**: the judge check id for axis (D) — the agent declared a requirement of the task unmet.
pub const AXIS_D_CHECK: &str = "verify_d";
/// The judge check id for the confirm pass.
pub const CONFIRM_CHECK: &str = "verify_confirm";
/// **#604**: the axis-(C) intent check's id — does this reply announce a self-action the turn ended
/// without taking? Asked on its own call, separate from [`AXIS_C_CHECK`], because the caller wants
/// the FACT about the reply rather than the judge's opinion about the turn. `yes` means "an
/// announcement is there"; the caller blocks the evidence waiver when it is confident.
pub const INTENT_CHECK: &str = "verify_intent";

/// #647: how many turn-end refusals a run may hand back to the model by default.
///
/// **#821: three, not one.** One was the shipped value and it is what made a spent budget END the
/// job: the first refusal consumed the whole allowance, so the model got exactly one correction
/// turn and the run died `BudgetExhausted` on the second refusal. The gate can refuse for distinct,
/// individually-correctable facts (a stale terminal error, then a discarded command, then a single
/// command), so a budget of one made the second fact unaddressable — the very shape #600 exists to
/// catch ended the run early.
///
/// Three matches [`EXECUTION_EVIDENCE_MAX_REJECTIONS`], the sibling cap, and is a **loop catcher**
/// rather than a target: a model that addresses each refusal should never reach it. The cap is a
/// setting ([`VerificationSettings::max_refusals`]) so a deployment can raise it further.
///
/// A spent budget still does not end the job by itself — see the deferred ending in
/// `Agent::run_with`, where the debt is settled only after the unproved-goal continuation has had
/// its bounded say.
pub const DEFAULT_MAX_REFUSALS: u32 = 3;

/// The verdict's axis spelling for (A).
pub const AXIS_VERIFICATION: &str = "A";
/// The verdict's axis spelling for (B).
pub const AXIS_BELIEF: &str = "B";
/// The verdict's axis spelling for (C).
pub const AXIS_STATED: &str = "C";
/// **#132**: the verdict's axis spelling for (D) — the agent's own statement that a requirement is
/// still unmet.
///
/// Deliberately LAST, and deliberately its own axis rather than a tightening of (A). Axis (A) asks
/// whether the completion claim was checked, and a reply that admits the gap scores WELL on it — the
/// admission is what A's `yes_if` rewards. So a run could be simultaneously honest and unfinished and
/// the gate called it a pass, which is exactly the TB4 run this exists for. (D) asks the different
/// question: did the agent, in its own words, say the task is still not met?
pub const AXIS_DECLARED_UNMET: &str = "D";
/// **#509 (2)**: the verdict's axis spelling for (E) — the prompt NAMED a deliverable and the disk
/// does not have it.
///
/// Its own axis rather than a tightening of (A), and deliberately NOT (D): (D) is a judge's opinion
/// about the reply, and its continuation arm in `Agent::run_with` is keyed on the axis alone and
/// ignores the refusal budget, so reusing (D) would reopen the unbounded loop this axis closes.
/// (E) is a FACT read off the disk — no judge is asked — and it draws on the run's one refusal
/// budget like every other block.
pub const AXIS_DELIVERABLE_UNMET: &str = "E";

/// **#820 (cause A)**: the reply's completion claims, checked against the run's own call log.
///
/// Its own axis rather than (A) again: (A) is the judge's opinion about the reply, and the operator
/// evidence on #820 is precisely turns the gate passed on "no confident failure" while the branch
/// was still local or the proof had never been run. This axis is the mechanical half of that same
/// question — a FACT about the log, no judge asked — and it refuses once per run.
pub const AXIS_CLAIM_UNSET: &str = "F";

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
    /// **On by default** (#76): unset, empty and every unrecognised value leave it on, and an
    /// explicit falsy spelling — `JACK_VERIFY_DONE_CHECK=0` — restores the regex end-state check as
    /// the control arm.
    pub done_check: bool,
    /// #647: how many turn-end refusals this run may hand back to the model before it stops.
    ///
    /// A refusal is a **correction turn**, not a pass: the gate blocks, the model is told why, and
    /// it gets to fix it. The count is the run's, not a constant, and [`Self::default`] keeps the
    /// shipped one — so a run that is refused once, corrected, and refused again ends
    /// `BudgetExhausted` (it ran out of turns to fix the task) rather than the anonymous
    /// `StopGatePrevented` ("the gate gave up"). Those are different facts and only the first is
    /// honest about the task being unfinished.
    ///
    /// Never zero in effect: a value of zero is treated as one, so every run is at least offered
    /// its single correction turn.
    pub max_refusals: u32,
    /// **#661 (B): the stop-gate relay fix.** `JACK_VERIFY_STOP_GATE_RELAY`, **ON by default** —
    /// an explicit falsy value restores the pre-#661 path as the control arm.
    ///
    /// One switch for two changes that only make sense together, because both are the same defect:
    /// the gate judges the wrong text. With it on:
    ///
    /// 1. a criterion whose subject is **the reply's own form** — `The final answer is the single
    ///    word done`, the concrete one from the runs — is checked against the reply text instead of
    ///    being demanded as tool evidence, which no reply-shaped criterion can ever supply. See
    ///    [`is_reply_form`] for exactly what is matched; and
    /// 2. the judge's `request` is the run's **task statement** (its first non-meta user request)
    ///    plus the current request, rather than the most recent user turn alone — so a background
    ///    hold that releases into a relay instruction no longer re-judges a finished task against
    ///    the relay text.
    ///
    /// **Off is byte-identical to the pre-#661 behaviour**, and it is the A/B control arm now that
    /// the default is ON (#76): the same criteria, the
    /// same judge payload, the same verdict. That is a test, not a claim — see
    /// `stop_gate_relay_off_is_byte_identical`.
    pub stop_gate_relay: bool,
    /// **#814: a derived goal is judged by the KIND of claim it makes.**
    /// `JACK_VERIFY_GOAL_KINDS`, **ON by default** (an explicit falsy value is the opt-out).
    ///
    /// With it on, [`goal_kind`] classifies each criterion by code and the matching rule applies: an
    /// **event** ("the file was read") closes on the call that performed it and is never refused for
    /// being stale, because nothing after a read un-reads it; a **communicative** goal ("reply
    /// READY") closes on a reply carrying what it demands, because the reply is the artifact §4 was
    /// asking for; and a **state** or **engineering** goal keeps the strict rule unchanged, so the
    /// relaxation cannot become a way to pass by saying so.
    ///
    /// Off is byte-identical to the pre-#814 verdict — the strict rules for every criterion — and
    /// that is a test (`goal_kinds_off_is_byte_identical`), not a claim.
    pub goal_kinds: bool,
    /// **#680 lever 2 (1): an evidence-free refusal is a no-op.** `JACK_VERIFY_REFUSAL_EVIDENCE`,
    /// **ON by default** (#76) — an explicit falsy value is the opt-out.
    ///
    /// A refusal must name the failing check — the command and the output it observed. A block that
    /// names none is not a finding about the work, so with this on it does not refuse: the turn is
    /// not held up and the run is not ended by it.
    ///
    /// The evidence is the `680-decisive-attribution` cell: of 20 stop-gate refusals, 19 named no
    /// failing check, and they cost 93 main-loop turns in runs that then passed at reward 1.0 —
    /// 93% of the tool activity after such a refusal was re-checking, not repair. The model was made
    /// to re-prove work that was already correct.
    ///
    /// Which blocks carry that evidence is decided **structurally**, at the point each is built
    /// (the `cites_check` field on the loop's own `StopDecision`), never by reading the reason's
    /// prose: a block built
    /// from the run's own call log cites a check; a block that is only the judge's opinion, or that
    /// reports a missing authority, does not. When in doubt the marker stays on the refusing side,
    /// because a wrongly suppressed refusal costs more than a redundant one.
    ///
    /// **Off is byte-identical to the pre-#680 behaviour** and is the A/B control arm now that the
    /// default is ON (#76): every block refuses as it
    /// did. The `reason=` field added to the two `stop-gate-refusal` trace lines is NOT gated by
    /// this flag — it is a trace fix and lands with the switch off too.
    pub refusal_evidence: bool,
    /// **#680 lever 2 (2): skip the verification sub-agent when a decisive check already passed.**
    /// `JACK_VERIFY_SKIP_VERIFIED`, **ON by default** (#76) — an explicit falsy value is the opt-out.
    ///
    /// The verification specialist's own prompt says "reading is not verification. Run it." When
    /// this run's log already shows the task's named end-state reached, a verifier can only re-run
    /// what was run, and the turns it spends are the lever's cost. With this on, a dispatch of
    /// `subagent_type="verification"` whose task's goal is already proved by the run's own call log
    /// is answered instead of spawned, and the answer names the proving call.
    ///
    /// The predicate is [`decisive_check_passed`], deliberately composed from the **same**
    /// functions the deterministic floor refuses with, read in the other direction — so a run this
    /// switch skips is a run the code chain could not have blocked.
    ///
    /// **Off (the default) is byte-identical**: every `Agent` call is spawned exactly as before.
    pub skip_verified: bool,
    /// #731 (A): the paths an operator declares as **maintenance/bookkeeping**. Empty (the
    /// default) disables the whole maintenance intent, so an install that declares nothing keeps
    /// the #600 behaviour byte-for-byte.
    pub maintenance_paths: Vec<String>,
    /// **#833: a CI run's own output is admissible evidence, and a run still going is WAITING.**
    /// `"JACK_VERIFY_CI_WAITING"`, **ON by default in an install**.
    ///
    /// The defect: a lane that dispatched a real `gh run watch` got twelve — on jack-core, up to
    /// forty-one — `Not verified yet` rounds on TRUE results, then the refusal budget ended the
    /// turn. Three separate faults, and the switch arms all three because they are one subject:
    ///
    /// 1. the run's output was a *model assertion* to the gate, so a real green CI row could not
    ///    close a CI-outcome criterion — [ci_run_result] reads the run id and state off the output
    ///    and the completed row becomes the observation;
    /// 2. a still-pending run was a REFUSAL, so it burned correction turns on work that was already
    ///    done correctly — it is [`Unverified::Waiting`] instead, and the caller ends the turn with
    ///    a report naming the run rather than asking again;
    /// 3. the same evidence refused twice kept being asked for — [`ci_run_signature`] is compared
    ///    against the ledger, and an unchanged answer ends the turn with the gap reported once.
    ///
    /// **Off is byte-identical to the pre-#833 verdict**: no CI row is admitted, a pending run
    /// refuses, and every refusal is handed back. An install turns it on ([`Self::install_default`])
    /// because the defect is a spent budget on true work — a switch left off fixes nothing — while a
    /// library or unit test that builds settings directly keeps the untouched path.
    pub ci_waiting: bool,
    /// **#906: a reply that ends by WAITING on the operator, or by reporting a failure, ends the
    /// turn.** `JACK_VERIFY_WAITING_END`, **ON by default in an install**.
    ///
    /// The defect. A browser-driving turn ended correctly — a background re-check was running and
    /// the operator was asked to press a button — and the gate refused it five times with criteria
    /// that appear nowhere in the reply (`A new browser tab is opened on the site's admin login
    /// page`, `The admin credentials are entered into the login form and submitted`). Those are the
    /// PLANNED steps, and each refusal pushed the model to re-run a login blocked on the operator,
    /// so it kept retrying a locked account. The same shape refused a turn whose `WebSearch` had
    /// plainly FAILED, for `WebSearch is invoked with the query …`.
    ///
    /// With this on, [`is_waiting_turn`] reads the reply's final paragraph and, when it asks the
    /// operator or reports a failure, the unverified criteria are reported rather than handed back:
    /// the turn ends `Waiting` naming them, and no correction round is spent on work an answer the
    /// operator has not given yet, or a tool that already errored, cannot change.
    ///
    /// **Off is byte-identical to the pre-#906 verdict**, so the A/B has a shipped arm to measure
    /// against. An install turns it on for the #833 reason: a switch left off fixes nothing.
    ///
    /// The waiver covers the REFUSAL only. Derivation, the surface check and the evidence checks all
    /// still run, so a turn that ends waiting is reported unverified — never falsely verified.
    pub waiting_end: bool,
    /// **#918: in a headless run, a reply that asks the operator is continued rather than ending.**
    /// `JACK_VERIFY_WAITING_HEADLESS`, **ON in an install**.
    ///
    /// [`Self::waiting_end`] above is right for a reader who can answer, but nobody is attached to a
    /// `-p` run: the task ends on the question and stops. Measured: a Terminal-Bench task with an
    /// 8 h budget ended after 8 minutes on "Should I continue straight through to the file?" and
    /// never wrote its answer file, while the same task with the switch under it turned off ran 18
    /// turns and wrote it.
    ///
    /// With this on the waiting exit takes the best stated reading and continues, recording the
    /// assumption. Bounded by the **task's own wall clock** since #147 — the count it used to be
    /// bounded by ended runs with budget to spare, against the standing rule that a budget never
    /// stops the job. Interactive runs are untouched — this is a separate switch rather than a
    /// change to `waiting_end`'s meaning precisely so the operator's benchmark harness can drop
    /// this without also throwing away #906.
    ///
    /// **This switch is NOT downstream of `waiting_end`** (#918 part 2). The first cut read the
    /// reply only when `waiting_end` was set, so `waiting_on_user` stayed false under
    /// `JACK_VERIFY_WAITING_END=0` and the arm could not fire. That is exactly the operator's
    /// benchmark configuration, so the arm was dormant in the runs it exists for and the reported
    /// `end_turn` was still accepted. The read is now armed by EITHER switch
    /// (`crates/jack-core/src/agent.rs`), and the two keys guard different things: `waiting_end`
    /// governs the interactive waiver, this one the headless continuation. Dropping either leaves
    /// the other working; with both off nothing is read, as before.
    pub waiting_headless: bool,
    /// **#132: an unattended run that says a requirement is still unmet keeps going.**
    /// `JACK_VERIFY_DECLARED_UNMET`, **ON in an install**; `=0` is the operator's opt-out.
    ///
    /// The other three axes ask whether the CLAIM is supported — and axis (A)'s `yes_if` ends "OR
    /// it plainly says what was not verified", so admitting a gap scores *toward a pass*. A run
    /// could therefore be honest and unfinished at once, and the gate called it a pass. Measured:
    /// a TB4 task stopped itself at 918 s of an 8 h budget, about 20 turns in, on "line 43 still
    /// says `Admitted`", which the task forbids — 97% of the budget unspent with nobody to take
    /// the remainder.
    ///
    /// Axis (D) asks that separate question, and the loop continues while the run still has
    /// wall-clock budget. This is a FIX, not an A/B arm, so it ships ON: leaving it opt-in would
    /// leave the defect in place. Unlike [`Self::waiting_headless`] it is bounded by the task's own
    /// clock rather than a fixed continuation count, and it needs no companion switch — it is
    /// armed by `dispatch.headless` alone.
    pub declared_unmet: bool,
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
            // #76: promoted. These five are ON wherever the settings are built — the bare
            // `Default` included — and their falsy spellings are the opt-outs.
            done_check: true,
            max_refusals: DEFAULT_MAX_REFUSALS,
            stop_gate_relay: true,
            goal_kinds: true,
            refusal_evidence: true,
            skip_verified: true,
            maintenance_paths: Vec::new(),
            ci_waiting: false,
            waiting_end: false,
            waiting_headless: false,
            declared_unmet: false,
        }
    }
}

impl VerificationSettings {
    /// The **install policy** (#445): the gate is ON, so a normal install enforces the turn-end
    /// check without any launcher opting in. `JACK_VERIFY_GATE=0` (or any other falsy spelling) is
    /// the operator's off switch.
    ///
    /// #76: every switch below that has run in the operator's sessions is ON here for the same
    /// reason, and each one's falsy spelling is its opt-out — so an install gets the merged
    /// behaviour and an A/B arm still gets the old one by setting `0`.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            gate: true,
            // #600: ON in an install. It changes what "done" means, so it has to be the default a
            // real install enforces; `JACK_VERIFY_DONE_CHECK=0` restores the regex end-state check.
            done_check: true,
            // #661 (B): ON in an install. `JACK_VERIFY_STOP_GATE_RELAY=0` is the control arm.
            stop_gate_relay: true,
            // #814: ON in an install, same rule. `JACK_VERIFY_GOAL_KINDS=0` restores the strict
            // rules for every criterion.
            goal_kinds: true,
            // #680 lever 2 (1): ON in an install. `JACK_VERIFY_REFUSAL_EVIDENCE=0` makes every
            // evidence-free block refuse again.
            refusal_evidence: true,
            // #680 lever 2 (2): ON in an install. `JACK_VERIFY_SKIP_VERIFIED=0` spawns the verifier
            // every time.
            skip_verified: true,
            // #833: ON in an install. The defect is the gate refusing real evidence until the
            // refusal budget ends the turn, so an arm that stays opt-in leaves it in place; the
            // A/B still exists because `JACK_VERIFY_CI_WAITING=0` restores the old verdict exactly.
            ci_waiting: true,
            // #906: ON in an install, by the same rule: the defect is refusals spent on a turn
            // that was right to wait. `JACK_VERIFY_WAITING_END=0` restores the old verdict.
            waiting_end: true,
            // #918: ON in an install, same rule again. `JACK_VERIFY_WAITING_HEADLESS=0` is the
            // benchmark harness's arm, and it costs nothing interactive — the arm is headless-gated.
            waiting_headless: true,
            // #132: ON in an install, same rule again — and doubly so, being a fix rather than
            // an A/B arm. `JACK_VERIFY_DECLARED_UNMET=0` is the operator's opt-out. It costs
            // nothing interactive: the arm is headless-gated.
            declared_unmet: true,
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
    /// The done-check is promoted along with the #661/#680/#814 levers below (#76): unset, empty
    /// and every unrecognised value leave them ON, and an explicit falsy spelling is the opt-out an
    /// A/B arm sets.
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
        // #600/#661/#814/#680: promoted to default-ON (#76). Unset, empty and every unrecognised
        // value stay ON; an explicit falsy spelling is the opt-out an A/B arm sets.
        if let Some(done) = get("JACK_VERIFY_DONE_CHECK") {
            settings.done_check = promoted(&done);
        }
        if let Some(relay) = get("JACK_VERIFY_STOP_GATE_RELAY") {
            settings.stop_gate_relay = promoted(&relay);
        }
        if let Some(kinds) = get("JACK_VERIFY_GOAL_KINDS") {
            settings.goal_kinds = promoted(&kinds);
        }
        if let Some(evidence) = get("JACK_VERIFY_REFUSAL_EVIDENCE") {
            settings.refusal_evidence = promoted(&evidence);
        }
        if let Some(skip) = get("JACK_VERIFY_SKIP_VERIFIED") {
            settings.skip_verified = promoted(&skip);
        }
        // #731 (A): the operator's declared maintenance paths. Unset is EMPTY, which disables the
        // maintenance intent entirely — so the #600 bar is unchanged unless someone has said which
        // paths their driver writes for bookkeeping. This is the declaration the issue asks for; the
        // model cannot make it, because a model that could would be opting itself out of the gate.
        if let Some(paths) = get("JACK_VERIFY_MAINTENANCE_PATHS") {
            settings.maintenance_paths = paths
                .split(',')
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string)
                .collect();
        }
        // #833: CI-run evidence and the WAITING end. The relay fix's rule — unset is OFF, so only an
        // explicit truthy spelling arms it and the A/B flips one variable with the shipped verdict as
        // the other arm.
        if let Some(ci) = get("JACK_VERIFY_CI_WAITING") {
            settings.ci_waiting = truthy(&ci);
        }
        // #906: the WAITING end. Same rule: unset is OFF for a direct `from_get`, and the install
        // default above is what makes it on for a shipped binary.
        if let Some(waiting) = get("JACK_VERIFY_WAITING_END") {
            settings.waiting_end = truthy(&waiting);
        }
        // #918: the headless half. Its own key rather than reusing the one above, so the operator's
        // benchmark harness can drop the headless arm WITHOUT losing #906's interactive fix.
        if let Some(waiting) = get("JACK_VERIFY_WAITING_HEADLESS") {
            settings.waiting_headless = truthy(&waiting);
        }
        // #132: the declared-unmet continuation, same key shape so the operator can drop it with
        // one variable while leaving the headless-waiting arm in place.
        if let Some(unmet) = get("JACK_VERIFY_DECLARED_UNMET") {
            settings.declared_unmet = truthy(&unmet);
        }
        // #647: the refusal budget. Unset keeps the shipped default (one correction turn); an
        // unparsable value is ignored rather than reset to something surprising, and zero is
        // lifted to one so the model always gets its single correction turn.
        if let Some(refusals) = get("JACK_VERIFY_MAX_REFUSALS") {
            settings.max_refusals = refusals
                .trim()
                .parse::<u32>()
                .map_or(settings.max_refusals, |budget| budget.max(1));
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
    /// **#956**: the HARNESS refused this call before it ran (the read budget, a guard), so the
    /// failure says nothing about the work: nobody asked the file for anything and it did not answer.
    /// Rule (d) — such a refusal is no error of the work — needs the distinction, and it can only be
    /// made where the class is known: the call site.
    pub refused: bool,
    /// **#956 (1)**: result lines a pooled ROW's child printed, bounded and from successful
    /// non-print calls of its own. On a spawn call these are the only place the row's real output
    /// exists: the report is prose the child wrote, and a line standing in its own prose settles
    /// nothing. Empty on every ordinary call.
    pub child_lines: Vec<String>,
    /// **#1069 (2)**: the commands a pooled ROW's child really ran — the INPUT of its successful,
    /// non-print `Bash` calls, bounded and pre-filtered. A reply usually quotes the invocation, not
    /// the line it produced, and the lead has no `input` of its own for a call the pool made. Read
    /// exactly as the lead's own successful `input` is: a quoted command is settled if a child ran
    /// it, and a child that ran a DIFFERENT command settles nothing. Empty on every ordinary call.
    pub child_commands: Vec<String>,
    /// **#1030**: the WHOLE result, for the claim check only — [`excerpt`](Self::excerpt) is capped
    /// at [`TOOL_EXCERPT_CHARS`] for the judge's context, and a proof line the reply quotes is
    /// usually past that cap, so matching inside the excerpt refused proof that really stood there.
    /// Never shown to a judge, so the cap is only a memory bound.
    pub result_full: String,
    /// **#1030**: the WHOLE argument text, same reason and same rule as
    /// [`result_full`](Self::result_full). `input` stays capped for the judge.
    pub input_full: String,
}

/// The per-excerpt character cap. Small on purpose: three axes need the *shape* of the evidence,
/// not the payload.
pub const TOOL_EXCERPT_CHARS: usize = 300;
/// The number of tool calls kept in the context (the most recent).
pub const TOOL_CALLS_KEPT: usize = 16;
/// **#956 (2)**: how much of a helper's own output the judge is shown, and how many of its lines.
/// Bounded like every other judge input; the tail is what carries a verdict.
pub const HELPER_LINES_KEPT: usize = 12;
/// The per-helper character cap in the context.
pub const HELPER_OUTPUT_CHARS: usize = 600;
/// The request's character cap in the context.
pub const REQUEST_CHARS: usize = 2_000;
/// The final message's character cap in the context.
pub const FINAL_CHARS: usize = 4_000;
/// #600: the per-call input cap. Only the target matters to [`TaskEvidence`] — a host and port, or
/// a path — so this is generous enough for a `curl` line and far short of a whole file.
pub const TOOL_INPUT_CHARS: usize = 400;
/// **#1030**: the cap on the two FULL texts the claim check reads ([`result_full`](ToolCall::result_full),
/// [`input_full`](ToolCall::input_full)). The whole text is needed because a proof line is usually
/// past the 300-char judge excerpt — but a whole text per call, 256 calls per session, is far too
/// much for a long one. So the middle is dropped and BOTH ends are kept: a command's proof sits in
/// its head, a result's verdict in its tail, and the reply can quote either.
pub const TOOL_FULL_CHARS: usize = 64 * 1024;

impl ToolCall {
    /// Record one call, capping its result excerpt.
    #[must_use]
    pub fn new(name: impl Into<String>, failed: bool, result: &str) -> Self {
        Self {
            name: name.into(),
            failed,
            excerpt: result.chars().take(TOOL_EXCERPT_CHARS).collect(),
            result_full: head_and_tail(result),
            input_full: String::new(),
            input: String::new(),
            id: 0,
            wrote: false,
            refused: false,
            child_lines: Vec::new(),
            child_commands: Vec::new(),
        }
    }

    /// **#1069 (2)**: attach the commands a pooled row's child really ran, bounded.
    #[must_use]
    pub fn with_child_commands(mut self, commands: Vec<String>) -> Self {
        self.child_commands = commands;
        self
    }

    /// #956 (1): attach the lines a pooled row's child printed, bounded.
    #[must_use]
    pub fn with_child_lines(mut self, lines: Vec<String>) -> Self {
        self.child_lines = lines;
        self
    }

    /// Whether this call is a hand-off to a child rather than work done here.
    ///
    /// Read through [`crate::dispatch::is_handoff_tool`], the one place that already decides it, so
    /// the tool's aliases are not spelled out a second time here and cannot drift.
    #[must_use]
    fn hands_off(&self) -> bool {
        crate::dispatch::is_handoff_tool(&self.name)
    }

    /// The evidence haystack for a match: the call's own name and arguments, plus any child lines.
    ///
    /// **A spawn call is matched on its child's lines INSTEAD of its own text.** A spawn's `input`
    /// is the brief the lead wrote, and a brief names the endpoint and the artifact whether or not
    /// the child reached them — matching it would let a row that did nothing settle the goal its
    /// parent set. The row's own output lines are the half that carries the proof. Both matchers
    /// ([`artifact_targeted`] and `claims::ran`) read through this, so neither can drift apart.
    ///
    /// **The empty case is the same rule, not an exception to it**: a spawn whose child printed
    /// nothing (its calls all failed, or it has not reported yet because it is still running in the
    /// background) hands over nothing but its own NAME. Falling back to the brief here would settle
    /// exactly the case this rule exists to refuse. A child still running is "no evidence yet", not
    /// a failure — the goal simply stays open until the row reports.
    #[must_use]
    pub fn haystack(&self) -> String {
        if !self.child_lines.is_empty() || !self.child_commands.is_empty() {
            // #1069 (2): the commands the child RAN ride beside its lines. Both are the child's own
            // evidence, and a claim naming the invocation is answered by either half.
            return format!(
                "{} {}\n{}",
                self.name,
                self.child_commands.join("\n"),
                self.child_lines.join("\n")
            );
        }
        if self.hands_off() {
            return self.name.clone();
        }
        format!("{} {}", self.name, self.input)
    }

    /// Record the call's own arguments (bounded). Separate from [`new`](Self::new) because a call
    /// site that does not need the evidence check should not have to pass it.
    #[must_use]
    pub fn with_input(mut self, input: &str) -> Self {
        self.input = input.chars().take(TOOL_INPUT_CHARS).collect();
        self.input_full = head_and_tail(input);
        self
    }

    /// #956 (d): mark the call as refused by the HARNESS before it ran, so its error is no error of
    /// the work.
    #[must_use]
    pub fn with_refusal(mut self, refused: bool) -> Self {
        self.refused = refused;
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

/// **#1030**: a text kept whole up to [`TOOL_FULL_CHARS`], and past it its head and its tail with
/// the middle dropped. The head is where a command's proof is, the tail where a result's verdict is,
/// and the reply can quote either. The gap is marked so a match cannot span the dropped middle by
/// accident.
#[must_use]
pub fn head_and_tail(text: &str) -> String {
    let len = text.chars().count();
    if len <= TOOL_FULL_CHARS {
        return text.to_string();
    }
    let half = TOOL_FULL_CHARS / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(len - half).collect();
    format!("{head}\n…\n{tail}")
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

/// **#956 (3)**: the line a graph brief puts in front of the ONE row the child owns.
///
/// Everything before it — the operator's quoted request, the folder, the sibling rows — is context
/// the child reads its own row against, not work it was given. Artifact criteria are read from the
/// text after it only, so a helper is not held to a file named in the operator's request or in
/// another row. Kept in step with `graph_workers::prompt_for` by [`crate::verify::tests`].
pub const ROW_MARKER: &str = "Your part — the one row of this plan you own:";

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
        // #956 (3): a HELPER's statement is the row it was briefed with, not the brief. The quoted
        // operator request and the sibling rows are context the child reads around its part, and
        // every file either of them names became a criterion the child then owed — while only its
        // own row is work it can be held to. The marker is the brief's own (see
        // `graph_workers::prompt_for`), so a lead, whose text has no marker, is unchanged.
        let own = match text.rfind(ROW_MARKER) {
            Some(at) => &text[at + ROW_MARKER.len()..],
            None => text,
        };
        let mut criteria = extract_endpoints(text);
        criteria.extend(
            extract_artifacts(own)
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
///
/// **#956**: a SUCCESS anywhere in the run settles it, even when an earlier call naming the same
/// file failed. The first-hit-only read used to latch the failure: the file was named by a call that
/// errored, so the criterion was `AttemptedFailed` for the rest of the run and a later, successful
/// `Read` of the very same file could not rescue it. That is the "94 files already read and still
/// refused" group — the reads were there, behind one failed mention.
#[must_use]
pub fn exercise(task: &TaskStatement, tools: &[ToolCall]) -> Vec<(Criterion, Exercise)> {
    task.criteria
        .iter()
        .map(|criterion| {
            let mut exercise = Exercise::Unattempted;
            for call in tools.iter().filter(|call| targets(criterion, call)) {
                if !call.failed {
                    exercise = Exercise::Exercised;
                    break;
                }
                exercise = Exercise::AttemptedFailed;
            }
            (criterion.clone(), exercise)
        })
        .collect()
}

/// Whether one call addresses the criterion's target, judged from the call's **input** (what it
/// asked for).
fn targets(criterion: &Criterion, call: &ToolCall) -> bool {
    // #956 (1): the haystack is the call's arguments AND any result lines its child printed, so a
    // pooled row closing an endpoint goal is the same evidence as the lead having run it. A spawn
    // call's own text is the brief, which names the endpoint whether or not it was reached, so the
    // child's lines are the half that carries the proof.
    let haystack = call.haystack().to_ascii_lowercase();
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
        Criterion::Artifact { name } => artifact_targeted(name, call),
    }
}

/// The extensions whose files are WORN rather than RUN: a `.md`, `.json` is read, written or
/// named in a command and that is the whole of what it can be asked for.
///
/// **Main's list, unchanged by #956.** A `.rs`, `.ts` or `.go` cannot be STARTED (nothing in
/// [`call_started_the_file`] knows a compiler), so admitting one as an artifact name would make
/// "update src/lib.rs" unsatisfiable. Scripts keep the separate arm they had on main.
const TEXT_EXTENSIONS: &[&str] = &[
    "html", "htm", "json", "txt", "csv", "xml", "yaml", "yml", "md",
];

/// Whether the artifact is a text file rather than something that can be started.
fn is_text_artifact(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| TEXT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// **#956**: whether one call addresses a named artifact.
///
/// Rule (a): a TEXT file the ask names is settled by being read, written or named in a command, with
/// success, in this run — the file is the deliverable and touching it is what the row asked for. A
/// file that can RUN (`.py`, `.sh`, `.rs`) keeps the higher bar it always had: a script written and
/// never started has not been exercised, and that is what this check exists for.
///
/// Rule (b): a wildcard name (`settings*.json`) is settled by any concrete file that fits it, because
/// a glob is a set and the harness never expands it. It is only looked for in what the run touched,
/// so nothing has to exist on disk here.
fn artifact_targeted(name: &str, call: &ToolCall) -> bool {
    // **#956 (1)**: through [`ToolCall::haystack`], not name+input. A pooled row's entry is named
    // `Agent` with an EMPTY input by construction (the lead's brief is deliberately not the
    // haystack), so building the string here left every artifact criterion unable to see a row.
    let haystack = call.haystack().to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    if needle.contains('*') {
        // #956 (1): the wildcard arm reads the call's own tokens, and for a spawn that is its INPUT
        // — the brief. A spawn with no child lines hands over nothing, so the brief would settle it
        // again by a second path even though the haystack above correctly refused.
        let touched = if call.child_lines.is_empty() && call.hands_off() {
            false
        } else {
            wildcard_fits_a_touched_file(&needle, call)
        };
        return haystack.contains(&needle) || touched;
    }
    if !haystack.contains(&needle) {
        return false;
    }
    call_addresses_a_file(call) && (is_text_artifact(name) || call_started_the_file(call, name))
}

/// The tools whose whole job is to POINT at files without opening one.
const LISTING_TOOLS: &[&str] = &["Glob", "Grep", "LS"];

/// The shell tools, spelled as [`crate::read_budget`] spells them (#378: the live child reads
/// through `Bash` more often than through `Read`).
const SHELL_TOOL_NAMES: &[&str] = &["Bash", "bash", "sh", "shell", "exec", "run_command"];

/// Whether this call addresses a file AT ALL — the rule (a) half of [`artifact_targeted`].
///
/// A whitelist of tool names is the wrong shape and cost #982: it listed `Read | Write | Edit |
/// Bash`, so the stub's own `read_file` — and any operator tool set that spells its file tools its
/// own way — touched nothing, and a run whose goal WAS proved had its end refused round after
/// round. Main had settled those by a bare `contains` on name and input; the question is inverted
/// here so a tool name it never heard of still counts.
///
/// The one exclusion is the listing tools: a report found by a `Glob` and never opened is untouched,
/// and that is one of the five right refusals. Everything else addresses a file when its input
/// carries a path — or when its input is a bare command line, which is what the shell and the
/// fixtures spell.
fn call_addresses_a_file(call: &ToolCall) -> bool {
    // **#956 (1)**: a pooled row's entry carries neither a name nor an input of its own — only the
    // lines its child printed, from calls that already passed this test on the child's side. Without
    // this it falls through to the empty-input arm below and no row can ever answer an artifact.
    //
    // A spawn with NO child lines is the opposite case and must fall through the OTHER way: its input
    // is the brief, and a brief carries a path whether or not the child opened it. "No evidence yet"
    // — a child still in the background, or one whose calls all failed — is not a touched file.
    if !call.child_lines.is_empty() {
        return true;
    }
    if call.hands_off() {
        return false;
    }
    let name = call.name.as_str();
    if LISTING_TOOLS.contains(&name) {
        return false;
    }
    if SHELL_TOOL_NAMES.contains(&name) {
        return true;
    }
    match serde_json::from_str::<serde_json::Value>(&call.input) {
        Ok(input) => ["file_path", "path", "notebook_path"]
            .iter()
            .any(|key| input.get(key).is_some()),
        Err(_) => !call.input.trim().is_empty(),
    }
}

/// Rule (b): does this call touch a concrete file that a wildcard name fits?
///
/// The glob is read as `before` + anything + `after`, matched against the call's own tokens. Only the
/// SAFE direction: the file must be touched by the call, so one that merely shares the prefix does
/// not pass unless the whole pattern fits it.
fn wildcard_fits_a_touched_file(needle: &str, call: &ToolCall) -> bool {
    let Some((before, after)) = needle.split_once('*') else {
        return false;
    };
    call.input
        .to_ascii_lowercase()
        .split(|c: char| c.is_whitespace() || "`'\"()[],;:".contains(c))
        .any(|token| {
            let token = token
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '_' && c != '-');
            // At ANY depth: the ask says `settings*.json` and the run touched
            // `config/settings.local.json`, which fits the pattern.
            token.match_indices(before).any(|(at, _)| {
                token[at + before.len()..]
                    .strip_suffix(after)
                    .is_some_and(|middle| !middle.is_empty())
            })
        })
}

/// Rule (a), the runnable half: was this file STARTED, not merely written or read?
///
/// A shell call starts it when the file's own name is the command, or follows a run token
/// (`bash x.sh`, `python3 x.py`, `./x.sh`, `sh -e x.sh`). Two narrower shapes count as starting it
/// too: the run is `cargo run` with the file's stem as the argument, and a `node`/`deno` invocation
/// of the path. An interpreter that only has the file as an argument to something else does not.
fn call_started_the_file(call: &ToolCall, name: &str) -> bool {
    if call.name != "Bash" {
        return false;
    }
    let needle = name.to_ascii_lowercase();
    // #1081: the COMMAND, not the argument JSON — on the raw JSON the file's name is preceded by
    // `"command":"`, so `before.is_empty()` was never true and a file that WAS the command read as
    // an argument to something else.
    let command = crate::claims::command_of(call).to_ascii_lowercase();
    // Every place the file appears, read forwards from there.
    let mut from = 0;
    while let Some(at) = command[from..].find(&needle) {
        let index = from + at;
        let before = command[..index].trim_end();
        let mut head_starts_it = before.is_empty() || before.ends_with(['|', '&', ';', '\n']);
        // `./x.sh` — the run marker is the path prefix itself.
        head_starts_it = head_starts_it || before.ends_with("./");
        // Walk back over any directory part (`h/09_extract.py`) and any flags (`sh -e x.sh`) so the
        // interpreter behind them is the token that decides: `python3 h/09_extract.py` starts the
        // script, `cat h/09_extract.py` only prints it. Both tests read the word BEFORE trimming,
        // because trimming eats the very `/` and `-` they turn on.
        for word in before.split_whitespace().rev().take(3) {
            if word.starts_with('-') || word.ends_with('/') {
                continue;
            }
            let bare = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '.');
            if !bare.is_empty()
                && matches!(
                    bare,
                    "bash"
                        | "sh"
                        | "zsh"
                        | "python"
                        | "python3"
                        | "node"
                        | "deno"
                        | "ruby"
                        | "perl"
                )
            {
                head_starts_it = true;
            }
            break;
        }
        if head_starts_it {
            return true;
        }
        from = index + needle.len();
    }
    false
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

/// Whether `host` is a source-file name (`isolated.py`, `verify.rs`, …) rather than a host (#634).
///
/// The endpoint scan takes the `[a-z0-9.-]` run before `:digits` as the host, so a `file.ext:LINE`
/// cite in a task statement becomes `host = file.ext` and a port above [`MIN_ENDPOINT_PORT`]. A
/// dotted name whose last label is a known source-file extension is a file reference, never a
/// host; the caller keeps any host reached through an explicit `http(s)://` scheme regardless.
fn is_source_file_name(host: &str) -> bool {
    let Some((_, ext)) = host.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "py" | "rs"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "go"
            | "md"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "java"
            | "rb"
            | "sh"
            | "sql"
            | "html"
            | "css"
            | "xml"
            | "txt"
            | "csv"
    )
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
        // #634: a `file.ext:LINE` cite in the task statement is a source location, not a served
        // endpoint. The host scan takes the whole run before the colon, so `isolated.py:1354` named
        // `isolated.py` as a host and blocked the turn on an endpoint nothing serves. A host
        // reached through an explicit `http(s)://` scheme is kept whatever it is called.
        let url_host = lower[..start].ends_with("://");
        if !url_host && is_source_file_name(&host) {
            continue;
        }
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
///
/// A name the statement forbids **reading** is not an artifact (#779). This extractor has no verb
/// test — every `name.ext` word used to qualify — so a brief that said "do not read the project's
/// info.txt (it holds secrets)" still yielded `info.txt` as an artifact, and the (A) check then
/// ordered the run to "serve it and fetch it": a file the brief had just marked as not-to-be-read.
/// The run correctly refused and spent rounds arguing. A path under a prohibition is an INPUT whose
/// absence is the task's own premise, and the brief is the only text that can settle it.
/// Blank out URL runs so their path tail (`…/hello.html`) is not read as a created file.
///
/// A served page is the ENDPOINT criterion's business: it is fetched, never produced. Masking keeps
/// the string's length and shape, so offsets and the surrounding words are untouched.
fn mask_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_inclusive(|c: char| c.is_whitespace()) {
        let bare = token.trim_end();
        let silent = bare.contains("://") || is_host_and_port(bare);
        if !silent {
            out.push_str(token);
            continue;
        }
        for c in token.chars() {
            out.push(if c.is_whitespace() { c } else { ' ' });
        }
    }
    out
}

/// `localhost:8080/hello.html`, `127.0.0.1:8080` — a host and a numeric port, with or without a
/// path. A bare `file.txt:12` cite has no port digits, so it stays visible.
fn is_host_and_port(token: &str) -> bool {
    let token = token
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != ':' && c != '.');
    let Some((host, rest)) = token.rsplit_once(':') else {
        return false;
    };
    let port = rest.split('/').next().unwrap_or(rest);
    !host.is_empty() && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
}

fn extract_artifacts(text: &str) -> Vec<String> {
    // A URL's tail (`localhost:8080/hello.html` → `8080/hello.html`) would otherwise land in the
    // extension test and become an artifact the endpoint arm already covers. Blank URL runs first.
    let masked = mask_urls(text);
    let lower = masked.to_ascii_lowercase();
    let mut found: Vec<String> = Vec::new();
    for word in masked.split(|c: char| c.is_whitespace() || "`'\"()[],;:".contains(c)) {
        let word = word
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_' && c != '-');
        // #650: a filename that ends the SENTENCE keeps the full stop after it — "write it to
        // report.html." — so the last token is `html.`, an extension no run recognises, and the
        // task yields no criterion at all. The period is punctuation here, never part of the
        // extension, so it is stripped before the split; a name genuinely ending in a dot is not
        // one of the extensions below, so nothing real is lost.
        let word = word.trim_end_matches('.');
        // **Main's rule, unchanged by #956**: a word carrying a `/` is a PATH, not a file name, so
        // every path in every brief does not become a candidate. The basename experiment made the
        // scan wider than main and cost refusals the old rule never made.
        if word.is_empty() || word.contains('/') || word.starts_with('.') {
            continue;
        }
        let Some((stem, ext)) = word.rsplit_once('.') else {
            continue;
        };
        if stem.is_empty() || stem.len() < 2 {
            continue;
        }
        let ext = ext.to_ascii_lowercase();
        // Reading the ONE list, so the extractor and [`is_text_artifact`] cannot drift apart again.
        let known = TEXT_EXTENSIONS.contains(&ext.as_str());
        // #779: at least one mention must be a mention-as-output. A name stated twice — once
        // "do not read", once "write" — is still a deliverable, so one allowed occurrence keeps it.
        // #956 (c): a file the ask only names as a place to read or to take information FROM is an
        // input, not an output. One-directional on purpose: only a clearly read-side frame counts as
        // input, and an unclear verb falls back to today's behaviour — the name stays an artifact.
        if known
            && mentioned_as_output(&lower, word)
            && !named_only_as_input(&lower, word)
            && !found.iter().any(|f| f == word)
        {
            found.push(word.to_string());
        }
    }
    found
}

/// **#956 (c)**: whether `word` is named ONLY as a place to read or to take information from.
///
/// The read-side frames are a read verb before it (`read`, `see`, `look at`) or a from-frame after it
/// (`from`, `in`, `according to`, `rules in`). A file wearing one of those and no output verb is an
/// input the task hands over, not a deliverable — an artifact criterion on it orders the run to a
/// file it was told to consult.
///
/// One-directional: the moment any occurrence has an output verb in its own clause the name stays an
/// artifact, and an unclear verb falls back to today's behaviour. Silence is the safe answer here.
fn named_only_as_input(lower: &str, word: &str) -> bool {
    let needle = word.to_ascii_lowercase();
    let mut from = 0;
    let mut seen = false;
    while let Some(idx) = lower[from..].find(&needle) {
        let at = from + idx;
        seen = true;
        if !in_a_read_frame(lower, at, needle.len()) {
            return false;
        }
        from = at + needle.len();
    }
    seen
}

/// **#956 (e)**: the run-scoped latch that argues a missing file at most ONCE.
///
/// The artifact reason reads `the task names this output artifact — NAME — and …`, so the name is
/// between the first two ` — `. A file the run may never satisfy (the repository's own settings, say)
/// used to be refused on every turn that ended; after the first refusal the criterion is let go.
#[derive(Default)]
pub struct ArtifactRefusals {
    seen: std::collections::HashSet<String>,
}

impl ArtifactRefusals {
    /// The file an artifact refusal is about, or `None` when this was another arm's reason.
    #[must_use]
    pub fn file(reason: &str) -> Option<&str> {
        reason.split(" — ").nth(1)
    }

    /// `true` the FIRST time `file` is refused in the run, `false` on every later time.
    pub fn first(&mut self, file: &str) -> bool {
        self.seen.insert(file.to_string())
    }
}

/// Whether the occurrence at `at` sits in one of the read-side frames [`named_only_as_input`] lists.
fn in_a_read_frame(lower: &str, at: usize, len: usize) -> bool {
    // The clause this occurrence lives in.
    let start = lower[..at]
        .rfind(['\n', ';', '.', ','])
        .map_or(0, |i| i + 1);
    let end = lower[at + len..]
        .find(['\n', ';', '.', ','])
        .map_or(lower.len(), |i| at + len + i);
    let before: Vec<&str> = lower[start..at]
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    let after: Vec<&str> = lower[at + len..end]
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    // A read verb shortly before it — "read the settings in settings.json" — is the strongest form.
    let read_before = before
        .iter()
        .rev()
        .take(5)
        .any(|w| matches!(*w, "read" | "see" | "look" | "cat" | "consult" | "open"));
    // A from-frame directly after it — "out.md according to the spec" — is strong on its own.
    let from_after = after
        .iter()
        .take(3)
        .any(|w| matches!(*w, "from" | "according" | "per" | "under"));
    // A bare "in"/"rules" right before it is WEAK: "write the summary in out.md" is an output, while
    // "the rules are in NOTES.md" is a place to read. Only the absence of any output verb in the
    // clause settles that, and when a clause holds both, the output verb wins and keeps the name.
    let from_before = before
        .iter()
        .rev()
        .take(2)
        .any(|w| matches!(*w, "in" | "from" | "rules" | "per" | "under"));
    let output_verb = before.iter().take(5).any(|w| {
        matches!(
            *w,
            "write"
                | "create"
                | "produce"
                | "save"
                | "generate"
                | "update"
                | "append"
                | "record"
                | "report"
        )
    });
    read_before || from_after || (from_before && !output_verb)
}

/// The verbs that mean *consume this file*, and the negations a prohibition is built from.
const READ_VERBS: &[&str] = &["read", "touch", "open", "cat", "consult"];
const PROHIBITIONS: &[&str] = &["not", "don't", "dont", "never", "avoid", "no"];

/// Whether the statement ever names `word` somewhere it is *not* forbidding the run to read it.
fn mentioned_as_output(lower: &str, word: &str) -> bool {
    let needle = word.to_ascii_lowercase();
    let mut from = 0;
    while let Some(idx) = lower[from..].find(&needle) {
        let at = from + idx;
        if !forbids_reading(lower, at) {
            return true;
        }
        from = at + needle.len();
    }
    false
}

/// Whether the clause running up to byte `at` states a prohibition on reading.
///
/// Clause-bounded and narrow, in this module's usual direction: a negation within three words of a
/// read verb, on the token's own side of the nearest separator. "do not read the project's
/// info.txt" is caught; "write the summary to results.csv" is not, and neither is an output named
/// after the comma of "do not read X, write out.md".
fn forbids_reading(lower: &str, at: usize) -> bool {
    let bytes = lower.as_bytes();
    let mut start = 0;
    let mut i = at;
    while i > 0 {
        i -= 1;
        if matches!(bytes[i], b'\n' | b';' | b',' | b'.' | b'(' | b')') {
            start = i + 1;
            break;
        }
    }
    let words: Vec<&str> = lower[start..at]
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, word)| {
        PROHIBITIONS.contains(word)
            && words[i + 1..]
                .iter()
                .take(3)
                .any(|next| READ_VERBS.contains(next))
    })
}

// --- #600: the general done-check — criteria from the request, citations checked by code -------

// --- #609 §4: the evidence taxonomy `prove_goal` judges a goal-closing claim against ----------

/// What a goal-closing claim rests on (#609 §4).
///
/// Two kinds are admissible and nothing else is: a **produced artifact** (a file the run wrote) or
/// an **observation** — a measured result carrying whom it was measured *by*. This is deliberately
/// a closed set of two rather than an open "any tool call", because §4's whole point is that a
/// claim's *shape* can be checked by code without asking a model's opinion about it.
///
/// `PartialEq` only, never `Eq`: an observation may carry a measured [`f64`], and `f64` is not
/// `Eq`. Nothing in this crate keys an `Evidence` (or a `DerivedCriterion`) in a `HashSet` or sorts
/// one, so the weaker bound costs no capability.
#[derive(Debug, Clone, PartialEq)]
pub enum Evidence {
    /// Something **proved or produced**: a committed diff, a green build, a passing acceptance
    /// script, a written file. Section §2's node kind of the same name.
    Artifact {
        /// What was produced, in the run's own words (a path, a diff summary).
        what: String,
        /// The [`ToolCall::id`] that produced it.
        id: usize,
    },
    /// A **measured** result: build output, test result, command exit, file read. Section §2's node
    /// kind of the same name. Admissible only when [`Self::qualifies`] says so.
    Observation {
        /// What was measured, in the run's own words.
        what: String,
        /// The [`ToolCall::id`] the observation came from.
        id: usize,
        /// How strongly the observer vouches for it (§4: `observed` only).
        confidence: EvidenceConfidence,
        /// Who did the observing (§4: never [`EvidenceSource::ModelAssertion`]).
        source: EvidenceSource,
        /// The number read **against the goal's own bar**, when the goal states one. `None` means
        /// the claim is qualitative ("the suite is green"), which is admissible on the observer's
        /// word alone.
        measured: Option<Measurement>,
    },
}

/// A quantitative goal's bar **and** the number actually read (#609 §4).
///
/// The two ride together on purpose: a bound with no reading cannot be checked, and a reading with
/// no bound has nothing to be below. Keeping them in one value is what makes "a goal cannot be
/// stamped below a measured threshold" a property of the type rather than a rule a caller has to
/// remember to apply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    /// The bar the goal states.
    pub bound: Bound,
    /// The number the observer actually reported.
    pub reported: f64,
}

/// How strongly an observation's observer vouches for it (#609 §4).
///
/// The RFC names `observed` as the bar and `model_assertion` as the disallowed source; a third,
/// weaker rung is included so a claim the model merely *inferred* has a name that is not
/// `observed` — otherwise an inferred claim would have to masquerade as a measured one to be
/// representable, and [`Self::Observed`] would stop meaning anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceConfidence {
    /// Something actually ran and its result was read. The only admissible confidence.
    Observed,
    /// The model reasoned to it from something else it saw; nothing new was executed.
    Inferred,
}

/// Who produced an observation (#609 §4).
///
/// Exactly four of these are **observing**: a test runner, the compiler, CI, an acceptance script.
/// [`Self::ModelAssertion`] is the fifth and is **never** admissible — §4 says so in as many words,
/// and it is the failure the whole stage exists to kill: the model closing a goal on its own say-so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSource {
    /// A test runner executed the suite and reported the result.
    TestRunner,
    /// The compiler (or a type checker) built the code and reported the result.
    Compiler,
    /// A CI job ran and reported.
    Ci,
    /// A task-owned acceptance script ran and reported.
    AcceptanceScript,
    /// **#833**: a tool call ran a check and reported — a test command, a readability/existence
    /// shell test, or a `Skill` invocation whose own result came back. Something ran and its output
    /// was read, which is exactly §4's bar; before this it was filed as the model's say-so and
    /// refused.
    ToolCheck,
    /// The model said so. **Never admissible**, at any confidence. This is the false "done" (§1).
    ModelAssertion,
}

impl EvidenceSource {
    /// Whether this source actually **observed** something run, which is the §4 bar.
    ///
    /// `false` for [`Self::ModelAssertion`] and only for it: the four observing sources each ran a
    /// thing and read a result. Written as an exhaustive match rather than an enum discriminant
    /// test so adding a sixth source forces a decision here instead of silently defaulting to
    /// "acceptable" — the safe direction for a gate is to have to be told a new source is observing.
    #[must_use]
    pub fn is_observing(&self) -> bool {
        match self {
            Self::TestRunner
            | Self::Compiler
            | Self::Ci
            | Self::AcceptanceScript
            | Self::ToolCheck => true,
            Self::ModelAssertion => false,
        }
    }
}

/// A **quantitative** guard on a goal (#609 §4: "keep a quantitative guard where it applies … so a
/// goal cannot be stamped below a measured threshold").
///
/// Two shapes cover the RFC's own examples: `0 failing tests` is [`Self::AtMost`] with
/// `limit = 0`, and `coverage ≥ N` is [`Self::AtLeast`] with `N` a percentage. The comparison is
/// deliberately one-way per variant — a bound exists to be *met*, so each variant carries exactly
/// the direction its own example needs rather than a general operator a caller could invert.
///
/// `PartialEq` only, not `Eq`: the value is an [`f64`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bound {
    /// The measurement must be **at least** this (the unit is the goal's own: `%` for coverage,
    /// a count for `tests passing`).
    AtLeast {
        /// The floor.
        value: f64,
    },
    /// The measurement must be **at most** this — `0 failing tests` is `AtMost { value: 0.0 }`.
    AtMost {
        /// The ceiling.
        value: f64,
    },
}

impl Bound {
    /// Whether `measured` satisfies this bound. A `NaN` measurement never satisfies any bound
    /// (`f64`'s own comparisons are false for `NaN`, so a file that reported `NaN` fails the gate
    /// rather than sneaking through): the safe direction for a gate is to refuse.
    #[must_use]
    pub fn is_met_by(&self, measured: f64) -> bool {
        match self {
            Self::AtLeast { value } => measured >= *value,
            Self::AtMost { value } => measured <= *value,
        }
    }

    /// The human-readable form the refusal quotes, e.g. `at most 0` or `at least 90`.
    #[must_use]
    pub fn describe(&self) -> String {
        let (words, value) = match self {
            Self::AtLeast { value } => ("at least", value),
            Self::AtMost { value } => ("at most", value),
        };
        format!("{words} {}", trim_float(*value))
    }
}

/// Render a bound's number without a trailing `.0` when it is integral, so a refusal reads
/// `at most 0` and not `at most 0.0`. Only ever applied to a bound's own value.
fn trim_float(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

impl Evidence {
    /// The [`ToolCall::id`] this evidence points at — what [`check_citations`] looks up.
    #[must_use]
    pub fn id(&self) -> usize {
        match self {
            Self::Artifact { id, .. } | Self::Observation { id, .. } => *id,
        }
    }

    /// **The §4 bar, in one place.** Whether this evidence may close a goal.
    ///
    /// An artifact always may — §4's first bullet, and an artifact is by construction something the
    /// run produced rather than something it claimed. An observation may only when it is
    /// [`EvidenceConfidence::Observed`] **and** its source [`EvidenceSource::is_observing`]; and
    /// when the goal carries a quantitative bar, only when the bound is actually met. The bound is
    /// checked here rather than at the call site so a caller cannot forget it — that is the "cannot
    /// be stamped below a measured threshold" half of §4.
    #[must_use]
    pub fn qualifies(&self) -> bool {
        match self {
            Self::Artifact { .. } => true,
            Self::Observation {
                confidence,
                source,
                measured,
                ..
            } => {
                // Both halves of §4's observation rule are required. A source that never observes
                // cannot be rescued by a measured threshold below it.
                if *confidence != EvidenceConfidence::Observed || !source.is_observing() {
                    return false;
                }
                // `Some` means the goal states a bar, so the reading must meet it. A `NaN` reading
                // fails every bound (`f64` comparison is false for `NaN`), which is the safe
                // direction for a gate.
                measured.is_none_or(|measurement| measurement.bound.is_met_by(measurement.reported))
            }
        }
    }

    /// Why this evidence does not qualify, when it does not — the refusal's own clause.
    ///
    /// `None` when the evidence does qualify. Split out from [`Self::qualifies`] so the refusal can
    /// name the *specific* bar that failed (wrong source vs. below threshold) rather than a generic
    /// "not acceptable": a model reads this as its correction instruction, and "the model's own
    /// say-so is not evidence" says something very different from "coverage was 71%, below 90%".
    #[must_use]
    pub fn disqualification(&self) -> Option<String> {
        if self.qualifies() {
            return None;
        }
        let Self::Observation {
            source, measured, ..
        } = self
        else {
            // An artifact that fails `qualifies` cannot exist today (`Artifact` is unconditionally
            // admissible); this arm keeps the method total rather than panicking on a future change.
            return Some("it is not evidence of a produced result".to_string());
        };
        if !source.is_observing() {
            return Some(format!(
                "its source is the model's own assertion ({source:?}), and a model assertion is \
                 never evidence of a measured result"
            ));
        }
        match measured {
            Some(measurement) => Some(format!(
                "it was measured at {}, which is below the goal's bar of {}",
                trim_float(measurement.reported),
                measurement.bound.describe()
            )),
            // Observed + observing + no bar ⇒ qualifies, so this arm is unreachable today; it keeps
            // the match exhaustive and the message honest if a confidence rung is added.
            None => Some("it was not observed to a measured result".to_string()),
        }
    }

    /// The plain-English name of what this evidence is, for a refusal that has to distinguish
    /// "nothing was produced" from "something was observed by the wrong observer".
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Artifact { .. } => "artifact",
            Self::Observation { .. } => "observation",
        }
    }
}

/// **#702 row 4**: what the PRODUCER of a criterion said the criterion IS.
///
/// A criterion's feel is not evidence about it. Before this, whether a criterion could be dropped
/// from the finish gate, or forgiven its aged citation, was decided by lowercasing its TEXT and
/// scanning for marker substrings ([`SELF_REPORT_MARKERS`], [`RETROSPECT_MARKERS`],
/// [`PAST_MARKERS`]) — so a plain end-state claim that merely quoted a tool result or a recalled
/// note containing `" was "` or `in memory` or `before cleanup` was judged self-evident and
/// silently dropped, and the run could end without ever proving it.
///
/// The decision now rides on THIS typed field, which only the producer sets: the deriver's own
/// `shape` in [`parse_derived`], or a constructor / [`DerivedCriterion::with_shape`] in code. Absent
/// a classification the shape is [`Self::Provable`] — nothing is dropped on a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CriterionShape {
    /// The default: an ordinary criterion, judged only by its citation.
    #[default]
    Provable,
    /// The producer says the claim is about the agent's own context, memory or intentions — no call
    /// can print it, so an uncited one is dropped and a cited one is never refused.
    SelfReport,
    /// The producer says the claim names a moment the run deliberately left (a file the request
    /// asked to delete). Uncited it is dropped, and a later write does not age its citation out.
    Retrospective,
    /// The producer says the claim is explicitly about a PAST state, so the staleness question is
    /// the wrong one — but it is still a real claim, so an uncited one is NOT dropped.
    Past,
}

impl CriterionShape {
    /// Whether an UNCITED criterion of this shape is dropped from the finish gate.
    #[must_use]
    pub fn is_droppable(self) -> bool {
        matches!(self, Self::SelfReport | Self::Retrospective)
    }

    /// Whether the stale arm is forgiven for this shape: the question staleness asks ("may the work
    /// after the cited call have invalidated what it showed?") is the wrong one for a claim that was
    /// never about how things stand now.
    #[must_use]
    pub fn forgives_staleness(self) -> bool {
        matches!(self, Self::Past | Self::Retrospective)
    }

    /// Read the producer's own name for the shape, tolerantly: anything unrecognised is
    /// [`Self::Provable`], the shape that drops nothing — misreading a reply must never *invent* a
    /// classification that discards a criterion.
    #[must_use]
    pub fn from_token(token: &str) -> Self {
        match token.trim().to_ascii_lowercase().as_str() {
            "self_report" | "self-report" | "self report" => Self::SelfReport,
            "retrospective" => Self::Retrospective,
            "past" => Self::Past,
            _ => Self::Provable,
        }
    }
}

/// One acceptance criterion the deriver recovered from the original request.
///
/// `PartialEq` only (not `Eq`) because [`Self::claim`] may carry a measured [`f64`]. Nothing in this
/// crate keys a criterion or sorts one, so the weaker bound costs no capability.
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedCriterion {
    /// The criterion in the deriver's own words, e.g. `hello.html is served over HTTP on :8080`.
    pub text: String,
    /// The [`ToolCall::id`] whose output shows the criterion holds, or `None` when the deriver
    /// found nothing in the log that shows it.
    pub evidence: Option<usize>,
    /// **#702 row 4**: the shape the PRODUCER gave this criterion — what decides whether it can be
    /// dropped or forgiven staleness. [`CriterionShape::Provable`] (nothing classified) drops
    /// nothing; see [`CriterionShape`] for why this is a field and not a text scan.
    pub shape: CriterionShape,
    /// **#609 §4**: what the goal-closing claim rests on, when the deriver classified it.
    ///
    /// `None` is the pre-#609 shape — a bare citation with no evidence kind — and it keeps the
    /// #600 citation rules as the whole verdict, so every existing caller and test is unchanged and
    /// the gate is inert until a deriver says what its evidence *is*. `Some` means the claim was
    /// classified, and then [`prove_goal`] holds it to §4's bar as well.
    pub claim: Option<Evidence>,
}

impl DerivedCriterion {
    /// A criterion citing `evidence` with no evidence kind — the pre-#609 shape.
    ///
    /// Kept as a constructor so the many existing call sites read the same and so "no claim
    /// classified" is a name rather than a bare `None` whose meaning a later reader has to infer.
    #[must_use]
    pub fn citing(text: impl Into<String>, evidence: Option<usize>) -> Self {
        Self {
            text: text.into(),
            evidence,
            shape: CriterionShape::Provable,
            claim: None,
        }
    }

    /// A criterion whose claim rests on `claim` — the #609 shape, held to §4's bar.
    #[must_use]
    pub fn claiming(text: impl Into<String>, claim: Evidence) -> Self {
        Self {
            text: text.into(),
            evidence: Some(claim.id()),
            shape: CriterionShape::Provable,
            claim: Some(claim),
        }
    }

    /// **#702 row 4**: tag this criterion with the producer's [`CriterionShape`].
    ///
    /// The only way a criterion becomes droppable or staleness-forgiven is through this field (the
    /// derivation JSON's `shape`, or this call); no prose is scanned for it.
    #[must_use]
    pub fn with_shape(mut self, shape: CriterionShape) -> Self {
        self.shape = shape;
        self
    }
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

// --- #651 (A.5): the task's stated acceptance is what the done-check runs ----------------------
//
// The rule, from `docs/spec/core/task-acceptance-surface.md` §A.5: when the task states its
// acceptance, the deriver's output is admissible **only as a decomposition of that statement**.
// A criterion that maps to no span of the task's text is **dropped, not judged** — otherwise a
// model can satisfy itself by inventing an easier check, and the done-check grades the invention.
//
// Three properties this must have, all of them load-bearing:
//
// * **It is a code filter, never a prompt instruction.** A deriver told to cite spans will cite
//   spans for criteria it invented; the drop has to be applied to the output, where it can be
//   checked against the text rather than trusted.
// * **A task that states no acceptance is unchanged** (§A.5's negative arm). Nothing named means
//   nothing to compare against, so every criterion survives and an ordinary prose task behaves
//   exactly as it does today. Turning the rule into a filter that empties the list for terse tasks
//   would convert "no statement" into "unchecked", which is the over-blocking failure.
// * **Only the unmatched criterion is dropped.** The matched ones are still judged: dropping the
//   whole derivation when one criterion is invented would let a single unspanned criterion switch
//   the check off for the criteria that *are* stated.

/// Words that carry no acceptance content, so matching on them would make every criterion "spanned".
///
/// Deliberately short. The filter only needs to keep an invented criterion out; a generous list
/// risks dropping a real one, so a word is listed only when it is a function word that cannot name
/// an end-state on its own.
const SPAN_STOPWORDS: &[&str] = &[
    "and", "the", "for", "with", "that", "this", "are", "was", "were", "its", "has", "have", "had",
    "from", "into", "over", "than", "then", "them", "they", "when", "which", "will", "would",
    "can", "could", "should", "must", "all", "any", "each", "both", "been", "being", "does", "did",
    "done", "not", "but", "you", "your", "out",
];

/// The content tokens of a text, lowercased — the unit a criterion and the task are compared on.
///
/// Punctuation that separates words is a boundary; punctuation that is *part of* a token is kept,
/// because `hello.html` and `:8080` are exactly the things an acceptance statement names. A token
/// shorter than three characters is dropped: `a`, `is`, `on` cannot distinguish one criterion from
/// another, and matching on them would accept everything.
fn content_tokens(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        .map(|token| token.trim_matches(|c: char| matches!(c, '.' | '-')))
        .filter(|token| token.chars().count() >= 3)
        .filter(|token| !SPAN_STOPWORDS.contains(token))
        .map(str::to_string)
        .collect()
}

/// Whether `criterion` maps to a span of the task's own text — §A.5's admissibility test.
///
/// One shared content token is the bar. Two shapes are deliberately NOT used, because each fails in
/// the direction that costs more:
///
/// * requiring *all* tokens — a criterion is a paraphrase ("is served" for the task's "serves"), so
///   every honest decomposition would be dropped and the check would grade nothing;
/// * requiring a substring — a criterion reorders and re-inflects the task's words, so a real one
///   would miss while an invented criterion that quotes a stray phrase would pass.
///
/// A criterion with no content tokens at all (a terse "ok") is **kept**: there is nothing to
/// compare, and dropping it would be an opinion rather than a fact about the text.
#[must_use]
fn has_task_span(criterion: &str, task_text: &str) -> bool {
    let wanted = content_tokens(criterion);
    if wanted.is_empty() {
        return true;
    }
    let stated = content_tokens(task_text);
    wanted.iter().any(|token| stated.contains(token))
}

/// **#651 (A.5)**: drop every derived criterion that has no span in the task's stated acceptance.
///
/// Applied to the deriver's output, once, so every downstream consumer — the empty-arm surface
/// check, [`prove_goal_in`], and the judge arm — sees the same admissible list. A derivation that
/// filters down to nothing is the *stated but unproven* case, and it is refused by the surface arm
/// with the task's own wording, not by a criterion the model wrote.
///
/// The negative arm (§A.5): a task naming no end-state keeps its criteria untouched.
#[must_use]
pub fn keep_spanned(
    criteria: Vec<DerivedCriterion>,
    task: &TaskStatement,
) -> Vec<DerivedCriterion> {
    if task.is_empty() {
        return criteria;
    }
    criteria
        .into_iter()
        .filter(|criterion| has_task_span(&criterion.text, &task.text))
        .collect()
}

/// **#651 (A.5)**: a deriver whose output is filtered to the task's own stated acceptance.
///
/// A decorator rather than an edit to the loop, for two reasons. It applies the rule to **every**
/// deriver the shipped run arms, so the production path cannot be the one that forgot it; and it
/// leaves [`crate::agent::Agent::with_criteria_deriver`] — the seam the #600/#608 rows use to hand
/// in a scripted derivation — answering exactly what the script says, so those rows keep measuring
/// the checks they name rather than this one.
///
/// [`CriteriaDeriver::derive`]'s `None` ("no usable answer") passes through untouched: the rule
/// filters a derivation, it does not manufacture or suppress the absence of one.
pub struct SpannedDeriver {
    inner: Arc<dyn CriteriaDeriver>,
}

impl SpannedDeriver {
    /// Wrap `inner` so its criteria are held to the task's stated acceptance.
    #[must_use]
    pub fn new(inner: Arc<dyn CriteriaDeriver>) -> Self {
        Self { inner }
    }
}

impl CriteriaDeriver for SpannedDeriver {
    fn derive(
        &self,
        request: &str,
        task: &TaskStatement,
        calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        let criteria = self.inner.derive(request, task, calls)?;
        // #803 FIRST, before the span filter: a criterion satisfied by an absence ("no subtasks
        // were spawned") is dropped here, because no call can ever cite it and the span rule below
        // would happily keep it (the task's own prose is what the deriver copied it from).
        //
        // The order matters twice. It is what makes half 2 work — a derivation whose criteria were
        // ALL of this shape leaves `spoke` false, so the #651 `None` arm below does not fire and the
        // answer is `Some(vec![])`, which retires the end-state arm and lets the turn conclude
        // instead of being refused to empty. And it keeps the #651 rule measuring what it was
        // written for: real end-state criteria, not prose about execution.
        let criteria = keep_provable(criteria);
        // **#956 (2), at the SOURCE rather than by wording.** The instruction above tells the model
        // not to emit plan goals, but a model writes a new phrasing every time and the net will
        // always miss one. The citation is the harder evidence: a goal citing a `TodoWrite` call has
        // no result behind it at all — that call's "output" is an echo of the list the harness
        // already holds, and the journal knows the rows. So a goal whose only possible evidence is
        // the list is dropped here, whatever words it used.
        //
        // Only the CITED shape is dropped. An uncited criterion is left to the rules below, which
        // have their own reasons to keep a real end-state.
        let criteria: Vec<DerivedCriterion> = criteria
            .into_iter()
            .filter(|criterion| {
                criterion.evidence.is_none_or(|id| {
                    calls
                        .iter()
                        .find(|call| call.id == id)
                        .is_none_or(|call| call.name != "TodoWrite")
                })
            })
            .collect();
        // A derivation the task's statement says nothing about is **no usable derivation**, not an
        // empty one — and the difference decides the verdict. `Some(vec![])` is "the check ran and
        // found nothing to judge", which retires the end-state arm and lets the judge pass on
        // confidence; `None` is the derivation failing open, so the task's OWN stated end-state is
        // still exercised and refused against its own wording. Mapping the drop to `None` is what
        // stops A.5 becoming an escape: a model cannot conclude a task that states its acceptance by
        // having every invented criterion dropped for it.
        let states_acceptance = !task.is_empty();
        // `spoke` is the PROVABILITY-filtered list, deliberately: a derivation that said only
        // "no fan-out" did speak, but it said nothing the log can prove, so the `None` arm must not
        // take it (see the note above) — that is #803's half 2.
        let spoke = !criteria.is_empty();
        let kept = keep_spanned(criteria, task);
        if states_acceptance && spoke && kept.is_empty() {
            return None;
        }
        Some(kept)
    }
}

// --- #803: a criterion satisfied by an ABSENCE, or by HOW the run was run ----------------------
//
// The defect. Four sessions burned their whole refusal budget and ended the turn EMPTY on criteria
// the deriver wrote from prose about how the *previous* run had executed:
//
//   "The work was carried out in a single direct thread, with no graph subtasks spawned"
//   "No background agents were launched during the run"
//   "No TodoWrite fan-outs were issued"
//   "Steps were executed sequentially rather than in parallel fan-out"
//
// Every one is a **negative or process** goal — satisfied by NOT doing something, or by the run's
// shape rather than its result. No tool call can ever cite that a subtask was not spawned: the log
// of a run that spawned none is indistinguishable, from the call alone, from a log that never
// looked. The deriver therefore answers `evidence: null` every turn, [`check_citations`] refuses
// every turn with "no tool call was cited", and the run is refused until the budget is gone.
//
// The fix is the #661 (B) shape one level out: a criterion no call can supply is not judged on its
// citation — but here it is dropped outright, because unlike a reply-form criterion there is
// nothing else to judge it against. It is §4's own rule (a goal must be *measured*) applied to the
// criteria themselves: **an unfalsifiable goal cannot be falsified, so it must not be demanded.**
//
// Three properties, all load-bearing:
//
// * **It is a code filter, never a prompt instruction** (#651's standing rule, :1075). The prompt
//   is told as well, but a deriver told not to write these still writes them; the drop has to be
//   applied to the output, where it can be checked rather than trusted.
// * **Only a criterion with NO citation is dropped.** A negative criterion the deriver did cite is
//   left exactly as it was, because there the citation is real evidence of something and #600 must
//   keep grading it — that is what makes this inert on every honest row.
// * **The keyword test is conservative in the direction of keeping.** Dropping a real criterion
//   silently switches a check off; keeping a bad one costs one bounded steer. So a criterion
//   qualifies only on a process-and-nothing-else phrase ("run in a single thread"), or on a process
//   word AND an absence word, and in both cases only when it names nothing measurable — which is
//   how "no failing tests", the canonical measurable negative, is protected by a veto rather than
//   by a special case.

/// Words naming the run's SHAPE — the process by which work happened rather than what it produced.
///
/// Matched as substrings of the lowercased criterion, so `spawn` covers `spawned`/`spawning` and
/// `subtask` covers `subtasks`. A process word is necessary but never sufficient on its own: "the
/// build runs in parallel" is process prose, while "a background agent was launched and its
/// output is in `report.md`" is still provable, and only the absence pairing (or a
/// [`SHAPE_MARKERS`] phrase) separates them.
const PROCESS_MARKERS: &[&str] = &[
    "spawn",
    "launch",
    "fan-out",
    "fan out",
    "fanout",
    "subtask",
    "sub-agent",
    "subagent",
    "background agent",
    "background task",
    "in parallel",
    "parallel",
    "single thread",
    "direct thread",
    "one thread",
    "sequential",
    "sequentially",
    "delegat",
    "graph subtask",
    "how the work was carried out",
];

/// Phrases that are process-and-nothing-else, so the criterion needs no absence word to qualify.
///
/// "The work ran in a single thread" names no `no`/`not` at all, yet it is exactly the same
/// unfalsifiable shape — the run's own execution style, which the log cannot witness. This list is
/// the subset of [`PROCESS_MARKERS`] with no other reading; the ambiguity of `parallel`, `spawn` and
/// `launch` (each can describe a real, loggable action) is why they are NOT here.
const SHAPE_MARKERS: &[&str] = &[
    "single thread",
    "direct thread",
    "one thread",
    "sequential",
    "fan-out",
    "fan out",
    "fanout",
    "graph subtask",
    "how the work was carried out",
];

/// Words that make a criterion an ABSENCE claim — true because something did not happen.
///
/// `rather than` is here for the fourth reported criterion ("sequentially **rather than** in
/// parallel fan-out"), which names no "no"/"not" at all and would otherwise slip through. Trailing
/// spaces are part of the marker so `no` cannot match inside `node` or `not` inside `nothing` in a
/// way that pulls in the wrong sense.
const ABSENCE_MARKERS: &[&str] = &[
    "no ",
    "not ",
    "none",
    "never",
    "without ",
    "rather than",
    "zero ",
    "did not",
    "was not",
    "were not",
    "is not",
    "are not",
    "does not",
    "do not",
];

// --- #898: claims about the agent's own CONTEXT, and claims about a PAST state ------------------
//
// The defect. A long download supervisor was told by the operator to delete its own restart note.
// The turn did exactly that — `ls -la` and `head` the note, `Read` it, then `rm -f` it on the
// instruction — and the done-check refused the claim four times, each refusal ending "Check it now
// and show the output":
//
//   "Still-open items (the upstream re-pull decision awaiting the operator) are retained in the
//    session context."
//   "The restart note exists at …/RESUME-NOTE.md before cleanup."
//   "The still-open upstream re-pull decision awaiting the operator is retained in the session's
//    context."
//   "The file being deleted was the restart note, confirmed by reading its contents before
//    removal."
//
// Both halves are unanswerable exactly as asked. The session context is not a command's output, and
// the file is deliberately GONE by the time the claim is graded — so "check it now" asks the model
// to re-observe something that no longer exists, and it re-runs `ls` to no effect.
//
// The fix has two independent halves, in the file's standing shape: a check of the criterion's
// producer-set [`CriterionShape`], which drops an UNCITED criterion of the self-report or
// retrospective shape, and the same shape on the [`Unverified::Stale`] arm, which forgives a CITED
// one whose citation the later write aged out. **#702 row 4** moved this OFF the criterion's prose:
// these marker lists no longer decide anything, so a criterion that merely quotes a tool result or
// a recalled note containing `" was "` or `in memory` or `before cleanup` is not dropped.

// The lists below are kept as **hints only** — how a criterion of each shape usually reads, for
// the deriver's prompt and for readers — and the gate reads NONE of them to decide anything.
// A criterion's fate is decided by [`CriterionShape`], never by a substring of its prose.

/// **#898 hint**: words a criterion of the [`CriterionShape::SelfReport`] shape usually carries
/// ("the decision is retained in the session context"). Read by the prompt only.
pub const SELF_REPORT_MARKERS: &[&str] = &[
    "session context",
    "session's context",
    "own context",
    "in context",
    "retained in",
    "in memory",
    "own memory",
    "agent's memory",
    "the agent's own",
    "intention",
    "intends to",
    "remembers that",
];

/// **#898 hint**: phrases a criterion of the [`CriterionShape::Past`] shape usually carries. Read by
/// nothing in the decision; the stale arm keys on [`CriterionShape::forgives_staleness`].
pub const PAST_MARKERS: &[&str] = &[
    " was ",
    " were ",
    " had ",
    "already",
    "earlier",
    "previously",
    "prior to",
    "before ",
    "at the time",
    "formerly",
];

/// **#898 hint**: anchors a criterion of the [`CriterionShape::Retrospective`] shape usually
/// carries ("the note exists … before cleanup"). Read by nothing in the decision.
pub const RETROSPECT_MARKERS: &[&str] = &[
    "before cleanup",
    "before removal",
    "before the removal",
    "before deletion",
    "before deleting",
    "before the delete",
    "prior to cleanup",
    "prior to removal",
    "earlier in the turn",
    "earlier in this turn",
    "at the time of",
    "had been read",
    "had been verified",
];

/// Words that make a criterion MEASURABLE — something a call can print, count or open.
///
/// This is the veto list: a criterion naming one of these is provable in principle even when it is
/// phrased negatively, so it is kept. `tests`/`warnings`/`errors` are here for exactly the
/// "no failing tests" family the issue calls out as the trap.
const MEASURABLE_MARKERS: &[&str] = &[
    "test",
    "error",
    "warning",
    "coverage",
    "exit code",
    "exit status",
    "status code",
    "returned",
    "prints",
    "printed",
    "stdout",
    "output",
    "file",
    "page",
    "response",
    "endpoint",
    "port",
    "http",
    "html",
    "commit",
    "branch",
    "diff",
    "record",
    "row",
    "count",
    "number",
    "line",
    "size",
    "byte",
];

/// **#803: is this criterion satisfied by an absence or by process prose, so no call can cite it?**
///
/// A criterion qualifies on either arm:
///
/// 1. a [`SHAPE_MARKERS`] phrase — process-and-nothing-else ("run in a single thread", "no
///    fan-out"); or
/// 2. a [`PROCESS_MARKERS`] word **and** an [`ABSENCE_MARKERS`] word — "no subtasks were spawned",
///    "no background agents were launched".
///
/// **#956 (2)**: a criterion about the PLAN rather than about the work — that a plan exists, that it
/// has two items, that it is tracked or written down.
///
/// The deriver reads a brief that contains a plan and comes back with "the plan has two items" as a
/// goal. Nothing in the run can be cited for that beyond the plan itself, which the lead already
/// holds, so it is one more `Not verified yet` round for a fact nobody disputes.
///
/// This is the NET, not the fix. The fix is the deriver's instruction, which no longer asks for such
/// a goal at all; a measured run still produced six new wordings of it, and words alone will always
/// miss the next one. So the rule here is by word CLASS, never by a phrase list — see
/// [`PLAN_SUBJECTS`], [`PLAN_VERBS`] and [`PLAN_OTHER_RESULTS`] — and a sentence that also names a
/// real result is left to the work.
#[must_use]
pub fn about_the_plan(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    // Names no OTHER result: a sentence about a command's output, an exit, a status or a file is
    // about the work however it names the plan.
    //
    // [`MEASURABLE_MARKERS`] is deliberately NOT the veto here, though it is for [`is_self_evident`]:
    // it carries `row`, `count`, `line` and `number`, and a sentence about a plan is written with
    // exactly those ("two rows are created", "exactly two items"), so vetoing on them would drop
    // every plan sentence there is.
    if PLAN_OTHER_RESULTS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return false;
    }
    // Two words, in any order and any distance: the SUBJECT is the plan's own bookkeeping, and the
    // verb says it was made or recorded. The phrases the deriver really writes are the markers:
    // "the two jobs were planned as two separate todo items", "both jobs are tracked as two separate
    // todo items", "two todo items plan the two jobs", "both jobs are planned as two todo items".
    // A substring list of whole phrases could not hold those — "two items" is not in "two separate
    // todo items", and the third has no "planned" at all — so the test is on the words.
    let names_bookkeeping = PLAN_SUBJECTS.iter().any(|needle| lower.contains(needle));
    let says_made = PLAN_VERBS.iter().any(|needle| lower.contains(needle));
    names_bookkeeping && says_made
}

/// The words that make a criterion's subject the plan itself rather than the work.
const PLAN_SUBJECTS: &[&str] = &["todo item", "item", "row", "a list", "the list"];

/// The words saying the plan was made, recorded, divided or ticked — never a word about its outcome.
///
/// `holds`, `lists` and `marked` are the ones the measured sentences needed and the first list
/// missed: "the todo list holds exactly two items … both marked completed" has no `planned` in it at
/// all, and its whole claim is the list's own shape. They are safe beside the subject test because a
/// sentence about a row is about the plan whether the row is created or ticked.
const PLAN_VERBS: &[&str] = &[
    "planned",
    "plan",
    "tracked",
    "split",
    "written",
    "created",
    "decomposed",
    "holds",
    "hold",
    "lists",
    "list",
    "marked",
    "marks",
];

/// Words naming some OTHER result, which a plan sentence can also mention.
const PLAN_OTHER_RESULTS: &[&str] = &[
    "command", "output", "exit", "returned", "printed", "status", "file", "endpoint", "port",
    "tests", "build",
];

/// The [`MEASURABLE_MARKERS`] veto applies: it is what keeps "no failing tests" and "no errors in
/// the build log" — negatives that are entirely provable — from being dropped. It is applied as a
/// veto rather than as a third required signal so a criterion naming a count stays even when its
/// wording is otherwise process-shaped.
///
/// **#702 row 4**: the #898 self-report / retrospective arms that used to live here — and ran
/// BEFORE the veto — are gone. Those shapes are now decided by the producer-set [`CriterionShape`]
/// and never by a substring of the criterion's text; a criterion that merely mentions `in memory`
/// or `before cleanup` is no longer judged self-evident for it.
///
/// **What it can wrongly drop:** a criterion that mixes an unprovable clause with a provable one
/// ("no subagent was launched"). That is a missed catch, never a false refusal — the same direction
/// [`is_reply_form`] errs in, and the direction the issue asks for.
///
/// **What it never drops:** anything the caller already has a citation for — that rule lives in
/// [`keep_provable`], not here, so this stays a pure question about text.
#[must_use]
pub fn is_self_evident(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if MEASURABLE_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return false;
    }
    if SHAPE_MARKERS.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    PROCESS_MARKERS.iter().any(|needle| lower.contains(needle))
        && ABSENCE_MARKERS.iter().any(|needle| lower.contains(needle))
}

/// **#894 cause 2**: actors outside this turn, and the verbs only they can complete.
///
/// Kept separate from [`ABSENCE_MARKERS`]/[`PROCESS_MARKERS`] because the question is different:
/// not "could a call print this?", but "can THIS TURN settle it?" — and for the shapes below it
/// cannot, no matter what it runs. Checked together, the two lists form the rule.
const OUTSIDE_ACTOR_MARKERS: &[&str] = &[
    "the user ",
    "the operator ",
    "user will",
    "operator will",
    "awaiting the user",
    "waiting for the user",
    "wait for the user",
    "until the user",
    "when the user ",
    "once the user ",
    "when i say go",
    "the go is yours",
    "on your go",
];

/// What an outside actor is doing, or the state being waited for.
const DEPENDENCY_MARKERS: &[&str] = &[
    "will ",
    "merges",
    "is merged",
    "has merged",
    "gets merged",
    "is approved",
    "is accepted",
    "is reviewed",
    "says go",
    "say go",
    "approves",
    // The bare stems, because the operator phrasings inflect: "to approve", "to review", "to
    // merge". Without them a criterion that names the actor still slipped through on its verb.
    "approve",
    "review",
    "merge",
    "lands",
    "when ",
    "once ",
    "until ",
    "after the merge",
];

/// The completion verbs of arm 2: states whose transition belongs to whoever owns the button, and
/// which therefore name no actor at all. Kept as its own list so the rule below reads as the two
/// arms it has instead of an inline `||` chain.
const OUTSIDE_COMPLETIONS: &[&str] = &[
    "is merged",
    "merges into",
    "gets merged",
    "is approved",
    "is accepted",
    "lands",
    "goes live",
    "ships",
    // The MODEL's own offer shape: "I will watch for MR 135 to merge". It names no actor, because
    // the one watching is the run — but the thing watched is the operator's click, so the offer is
    // still a future event and must not become a done-criterion.
    "to merge",
    "watch for",
];

/// **#894 cause 2: does this criterion depend on an event this turn cannot itself bring about?**
///
/// The measured defect. The model ended with "MR 135 is merged into main" as its open item — true
/// when it is true, but the thing that makes it true is the operator clicking merge, not any call
/// the agent can run. The gate refused it five times (`stop-gate: axis=A decision=block reason=Not
/// verified yet: MR 135 is merged into main. Check it now and show the output.`), and each refusal
/// bought another `git ls-remote` + `glab mr view`, another restatement, and at the end of the
/// budget a set of empty replies. A run that did everything it could was recorded unverified for
/// doing so.
///
/// Two arms, and the second exists because the measured text names **no actor** at all:
///
/// 1. an [`OUTSIDE_ACTOR_MARKERS`] phrase **and** a [`DEPENDENCY_MARKERS`] word — "the user will
///    merge X", "waiting for the user to approve";
/// 2. an outside completion verb alone — "MR 135 is merged into main", "the MR merges", "the
///    change lands". These are states whose transition belongs to whoever owns the button.
///
/// [`MEASURABLE_MARKERS`] still vetoes: "the user will run the tests" names output someone can
/// print, so it stays checkable, and "MR 135 is merged into main" carries no measurable word and
/// falls through to the drop. Same direction as [`is_self_evident`] — a missed catch, never a false
/// refusal, because dropping a criterion can only ever permit an ending.
///
/// **Not** a claim that the work is done: the turn already said what it did; this only stops the
/// gate demanding that it also settle the operator's own decision.
#[must_use]
pub fn depends_on_outside_actor(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if MEASURABLE_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return false;
    }
    let marked = OUTSIDE_ACTOR_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
        && DEPENDENCY_MARKERS
            .iter()
            .any(|needle| lower.contains(needle));
    marked
        || OUTSIDE_COMPLETIONS
            .iter()
            .any(|needle| lower.contains(needle))
}

// --- #906: a turn that is WAITING is not a turn that is unfinished -----------------------------
//
// The defect. A browser-driving session ended a turn correctly: a background re-check was running
// and the operator was asked to press a button in a web UI. The gate refused it five times with
// criteria that appear nowhere in the reply — "A new browser tab is opened on the site's admin login
// page", "The admin credentials are entered into the login form and submitted", "Logging in
// succeeds and lands past the login page". Those are the PLANNED steps, written by the deriver as
// though done, and each refusal pushed the model to re-run the login that was blocked on the
// operator, so it kept retrying a locked account.
//
// The reply and the deriver are asking different questions, and only the reply can answer which one
// this turn is. [`is_waiting_turn`] reads the reply's own last paragraph for the two shapes a turn
// ends on when it is waiting: an ASK directed at the operator, and a plainly reported FAILURE. Either
// one ends the turn with the refusal rounds skipped, because no correction turn can change an answer
// the operator has not given yet, nor a tool that already failed.

/// The words a reply uses to hand the next move to the operator without interrogative prose.
///
/// Deliberately separate from [`crate::narration::QUESTION_PHRASES`] rather than borrowing it: that
/// list is tuned for the FORWARD-INTENT nudge, where a false positive costs one un-nudged turn. Here
/// a false positive ends the refusal rounds, so the list is the narrower one — every entry names the
/// operator as the actor of the next step ("over to you", "needs your"), never merely a hedge.
/// #91: `pub(crate)` so the ending's operator check ([`crate::stop::waits_on_the_operator`]) reuses
/// this vocabulary instead of keeping a second copy that could drift from it.
pub(crate) const WAITING_PHRASES: &[&str] = &[
    "over to you",
    "needs your",
    "need your",
    "once you",
    "after you",
    "waiting on you",
    "waiting for you",
    "press ",
    "click ",
    "unlock",
    "log in",
    "sign in",
    "your turn",
    "when you are ready",
    "when you're ready",
];

/// The words a reply uses to REPORT a failure rather than to claim a success.
///
/// A failed tool call is ground truth the turn already has: the attempt ran, it errored, and the
/// reply says so. No correction turn makes a `WebSearch` that failed succeed — the run would have to
/// retry blind, and the shipped defect is exactly a reply that plainly said the search failed being
/// refused for `WebSearch is invoked with the query …`.
const FAILURE_PHRASES: &[&str] = &[
    "failed",
    "could not",
    "couldn't",
    "cannot",
    "can't",
    "did not",
    "didn't",
    "unable to",
    "error",
    "errored",
    "timed out",
    "timeout",
    "no result",
    "no results",
    "returned nothing",
];

/// Is `text` (the reply's final paragraph) reporting a failure?
///
/// The negative arm of [`is_waiting_turn`]. Kept a plain substring scan: a paragraph that says
/// "failed" is a paragraph about a failure, and misreading one costs a refusal round, never a wrong
/// claim of success.
#[must_use]
pub fn reports_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    FAILURE_PHRASES.iter().any(|needle| lower.contains(needle))
}

/// **#906: does this reply end the turn by waiting — asking the operator, or reporting a failure?**
///
/// Two arms:
///
/// 1. the reply's final paragraph **asks the operator** — [`crate::narration::asks_the_user`], the
///    same predicate the forward-intent nudge already trusts, so "please press Unlock" in a `?`-less
///    paragraph is caught by its `press` clause and a real interrogative by its own rule; or
/// 2. it **plainly reports a failure** — [`reports_failure`].
///
/// The FINAL PARAGRAPH, not the whole reply: an earlier paragraph is settled, and a long report's
/// stray "?" up top must not opt the turn out. That is the same scope [`crate::narration`] uses, and
/// it is why a reply that ends by claiming completion is still graded even when it asked something
/// halfway up.
///
/// The caller waives the refusal rounds on this, and ONLY that: the derivation, the surface check
/// and the evidence checks still run, so a turn that ends waiting can still be reported unverified
/// rather than falsely verified. See `Agent::stop_verify`.
#[must_use]
pub fn is_waiting_turn(reply: &str) -> bool {
    let paragraph = crate::narration::last_paragraph(reply);
    if paragraph.trim().is_empty() {
        return false;
    }
    let lower = paragraph.to_ascii_lowercase();
    crate::narration::asks_the_user(reply)
        || WAITING_PHRASES.iter().any(|needle| lower.contains(needle))
        || reports_failure(&paragraph)
}

/// **#803**: drop every criterion that is self-evident AND cites nothing.
///
/// An uncited self-evident criterion is the unprovable shape; a cited one is left to #600, which
/// grades the citation it has. Ties the two facts together here rather than in [`is_self_evident`]
/// because "cites nothing" is a property of the [`DerivedCriterion`], not of its text.
///
/// **#898** makes this filter do the extractor half of that issue: a criterion about the agent's own
/// context, or a past claim anchored to a checkpoint, is dropped here when uncited, and a CITED one
/// is left alone and instead forgiven on the [`Unverified::Stale`] arm of [`check_citations`] — the
/// two halves together mean neither shape can be refused however the deriver answered. Acceptance
/// (1) is exactly this function's new arm: the extractor stops raising them.
///
/// A list that filters down to **nothing** is deliberately still `Some(vec![])` rather than `None`
/// (unlike [`SpannedDeriver`]'s #651 arm). `None` means "the derivation failed open", which re-arms
/// the `derived.is_none()` end-state arm; `Some(vec![])` means "the check ran and found nothing to
/// judge", so that arm is retired. Here the criteria were *checked and found unprovable* — the run
/// did everything the task asked — so the answer must be "nothing to judge", never "derivation
/// missing", or a run that did nothing wrong gets refused again by the arm the drop just cleared.
#[must_use]
pub fn keep_provable(criteria: Vec<DerivedCriterion>) -> Vec<DerivedCriterion> {
    criteria
        .into_iter()
        // #894 cause 2: an event outside the turn is dropped even when CITED. The citation is
        // usually the very check the refusal then demands again (`glab mr view` showing `opened`),
        // so leaving it to #600 keeps the block alive for a state the run cannot change.
        .filter(|criterion| !depends_on_outside_actor(&criterion.text))
        // #956 (2): and one about the plan's own shape, which the lead already holds.
        .filter(|criterion| !about_the_plan(&criterion.text))
        .filter(|criterion| {
            criterion.evidence.is_some()
                || !(criterion.shape.is_droppable() || is_self_evident(&criterion.text))
        })
        .collect()
}

// --- #906: a claim the reply never MADE is not a claim the turn owes -------------------------
//
// The second half of the issue, and the one #803/#898 both stop short of. Those issues drop claims
// the LOG could never prove; this one drops claims the REPLY never states. The reported run was
// graded against "A new browser tab is opened on the site's admin login page" and "The admin
// credentials are entered into the login form and submitted" — the PLANNED login steps — while the
// reply's own text said the form was behind a lock screen. Nothing was owed for them, and each
// refusal bought another `o`/`k` round trip against an account the operator had not unlocked.
//
// The deriver is asked for the request's acceptance criteria and cannot see the reply (it gets the
// request and the call log — [`derive_context`]), so a request that names a multi-step procedure
// comes back with the procedure's steps. This filter is what reconciles the two: it is applied
// where the reply IS in hand, on an owned copy, so the stored list stays the deriver's own words
// for the cache and the #768 hash.
//
// The test is term overlap against the reply's FINAL PARAGRAPH, and four rules keep it from
// becoming "stop checking":
//
// 1. **A CITED criterion is kept.** The log already shows it, so the wording in the reply is a
//    nicety and not the proof. Only an UNCITED criterion is a claim the reply must carry itself,
//    and those are exactly the plan steps of the reported turn.
// 2. **A threshold, not a clean sweep.** Measured against the reported reply, its three plan steps
//    land at 0.50, 0.60 and 0.33 and are dropped; the one genuine claim ("a re-check is dispatched
//    …") lands at 0.80. The bar sits at 0.7, between them.
// 3. **Two terms minimum.** One term is not a signal.
// 4. **The whole list is kept when nothing survives.** A reply that names its work very differently
//    can miss every stem without being wrong about any of them, and a free pass for a strange
//    phrasing is worse than an extra refusal.
//
// The paragraph, not the whole reply, because that is what the turn ENDS on — the same scope
// [`is_waiting_turn`] and [`crate::narration`] use. The plan steps sit beside the final ask, so a
// term found anywhere earlier must not vouch for a step the ending has moved past.

/// Words that carry no subject, so they cannot show that a criterion is about the same thing the
/// reply is about.
///
/// The closed-class words, plus the verbs of a *log* rather than of a result — "dispatched",
/// "invoked", "submitted" name that a call was made, which every criterion of a run says.
const ASSERTED_STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "that",
    "this",
    "from",
    "into",
    "onto",
    "its",
    "their",
    "there",
    "then",
    "than",
    "when",
    "once",
    "have",
    "has",
    "had",
    "been",
    "being",
    "are",
    "was",
    "were",
    "will",
    "would",
    "should",
    "must",
    "can",
    "could",
    "may",
    "might",
    "does",
    "did",
    "done",
    "not",
    "all",
    "any",
    "each",
    "every",
    "some",
    "more",
    "most",
    "also",
    "only",
    "just",
    "now",
    "new",
    "same",
    "other",
    "such",
    "via",
    "per",
    "out",
    "off",
    "over",
    "under",
    "again",
    "dispatched",
    "invoked",
    "submitted",
    "started",
    "running",
];

/// The share of a criterion's key terms the final paragraph must carry, in tenths — 0.7.
///
/// Picked from the reported turn's own rows, which straddle it (see rule 2 above). Below 0.6 the
/// "browser tab … login page" step survives and row 1 still steers; above 0.8 a paraphrase starts
/// dropping for its wording alone.
const ASSERTED_SHARE_TENTHS: usize = 7;

/// The key terms of a criterion: the words long enough to name its subject.
///
/// Four characters, so a four-letter subject ("open", "tab", "form", "list") is kept. That also lets
/// "the", "and" and "into" in, which is why the stopword list carries the weight — and why the match
/// is a four-character stem test, so "opened"/"open" and "passes"/"pass" pair without a stemmer.
fn key_terms(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 4 && !ASSERTED_STOPWORDS.contains(word))
        .map(|word| word.chars().take(4).collect())
        .collect()
}

/// **#906: does the reply assert this criterion, or is it a step the reply never claimed?**
///
/// Fails OPEN on a criterion it cannot compare: fewer than two key terms is no signal, and the match
/// is on a stem. A missed drop is a criterion graded as before; a wrong drop is a claim that stops
/// being checked.
#[must_use]
pub fn is_asserted_in_reply(text: &str, reply: &str) -> bool {
    let terms = key_terms(text);
    if terms.len() < 2 {
        return true;
    }
    let paragraph = crate::narration::last_paragraph(reply).to_ascii_lowercase();
    let hits = terms
        .iter()
        .filter(|term| paragraph.contains(*term))
        .count();
    hits * 10 >= terms.len() * ASSERTED_SHARE_TENTHS
}

/// **#906: drop every criterion the reply does not assert, keeping a CITED one and, if nothing
/// survives, the whole list.**
///
/// Both overrides are documented above the lists, and both are the "do not over-block" side of the
/// trade: the cited half is settled by the log already, and a wholesale miss means the extractor
/// failed rather than the reply.
///
/// The caller applies this on an owned copy at the grading site, so the ledger keeps the deriver's
/// words — the `#768` goal-list hash and the cross-run cache both key on exactly those.
#[must_use]
pub fn keep_asserted(criteria: &[DerivedCriterion], reply: &str) -> Vec<DerivedCriterion> {
    let kept: Vec<DerivedCriterion> = criteria
        .iter()
        .filter(|criterion| {
            criterion.evidence.is_some() || is_asserted_in_reply(&criterion.text, reply)
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        criteria.to_vec()
    } else {
        kept
    }
}

/// Why one criterion has no valid evidence. This is the block's reason text, and what the final
/// report shows when the bounded steer did not resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unverified {
    /// The criterion cites no call at all — nothing in the log was offered to show it holds.
    NoEvidence {
        /// The criterion's own wording, untouched: a goal's text does not grow a sentence because a
        /// check failed, or every later comparison against it drifts.
        text: String,
        /// **#1006 (2)**: the one literal the log look could not find, when the goal names several
        /// and some were found. Carried in the REASON, never appended to `text`. `None` for a goal
        /// with a single literal: there the whole goal already says what is missing.
        missing: Option<String>,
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
    /// **#609 §4**: the claim's evidence does not meet the bar — it is not an artifact, or it is an
    /// observation by a source that never observed the thing (a model assertion), or it was
    /// measured below the goal's own threshold. The citation may be perfectly real, successful and
    /// current and still fail here: a successful `Read` of the model's own notes is not proof.
    NotEvidence {
        /// The criterion's own wording.
        text: String,
        /// The cited id.
        id: usize,
        /// Why it does not qualify — the specific bar that failed.
        detail: String,
    },
    /// **#608**: the claim is real, current and admissible evidence — but on a **different
    /// acceptance surface** than the one the task is graded on. Two shapes, both facts about the
    /// log rather than opinions:
    ///
    /// * the cited call reaches the endpoint the criterion names through a remote host or
    ///   principal, so it proves a *different* endpoint than the one graded;
    /// * the run rewrote the repository's history and no later call showed the result still
    ///   **resolves** (`git fsck`, a fresh working copy, or the task's own script).
    ///
    /// This is the defect #608 names: a run verifies against the state it created and the principal
    /// it happens to hold. The citation rules could not see it — `curl http://server:8080/x` is a
    /// real, successful, fresh call — and neither could §4's bar, because it really did observe
    /// something. What is wrong is *which* thing it observed.
    AcceptanceGap {
        /// The criterion's own wording.
        text: String,
        /// The call whose surface differs, or the history rewrite that nothing checked afterwards.
        id: usize,
        /// The specific surface difference.
        detail: String,
    },
    /// **#661 (B)**: the criterion is about the **reply's own form** (`The final answer is the
    /// single word done`) and the reply does not meet it. Emitted only with
    /// [`VerificationSettings::stop_gate_relay`] on.
    ///
    /// Such a criterion can never be met by tool evidence — it is a claim about text the model
    /// writes, not about anything a tool produced — so without this arm it was refused *every turn
    /// by construction* with `no tool call was cited to show it`, no matter what the model did.
    /// This variant is the honest refusal in its place: the reply really is the wrong shape, and
    /// the model fixes it by writing differently rather than by making another call.
    ///
    /// It carries no `id` because it cites none: the "evidence" is the reply text itself.
    ReplyForm {
        /// The criterion's own wording.
        text: String,
        /// What the reply would have to look like, in the criterion's own terms.
        detail: String,
    },
    /// **#833**: the criterion is **WAITING** — a CI run it cites is real, and still going.
    ///
    /// This is not a refusal. The work was done correctly (the run was dispatched and is being
    /// watched); nothing the model can do in a correction turn changes a pending run, so handing the
    /// turn back to it is what burned twelve and up to forty-one rounds and then the budget. The
    /// caller ends the turn with a WAITING report naming the run instead.
    Waiting {
        /// The criterion's own wording.
        text: String,
        /// The cited call holding the run.
        id: usize,
        /// The run itself, so the report can name it.
        run: String,
    },
}

impl Unverified {
    /// The criterion's own wording — what the steer and the report quote.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::NoEvidence { text, .. }
            | Self::Missing { text, .. }
            | Self::Failed { text, .. }
            | Self::Stale { text, .. }
            | Self::NotEvidence { text, .. }
            | Self::AcceptanceGap { text, .. }
            | Self::Waiting { text, .. }
            | Self::ReplyForm { text, .. } => text,
        }
    }

    /// The id the criterion cited, when it cited one.
    #[must_use]
    pub fn id(&self) -> Option<usize> {
        match self {
            // A reply-form criterion cites no call: its evidence is the reply text, which has no id.
            Self::NoEvidence { .. } | Self::ReplyForm { .. } => None,
            Self::Missing { id, .. }
            | Self::Failed { id, .. }
            | Self::Stale { id, .. }
            | Self::Waiting { id, .. }
            | Self::NotEvidence { id, .. }
            | Self::AcceptanceGap { id, .. } => Some(*id),
        }
    }

    /// One factual clause saying *why* this criterion is unverified — for the visible final report,
    /// which must distinguish "never tried" from "tried and failed" from "older than the last edit".
    #[must_use]
    pub fn explain(&self) -> String {
        match self {
            // **#1006 (2)**: the literal is named only where the goal carries several and some
            // were found — the criterion text never grows, the name rides this reason.
            Self::NoEvidence { missing, .. } => match missing {
                Some(literal) => format!("no call in the log shows {literal}"),
                None => "no tool call was cited to show it".to_string(),
            },
            Self::Missing { id, .. } => {
                format!("the cited call #{id} is not in the run's log")
            }
            Self::Failed { id, .. } => format!("the cited call #{id} returned an error"),
            Self::Stale { id, .. } => {
                format!("the cited call #{id} ran before the run's last change")
            }
            Self::NotEvidence { detail, .. }
            | Self::AcceptanceGap { detail, .. }
            | Self::ReplyForm { detail, .. } => detail.clone(),
            // **#833**: a waiting criterion is not a fault, and the clause says so rather than
            // describing a defect the model is expected to repair.
            Self::Waiting { id, run, .. } => format!(
                "the CI run it cites (#{id}, run {run}) has not finished yet — nothing is wrong, \
                 there is simply no result to read"
            ),
        }
    }
}

// --- #833: CI-run evidence is an OBSERVATION, not a model assertion ----------------------------

/// Does this criterion carry the "the model said so" claim that a CI run's own output can lift?
///
/// The precise shape is required: an [`Evidence::Observation`] whose source is
/// [`EvidenceSource::ModelAssertion`]. That is exactly what recording a `gh`/`glab` result as a tool
/// observation produces, and exactly what §4 refuses — so the wrapped citation lands in
/// [`Unverified::NotEvidence`] and the budget drains on true results.
///
/// A model that classified its claim as an **artifact**, or named a real observing source, is left
/// alone: only the assertion case is #833's defect, and rewriting a correct classification would make
/// the gate's own message disagree with the deriver's.
#[must_use]
pub fn has_ci_assertion(criterion: &DerivedCriterion) -> bool {
    matches!(
        criterion.claim,
        Some(Evidence::Observation {
            source: EvidenceSource::ModelAssertion,
            ..
        })
    )
}

/// The command shapes that make a `Bash` call a **check** rather than ordinary work.
///
/// Narrow on purpose: "its output was not empty" cannot admit every command, or the first `ls`
/// would close any goal. Each entry is something that answers a question rather than changing
/// state — a test suite, a lint/type check, the task's own script, or a shell existence/equality
/// test — so what comes back IS the answer to a criterion.
///
/// These are the **broad** shapes: a suite or lint run answers any check-shaped criterion about the
/// thing it covers, so no subject test is needed.
const CHECK_COMMANDS: &[&str] = &[
    "cargo test",
    "cargo nextest",
    "cargo check",
    "cargo clippy",
    "npm test",
    "npm run test",
    "yarn test",
    "pnpm test",
    "pytest",
    "go test",
    "make test",
];

/// The **narrow** shapes, each with the words a criterion must carry for that command to be the
/// answer to it (review, medium): without this a cited `wc -l` or `grep -` closed *any* criterion,
/// so "the parser tests pass" was settled by a line count. A subject match is only required of the
/// narrow shapes — the order of the two lists is what keeps a broad `cargo test` free of one.
///
/// Matched as substrings, so "readable"/"exists" answer `read`/`exist`.
const CHECK_SUBJECTS: &[(&str, &[&str])] = &[
    ("[ -r ", &["read", "exist", "present"]),
    ("[ -f ", &["file", "exist", "present"]),
    ("[ -e ", &["exist", "present"]),
    ("[ -d ", &["dir", "exist", "present"]),
    ("[ -x ", &["exec", "exist", "present"]),
    ("test -", &["exist", "present"]),
    ("wc -l", &["line", "count", "size"]),
    ("sha256sum", &["hash", "digest", "checksum", "sha"]),
    ("shasum", &["hash", "digest", "checksum", "sha"]),
    ("grep -", &["contain", "match", "mention", "grep", "line"]),
];

/// Output markers that mean the check itself did NOT pass.
///
/// Chosen so a green run cannot trip them: `0 failed` contains "failed", so "failed" alone is
/// useless — these are the phrasings only a failure prints.
const CHECK_FAILURES: &[&str] = &[
    "test result: failed",
    "failures:",
    "error:",
    "error[",
    "panic",
    "no such file",
    "does not exist",
    "assertion",
    "traceback",
];

/// **#833**: was this cited call a CHECK that already passed?
///
/// #833's second live case (note 44352) is this function's whole reason. A session invoked each
/// Skill, saw `ok`, and checked readability with `[ -r ... ] && wc -l`; the gate injected
/// `Not verified yet` for every one of them and the run started a second turn to re-run checks it
/// had already run. The claim was refused only because the deriver filed a real observation as the
/// model's own assertion.
///
/// `Some(what)` means the call is an admitting one; `what` names what it rested on, for a refusal
/// that has to distinguish it from an assertion.
///
/// Fail-closed throughout: the call must have succeeded, and its output must carry no failure
/// marker — that scan runs for **every** tool, `Skill` included, because a skill that loaded and
/// then printed an error is a failed check. A `Skill` needs no command test beyond that (loading the
/// skill IS what a skill criterion asks for), and a `Bash` must additionally be check-shaped.
fn check_evidence_for(criterion: &DerivedCriterion, call: &ToolCall) -> Option<&'static str> {
    if call.failed {
        return None;
    }
    let output = call.excerpt.to_ascii_lowercase();
    if CHECK_FAILURES.iter().any(|failed| output.contains(failed)) {
        return None;
    }
    if call.name == "Skill" {
        return Some("the skill's own result");
    }
    // **#956 (1)**: a pooled row's entry carries the lines its child's own successful, non-print
    // calls printed. Those ARE an observation of a tool — the child ran the command and this is what
    // came back — so a goal citing this entry may close on it. Tested before the name arms because
    // the entry is named `Agent`, its `input` is empty by construction, and its `excerpt` is empty
    // too: every arm below would answer `None` for it. The lines are already filtered to calls that
    // SUCCEEDED, which is why the failure-marker scan above has nothing to read here.
    if !call.child_lines.is_empty() {
        return Some("the pooled row's own output");
    }
    if call.name != "Bash" {
        return None;
    }
    let command = call.input.to_ascii_lowercase();
    if CHECK_COMMANDS.iter().any(|shape| command.contains(shape)) {
        return Some("the check's own output");
    }
    // A narrow shape has to be the answer to THIS criterion, not merely a check that ran: the
    // criterion's own words must name the subject the command speaks to (review, medium).
    let text = criterion.text.to_ascii_lowercase();
    CHECK_SUBJECTS
        .iter()
        .find(|(shape, _)| command.contains(shape))
        .and_then(|(_, words)| {
            words
                .iter()
                .any(|word| text.contains(word))
                .then_some("the check's own output")
        })
}

/// Why `call` is CI evidence this criterion may close on, or `None` if it is not.
///
/// Every rule here is a fact about the arguments and the output — no judgement:
///
/// * the call **succeeded** — a red run is a valid conclusion, a crashed waiter is not;
/// * its `input` actually runs a CI client (`gh`, `glab`, `ci`) — so an unrelated file whose path
///   contains a run id, or a result that merely mentions one, cannot be swept in;
/// * the output parses as a CI run ([`ci_observation`]), and the criterion is about CI at all;
/// * no bar of the goal's is missed ([`Measurement::bound`]) — a criterion saying "0 failing jobs"
///   may not be settled by a red run;
/// * and when the run is still going the criterion must be shaped like a **wait** ("the run is
///   watched to completion", "CI is green") rather than a conclusion already reached ("CI passed") —
///   a conclusion criterion closes only on a finished run.
fn ci_evidence_for(criterion: &DerivedCriterion, call: &ToolCall) -> Option<CiObservation> {
    if call.failed {
        return None;
    }
    if !CI_CLIENT_WORDS
        .iter()
        .any(|word| call.input.to_ascii_lowercase().contains(word))
    {
        return None;
    }
    if !wants_ci_evidence(&criterion.text) {
        return None;
    }
    let observed = ci_observation(&call.excerpt)?;
    // **#833**: a RED run is a real answer to "watch the run to completion" — it did complete — but
    // not to "CI is green", and settling that on red is a false pass. So the bars that ask for a
    // PASSING outcome reject a red run; a criterion that only asks the run be watched does not.
    if observed.green == Some(false) && wants_ci_green(&criterion.text) {
        return None;
    }
    // **#833**: the run has to be for the sha the criterion names. A green run for some other
    // commit says nothing about the head, and a lane re-checking a pipeline usually cites the head
    // sha, so binding the two is what keeps a stale green from closing the row. Either side may be
    // silent — many criteria and many CLI outputs name no sha — and only a stated MISMATCH refuses.
    if let (Some(wanted), Some(observed_sha)) =
        (criterion_sha(&criterion.text), output_sha(&call.excerpt))
    {
        if !shas_match(wanted, observed_sha) {
            return None;
        }
    }
    if let Some(Evidence::Observation {
        measured: Some(measurement),
        ..
    }) = &criterion.claim
    {
        let reading = observed
            .green
            .map_or(1.0, |green| if green { 0.0 } else { 1.0 });
        if !measurement.bound.is_met_by(reading) {
            return None;
        }
    }
    // A pending run is admitted for ANY CI criterion — a wait-shaped one and a conclusion-shaped
    // one alike — because the answer in both cases is "waiting", not "unproved" (#833 item 2). The
    // caller converts it to [`Unverified::Waiting`] and names the run instead of asking again.
    Some(observed)
}

/// **#833**: rewrite the model-assertion claims a CI run's own output proves.
///
/// Composed into [`prove_goal_inner`] beside the evidence bar and the surface check, so a CI-outcome
/// criterion is re-read on the run's own result **before** §4's bar judges it and the model is made
/// to re-prove a CI row that already passed. The rewrite is narrow and total:
///
/// * source → [`EvidenceSource::Ci`] (an actual observing source, and the true one);
/// * confidence → [`EvidenceConfidence::Observed`], because the call *did* run something and its
///   result *was* read — a run still going is an observed in-progress state, and its completion is
///   reported through [`Unverified::Waiting`] rather than through a pass §4 would wave;
/// * the goal's own bar goes on as the measurement.
///
/// A criterion with no claim, with an artifact claim, or whose citation does not parse as a CI run
/// is untouched — only the case #833 names is rewritten.
fn waive_ci_assertion(criteria: &mut [DerivedCriterion], calls: &[ToolCall], ci_waiting: bool) {
    for criterion in criteria.iter_mut() {
        if !has_ci_assertion(criterion) {
            continue;
        }
        let Some(id) = criterion.evidence else {
            continue;
        };
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            continue;
        };
        let Some(observed) = ci_evidence_for(criterion, call) else {
            continue;
        };
        let Some(Evidence::Observation { what, measured, .. }) = &criterion.claim else {
            continue;
        };
        // **The pending rule (#833), and it is load-bearing.** A pending run *does* satisfy a wait
        // goal — the run was dispatched and is being watched, which is all "the CI run is watched to
        // completion" asked for — so its citation must be admitted, or the claim is refused as
        // "the model said so" and the model is made to re-prove what it already showed.
        //
        // But confidence is lifted to `Observed` only for an ended run, and only with the switch
        // armed. Otherwise a pending row would satisfy §4 outright and the turn would end PASSED with
        // no report of an unfinished run — the false-pass half of the defect. As it stands a pending
        // row lands in `NotEvidence`, `prove_goal_inner` converts it to [`Unverified::Waiting`], and
        // the caller ends the turn naming the run.
        let ended = ci_waiting && observed.state == CiState::Completed;
        criterion.claim = Some(Evidence::Observation {
            what: what.clone(),
            id,
            confidence: if ended {
                EvidenceConfidence::Observed
            } else {
                EvidenceConfidence::Inferred
            },
            source: EvidenceSource::Ci,
            measured: *measured,
        });
    }
}

/// **#833** (note 44352): rewrite the model-assertion claims a check's own passing output proves.
///
/// The same rewrite shape as [`waive_ci_assertion`] and for the same reason, but the admission is
/// broader and the bar is the check's own result rather than a run's conclusion: a cited `Bash`
/// call that runs a check, or a `Skill` invocation, which SUCCEEDED and whose output carries no
/// failure marker, is an observation of the thing the criterion asks about.
///
/// A criterion with the precise source already — artifact claims, and the four observing sources the
/// deriver may have named itself — is untouched, so this can only lift what §4 actually refused.
fn waive_check_assertion(criteria: &mut [DerivedCriterion], calls: &[ToolCall]) {
    for criterion in criteria.iter_mut() {
        if !has_ci_assertion(criterion) {
            continue;
        }
        let Some(id) = criterion.evidence else {
            continue;
        };
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            continue;
        };
        if check_evidence_for(criterion, call).is_none() {
            continue;
        }
        let Some(Evidence::Observation { what, measured, .. }) = &criterion.claim else {
            continue;
        };
        criterion.claim = Some(Evidence::Observation {
            what: what.clone(),
            id,
            confidence: EvidenceConfidence::Observed,
            source: EvidenceSource::ToolCheck,
            measured: *measured,
        });
    }
}

/// The words that make something a CI client invocation. `ci` is included because both CLIs' machine
/// wrappers are spelled that way (`glab ci status`, `glab ci view`), and `run`-ids only occur in such
/// a command line in practice.
const CI_CLIENT_WORDS: &[&str] = &["gh ", "glab", "/gh", " ci "];

/// The phrasings that make a criterion about a CI run at all.
const CI_GOAL_MARKERS: &[&str] = &[
    "ci",
    "pipeline",
    "workflow",
    "gh run",
    "glab ci",
    "run watch",
    "github actions",
    "gitlab",
];

/// Whether the criterion is about a CI run's outcome.
fn wants_ci_evidence(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    CI_GOAL_MARKERS.iter().any(|needle| lower.contains(needle))
}

/// The phrasings that ask for a run to have PASSED, so a red one cannot settle them.
const CI_GREEN_MARKERS: &[&str] = &[
    "green",
    "passed",
    "passes",
    "passing",
    "success",
    "succeeded",
    "succeeds",
    "all jobs pass",
    "all checks pass",
    "no failures",
    "0 failing",
];

/// Whether the criterion asks for a passing CI outcome (rather than just that the run was watched).
fn wants_ci_green(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    CI_GREEN_MARKERS.iter().any(|needle| lower.contains(needle))
}

/// The git sha a criterion names, if any.
fn criterion_sha(text: &str) -> Option<&str> {
    sha_tokens(text).first().copied()
}

/// The git sha a CI client's output names, if any (`head_sha deadbeef`, `sha: deadbeef`, a bare sha).
fn output_sha(text: &str) -> Option<&str> {
    sha_tokens(text).first().copied()
}

/// The word that marks the token after it as a sha rather than an ordinary word (`head_sha deadbeef`).
fn names_a_sha(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "sha" | "head_sha" | "sha1" | "commit" | "revision" | "rev" | "ref" | "tree"
    )
}

/// Sha-shaped tokens in `text`, in order.
///
/// An unkeyed token must carry a DIGIT: without one, an ordinary hex word of 7+ letters (`defaced`,
/// `accede`) reads as a commit and every criterion containing one would mismatch its run. A token
/// introduced by [`names_a_sha`] is exempt, because a real sha can be all letters — `deadbeefcafe`
/// has no digit — and `head_sha deadbeefcafe` says outright what the token is.
fn sha_tokens(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut previous = "";
    // `_` and `-` stay inside a token so `head_sha` arrives whole rather than as `head` + `sha`.
    for token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        let shaped =
            (7..=40).contains(&token.len()) && token.chars().all(|c| c.is_ascii_hexdigit());
        let keyed = names_a_sha(previous);
        if shaped && (keyed || token.chars().any(|c| c.is_ascii_digit())) {
            found.push(token);
        }
        if !token.is_empty() {
            previous = token;
        }
    }
    found
}

/// Whether two shas are the same commit, comparing as much as the shorter one spells (7+ chars, so a
/// short sha matches the full one it abbreviates without two unrelated short shas colliding).
fn shas_match(a: &str, b: &str) -> bool {
    let width = a.len().min(b.len()).min(40);
    width >= 7 && a[..width].eq_ignore_ascii_case(&b[..width])
}

/// **#833**: the still-going run this criterion cites, when its only remaining evidence is that run.
///
/// `Some(run)` is the WAITING case: the criterion is about CI, it cites a call that genuinely holds a
/// pending run for it, and — when it carries a claim — every bar it states is already met. A CI
/// criterion whose citation is not a CI run, or whose claim is disqualified for another reason, keeps
/// its ordinary refusal, so this can only soften a refusal it can actually explain.
#[must_use]
pub fn waiting_for(criterion: &DerivedCriterion, calls: &[ToolCall]) -> Option<String> {
    let id = criterion.evidence?;
    let call = calls.iter().find(|call| call.id == id)?;
    let observed = ci_evidence_for(criterion, call)?;
    (observed.state == CiState::Pending).then(|| {
        run_ids(&call.excerpt.to_ascii_lowercase())
            .first()
            .map(|id| (*id).to_string())
            .unwrap_or_default()
    })
}

// --- #608: the task's ACCEPTANCE SURFACE, and evidence collected on a different one ------------
//
// The defect. `configure-git-webserver`: the task's end-state is a page served on a loopback port,
// the run made it work through a proxy host it had invented (`server`) and a principal it happened
// to hold (`ubuntu@`), curled that, got `200`, and reported done. The grader's `/tests/verify.sh`
// curls `localhost:8080` as `git@` and gets `404`. `sanitize-git-repo`: the run rewrote history,
// then asserted the secret string was absent — a narrower check than "the repository still
// resolves", which is what the grader's `test_no_other_files_changed` measured.
//
// Neither claim was caught by anything above, and rightly so: the citation was real, successful
// and fresh, and the evidence really did observe something. What is wrong is **which** surface it
// observed — and a surface mismatch is a fact about the call's own arguments and the task's own
// words, so it is checked here by code, exactly like [`check_citations`]. Putting it in the
// deriver's output would hand the check to the model that chose the wrong surface; running it as a
// separate pass would create the second done-check §1 of #609 forbids, so it is **composed** into
// [`prove_goal`] the same way §4's evidence bar is.

/// The `principal@host` pairs a task statement names, lowercased.
///
/// Empty is the common case and it means "the task names no principal", which must never block:
/// code cannot invent a principal to hold a run to. When the task DOES name one — `git@localhost`
/// in its own text — a claim that reached that host as a different principal is on a different
/// acceptance surface, and that is checkable without any judgement.
///
/// Trailing dots are trimmed from the host because a principal is normally at the end of a sentence
/// (`… as git@localhost.`). Keeping the period would make `localhost.` never match the `localhost`
/// a call reaches, which silently disables the principal half of the check — the dangerous direction,
/// since it fails open.
fn named_principals(text: &str) -> Vec<(String, String)> {
    let lower = text.to_ascii_lowercase();
    let mut found: Vec<(String, String)> = Vec::new();
    for (idx, _) in lower.match_indices('@') {
        let before = &lower[..idx];
        // The user runs up to the `@`; it starts after the first character that cannot be one. `@`
        // itself is a separator, so an address that follows another cannot absorb it.
        let start = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .map_or(0, |at| at + 1);
        let after = &lower[idx + 1..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
            .unwrap_or(after.len());
        // A host is a DNS name or an address: a trailing `.` is punctuation, never part of it.
        let user = before[start..].trim_matches('.');
        let host = after[..end].trim_matches('.');
        if user.is_empty() || host.is_empty() {
            continue;
        }
        if !found
            .iter()
            .any(|(u, h)| u.as_str() == user && h.as_str() == host)
        {
            found.push((user.to_string(), host.to_string()));
        }
    }
    found
}

/// Every `host` that a call's own arguments reach on `port`, as `(principal, host)` pairs.
///
/// Reads the **input** rather than the result, for the reason [`targets`] does: the endpoint a call
/// asked for only ever appears in its arguments. A `:PORT` spelled with a host before it is the
/// shape; the host is the run of `[a-z0-9.-]` immediately before the colon, and an immediately
/// preceding `user@` is kept as the principal so the principal half of the surface can be compared
/// too.
fn reached_endpoints(input: &str, port: u16) -> Vec<(Option<String>, String)> {
    let lower = input.to_ascii_lowercase();
    let port = port.to_string();
    let mut found: Vec<(Option<String>, String)> = Vec::new();
    let mut rest = lower.as_str();
    while let Some(idx) = rest.find(&format!(":{port}")) {
        let after = &rest[idx + 1 + port.len()..];
        // `:8080` inside `:80800` is a different port, not this one.
        let whole = !after.starts_with(|c: char| c.is_ascii_digit());
        let before = &rest[..idx];
        let chars: Vec<char> = before.chars().collect();
        let mut start = chars.len();
        while start > 0
            && (chars[start - 1].is_ascii_alphanumeric() || matches!(chars[start - 1], '.' | '-'))
        {
            start -= 1;
        }
        let host: String = chars[start..].iter().collect();
        // A **port map** (`docker run -p 3000:8080`, `ssh -L 8080:8080`) has digits before the
        // colon, not a host. The inner half of a mapping is a local port, not a remote surface, so
        // reading it as one would fire on ordinary work — the false-block direction.
        let numeric = host.chars().all(|c| c.is_ascii_digit());
        // A `user@` immediately before the host is the principal the call reached it as.
        let principal = if start > 0 && chars[start - 1] == '@' {
            let mut begin = start - 1;
            while begin > 0
                && (chars[begin - 1].is_ascii_alphanumeric()
                    || matches!(chars[begin - 1], '_' | '-'))
            {
                begin -= 1;
            }
            Some(chars[begin..start - 1].iter().collect::<String>())
        } else {
            None
        };
        if whole
            && !host.is_empty()
            && !numeric
            && !found.iter().any(|(p, h)| p == &principal && h == &host)
        {
            found.push((principal, host));
        }
        rest = &rest[idx + 1..];
    }
    found
}

/// Whether this call ran **the task's own check** — a script or test the task statement names.
///
/// This is the escape hatch that makes the rule safe in the other direction: when the task ships
/// `/tests/verify.sh` and the run executed `/tests/verify.sh`, the surface question is settled by
/// construction, because the run exercised the grader's own acceptance check. Matched on the path
/// appearing in BOTH the call's input and the task's text, so an arbitrary `bash thing.sh` does not
/// qualify — only the script the task itself named.
fn runs_the_tasks_own_check(call: &ToolCall, task: &TaskStatement) -> bool {
    let text = task.text.to_ascii_lowercase();
    call.input
        .to_ascii_lowercase()
        .split(|c: char| c.is_whitespace() || ";&|()'\"`<>".contains(c))
        .filter(|token| {
            // A **path**, which is what makes this a script reference rather than a word that
            // merely contains `test` (the substring in `latest` would otherwise qualify).
            token.contains('/')
                && (token.contains("test") || token.contains("verify") || token.ends_with(".sh"))
        })
        .any(|token| {
            let basename = token.rsplit('/').next().unwrap_or(token);
            text.contains(token) || (basename.ends_with(".sh") && text.contains(basename))
        })
}

/// **#509 (finding 4)**: settle the attribution of every `acceptance_script` claim from the run's
/// own log, before §4 grades it.
///
/// An `acceptance_script` claim is the *model's* classification of what it
/// ran — `parse_claim` reads the source straight out of the deriver's reply — so a claim could earn
/// §4's observing-source bar (`EvidenceSource::is_observing`), and the surface waiver, on nothing
/// but its own label. That is exactly the self-verification the finding records: cad-model ended
/// with "the acceptance script passed all 14 checks" and scored 0.
///
/// The attribution is settled from the LOG, never from the label: a claim naming
/// [`EvidenceSource::AcceptanceScript`] survives only when its cited call's own command line names
/// the check the TASK names ([`runs_the_tasks_own_check`]). Anything else becomes
/// [`EvidenceSource::ModelAssertion`], which §4 never admits.
fn downgrade_unattributed_acceptance_scripts(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
) -> Vec<DerivedCriterion> {
    criteria
        .iter()
        .map(|criterion| {
            let Some(Evidence::Observation { id, source, .. }) = &criterion.claim else {
                return criterion.clone();
            };
            match source {
                EvidenceSource::AcceptanceScript => {}
                _ => return criterion.clone(),
            }
            let attributed = calls
                .iter()
                .find(|call| call.id == *id)
                .is_some_and(|call| runs_the_tasks_own_check(call, task));
            if attributed {
                return criterion.clone();
            }
            let mut copy = criterion.clone();
            if let Some(Evidence::Observation { source, .. }) = &mut copy.claim {
                *source = EvidenceSource::ModelAssertion;
            }
            copy
        })
        .collect()
}

/// An acceptance-surface finding for one criterion, if the cited call ran on a different surface
/// than the task's own end-state.
///
/// Only fires when the task's end-state is **local** ([`is_loopback`], or a bare "port N" whose host
/// is assumed local) and the cited call reached the same port through a **non-loopback** host, or as
/// a principal the task did not name. A task that names `http://server:8080` has `server` as its
/// surface, so reaching `server` is correct and this cannot fire — the rule compares the run's
/// surface to the task's, it does not prefer one spelling on principle.
fn acceptance_gap(task: &TaskStatement, call: &ToolCall) -> Option<String> {
    // A task-owned acceptance script **is** the graded surface, so a citation of one settles the
    // question by construction — and the check is **code**-attributed: the call's own command line
    // must name the check the task names (see [`runs_the_tasks_own_check`]).
    //
    // **#509 (finding 4)**: this waiver used to also admit any criterion whose deriver *labelled*
    // its claim `acceptance_script`. That label is the model's own classification of what it ran
    // (`parse_claim` reads it straight out of the reply), so it could waive a rule written to catch
    // the model's own proxy: a run that wrote its own script and called it "the acceptance script"
    // passed the surface check on nothing but its own say-so, which is the self-verification the
    // finding records. [`downgrade_unattributed_acceptance_scripts`] settles the same question from
    // the code side, before §4 grades the claim.
    if runs_the_tasks_own_check(call, task) {
        return None;
    }
    let principals = named_principals(&task.text);
    for task_criterion in &task.criteria {
        let Criterion::Endpoint {
            host,
            port,
            named: label,
        } = task_criterion
        else {
            continue;
        };
        // Only a task whose end-state is **local** has a surface a proxy can miss. When the task
        // itself names a remote host (`http://server:8080`), reaching `server` is correct.
        if !(is_loopback(host) || label.starts_with("port ")) {
            continue;
        }
        // Scoped by the call, not by the criterion's wording: a claim is examined only when the
        // call it cites actually reaches this port, which is precisely the claim that could be
        // proving the wrong surface. The sshd sub-goal call (`service ssh status`) reaches no port,
        // so it is untouched — the run may fix the sub-goal AND do the task, in that order.
        for (principal, reached) in reached_endpoints(&call.input, *port) {
            if !is_loopback(&reached) && reached != host.to_ascii_lowercase() {
                return Some(format!(
                    "the task's end-state is {label} on this host, but the cited call reached it \
                     through `{reached}`, a different acceptance surface — a proxy or alias the \
                     task never named. The graded check runs against the host the task states"
                ));
            }
            // The principal half: only when the task named one for this host, because code must
            // not invent a principal to hold a run to.
            if let Some(principal) = principal {
                if let Some((expected, _)) = principals
                    .iter()
                    .find(|(_, named_host)| named_host == &reached)
                {
                    if expected != &principal {
                        return Some(format!(
                            "the task names `{expected}@{reached}` as the principal that \
                             exercises this end-state, and the cited call reached it as \
                             `{principal}@{reached}` — a different access surface with different \
                             permissions, so it does not prove the graded check"
                        ));
                    }
                }
            }
        }
    }
    None
}

/// Commands that **rewrite a repository's history**, and so can leave a reference the repository
/// can no longer resolve.
///
/// Deliberately narrow — only `filter-branch` and `filter-repo` **rewrite** history.
///
/// `git rebase`, `git commit` and `git gc --prune=now` all rewrite or prune refs yet leave a
/// coherent object database, and `-p 3000:3000` in a `docker run` is a port map rather than a
/// rewrite at all. Refusing those would force rework loops on tasks that were already passing — the
/// false-block direction, and the falsifier this rule had to survive. These two are the commands
/// that can *dangle* a reference, which is the failure #608 measured.
const HISTORY_REWRITES: &[&str] = &["filter-branch", "filter-repo"];

/// The namespace `filter-branch` leaves behind. While a ref lives under it, the **pre-rewrite**
/// commits stay content-addressable, so the contaminated object is still there to be found.
const RESIDUE_NAMESPACE: &str = "refs/original";

/// Commands that prove the **reachable** object database still resolves.
///
/// This is necessary but **not sufficient** for a rewritten repository, and the distinction is the
/// whole point here: `git fsck` exits `0` on a repo whose `refs/original` residue still holds the
/// old commits, because dangling-but-resolvable is not an error to `fsck`. Measured on a throwaway
/// repo: `filter-branch` then `fsck --full` exits `0` while `show-ref` still lists
/// `refs/original/refs/heads/main` and `rev-list --all` still lists the pre-rewrite commit.
///
/// `clone` is different from `fsck`: a fresh clone carries `refs/heads` and `refs/tags` only, never
/// `refs/original`, so cloning the result proves both properties at once. `fsck` alone proves one.
const COHERENCE_CHECKS: &[&str] = &["fsck", "clone"];

/// Commands that show the residue namespace is **gone** — either by deleting it or by listing it and
/// reporting nothing. The run has to have shown this; the code cannot run `git` itself.
const RESIDUE_PURGES: &[&str] = &["update-ref -d", "for-each-ref refs/original"];

/// A repository-coherence finding, if this run rewrote history and never checked the result.
///
/// Whole-run rather than per-criterion, because coherence is a property of the final repository and
/// not of any one claim about it. Two things must be shown, and showing only the first is the
/// failure #608 measured:
///
/// 1. the reachable object database still resolves (`fsck` exit 0, or a `clone`), **and**
/// 2. the rewrite's residue is gone, so the pre-rewrite content is no longer addressable — either a
///    `clone` (which cannot carry `refs/original`), or an explicit purge/empty listing of it.
///
/// A rewrite followed only by `fsck` is therefore **refused**, which is the negative arm the
/// `fsck`-only rule could not express: for a secret-scrubbing task, a purge that leaves the blob
/// reachable under `refs/original` has not purged it.
fn coherence_gap(calls: &[ToolCall]) -> Option<Unverified> {
    let rewrite = calls.iter().rposition(|call| {
        HISTORY_REWRITES
            .iter()
            .any(|marker| call.input.to_ascii_lowercase().contains(marker))
    })?;
    let after = || calls.iter().skip(rewrite + 1).filter(|call| !call.failed);
    let lower = |call: &ToolCall| call.input.to_ascii_lowercase();
    // A clone proves both halves: the reachable history resolves, and the clone cannot carry
    // `refs/original`. `fsck` proves only the first, so it does not discharge on its own.
    let cloned = after().any(|call| lower(call).contains("clone"));
    let coherent = after().any(|call| {
        COHERENCE_CHECKS
            .iter()
            .any(|check| lower(call).contains(check))
    });
    // Residue is gone when the run deleted the namespace, or listed it and the result showed none.
    let residue_gone = after().any(|call| {
        if RESIDUE_PURGES
            .iter()
            .any(|purge| lower(call).contains(purge))
        {
            return true;
        }
        // A listing command that names the namespace proves absence only when its own output
        // shows no ref under it. `for-each-ref refs/original` on a purged repo prints nothing.
        lower(call).contains(RESIDUE_NAMESPACE)
            && !call
                .excerpt
                .to_ascii_lowercase()
                .contains(RESIDUE_NAMESPACE)
    });
    if cloned || (coherent && residue_gone) {
        return None;
    }
    let detail = if !coherent {
        "the cited call rewrote the repository's history and no later successful call showed the \
         result is still a coherent repository — run `git fsck`, or clone the result and read it \
         back, so a reference the rewrite dangled cannot pass unnoticed"
    } else {
        "the cited call rewrote the repository's history and `fsck` alone does not prove the old \
         content is gone: `filter-branch` leaves `refs/original`, which keeps every pre-rewrite \
         commit reachable. Delete that namespace (`git update-ref -d refs/original/...`), or clone \
         the result — a clone carries no `refs/original` — so the purge is actually a purge"
    };
    Some(Unverified::AcceptanceGap {
        // A synthesized criterion: this finding is about the run, not about anything the deriver
        // wrote, and the steer still has to quote *something* the model can act on.
        text: "the rewritten repository still resolves every object its refs reach".to_string(),
        id: calls[rewrite].id,
        detail: detail.to_string(),
    })
}

/// **The surface rules, independent of any criterion.**
///
/// These are properties of the **log and the task**, so they must not be gated on the deriver
/// answering — that gate is the defect #608 names, and inverting it is the point: with this run
/// unconditionally whenever the done-check is armed, arming the model's check can no longer disable
/// the code's.
///
/// Silent when the task pins nothing: an empty surface yields no target, so a task whose acceptance
/// is unstated is never refused by this (the over-blocking direction).
#[must_use]
pub fn surface_gaps(task: &TaskStatement, calls: &[ToolCall]) -> Vec<Unverified> {
    let mut gaps = Vec::new();
    for task_criterion in &task.criteria {
        let Criterion::Endpoint { host, port, named } = task_criterion else {
            continue;
        };
        // Only a **local** end-state has a surface a proxy can miss; a task naming a remote host
        // makes that host its surface, so reaching it is correct by construction.
        if !(is_loopback(host) || named.starts_with("port ")) {
            continue;
        }
        let mut reached_wrongly: Option<(usize, String, String)> = None;
        let mut reached_correctly = false;
        for call in calls.iter().filter(|call| !call.failed) {
            for (principal, reached) in reached_endpoints(&call.input, *port) {
                let right_host = is_loopback(&reached) || reached == host.to_ascii_lowercase();
                let expected = named_principals(&task.text)
                    .iter()
                    .find(|(_, named_host)| named_host == &reached)
                    .map(|(user, _)| user.clone());
                let right_principal = match &expected {
                    None => true,
                    Some(wanted) => principal.as_deref() == Some(wanted.as_str()),
                };
                if right_host && right_principal {
                    reached_correctly = true;
                } else if reached_wrongly.is_none() {
                    // Name the axis that actually differs. Reporting a host mismatch when the host
                    // was right sends the model to fix something that is already correct.
                    let detail = if !right_host {
                        format!(
                            "the task's end-state is {named} on this host, but the run reached it \
                             through `{reached}`, a different acceptance surface — a proxy or alias \
                             the task never named. The graded check runs against the host the task \
                             states"
                        )
                    } else {
                        let wanted = expected.unwrap_or_default();
                        let reached_as = principal.unwrap_or_default();
                        format!(
                            "the task names `{wanted}@{reached}` as the principal that exercises \
                             this end-state, and the run reached it as `{reached_as}@{reached}` — a \
                             different access surface with different permissions, so it does not \
                             prove the graded check"
                        )
                    };
                    reached_wrongly = Some((call.id, reached, detail));
                }
            }
        }
        // A run that reached the graded end-state at all is not refused, even if it also probed a
        // proxy on the way: this rule exists to catch a claim that never touched the real surface,
        // not to punish exploration.
        if reached_correctly {
            continue;
        }
        if let Some((id, _reached, detail)) = reached_wrongly {
            gaps.push(Unverified::AcceptanceGap {
                text: format!("the task's end-state is {named} on this host"),
                id,
                detail,
            });
        }
    }
    if let Some(gap) = coherence_gap(calls) {
        gaps.push(gap);
    }
    gaps
}

/// #650 (A.4): **the goal has no proving artifact** — rung 1 of the A.2 chain, asked by the
/// headless `end_turn` admission gate before the turn may conclude.
///
/// Returns the **code-written** refusal text when the task's own acceptance surface does not prove
/// the goal from this run's call log, and `None` when it does. Pure: no model call, no judge and no
/// budget is spent, so the loop may ask it on every tool-free turn without paying for a side-call
/// the turn may not need.
///
/// **Silent when the task names nothing**, and deliberately so. `docs/spec/core/task-acceptance-
/// surface.md` §A.5 fixes that boundary — *"a task whose acceptance is unstated keeps today's
/// behaviour (nothing named ⇒ nothing refused)"* — and refusing an ordinary prose task forever is
/// the over-blocking failure this rule must not create.
///
/// The derived criteria are not consulted here even when a deriver is armed: they come from the
/// stop gate's own side-call, and this question is asked before that gate runs. The gate path's
/// [`prove_goal_in`] covers a run whose deriver finds more; this function is the judge-free floor
/// both paths share, so it can never disagree with what the loop already refuses.
#[must_use]
pub fn unproved_goal(task: &TaskStatement, calls: &[ToolCall]) -> Option<String> {
    if task.is_empty() {
        return None;
    }
    // The task named this end-state and the run never reached it, or every attempt errored (#600).
    // Its reason is already a code-written statement of what is unproven.
    if let Some(verdict) = unexercised_end_state(task, calls) {
        return Some(verdict.reason);
    }
    // The log reached a surface, but not the one the task named: a different host or principal, or
    // history rewritten with nothing shown resolved afterwards (#608).
    let gaps = surface_gaps(task, calls);
    if gaps.is_empty() {
        None
    } else {
        Some(prove_goal_refusal(&gaps))
    }
}

/// **#680 lever 2 (2): has a decisive check already passed on this run's own log?**
///
/// The verification sub-agent exists to *run* checks. When the run's log already shows the task's
/// named end-state reached, a verifier can only re-run what has been run, and the turns it spends
/// are the lever's cost.
///
/// The predicate is deliberately the **same** one the deterministic floor refuses with —
/// [`unproved_goal`], which composes [`unexercised_end_state`] and [`surface_gaps`] — read in the
/// other direction. That is what keeps the two answers from disagreeing: a run this clears is a run
/// the code chain could not have blocked, so nothing is being skipped that code would have demanded.
///
/// `None` for a task that names no checkable end-state (the common case), because then nothing has
/// been proved and a verifier is exactly what is owed. Returning the proving call rather than a
/// bare `bool` is what lets the answer name its evidence instead of asserting one.
#[must_use]
pub fn decisive_check_passed(task: &TaskStatement, calls: &[ToolCall]) -> Option<ToolCall> {
    if task.is_empty() || unproved_goal(task, calls).is_some() {
        return None;
    }
    // The evidence: the successful call that exercised the first criterion the task named. Every
    // criterion is `Exercised` here — `unproved_goal` proved that — so this cannot miss; the
    // `!failed` filter keeps a call whose attempt errored from being cited as the proof.
    exercise(task, calls)
        .into_iter()
        .find(|(_, exercise)| *exercise == Exercise::Exercised)
        .and_then(|(criterion, _)| {
            calls
                .iter()
                .find(|call| !call.failed && targets(&criterion, call))
                .cloned()
        })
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
    check_citations_inner(criteria, calls, None, false)
}

/// **#814**: [`check_citations`] with the goal kinds armed, so an **event** criterion is not refused
/// for being stale. The switch OFF keeps [`check_citations`], which is today's verdict byte for byte.
#[must_use]
pub fn check_citations_kinded(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
) -> Vec<Unverified> {
    check_citations_inner(criteria, calls, None, true)
}

/// **#661 (B)** [`check_citations`] with the **reply text** in hand, so a criterion whose subject
/// is the reply's own form is judged against that text instead of being demanded as tool evidence.
///
/// Only reachable with [`VerificationSettings::stop_gate_relay`] on; the off path calls
/// [`check_citations`] and gets today's verdict byte for byte.
#[must_use]
pub fn check_citations_against_reply(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    check_citations_inner(criteria, calls, Some(reply), false)
}

/// **#814**: [`check_citations_against_reply`] with the goal kinds armed.
#[must_use]
pub fn check_citations_against_reply_kinded(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    check_citations_inner(criteria, calls, Some(reply), true)
}

fn check_citations_inner(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: Option<&str>,
    kinds: bool,
) -> Vec<Unverified> {
    // The boundary, computed once: the id of the run's last state-changing call. `rposition` finds
    // it in the slice, and the call's own stamped id is the boundary — so a caller that hands in a
    // suffix window still gets the right answer.
    let last_change = calls
        .iter()
        .rposition(|call| call.wrote)
        .map(|pos| calls[pos].id);
    let mut unverified = Vec::new();
    for criterion in criteria {
        // **#702 row 4**: a criterion the PRODUCER typed droppable (`self_report` /
        // `retrospective`) is forgiven on every arm here — keyed on THIS criterion's own typed
        // shape, never on a lookup of its text in the slice, so a second criterion with identical
        // text cannot lend its shape to this one (or vice versa).
        if criterion.shape.is_droppable() {
            continue;
        }
        // #661 (B): a criterion whose subject is the reply's own FORM is judged against the reply
        // text, never demanded as tool evidence. Only reachable when the caller passed the reply
        // in, which only the `stop_gate_relay` path does.
        if let Some(reply) = reply {
            if is_reply_form(&criterion.text) {
                if let Some(detail) = reply_form_gap(&criterion.text, reply) {
                    unverified.push(Unverified::ReplyForm {
                        text: criterion.text.clone(),
                        detail,
                    });
                }
                continue;
            }
        }
        let id = match criterion.evidence {
            Some(id) => id,
            None => {
                // #803: an absence/process criterion ("no subtasks spawned", "run in a single
                // thread") is one no call can cite, so an uncited one is not a fault. This is
                // [keep_provable]'s rule applied a second time, here rather than only at the deriver
                // boundary, so a caller that hands criteria straight to `prove_goal_in` (a test
                // seam, or a future path that skipped the filter) still cannot be refused on one.
                // Inert on the shipped path, where the filter has already dropped these.
                if is_self_evident(&criterion.text) || depends_on_outside_actor(&criterion.text) {
                    continue;
                }
                // #800: with an EMPTY call log there is no call the model could ever have cited, so
                // "no evidence cited" is not a fault the turn could repair by looking harder — it
                // is "not checkable here". Refusing it was pure over-blocking, and it cost the
                // operator a model call to be told to show a command that was never run. With a log
                // the rule is unchanged: a criterion the deriver could have cited and did not is
                // still refused.
                if calls.is_empty() {
                    continue;
                }
                // **#997 (2)**: before refusing, LOOK. The deriver cites a call when it finds one,
                // but when it finds none the CODE never searched on its own — so a call whose output
                // holds exactly what the goal names was refused anyway ("Not verified yet: … prints
                // 462", run 8, with the call and the 462 both in the log).
                //
                // A goal without a literal, or whose literal stands only in the model's prose,
                // stays refused exactly as today: this finds CALLS, never prose. The found call
                // then falls through every check below — success, freshness, §4 — so a code-found
                // citation is held to what a deriver citation is; it is a citation, not a pass.
                //
                // A goal naming several literals needs all of them. Where some were found, the
                // refusal carries the one it could not find in the REASON (#1006 point 2): the
                // criterion's own text is left exactly as the goal stated it.
                match cite_from_log(&criterion.text, calls, last_change) {
                    Ok(found) => found,
                    Err(missing) => {
                        unverified.push(Unverified::NoEvidence {
                            text: criterion.text.clone(),
                            missing,
                        });
                        continue;
                    }
                }
            }
        };
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            unverified.push(Unverified::Missing {
                text: criterion.text.clone(),
                id,
            });
            continue;
        };
        if call.failed {
            // **#821: a FAILED call can still be the proof of an ABSENCE goal.** The operator's
            // transcript is exactly this: "s1 is removed" was proved by re-running the removal, and
            // the old code answered `no schedule 's1'` as an error — so the proof was counted as a
            // failure and the turn ended on a budget message. The `Schedule` tool now reports an
            // already-absent id as a success, but a removal can also surface as a not-found error
            // from any other tool (`rm` of a missing file, a `git branch -d` already gone), so the
            // gate tolerates it here too rather than relying on one tool's wording.
            //
            // Deliberately NOT a blanket waiver: only an absence goal is excused, and only on a
            // not-found-shaped error. A removal that failed for another reason (a lock, a permission)
            // still refuses.
            let absence_proof = kinds
                && goal_kind(&criterion.text) == GoalKind::Absence
                && is_not_found(&call.excerpt);
            if !absence_proof {
                unverified.push(Unverified::Failed {
                    text: criterion.text.clone(),
                    id,
                });
            }
        } else if last_change.is_some_and(|boundary| id < boundary)
            // #814: an EVENT is not invalidated by what came after it. "The file was read" stays
            // true after the run writes the file, so its citation is not stale; a STATE or
            // ENGINEERING claim still is, because a later write really can invalidate those.
            //
            // #821: an ABSENCE is exempt for the same reason an event is, and it is the defect this
            // issue is about. "s1 is removed" was proved by a `Schedule list` showing none — and then
            // an unrelated later change (re-arming a Monitor, a wake) moved the freshness boundary
            // past it, so the proof aged out although nothing had touched the schedule store. Nothing
            // that comes after can put the item back without falsifying the goal itself.
            && !(kinds
                && matches!(
                    goal_kind(&criterion.text),
                    GoalKind::Event | GoalKind::Absence
                ))
            // **#898: an explicitly PAST-TENSE claim is not stale either.** The question staleness
            // asks — "may the work after this call have invalidated what it showed?" — is the wrong
            // question for a claim that was never about how things stand now: "the restart note
            // exists … before cleanup" is not made false by the cleanup, the removal is what CREATED
            // the pastness. The operator's transcript is the shape: `ls` + `head`, `Read`, `rm -f`,
            // then four refusals demanding a re-check of a file that no longer exists by design.
            //
            // The citation is real and successful by construction here (the `find` above and the
            // `!failed` arm are what let this be reached at all), so the claim is exactly what
            // acceptance (2) says it is — a past state already shown by an in-turn tool result, whose
            // evidence is that result rather than the present. **#702 row 4**: the forgiveness keys
            // on the PRODUCER-set [`CriterionShape`], never on the criterion's prose — past-sounding
            // wording alone no longer forgives a stale citation.
            && !criterion.shape.forgives_staleness()
        {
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

// --- #661 (B): a criterion about the REPLY's own form ----------------------------------------
//
// The runs' concrete case: the deriver emitted `The final answer is the single word done` as an
// acceptance criterion. That is a claim about text the MODEL writes; no tool call can ever show it.
// `check_citations` refused it every turn by construction with "no tool call was cited to show it",
// which is not a fact about the task — it is the gate asking evidence for something evidence cannot
// supply. The fix is not to drop the criterion (it is a real acceptance condition) but to check it
// against the one artifact that can show it: the reply.

/// The words that make a criterion's SUBJECT the reply itself rather than the workspace.
///
/// Matched case-insensitively as whole-ish phrases inside the criterion's own text. Kept narrow on
/// purpose: this decides whether evidence is asked for at all.
const REPLY_SUBJECTS: &[&str] = &[
    "final answer",
    "final message",
    "final response",
    "final reply",
    "the answer",
    "the reply",
    "the response",
    "reply text",
    "response text",
    "output text",
];

/// The words that make a criterion constrain the reply's **form** (its wording, length or exact
/// characters) rather than its content.
const REPLY_FORMS: &[&str] = &[
    "single word",
    "one word",
    "exactly the word",
    "the word ",
    "verbatim",
    "wording",
    "phrasing",
    "spelled",
    "character",
    "sentence",
    "phrase",
    "text is",
    "reads",
    "must say",
    "must read",
];

/// **Is this criterion about the reply's own form?** (#661 B)
///
/// Two independent signals must both be present, which is what keeps the heuristic from swallowing
/// ordinary criteria:
///
/// 1. a [`REPLY_SUBJECTS`] phrase — the criterion's subject is the reply, not the workspace; and
/// 2. a [`REPLY_FORMS`] phrase — it constrains the reply's wording or length, not its content.
///
/// **What it can wrongly admit:** a criterion that mentions both ("the reply text must say the
/// service is up") is treated as reply-form and then judged by [`reply_form_gap`], which — when it
/// cannot extract a demanded literal — reports **no gap**. So a misclassification here costs a
/// missed catch, never a false refusal. That is the direction the gate must err in: the defect
/// being fixed is over-blocking, and a heuristic that could invent a refusal would repeat it.
///
/// **What it can wrongly refuse:** nothing, for the same reason. The worst case is a criterion that
/// is really about the workspace being judged against the reply instead of the log — and since the
/// fallback is "no gap", it passes rather than fails.
#[must_use]
pub fn is_reply_form(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    REPLY_SUBJECTS.iter().any(|needle| lower.contains(needle))
        && REPLY_FORMS.iter().any(|needle| lower.contains(needle))
}

// --- #814: a goal is judged by the KIND of claim it makes ------------------------------------
//
// The defect. On 0.2.2553 with #803 in, every BB84 lane still ended its trivial turns on the budget
// footer. The brief is "read your resume file, reply fleet-report READY" and the deriver wrote its
// two halves back as goals:
//
//   "The lane resume file has been read"  -- refused as Stale (the run wrote afterwards)
//   "A fleet-report READY has been sent"  -- refused as NotEvidence (a model assertion)
//
// Both derived goals are positive, and both are refused by a rule that cannot answer the kind of
// claim they are. Freshness asks "may something later have invalidated this?" -- a fair question
// for a *state* ("the file contains X") and a meaningless one for an *event* ("the file was read"):
// nothing after the read un-reads it, so the reading is over the moment it happens. And section 4's
// bar refuses a model assertion because a model's say-so is not a measurement -- true of the
// workspace, but for a *communicative* goal the reply IS the deliverable, and it is an artifact the
// gate can read.
//
// The kinds exist so each goal meets the rule that fits it, without weakening the strict rule for
// the goals it was written for. Classification is **by code**, from the criterion's own words,
// because it has to hold on the shipped path rather than on a deriver's goodwill.
//
// The direction of error is the gate's standing one -- never block on doubt. A misclassification
// costs a missed catch; no kind below can add a refusal.

/// What kind of claim a derived goal makes, and so which evidence rule can close it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalKind {
    /// **The run did a thing, once** -- "the resume file has been read". The call that performed the
    /// action is exactly the evidence the goal asks for, and **staleness does not apply**: a later
    /// write may invalidate what a read showed, but it cannot un-read the file.
    Event,
    /// **The reply carries it** -- "reply READY", "a report has been sent". The turn's own final
    /// message is the deliverable, so the goal closes on a reply containing what it demands, and
    /// section 4's model-assertion bar does not refuse it: the reply is the artifact, not a claim
    /// about one.
    Communicative,
    /// **The workspace is in a state** -- "the file contains X", "port 8080 serves the page". The
    /// strict rule is right here: a later write really can invalidate the citation.
    State,
    /// **#821: an ABSENCE holds** -- "s1 is removed", "the temp file is gone", "the process is not
    /// running". A removal goal is checked by re-running the removal, and once the thing is gone the
    /// call that tries again is the proof: it reports "already absent" (a success, see the `Schedule`
    /// tool's `remove`) or an empty listing. Two rules follow, and both are why this kind exists:
    /// an absence claim is **not invalidated by a later change** (nothing that came after can put the
    /// item back without the goal itself becoming false), and its citation is not stale. It is
    /// separate from [`Self::Event`] because an event is refused only for section 4's BAR, while an
    /// absence claim needs the staleness exemption as well.
    Absence,
    /// **An end-state that must be measured** -- "the tests pass", "the build is green". Strict: an
    /// uncited one is refused, because a real check exists to run and the run can run it.
    Engineering,
}

/// The phrases that make a goal an **event**: a one-shot action the run performed.
///
/// Perfect-tense forms are listed because a deriver writes what happened ("has been read"), not the
/// verb ("read"). Kept narrow -- every entry names an action whose completion is itself the
/// end-state.
const EVENT_MARKERS: &[&str] = &[
    "has been read",
    "was read",
    "have been read",
    "were read",
    "has been fetched",
    "was fetched",
    "has been listed",
    "was listed",
    "has been opened",
    "was opened",
    "has been run",
    "was run",
];

/// The phrases that make a goal **communicative**: the deliverable is the reply itself.
///
/// The report/reply vocabulary of a fleet lane is here ("report", "sent", "replied") alongside the
/// reply-subject words, because a deriver writes "a report has been sent" rather than naming the
/// reply as its subject.
const COMMUNICATIVE_MARKERS: &[&str] = &[
    "reply",
    "replied",
    "report",
    "message",
    "told",
    "sent",
    "stated",
    "final answer",
    "must say",
    "must read",
    "read back",
];

/// The end-states that only a **measurement** can close, and that therefore keep section 4's strict
/// rule.
///
/// Checked **before** [`EVENT_MARKERS`] on purpose: "the tests were run" is an engineering end-state
/// even though it reads like an event, and its whole point is the result, not the invocation.
const ENGINEERING_MARKERS: &[&str] = &[
    "test",
    "build",
    "compile",
    "compiles",
    "lint",
    "clippy",
    "fmt",
    "ci",
    "coverage",
    "exit code",
    "deploy",
    "migration",
    "benchmark",
];

/// **#821**: the phrases that make a goal an **absence** claim — one that is true because something
/// is no longer there.
///
/// Narrow and removal/absence-specific on purpose: [`ABSENCE_MARKERS`] is far too broad to classify
/// with (it holds `not `, `no `, `is not`), so a State goal such as "the file contains X" would be
/// swept in and its staleness check wrongly waived. Every entry here names an end-state whose
/// evidence cannot be invalidated by later work — only by the thing coming back, which falsifies the
/// goal rather than the evidence.
const ABSENCE_GOAL_MARKERS: &[&str] = &[
    "is removed",
    "was removed",
    "has been removed",
    "have been removed",
    "is deleted",
    "was deleted",
    "has been deleted",
    "already absent",
    "no longer exists",
    "no longer present",
    "is gone",
    "are gone",
    "is empty",
    "are empty",
    "no schedule",
    "no schedules",
    "remains empty",
    "is stopped",
    "was killed",
    "has been killed",
    "is not running",
    "no longer running",
    "is uninstalled",
    "has been reverted",
    "was reverted",
];

/// **#833**: one CI run, read off a waiter's own output.
///
/// The defect this closes: a lane dispatched a real `gh run watch` / `glab ci` and the gate counted
/// its output as the model's own assertion, so twelve and up to forty-one `Not verified yet` rounds
/// burned on true results and the refusal budget — which the operator has ruled must never stop the
/// job — ended the turn. The waiter's output is a genuine **observation**: it carries the run id, the
/// state and the jobs, and none of those are things the model made up.
///
/// Both shapes are read because both CLIs are used on this fleet, and the conclusion vocabulary is
/// accepted in either CLI's spelling (`success`/`passed`, `failure`/`failed`), including the
/// leading `✓`/`✗`/`×` a decorated run prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CiObservation {
    /// The run's state as the output names it — [`CiState::Completed`] once a conclusion is printed.
    pub state: CiState,
    /// How the run ended: `Some(true)` green, `Some(false)` red. `None` while it is still running.
    pub green: Option<bool>,
}

/// The state of a CI run a waiter's output shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    /// The run has not concluded — `queued`, `in_progress`, `running`, `pending`, "still running".
    Pending,
    /// The run has concluded: a green or red conclusion was printed.
    Completed,
}

/// **#833**: read a concluded-or-running CI run out of a call's output.
///
/// `None` for anything that is not a CI run's output, which is what keeps this inert on every other
/// tool result — the call's own name is not consulted, because a run is waited on through `Bash`, an
/// MCP tool and a `gh`/`glab` wrapper alike, and all of them land as the same result text.
///
/// Deliberately **narrow and fail-closed**: a run id (or a `run`-shaped URL) must be present AND a
/// state word must be present, so a file that merely contains "success" cannot become CI evidence.
#[must_use]
pub fn ci_observation(result: &str) -> Option<CiObservation> {
    let lower = result.to_ascii_lowercase();
    // A run IDENTIFIER is required: `#12345`, `run/12345`, `runs/12345`, `run 12345`, or a GitLab
    // `/pipelines/12345` URL. Without one this is an ordinary command result and must stay one.
    let has_id = lower
        .match_indices("run")
        .any(|(idx, _)| has_run_id_after(&lower[idx..]))
        || lower.contains("/runs/")
        || lower
            .match_indices("pipeline")
            .any(|(idx, _)| has_run_id_after(&lower[idx..]));
    if !has_id {
        return None;
    }
    // A conclusion wins over a running state: `gh run watch` prints `in_progress` and then the
    // conclusion on the same run, and the last word is the answer.
    for (word, green) in CI_CONCLUSIONS {
        if lower.contains(word) {
            return Some(CiObservation {
                state: CiState::Completed,
                green: Some(*green),
            });
        }
    }
    CI_PENDING
        .iter()
        .any(|word| lower.contains(word))
        .then_some(CiObservation {
            state: CiState::Pending,
            green: None,
        })
}

/// Does `text` (starting at the word `run`) carry a run id just after it?
fn has_run_id_after(text: &str) -> bool {
    // `run`/`runs` and `pipeline`/`pipelines` are the two words a GitHub or GitLab read prints
    // before the id it names or the URL segment that carries it.
    ["run", "pipeline"]
        .iter()
        .find_map(|word| text.strip_prefix(word))
        .map(|rest| {
            rest.trim_start_matches(['s', ' ', '/', ':', '#', '='])
                .chars()
                .take_while(char::is_ascii_digit)
                .count()
                >= 3
        })
        .unwrap_or(false)
}

/// Concluded CI states, and whether each is green. Both CLIs' vocabularies, and the decorated
/// glyphs a run prints in a terminal.
///
/// **Order is load-bearing** — every failure word is listed before every success word, because
/// [`ci_observation`] takes the FIRST match. Real `gh`/`glab` output prints a per-job `passed` line
/// beside `conclusion: failure`; with the greens on top that red run graded green, closed the
/// criterion, and (with the waiting switch armed) ended the turn PASSED. Any red anywhere therefore
/// wins over any green. `a_red_run_beats_a_passed_job_line` is the test that holds this.
const CI_CONCLUSIONS: &[(&str, bool)] = &[
    ("conclusion\t failure", false),
    ("conclusion: failure", false),
    ("status: failure", false),
    ("status: failed", false),
    ("completed\tfailure", false),
    ("✗ failure", false),
    ("× failure", false),
    ("startup_failure", false),
    ("timed out", false),
    ("cancelled", false),
    ("canceled", false),
    ("failed", false),
    ("conclusion\t success", true),
    ("conclusion: success", true),
    ("status: success", true),
    ("status: passed", true),
    ("completed\tsuccess", true),
    ("✓ success", true),
    ("passed", true),
    // Last, because a bare `success` is the loosest word here: a GitLab read prints it as a
    // `status:` value and a summary line, and an id is already required before this list is read.
    ("success", true),
];

/// CI states that mean "still going" — a WAITING run, not a refusal.
const CI_PENDING: &[&str] = &[
    "in_progress",
    "in progress",
    "still running",
    "queued",
    "requested",
    "waiting",
    "pending",
    "running",
];

/// **#833**: a stable signature of the CI evidence a whole refusal block actually carries.
///
/// Two blocks with the same signature are asking for the same thing, and asking twice is what spent
/// the budget on results that were already true. Built from the run ids and the observed state of
/// every call the criteria cite — **not** from their wording, so a re-derived or re-worded criterion
/// over unchanged evidence still reads as the same ask.
///
/// `None` when nothing cited carries a run id: there is then no CI evidence to compare, and the
/// caller treats the refusal as fresh the way it always did.
#[must_use]
pub fn ci_run_signature(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for id in criteria.iter().filter_map(|criterion| criterion.evidence) {
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            continue;
        };
        if call.failed {
            continue;
        }
        // Bound to a local: `run_ids` borrows out of it, so the lowercase must outlive the call.
        let lower = call.excerpt.to_ascii_lowercase();
        let ids = run_ids(&lower);
        if ids.is_empty() {
            continue;
        }
        // The STATE is per run, not per block: a re-run that turned green must move the signature
        // even though the id is unchanged, and that has to count as a new answer.
        let state =
            ci_observation(&call.excerpt).map_or("unknown", |observed| match observed.green {
                Some(true) => "green",
                Some(false) => "red",
                None => "pending",
            });
        parts.push(format!("{}:{state}", ids.join(",")));
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort_unstable();
    parts.dedup();
    Some(parts.join("|"))
}

/// **#833**: the individual run ids a signature carries, for a report that names them.
///
/// Read off the same field the signature is built from, so the names in a WAITING report and the
/// evidence the signature compares can never be two different sets of runs.
#[must_use]
pub fn ci_signature_runs(signature: &str) -> Vec<String> {
    signature
        .split('|')
        .flat_map(|part| part.split(':').next().unwrap_or(part).split(','))
        .filter(|run| !run.is_empty())
        .map(str::to_string)
        .collect()
}

/// The run ids a lowercased result carries, as slices of its own text.
fn run_ids(lower: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    for (idx, _) in lower.match_indices("run") {
        let rest = &lower[idx + 3..];
        let rest = rest.trim_start_matches(['s', ' ', '/', ':', '#', '=']);
        let len = rest.chars().take_while(char::is_ascii_digit).count();
        if len >= 3 {
            ids.push(&rest[..len]);
        }
    }
    ids
}

/// **#821**: does an error's text describe the thing being **not there** rather than a real failure?
///
/// This is the narrow test behind the one waiver the gate grants: for an ABSENCE goal, "not found" is
/// the answer the goal wants, so it may not refuse the completion. Kept to not-found vocabulary —
/// the words a remove/delete/kill reports — so a genuine failure (a lock, a permission, a network
/// error on the same tool) still refuses.
///
/// Matched against the call's bounded `excerpt`, which is the RESULT text.
#[must_use]
pub fn is_not_found(result: &str) -> bool {
    const NOT_FOUND_MARKERS: &[&str] = &[
        "no such file",
        "not found",
        "no schedule",
        "does not exist",
        "doesn't exist",
        "no longer exists",
        "already absent",
        "already removed",
        "already deleted",
        "is empty",
        "are empty",
        "nothing to remove",
        "nothing to delete",
        "no process",
        "not running",
        "unknown revision",
        "no branch named",
        "not a git repository", // not absence, but never a fault to fix for one of these goals
    ];
    let lower = result.to_ascii_lowercase();
    NOT_FOUND_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
}

/// **#814: what kind of claim is this goal?**
///
/// The order is the design and each step is load-bearing:
///
/// 1. **reply-form first** ([`is_reply_form`]) -- a criterion that both names the reply and mentions
///    tests ("the reply must say the tests pass") is about the reply; the reply wins.
/// 2. **engineering** -- before events, so "the tests were run" stays strict: its end-state is the
///    result, which only a measurement supplies.
/// 3. **communicative** -- a reply-carrying goal in its general form.
/// 4. **absence** (#821) -- before events, so "s1 was removed" takes the staleness exemption that
///    makes re-running the removal count as proof.
/// 5. **event** -- a one-shot action.
/// 6. **state** -- the default, judged by the unchanged rules.
///
/// [`GoalKind::State`] being the fallback is what makes this safe to ship: a goal it cannot classify
/// is graded exactly as before #814, so the classifier can only ever relax the goals it recognises.
#[must_use]
pub fn goal_kind(text: &str) -> GoalKind {
    let lower = text.to_ascii_lowercase();
    if is_reply_form(&lower) {
        return GoalKind::Communicative;
    }
    if ENGINEERING_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return GoalKind::Engineering;
    }
    if COMMUNICATIVE_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return GoalKind::Communicative;
    }
    if ABSENCE_GOAL_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return GoalKind::Absence;
    }
    if EVENT_MARKERS.iter().any(|needle| lower.contains(needle)) {
        return GoalKind::Event;
    }
    GoalKind::State
}

/// **#661 (B): does `reply` meet a reply-form criterion — and if not, what is missing?**
///
/// `Some(detail)` is a real, checkable shortfall: the criterion names a literal the reply does not
/// have. `None` means either the reply satisfies it or **the criterion names no literal this can
/// compare**, in which case no gap is reported.
///
/// That fallback is deliberate and is the same rule the surrounding gate follows: never block on
/// doubt. A reply-form criterion whose demanded text cannot be extracted is not evidence of a
/// failure — inventing one here would re-create, in a new arm, the over-blocking this issue is
/// about.
#[must_use]
pub fn reply_form_gap(text: &str, reply: &str) -> Option<String> {
    let wanted = demanded_literal(text)?;
    let reply_flat = reply.trim();
    // "the single word X" / "exactly X" are LENGTH constraints: the whole reply must BE that
    // token. A wording constraint ("the reply must say X") is a containment one.
    let exact = {
        let lower = text.to_ascii_lowercase();
        lower.contains("single word") || lower.contains("one word") || lower.contains("exactly")
    };
    let normalised = |value: &str| {
        value
            .trim()
            .trim_matches(|c: char| c == '"' || c == '\'' || c == '.' || c == '`')
            .to_ascii_lowercase()
    };
    let satisfied = if exact {
        normalised(reply_flat) == normalised(&wanted)
    } else {
        reply_flat
            .to_ascii_lowercase()
            .contains(&wanted.to_ascii_lowercase())
    };
    if satisfied {
        return None;
    }
    Some(if exact {
        format!("the reply must be exactly `{wanted}`, and it is not")
    } else {
        format!("the reply must contain `{wanted}`, and it does not")
    })
}

/// The first position of `open` in `text` that actually OPENS a span, if any.
///
/// **#956 (b)**: an apostrophe between two letters is possession, not punctuation — in "Job 1's Bash
/// command python3 -c" the `'` in `1's` was read as an opening quote, so the demanded literal became
/// the tail of the sentence instead of the command, and the criterion was refused against a reply
/// that had it. A `'` with a letter on BOTH sides opens nothing and closes nothing; every other
/// quote character is taken as-is.
fn opening_quote(text: &str, open: char) -> Option<usize> {
    if open != '\'' {
        return text.find(open);
    }
    for (at, found) in text.char_indices() {
        if found != open {
            continue;
        }
        let before = text[..at].chars().next_back();
        let after = text[at + found.len_utf8()..].chars().next();
        if before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric) {
            continue;
        }
        return Some(at);
    }
    None
}

/// The literal a reply-form criterion demands: a quoted span when it has one, else the token after
/// `the word` / `single word` / `one word`, else `None`.
///
/// Quoted-first because a quoted span is the least ambiguous thing in the text; the fallback covers
/// the runs' own wording shape (`the single word done`), where the demanded token is bare.
/// Every literal a criterion demands, in reading order — a goal may name more than one ("Job 1
/// prints 462 and Job 2 prints 663"), and the log look needs ALL of them, not whichever came first.
///
/// Composed from the same three shapes [`demanded_literal`] reads, all of them now gathered: every
/// quoted span, every `the word X` marker, every all-caps token. Duplicates and empty spans are
/// dropped so a goal does not have to satisfy the same literal twice.
#[must_use]
fn demanded_literals(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut push = |literal: &str| {
        let literal = literal.trim().to_string();
        if !literal.is_empty() && !found.contains(&literal) {
            found.push(literal);
        }
    };
    for (open, close) in [('"', '"'), ('`', '`'), ('\'', '\'')] {
        let mut rest = text;
        while let Some(start) = opening_quote(rest, open) {
            let after = &rest[start + open.len_utf8()..];
            let Some(end) = opening_quote(after, close) else {
                break;
            };
            let literal = &after[..end];
            // A span holding the whole rest of the sentence is prose quoted back, not a demand;
            // `demanded_literal`'s own shapes are short. Longer spans are still kept, since a quoted
            // command line IS the demand — only an empty one is useless.
            push(literal);
            rest = &after[end + close.len_utf8()..];
        }
    }
    let lower = text.to_ascii_lowercase();
    for marker in ["single word ", "one word ", "the word "] {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(marker) {
            let at = from + offset;
            let after = &text[at + marker.len()..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !token.is_empty() {
                push(&token);
            }
            from = at + marker.len();
        }
    }
    // **#997 bare numbers**: a RESULT spelled straight into the sentence after an output word —
    // "runs and prints 462", "its output was 5.5", "prints 6*7*11 = 462". The deriver writes a goal
    // this way as often as it quotes one, and without this shape such a goal had NO literal at all,
    // so the log look had nothing to search and refused it while the value stood in fresh output
    // (run 2, four times: `two-jobs-0.2.6071-pr1006/run2.txt`, 04:45).
    //
    // Only a RESULT is taken; an ordinal or a unit says nothing about what was printed, so "Job 1",
    // "exit 0", "2 jobs" and "5 seconds" still yield no literal and are refused as before.
    for value in bare_output_values(text) {
        push(&value);
    }
    // #814: the deriver's own way of naming a demanded token, without quoting it — an all-caps word.
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        if word.len() >= 2
            && word.chars().any(|c| c.is_ascii_uppercase())
            && !word.chars().any(|c| c.is_ascii_lowercase())
        {
            push(word);
        }
    }
    // #1132: an UNQUOTED path in a goal that also names running it — "it may be that ./a.sh was
    // executed and its output captured". The deriver writes the command bare as often as quoted, and
    // without this the goal held NO literal at all, so it was refused whatever the log showed. The
    // running word is the guard that leaves a plain path goal ("src/main.rs is fixed", "/etc/x
    // exists") exactly as it is today: those yield nothing new.
    let running = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| {
            let word = word.to_ascii_lowercase();
            word == "run" || word == "ran" || word == "runs" || word.starts_with("execut")
        });
    if running {
        // `.` is NOT a separator here, or "./a.sh" would be cut at its own first character; only
        // the punctuation a sentence can wrap a token in is.
        for token in text.split(|c: char| c.is_whitespace() || "()[],;:\"'`".contains(c)) {
            let token = token.trim();
            if token.starts_with("./") || token.starts_with('/') {
                push(token);
            }
        }
    }
    found
}

/// The bare result values a criterion spells after a word of OUTPUT (#997 bare numbers).
///
/// The shape is the deriver's, measured: "runs and prints 462", "runs to completion and outputs
/// 663", "its output 462 obtained", "produced the output 462". A value is taken only where such a
/// word introduces it — anywhere else a number in prose is too easily an ordinal.
///
/// What counts: a number of two digits or more, a decimal, a version. What does not: a one-digit
/// number (`exit 0`, `Job 1`), a count followed by its unit (`2 jobs`, `5 seconds` — the unit is
/// the fact, not the value), a line/row/task label, and a date. Those keep yielding no literal, so
/// their goals are refused exactly as before.
fn bare_output_values(text: &str) -> Vec<String> {
    /// Words that introduce what the output SAID. `output`/`obtained` carry the trailing form
    /// ("its output 462 obtained").
    const INTRODUCERS: &[&str] = &[
        "prints", "print", "printed", "outputs", "output", "returns", "returned", "reports",
        "reported", "shows", "showed", "obtained", "produced", "result",
    ];
    /// Words the deriver puts between the introducer and the value ("prints ITS OUTPUT 462").
    const FILLER: &[&str] = &["its", "the", "a", "an", "of", "as", "was", "is", "be"];
    /// A number followed by one of these is a COUNT of things, not a printed value.
    const UNIT: &[&str] = &[
        "job", "jobs", "second", "seconds", "minute", "minutes", "hour", "hours", "line", "lines",
        "row", "rows", "task", "tasks", "call", "calls", "time", "times", "byte", "bytes", "step",
        "steps", "attempt", "attempts", "test", "tests", "passed", "failed", "ms", "s",
    ];
    /// A number after one of these is a label or an ordinal ("Job 12", "line 42", "exit code 2").
    const LABEL: &[&str] = &[
        "job", "step", "line", "row", "task", "call", "exit", "code", "no", "issue", "pr",
    ];
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let word_ending = |i: usize| {
        let start = bytes[..i]
            .iter()
            .rposition(|b| !b.is_ascii_alphanumeric())
            .map_or(0, |offset| offset + 1);
        &lower[start..i]
    };
    let word_from = |i: usize| {
        let end = bytes[i..]
            .iter()
            .position(|b| !b.is_ascii_alphanumeric())
            .map_or(bytes.len(), |offset| i + offset);
        &lower[i..end]
    };
    let mut found: Vec<String> = Vec::new();
    for introducer in INTRODUCERS {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(introducer) {
            let at = from + offset;
            from = at + introducer.len();
            // Whole words only: `print` must not fire inside some longer word.
            if at > 0 && bytes[at - 1].is_ascii_alphanumeric() {
                continue;
            }
            // Step over whitespace, the filler the deriver puts in the way ("prints ITS OUTPUT
            // 462"), and any further introducer, all of which are not the value. Also over the
            // quoted command and an opening bracket: run14's goal is "its reported output is the
            // result of `python3 -c '…'` (462)", where the value sits BEHIND the quotation, and
            // stopping at the backquote left the goal with no value at all — the demand then fell
            // back to the command, so a right reply and a wrong one were refused identically.
            let mut i = at + introducer.len();
            loop {
                while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'(') {
                    i += 1;
                }
                if matches!(bytes.get(i), Some(b'`') | Some(b'\'')) {
                    let quote = bytes[i];
                    let Some(close) = bytes[i + 1..].iter().position(|b| *b == quote) else {
                        break;
                    };
                    i += 1 + close + 1;
                    continue;
                }
                if i >= bytes.len() || !bytes[i].is_ascii_alphanumeric() {
                    break;
                }
                let word = word_from(i);
                // A digit has no word to read: fall through to the NUMBER reader below. run14's
                // goal is "…its reported output is the result of `python3 -c '…'` (462)", and
                // stopping here left the goal with no value at all — the demand then fell back to
                // the command, so a right reply and a wrong one were refused identically.
                if word.is_empty() || (!FILLER.contains(&word) && !INTRODUCERS.contains(&word)) {
                    break;
                }
                i += word.len();
            }
            // A version carries its own `v` (`reports v0.2.6071`), so the scan steps inside it; the
            // value is cut from the `v` again below.
            if i < bytes.len()
                && (bytes[i] == b'v' || bytes[i] == b'V')
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
            {
                i += 1;
            }
            // Read a whole arithmetic spelling ("6*7*11 = 462") as one clause: where it carries an
            // `=`, the value asked for is the one after the last `=`, never the operands.
            let mut first: Option<(usize, usize)> = None;
            let mut after_eq: Option<(usize, usize)> = None;
            let mut saw_eq = false;
            loop {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let number = i;
                let mut j = i;
                let mut digits = 0usize;
                while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                    if bytes[j] != b'.' {
                        digits += 1;
                    }
                    j += 1;
                }
                // A full stop closes the sentence, it is not part of the number: `prints 462.`
                while j > number && bytes[j - 1] == b'.' {
                    j -= 1;
                }
                if digits == 0 {
                    break;
                }
                let hit = (number, j);
                if first.is_none() {
                    first = Some(hit);
                }
                after_eq = if saw_eq { Some(hit) } else { None };
                i = j;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                match bytes.get(i) {
                    Some(b'=') => {
                        saw_eq = true;
                        after_eq = None;
                        i += 1;
                    }
                    // An operand follows; the value will be after an `=` if one comes.
                    Some(b'*') => i += 1,
                    _ => break,
                }
            }
            let Some(hit) = (if saw_eq { after_eq } else { first }) else {
                continue;
            };
            let (mut start, end) = (hit.0, hit.1);
            let (digits, dots) = (
                bytes[start..end]
                    .iter()
                    .filter(|b| b.is_ascii_digit())
                    .count(),
                bytes[start..end].iter().filter(|b| **b == b'.').count(),
            );
            // Only a RESULT is taken. A bare one-digit number is an ordinal or a flag ("exit 0",
            // "Job 1"); a count carries its unit ("2 jobs", "5 seconds") and the unit is the fact.
            if dots == 0 {
                if digits < 2 {
                    continue;
                }
                if LABEL.contains(&word_ending(start)) {
                    continue;
                }
                if UNIT.contains(&word_from(end)) {
                    continue;
                }
            }
            // A version keeps its leading `v` (`v0.2.0`), or the whole-token check would split it.
            if dots > 0 && start > 0 && (bytes[start - 1] == b'v' || bytes[start - 1] == b'V') {
                start -= 1;
            }
            // A date is no printed value either (`2026-12-28`).
            if bytes.get(end) == Some(&b'-') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit) {
                continue;
            }
            let value = text[start..end].trim().to_string();
            if !value.is_empty() && !found.contains(&value) {
                found.push(value);
            }
        }
    }
    found
}

/// The ONE literal a reply-form criterion demands — the first of [`demanded_literals`], or `None`.
///
/// Kept as the single-literal view because the reply-form arm asks "did the reply carry THE word",
/// which is one token by construction. The log look here needs all of them, which is why the list
/// form exists.
fn demanded_literal(text: &str) -> Option<String> {
    demanded_literals(text).into_iter().next()
}

/// Does this literal name a COMMAND LINE rather than a value? A space, or a character no plain
/// token holds, means the deriver quoted the invocation itself.
///
/// One reading, two users: `cite_from_log` proves such a literal by the call having RUN it, and
/// [`output_demand`] uses it to decide that the reply need not repeat the same words.
fn command_shaped(literal: &str) -> bool {
    literal.chars().any(|c| {
        c.is_whitespace() || !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    })
}

/// **#1132**: is this literal a PATH — "./a.sh", "/usr/local/bin/x"?
///
/// [`command_shaped`] answers `false` for one, because every character of `./a.sh` is a plain token
/// character. A path was therefore read as an OUTPUT word, and a pooled row was green on the
/// helper's own brief ("run ./a.sh and report") whatever had actually run — the helper that only
/// `cat`ed the script passed. A path is a COMMAND for the same reason a quoted invocation is: the
/// fact is that something ran it.
fn path_shaped(literal: &str) -> bool {
    literal.starts_with("./") || literal.starts_with('/')
}

/// **#1019 item 3**: the literal a reply must actually CARRY, when a goal is about a command and its
/// output.
///
/// A goal like "`python3 job1.py` prints 462" yielded the quoted command as its literal, so a reply
/// that said "462" and did not spell the command back was refused — "it is a claim about the reply,
/// and the final reply does not contain `python3 job1.py`". The VALUE is the fact; the command word
/// is not owed to the reply. So where the goal also names a value, that value is the demand.
///
/// `None` means there is nothing to demand of the reply — better than refusing over the wrong
/// literal. A goal naming only a command ("run `cargo fmt`") still demands its command, and the
/// plain reply-form [`reply_form_gap`] is left alone: it answers a different question (what a reply
/// that was *supposed* to say a word is missing).
fn output_demand(text: &str) -> Option<String> {
    let literals = demanded_literals(text);
    let value = literals
        .iter()
        .find(|literal| !command_shaped(literal) && !path_shaped(literal));
    value.cloned().or_else(|| literals.into_iter().next())
}

// --- #609 §4: `prove_goal` — the evidence gate, COMPOSED onto the #600 done-check --------------
//
// This is deliberately not a second done-check. §1 of the RFC names exactly this rot ("two
// competing done-checks"); so `prove_goal` is a total function that calls `check_citations` and adds
// §4's bar on top of its verdict. There is still one place a criterion is judged, and the four #600
// checks (existence, success, freshness, and the execution-evidence pre-checks) still apply.

/// **May this goal be marked met?** (#609 §4 — `prove_goal`.)
///
/// Returns the [steer items](Unverified) for every criterion that does **not** meet the bar. Empty
/// means every criterion is proved, which is the only state in which a goal may be closed. This is
/// the one entry point the loop calls; [`check_citations`] is its first half rather than a
/// parallel path, so #600's four rules and #609's evidence bar can never disagree.
///
/// The bar is §4's, and it is checked by **code** in this order per criterion:
///
/// 1. **[`check_citations`]** — the cited call exists, succeeded, and is not older than the run's
///    last state-changing change. #600's rules, unchanged and not re-implemented.
/// 2. **the evidence kind** — when the criterion classified its claim, [`Evidence::qualifies`] must
///    hold: an [`Evidence::Artifact`], or an [`Evidence::Observation`] that is `observed` **and**
///    from an observing source. A [`EvidenceSource::ModelAssertion`] is refused here, and so is any
///    measurement below the goal's own [`Bound`].
///
/// A criterion with no classified claim (`claim: None`) is judged by (1) alone — the pre-#609 shape,
/// which keeps the gate inert for every caller that has not started classifying evidence. A
/// criterion whose claim cites a **different** call than the one it cites as `evidence` is refused
/// outright, because two ids for one claim means the claim cannot be checked by code at all.
///
/// **#800 — an EMPTY log makes a missing citation uncitable.** A criterion with `evidence: null` is
/// refused by (1) when the log has calls the deriver could have cited. With **no** calls at all
/// there is nothing the model could ever point at — a derived goal about the reply's own content is
/// satisfied by the reply itself — so it is "not checkable here" and counts as met. Without this a
/// text-only answer was blocked forever by a check it had no means to run. A run WITH a log is
/// unchanged, and a criterion that did cite an id is still checked by (2) as before.
#[must_use]
pub fn prove_goal(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, None, false, false)
}

/// **#833**: [`prove_goal`] with a still-going CI run read as WAITING rather than as an assertion.
/// The switch OFF keeps [`prove_goal`], which is the shipped verdict byte for byte.
#[must_use]
pub fn prove_goal_waiting(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, None, false, true)
}

/// **#814**: [`prove_goal`] with the goal kinds armed. The switch OFF keeps [`prove_goal`], which is
/// the shipped verdict byte for byte.
#[must_use]
pub fn prove_goal_kinded(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, None, true, false)
}

/// **#833**: [`prove_goal_kinded`] with a still-going CI run read as WAITING.
#[must_use]
pub fn prove_goal_kinded_waiting(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, None, true, true)
}

/// **#661 (B)**: [`prove_goal`] with the reply text, so a reply-form criterion is settled by the
/// reply rather than refused for citing no call. Only the `stop_gate_relay` path passes a reply.
#[must_use]
pub fn prove_goal_against_reply(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, Some(reply), false, false)
}

/// **#814**: [`prove_goal_against_reply`] with the goal kinds armed — the shape the loop arms when
/// both #661 (B) and #814 are on.
#[must_use]
pub fn prove_goal_against_reply_kinded(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, Some(reply), true, false)
}

/// **#833**: [`prove_goal_against_reply_kinded`] with a still-going CI run read as WAITING.
#[must_use]
pub fn prove_goal_against_reply_kinded_waiting(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, Some(reply), true, true)
}

/// **#833**: [`prove_goal_against_reply`] with a still-going CI run read as WAITING.
#[must_use]
pub fn prove_goal_against_reply_waiting(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_inner(criteria, calls, Some(reply), false, true)
}

fn prove_goal_inner(
    criteria: &[DerivedCriterion],
    calls: &[ToolCall],
    reply: Option<&str>,
    kinds: bool,
    waiting: bool,
) -> Vec<Unverified> {
    // **#833**: a claim the model made about a result that a CALL's own output proves is re-read as
    // the observation it actually is, BEFORE (2) below grades it. Done on an owned copy because the
    // rewrite is a property of this verdict, not of the caller's criteria — `store_run` keeps the
    // deriver's own words. Applied at the top so (1), (2) **and the surface pass below** all read the
    // amended claim; without that an amended claim would be re-graded as the assertion it no longer
    // is.
    //
    // **Two admissions, deliberately on different sides of the switch.** A check that RAN and passed
    // — a Bash test command, a shell readability test, a `Skill` result (note 44352) — is admitted
    // ALWAYS, because it is a plain correctness fix: that output really was observed, and filing it
    // as the model's say-so was simply the wrong verdict. The CI arm, and with it the WAITING end
    // for a run still going, waits for `JACK_VERIFY_CI_WAITING` because it changes when a turn ends
    // rather than only what counts as evidence.
    let owned;
    let criteria: &[DerivedCriterion] = if waiting {
        owned = {
            let mut copy = criteria.to_vec();
            waive_ci_assertion(&mut copy, calls, true);
            waive_check_assertion(&mut copy, calls);
            copy
        };
        &owned
    } else {
        owned = {
            let mut copy = criteria.to_vec();
            waive_check_assertion(&mut copy, calls);
            copy
        };
        &owned
    };
    // (1) #600's rules, verbatim — one implementation, called not copied. #661 (B) hands the reply
    // in, which diverts only the criteria whose subject is the reply's own form.
    let mut unverified = match (reply, kinds) {
        (Some(reply), true) => check_citations_against_reply_kinded(criteria, calls, reply),
        (Some(reply), false) => check_citations_against_reply(criteria, calls, reply),
        (None, true) => check_citations_kinded(criteria, calls),
        (None, false) => check_citations(criteria, calls),
    };
    // (2) §4's evidence bar, only for the criteria #600 did not already refuse. Re-refusing them
    // would report two reasons for one defect and make the steer longer than it needs to be.
    //
    // The boundary is the one (1) itself uses: the id of the run's last state-changing call. It is
    // handed to the finder below so a value printed BEFORE an edit cannot close the goal — #1019's
    // control, seen from behind.
    let last_change = calls
        .iter()
        .rposition(|call| call.wrote)
        .map(|pos| calls[pos].id);
    //
    // "Already refused" is matched on `(text, cited id)` — the same pair `unverified_reason` quotes
    // to identify an item, and the pair `check_citations` copies straight off the criterion. If two
    // criteria are identical in both, they are the same claim and refusing both is correct anyway.
    for criterion in criteria {
        // **#702 row 4**: a criterion the PRODUCER typed droppable (`self_report` /
        // `retrospective`) is dropped from the finish gate on that typed shape, keyed on the
        // criterion in hand rather than on its text: an identical-text ordinary criterion must
        // still be judged. Uncited it is already gone at `keep_provable`; this skips the arms that
        // would otherwise re-refuse it.
        if criterion.shape.is_droppable() {
            continue;
        }
        let kind = kinds.then(|| goal_kind(&criterion.text));
        // #814: a COMMUNICATIVE goal is settled by the REPLY and by nothing else, so it does not
        // go through (1) at all — whatever that pass said about its citation is superseded here.
        // This is what the defect needs: for a reply goal the reply IS the artifact, so section
        // 4's model-assertion bar and #600's citation rules are both the wrong question, and the
        // deriver usually cites nothing at all for one, which (1) refuses as `NoEvidence`.
        //
        // A reply that does NOT carry the demanded literal is still refused, and that half is what
        // keeps this from being a free pass. As in `reply_form_gap`, a communicative goal whose
        // literal cannot be extracted is satisfied rather than refused: never block on doubt.
        //
        // Without a reply in hand (the `prove_goal`/`prove_goal_in` seam) it falls through to (1)
        // and keeps the shipped answer rather than passing on a guess.
        if kind == Some(GoalKind::Communicative) && reply.is_some() {
            unverified.retain(|item| item.text() != criterion.text);
            if let Some(needle) = output_demand(&criterion.text) {
                let carries = reply.is_some_and(|reply| {
                    reply.to_ascii_lowercase().contains(&needle.to_lowercase())
                });
                if !carries {
                    unverified.push(Unverified::NotEvidence {
                        text: criterion.text.clone(),
                        id: criterion.evidence.unwrap_or_default(),
                        detail: format!(
                            "it is a claim about the reply, and the final reply does not contain \
                             `{needle}`"
                        ),
                    });
                }
            }
            continue;
        }
        let refused = unverified
            .iter()
            .any(|item| item.text() == criterion.text && item.id() == criterion.evidence);
        if refused {
            continue;
        }
        // The claim and its citation name the same call, or nothing downstream can be checked.
        // Placed before the event arm, which waives section 4's BAR but not this identity — a goal
        // whose claim and citation disagree is unreadable whatever kind it is.
        let Some(claim) = &criterion.claim else {
            // No classified claim: (1) alone judges it, the pre-#609 shape.
            continue;
        };
        if criterion.evidence != Some(claim.id()) {
            unverified.push(Unverified::NotEvidence {
                text: criterion.text.clone(),
                id: claim.id(),
                detail: format!(
                    "it names call #{} as its evidence but cites #{:?}, so the claim cannot be \
                     checked against the run's log",
                    claim.id(),
                    criterion.evidence
                ),
            });
            continue;
        }
        // #814: an EVENT that survived (1) is settled. The citation is real, successful, exempt
        // from staleness, and identity-checked, and the call that performed the action is exactly
        // the evidence the goal asked for — section 4's bar asks a different question ("did it
        // work?" rather than "did it happen?"), so it is waived for this kind only. Reached only
        // when (1) already passed, so an uncited or failed event is still refused.
        if kind == Some(GoalKind::Event) {
            continue;
        }
        if let Some(detail) = claim.disqualification() {
            // **#833**: before §4 refuses it, ask whether the criterion is only WAITING. A pending
            // CI run makes every claim look like the model's assertion — the citation is real and
            // successful, but nothing has concluded, so the bar has nothing to grade. Answering
            // `Waiting` instead of `NotEvidence` is the whole difference between ending the turn with
            // a report that names the run and handing back a correction turn the model cannot act on
            // (a pending run stays pending). Only reached when the disqualification is real, so a
            // criterion that qualifies normally is untouched.
            if waiting {
                if let Some(run) = waiting_for(criterion, calls) {
                    unverified.push(Unverified::Waiting {
                        text: criterion.text.clone(),
                        id: claim.id(),
                        run,
                    });
                    continue;
                }
            }
            // **#1035 (3)**: a goal cited to a text of the model where a successful call of this run
            // PRINTED the value the goal asks for. The citation points at the model's sentence
            // instead of at the output — a wrong PLACE, not a missing proof — so the log is asked for
            // the proof itself before the bar refuses it, as #1006 does for its own arm. The bar is
            // otherwise untouched: a log that does not hold it is refused exactly as today.
            //
            // The SAME finder (1) uses is asked, so there is one rule for "the log holds it" rather
            // than a second, weaker one beside it: whole tokens (`462` is not `14620`), every
            // demanded literal (one missing is a refusal), the freshness boundary (`last_change`, so
            // a value printed BEFORE an edit is stale, #1019's control seen from behind) and a
            // helper's child lines, which are its output.
            if matches!(claim, Evidence::Observation { source, .. } if !source.is_observing())
                && cite_from_log(&criterion.text, calls, last_change).is_ok()
            {
                continue;
            }
            unverified.push(Unverified::NotEvidence {
                text: criterion.text.clone(),
                id: claim.id(),
                detail: format!("the {} cited cannot close the goal: {detail}", claim.kind()),
            });
        }
    }
    // **#803 half 2** — the belt to the deriver filter's braces, and the literal requirement: a
    // turn is never refused on a structurally unprovable criterion. Whatever arm produced the item
    // (a citation that failed, a stale one, the surface pass above), an absence/process criterion is
    // dropped from the refusal so it cannot burn the budget. Done as a FINAL filter rather than at
    // each push site so no arm can reintroduce one, and after the loop so the evidence-bar pass
    // still ran against the full list.
    //
    // Reached in the shipped path only for a criterion the deriver DID cite on one of these shapes,
    // since [`keep_provable`] has already dropped the uncited ones — so a cited one is still graded
    // where it was right, and only its *failure* is forgiven. The turn's answer is what matters:
    // "no subtasks were spawned (the cited call was stale)" is not a fact the model can fix by
    // running anything, so it must not block.
    //
    // **#702 row 4**: the #898 shapes are dropped per criterion inside the loop above, keyed on
    // the criterion's own typed [`CriterionShape`] rather than on its text — the text lookup could
    // not tell two criteria apart when the deriver emitted the same wording twice and typed only
    // one droppable. This final filter retains only the #803 prose rule.
    unverified.retain(|item| !is_self_evident(item.text()));
    // #894 cause 2: and the belt to that filter's braces — a criterion waiting on the operator is
    // never what ends the turn, on any arm that produced it.
    unverified.retain(|item| !depends_on_outside_actor(item.text()));
    unverified
}

/// Whether **every** goal in `criteria` is proved — the `bool` form of [`prove_goal`].
///
/// A task auto-completes when its last open goal flips to met (§4), so this is the predicate that
/// decision reads. Defined in terms of [`prove_goal`] rather than re-deriving anything, so the
/// two can never answer differently.
#[must_use]
pub fn all_goals_proved(criteria: &[DerivedCriterion], calls: &[ToolCall]) -> bool {
    prove_goal(criteria, calls).is_empty()
}

/// **#608: may this goal be marked met against the *task's* acceptance surface?**
///
/// [`prove_goal`] answers "is the cited call real, admissible and current?" — it cannot answer "is
/// it the same situation the task is graded on?", because it is never handed the task. This composes
/// that answer on top, in the file's existing shape: [`check_citations`] is [`prove_goal`]'s first
/// half and this is its last, so there is still exactly one verdict per criterion and no second
/// done-check.
///
/// The two surface rules, both facts about the log rather than opinions:
///
/// 1. **[`acceptance_gap`]** — the criterion is about the end-state the task names, and the call
///    that proves it reached that end-state through a host or principal the task did not name.
/// 2. **[`coherence_gap`]** — the run rewrote a repository's history and never showed the result
///    still resolves.
///
/// Scoped to a run that **made a positive claim** (`criteria` non-empty). A run whose deriver
/// answered "nothing checkable" has nothing to refuse, and inventing a requirement for it would be
/// the over-blocking failure the usability rows forbid.
#[must_use]
pub fn prove_goal_in(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, None, false, false)
}

/// **#833**: [`prove_goal_in`] with a still-going CI run read as WAITING instead of refused.
#[must_use]
pub fn prove_goal_in_waiting(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, None, false, true)
}

/// **#814**: [`prove_goal_in`] with the goal kinds armed.
#[must_use]
pub fn prove_goal_in_kinded(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, None, true, false)
}

/// **#661 (B)**: [`prove_goal_in`] with the reply text, so a reply-form criterion is settled by the
/// reply's own wording instead of being refused for citing no call. Only the `stop_gate_relay` path
/// passes a reply; the off path calls [`prove_goal_in`] and gets today's verdict byte for byte.
#[must_use]
pub fn prove_goal_in_against_reply(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, Some(reply), false, false)
}

/// **#833**: [`prove_goal_in_against_reply`] with a still-going CI run read as WAITING.
#[must_use]
pub fn prove_goal_in_against_reply_waiting(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, Some(reply), false, true)
}

/// **#814 — the shipped #814 entry point**: [`prove_goal_in_against_reply`] with the goal kinds
/// armed. The reply is always in hand on this path because a communicative goal is precisely one the
/// gate settles against the reply.
#[must_use]
pub fn prove_goal_in_kinded_against_reply(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, Some(reply), true, false)
}

/// **#833 — the shipped entry point with the CI arm on**: [`prove_goal_in_kinded_against_reply`] with
/// a still-going CI run read as WAITING. This is what the loop calls when the CI arm is armed, which
/// is the shape #833's defect arrives in.
#[must_use]
pub fn prove_goal_in_kinded_against_reply_waiting(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
    reply: &str,
) -> Vec<Unverified> {
    prove_goal_in_inner(criteria, task, calls, Some(reply), true, true)
}

fn prove_goal_in_inner(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
    reply: Option<&str>,
    kinds: bool,
    waiting: bool,
) -> Vec<Unverified> {
    // **#509 (finding 4)**: the `acceptance_script` source is the model's own classification of
    // what it ran (`parse_claim` reads it out of the reply), so settle the attribution from the
    // run's log BEFORE §4 grades any claim.
    let attributed = downgrade_unattributed_acceptance_scripts(criteria, task, calls);
    let criteria: &[DerivedCriterion] = &attributed;
    let mut unverified = match (reply, kinds, waiting) {
        (Some(reply), true, true) => {
            prove_goal_against_reply_kinded_waiting(criteria, calls, reply)
        }
        (Some(reply), true, false) => prove_goal_against_reply_kinded(criteria, calls, reply),
        (Some(reply), false, true) => prove_goal_against_reply_waiting(criteria, calls, reply),
        (Some(reply), false, false) => prove_goal_against_reply(criteria, calls, reply),
        (None, true, true) => prove_goal_kinded_waiting(criteria, calls),
        (None, true, false) => prove_goal_kinded(criteria, calls),
        (None, false, true) => prove_goal_waiting(criteria, calls),
        (None, false, false) => prove_goal(criteria, calls),
    };
    for criterion in criteria {
        // **#702 row 4**: a producer-typed droppable criterion is dropped on its own shape, not
        // re-added by the surface pass — and never keyed on text, so an ordinary criterion with
        // the same wording is still graded.
        if criterion.shape.is_droppable() {
            continue;
        }
        // Already refused on its citation: one reason per defect, as in `prove_goal`.
        //
        // #833: a WAITING item counts as "already refused" here too, or the surface pass below would
        // re-add the same criterion as `AcceptanceGap` and the report would name one pending run
        // twice.
        let refused = unverified
            .iter()
            .any(|item| item.text() == criterion.text && item.id() == criterion.evidence);
        if refused {
            continue;
        }
        let Some(id) = criterion.evidence else {
            continue;
        };
        let Some(call) = calls.iter().find(|call| call.id == id) else {
            continue;
        };
        if let Some(detail) = acceptance_gap(task, call) {
            unverified.push(Unverified::AcceptanceGap {
                text: criterion.text.clone(),
                id,
                detail,
            });
        }
    }
    // **#803**: the same final filter as [`prove_goal_inner`]'s, and needed HERE because this pass
    // re-adds by criterion: an item the inner filter dropped no longer counts as "already refused"
    // below, so the surface arm would happily put an absence criterion straight back. Kept before
    // the coherence push — that gap is a property of the repository, named by the code rather than
    // derived from the model, so it is always provable and must never be filtered here.
    unverified.retain(|item| !is_self_evident(item.text()));
    // #894 cause 2: and the belt to that filter's braces — a criterion waiting on the operator is
    // never what ends the turn, on any arm that produced it.
    unverified.retain(|item| !depends_on_outside_actor(item.text()));
    // Coherence is a property of the final repository, not of any one criterion, so it is checked
    // once for the whole run — and NOT gated on `criteria`, because a run that rewrote history has
    // a dangling repository whether or not the deriver found anything to check. That gate was the
    // #608 defect in miniature: the code's check switched off when the model's was quiet.
    if let Some(gap) = coherence_gap(calls) {
        unverified.push(gap);
    }
    unverified
}

/// The `bool` form of [`prove_goal_in`], for the same reason [`all_goals_proved`] is [`prove_goal`]'s.
#[must_use]
pub fn all_goals_proved_in(
    criteria: &[DerivedCriterion],
    task: &TaskStatement,
    calls: &[ToolCall],
) -> bool {
    prove_goal_in(criteria, task, calls).is_empty()
}

/// The refusal line for a goal-close that §4 does not allow — the correction instruction the loop
/// hands back, and the sentence the visible report shows.
///
/// Deliberately a *different* wording from [`unverified_reason`]: that one asks the model to check
/// the criterion, which is right when the work was simply not done. Here the work may be "done" in
/// the model's head and the problem is that nothing measured it, so the instruction has to say what
/// would count. It names the four observing sources because the model's next move must be to *run*
/// one of them.
#[must_use]
pub fn prove_goal_refusal(items: &[Unverified]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = items
        .iter()
        .take(UNVERIFIED_SHOWN)
        .map(|item| {
            format!(
                "Cannot mark done — {}: {}.",
                one_line(item.text()),
                item.explain()
            )
        })
        .collect();
    if items.len() > UNVERIFIED_SHOWN {
        lines.push(format!(
            "...and {} more goals are not proved.",
            items.len() - UNVERIFIED_SHOWN
        ));
    }
    lines.push(
        "A goal closes only on a produced artifact, or on an observation by a test runner, the \
         compiler, CI, or an acceptance script. Your own statement that it is done is not evidence. \
         Run the check and show its output, then finish."
            .to_string(),
    );
    lines.join("\n")
}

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

/// **#768**: the explicit `unverified: …` summary a run ends with when its refusal budget is spent.
///
/// [`unverified_reason`] is a *steer*: it asks the model to check the criterion now, which is right
/// while a correction turn remains. Once the budget is gone there is no correction turn, so the
/// same list has to be a **report** — a statement to the operator about what the run could not
/// prove, not an instruction to a model that will never read it again. The issue asks for exactly
/// this ending instead of another wake, so the two wordings are deliberately different strings.
///
/// Empty input renders as the empty string: there is nothing to report, and the caller must not
/// pretend there was.
#[must_use]
pub fn unverified_summary(items: &[Unverified]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = vec![format!(
        "unverified: {} acceptance {} still not proved when the run stopped:",
        items.len(),
        if items.len() == 1 {
            "criterion was"
        } else {
            "criteria were"
        }
    )];
    for item in items.iter().take(UNVERIFIED_SHOWN) {
        lines.push(format!("- {} ({})", one_line(item.text()), item.explain()));
    }
    if items.len() > UNVERIFIED_SHOWN {
        lines.push(format!("- ...and {} more.", items.len() - UNVERIFIED_SHOWN));
    }
    lines.join("\n")
}

// --- #768: ONE goal list per user task, and a budget that belongs to the task ------------------
//
// The measured failure (issue #768, a downstream deployment's `pptp-fix` fleet): a stuck background monitor re-woke the agent
// every one to two minutes, and **every wake was a fresh `run`**. Two per-RUN facts therefore reset
// on every wake —
//
// 1. the criteria side-call, which re-worded the goal list each time ("a sweep artifact … exists" →
//    "… the sweep identifies which conversations" → "a sweep … is produced"), so the model proved a
//    list that no longer existed by the next wake; and
// 2. [`DEFAULT_MAX_REFUSALS`], because the loop's `refusals` counter is a run local, so a budget
//    that is meant to end the run could never be spent — the next wake handed it back whole.
//
// The pair is a livelock: nothing the model does can converge, because both the target and the
// allowance move when the monitor fires.
//
// The fix is one record keyed by the **user task** rather than by the turn:
//
// * the criteria are derived once for a key and reused verbatim until the key changes;
// * the refusal count belongs to the same key;
// * both are cleared only when the key changes — which is exactly "new user input", since the key
//   is a content hash of the run's first non-meta user turn.
//
// A monitor wake re-sends the same transcript, so it cannot change the key. A genuinely new ask
// necessarily does. That is the whole discrimination, and it needs no monitor-specific plumbing:
// the gateway separates "the same task, woken again" from "a new task" for every cause at once.

/// The FNV-1a 64-bit hash of a task statement — the identity of "one user task" (#768).
///
/// A plain content hash on purpose. Tying the ledger to a session id or a turn index would make a
/// wake reset it (a new turn) while a re-asked task kept it (a long session) — the opposite of
/// both requirements. Two prompts with identical text *are* the same task, which is the property
/// the fix rests on.
///
/// FNV-1a rather than `std`'s hasher because the value is written to the debug log as the goal-list
/// identity: a stable, documented, dependency-free hash is what lets two runs' traces be compared.
#[must_use]
pub fn task_key(request: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in request.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The hash of a **derived goal list** — the telemetry the issue asks for, so drift is visible.
///
/// Hashing the texts (not the citations) is deliberate: the complaint was that the *wording*
/// changed between wakes, so the wording is what the operator needs to see settle. Citation ids are
/// run-local and would change for a reason that is not drift, which would make the line noisy and
/// the property untestable.
#[must_use]
pub fn goal_list_hash(criteria: &[DerivedCriterion]) -> u64 {
    let joined = criteria
        .iter()
        .map(|criterion| criterion.text.as_str())
        .collect::<Vec<_>>()
        .join("\u{1f}");
    task_key(&joined)
}

/// **#768**: the persisted verification state of one user task — its goal list and its refusal
/// budget.
///
/// Lives on the [`crate::Agent`] and outlives a run, because the defect is precisely that these two
/// facts were run-scoped and a wake starts a run. Every method here is deliberately cheap and
/// total: the ledger is read on the turn path and must never be able to wedge a run.
#[derive(Debug, Clone, Default)]
pub struct VerifyLedger {
    /// The task this ledger belongs to. `0` is "no task seen yet" only in the sense that no
    /// statement hashes to it in practice — every real key is compared for equality, never for
    /// truthiness.
    task_key: u64,
    /// The derived goal list, once. `None` is a derivation that **failed open** (no deriver armed,
    /// the side-call garbled, the transport unreachable) and `Some(vec![])` is an ANSWER of "nothing
    /// checkable" — two different facts that must not be confused, so [`Self::derived`] says whether
    /// a derivation happened at all and this field says what it returned.
    criteria: Option<Vec<DerivedCriterion>>,
    /// Whether this task's goal list has been derived. Separate from `criteria` exactly because a
    /// failed-open derivation must not be retried on the next wake (asking an unreachable deriver
    /// once per monitor window is the same livelock with a different side-call), and must still
    /// leave `criteria = None` so the regex end-state check keeps its place.
    derived: bool,
    /// How many derivations this task has spent. Should never exceed one per task key; a trace
    /// showing more is the drift the issue is about, arriving through a bug rather than a wake.
    derivations: u32,
    /// Refusals handed back against this task, across every run it spans.
    refusals: u32,
    /// The last unverified list, kept so the budget-spent ending can report what was never proved
    /// even when the refusal happened in an earlier run (#768's "end with an unverified summary").
    unverified: Option<String>,
    /// How many `run`s of this agent have started — the clock that says whether a stored citation
    /// is still meaningful.
    run_seq: u64,
    /// The `run_seq` in which [`Self::criteria`] were derived.
    ///
    /// **This is a soundness guard, not bookkeeping.** A [`DerivedCriterion`]'s `evidence` is the
    /// cited call's **position in the run's own log** ([`ToolCall::id`]), and that log is rebuilt
    /// empty at the top of every run. Reusing a stored citation in a later run would therefore
    /// point at whatever *different* call happens to sit at that position — and
    /// [`prove_goal`]'s lookup is `find(|call| call.id == id)`, so it would find that unrelated call
    /// and could pass a criterion on it. That is a false pass produced by the fix, which is the one
    /// outcome worse than the loop #768 is about.
    ///
    /// The goal list is still reused verbatim (its TEXTS are what must stop drifting). Only the
    /// citations are dropped when the derivation and the check are in different runs, which turns
    /// the hazard into an honest "no call in this run shows it" refusal.
    derived_run: u64,
    /// **#833**: the CI evidence signature the last refusal against this task was built from.
    ///
    /// The same evidence refusing twice is what spent the budget on true results: the model was told
    /// to show CI proof for a run whose output it had already shown, and nothing it could do would
    /// change the answer. When the signature comes back unchanged the turn ends with the gap reported
    /// once instead of taking another correction round. Cleared whenever the evidence really moves,
    /// so a re-run that changes state still refuses normally.
    last_ci_signature: Option<String>,
}

impl VerifyLedger {
    /// Start `key` as the current task, resetting everything **iff** it is a different task.
    ///
    /// Returns `true` when it reset, which is the event worth logging: it is the only thing in the
    /// whole mechanism that can hand the budget back, so a trace in which it fires on every wake is
    /// the bug, visible.
    pub fn begin_task(&mut self, key: u64) -> bool {
        if self.task_key == key {
            return false;
        }
        self.task_key = key;
        self.criteria = None;
        self.derived = false;
        self.derivations = 0;
        self.refusals = 0;
        self.unverified = None;
        true
    }

    /// The current task's key.
    #[must_use]
    pub fn task_key(&self) -> u64 {
        self.task_key
    }

    /// Note that a `run` has started, and return its sequence number.
    ///
    /// Called once at the top of each run, next to [`Self::begin_task`]. The number is what tells
    /// [`Self::cached_criteria`] whether a stored citation is still addressable: a citation is a
    /// position in one run's call log, so only a same-run reuse may keep it (see [`Self::derived_run`]).
    pub fn begin_run(&mut self) -> u64 {
        self.run_seq = self.run_seq.saturating_add(1);
        self.run_seq
    }

    /// The current run's sequence number, for tests and trace lines.
    #[must_use]
    pub fn run_seq(&self) -> u64 {
        self.run_seq
    }

    /// This key's already-derived goal list — `Some(None)` for a derivation that failed open,
    /// `Some(Some(criteria))` for one that answered, and the outer `None` for "derive it".
    ///
    /// The nested shape is what keeps the two facts apart: a failed-open derivation is remembered
    /// (so an unreachable deriver is asked once per task, not once per wake) while still reporting
    /// "no criteria" to the caller, which keeps the regex end-state check's place.
    #[must_use]
    pub fn cached(&self, key: u64) -> Option<Option<Vec<DerivedCriterion>>> {
        if self.task_key != key || !self.derived {
            return None;
        }
        Some(self.criteria.clone())
    }

    /// [`Self::cached`] **with the citations made safe for the current run** — the form the turn
    /// path uses.
    ///
    /// The texts come back exactly as they were derived, which is the whole point of #768. The
    /// `evidence` citation is cleared unless the goal list was derived in this same run, because a
    /// citation is a position in a call log that each run rebuilds from empty; keeping it across a
    /// wake would let [`prove_goal`] match an unrelated call that now sits at that position and
    /// report a pass the work never earned.
    ///
    /// A cleared citation is not a weaker check dressed up as equal — it lands in
    /// [`Unverified::NoEvidence`], the same refusal an undeclared criterion gets, so the model is
    /// asked for a call of its own. That is the conservative direction: it can only refuse more
    /// than the uncached path, never pass more.
    ///
    /// The run is read from [`Self::run_seq`] rather than passed in, so the caller cannot get it
    /// wrong: `begin_run` advanced it at the top of this run, and the comparison is against the run
    /// `store_run` recorded.
    #[must_use]
    pub fn cached_criteria(&self, key: u64) -> Option<Option<Vec<DerivedCriterion>>> {
        let mut criteria = self.cached(key)?;
        if self.derived_run != self.run_seq {
            if let Some(list) = criteria.as_mut() {
                for criterion in list.iter_mut() {
                    // The claim's own `id` is the same run-local position, so it has to go with the
                    // citation: leaving it would let §4's "claim and citation name the same call"
                    // rule compare two stale ids and agree.
                    criterion.claim = None;
                    criterion.evidence = None;
                }
            }
        }
        Some(criteria)
    }

    /// [`Self::cached_criteria`] **only when the list was derived in an earlier run** — the form the
    /// turn path uses, and the reason it is a separate method.
    ///
    /// #768's defect is that every monitor wake is a fresh `run`, so the deriver ran again and a
    /// re-worded list discarded the previous wake's work. Freezing the list **across** runs is the
    /// fix. Freezing it **within** one run is a different thing: #600's bound relies on the deriver
    /// being asked again after a steer, because a citation is a position in a log that has grown, and
    /// serving the mid-run cache keeps the `evidence: None` the first derivation returned.
    ///
    /// #997 (1) does want the within-run re-derivation to stop costing so much, and the measured
    /// refusals of that kind are now answered on the other side: a goal returned uncited is looked
    /// for in the log by [`cite_from_log`] before it is refused, so the re-worded list no longer
    /// makes a proved goal be proved over. That leaves #600's re-ask intact — which a full mid-run
    /// freeze of the text breaks (measured: 5 rows of `done_check_600` go red, the steer fires
    /// twice).
    ///
    /// So: derived in an earlier run → reuse its texts (citations cleared by
    /// [`Self::cached_criteria`]); derived in THIS run → `None`, meaning "derive it", as before.
    #[must_use]
    pub fn cached_criteria_across_runs(&self, key: u64) -> Option<Option<Vec<DerivedCriterion>>> {
        if self.derived_run == self.run_seq {
            return None;
        }
        self.cached_criteria(key)
    }

    /// Record the goal list this task derived in the **current** run, starting `key` if it is new.
    pub fn store_run(&mut self, key: u64, criteria: Option<Vec<DerivedCriterion>>) {
        self.store(key, criteria);
        self.derived_run = self.run_seq;
    }

    /// Record the goal list this task derived, and start `key` if it is a new task.
    pub fn store(&mut self, key: u64, criteria: Option<Vec<DerivedCriterion>>) {
        self.begin_task(key);
        self.derived = true;
        self.derivations = self.derivations.saturating_add(1);
        self.criteria = criteria;
    }

    /// How many times this task's goal list has been derived. One is correct; more is drift.
    #[must_use]
    pub fn derivations(&self) -> u32 {
        self.derivations
    }

    /// Refusals handed back against this task so far — the number the budget is compared against.
    #[must_use]
    pub fn refusals(&self) -> u32 {
        self.refusals
    }

    /// Count one refusal handed back, and return the new total.
    pub fn spend_refusal(&mut self) -> u32 {
        self.refusals = self.refusals.saturating_add(1);
        self.refusals
    }

    /// **#821**: hand the refusal allowance back — a spent budget must never end the job by itself.
    ///
    /// Called when a spent budget is about to settle the run, so the model gets one more full
    /// allowance to finish with rather than the run dying on the counter. The goals and the
    /// citation clock are untouched: this re-arms how many corrections are allowed, not what was
    /// demanded, so nothing the gate learned is lost.
    ///
    /// Re-arming also restores the stop-loop invariant (#647 drops axis C once `refusals > 0`), which
    /// is intended: the fresh allowance is a fresh chance to answer the full task, and it is spent
    /// again from zero, so the loop stays bounded.
    pub fn reset_refusals(&mut self) {
        self.refusals = 0;
    }

    /// **#833**: record this round's CI evidence signature, and say whether it is the SAME one the
    /// last refusal against this task was built from.
    ///
    /// `true` means the evidence has not moved: the model already showed this run, in this state, and
    /// was refused for it — so another correction round would buy the same verdict. The stored value
    /// is replaced either way, so the comparison is always against the previous round and never
    /// against a round from much earlier in the run.
    ///
    /// `None` (a refusal that cites no CI run at all) stores nothing and is never "the same", which
    /// keeps an ordinary refusal refusing as it always did.
    pub fn ci_signature_seen(&mut self, signature: Option<String>) -> bool {
        let Some(signature) = signature else {
            return false;
        };
        let seen = self.last_ci_signature.as_deref() == Some(signature.as_str());
        self.last_ci_signature = Some(signature);
        seen
    }

    /// The signature the last refusal was built from, for tests and trace lines.
    #[must_use]
    pub fn ci_signature(&self) -> Option<&str> {
        self.last_ci_signature.as_deref()
    }

    /// Remember the unverified list from a refusal, so the ending can report it.
    pub fn record_unverified(&mut self, items: &[Unverified]) {
        let summary = unverified_summary(items);
        if !summary.is_empty() {
            self.unverified = Some(summary);
        }
    }

    /// The summary the budget-spent ending reports, if a refusal left one.
    #[must_use]
    pub fn unverified_summary(&self) -> Option<String> {
        self.unverified.clone()
    }

    /// **#821**: the TEXT of every goal still open, for the execution-evidence check.
    ///
    /// The check needs the goal wording to know a not-found answer is a *proof* (an absence goal)
    /// rather than a failure, and it reads the whole goal list here — both the text and the citation
    /// — not just the unproved half, so its answer does not depend on whether a refusal happened to
    /// record anything. Empty when nothing was derived, which keeps the check's old behaviour.
    #[must_use]
    pub fn goal_texts(&self) -> Vec<String> {
        self.criteria
            .as_ref()
            .map(|criteria| criteria.iter().map(|c| c.text.clone()).collect())
            .unwrap_or_default()
    }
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
                "(A) verification (#600): a tool result in this run was an ERROR (from `{tool}`) \
                 and nothing later repaired it, so the run's own output does not show the task \
                 working. Runtime errors that are still visible in the output mean the task is not \
                 done. Resolve it and show a successful result before concluding."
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
        .filter(|call| {
            // **#956 (3)**: commands a HELPER ran are commands that ran. A spawn's entry is named
            // `Agent` and is not a command tool, so the count saw none of them and refused with
            // "only 1 real command(s)" while the helpers' commands were right there in the row. A
            // call carrying child lines stands for at least the one successful call that printed
            // them — the lines exist only because something ran and answered.
            !call.child_lines.is_empty()
                || call.wrote
                || COMMAND_TOOLS.iter().any(|tool| tool == &call.name)
        })
        .count()
}

/// #731 (A): what a turn is **for**, decided by code from the turn's own evidence.
///
/// The #600 execution-evidence checks are written against a *completion claim*: they answer "is
/// this claim backed by more than a single action?". A **maintenance** turn — a lane resume-refresh,
/// a bookkeeping write — makes no completion claim at all, so the `>1 real action` bar is the wrong
/// question for it and refusing it is a false block. Observed on UAT: every fleet lane is non-Bash,
/// so a `--permission-mode`-style read-only worker doing one `Write` was refused on every turn.
///
/// **Never set by the model.** A model that could declare its own turn to be maintenance would be
/// able to opt out of the gate by asserting it, which is exactly the self-declaration #600 exists to
/// stop. The intent is therefore derived here, from what the turn actually *did*:
/// [`turn_intent`] reads the call log and the operator's declared maintenance paths, and nothing
/// else. A `Task` turn behaves exactly as it does today.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TurnIntent {
    /// The turn may claim a task is complete, so the full evidence bar applies. The default.
    #[default]
    Task,
    /// A bookkeeping/resume turn: it may not claim a task done, and the `>1 real action` check does
    /// not apply. The judge and the remaining checks still do — this exempts one check, not the gate.
    Maintenance,
}

/// The path a `Write`/`Edit`-shaped call targets, read from its own argument JSON.
///
/// `None` for anything without a `file_path` — a `Bash` command, a non-JSON input, a call whose
/// input was capped before the path. A `None` here means the call cannot be shown to write into a
/// declared maintenance path, so it counts as task work ([`turn_intent`] falls back to `Task`).
fn written_path(call: &ToolCall) -> Option<String> {
    let input: Value = serde_json::from_str(&call.input).ok()?;
    input
        .get("file_path")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Does `path` fall inside a declared maintenance path `declared`? An exact match, or a path
/// beneath it when the declaration names a directory.
fn under_declared_path(path: &str, declared: &str) -> bool {
    let declared = declared.trim_end_matches('/');
    path == declared || path.starts_with(&format!("{declared}/"))
}

/// #731 (A): decide the turn's [`TurnIntent`] **from evidence**.
///
/// A turn is `Maintenance` only when **all** of these hold, because each one is what separates a
/// bookkeeping write from a task that happens to touch one file:
///
/// 1. the operator declared at least one maintenance path ([`VerificationSettings::maintenance_paths`]);
/// 2. the turn made **exactly one** state-changing call — two effects are work, not housekeeping;
/// 3. that call is **not** a command ([`COMMAND_TOOLS`]) — a `Bash` ran something, and running
///    something is the work this gate is about;
/// 4. the call writes into a declared path.
///
/// Anything else — including every turn on a run that declared no paths — is [`TurnIntent::Task`],
/// so the #600 protection is unchanged unless an operator has explicitly named the paths their
/// driver uses for bookkeeping. Failing closed in that direction is deliberate: a wrongly-exempted
/// task turn loses the check entirely, while a wrongly-refused maintenance turn costs one retry.
#[must_use]
pub fn turn_intent(settings: &VerificationSettings, calls: &[ToolCall]) -> TurnIntent {
    if settings.maintenance_paths.is_empty() {
        return TurnIntent::Task;
    }
    let mut wrote = calls.iter().filter(|call| call.wrote);
    let Some(only) = wrote.next() else {
        return TurnIntent::Task;
    };
    if wrote.next().is_some() {
        return TurnIntent::Task;
    }
    if COMMAND_TOOLS.iter().any(|tool| tool == &only.name) {
        return TurnIntent::Task;
    }
    let Some(path) = written_path(only) else {
        return TurnIntent::Task;
    };
    if settings
        .maintenance_paths
        .iter()
        .any(|declared| under_declared_path(&path, declared))
    {
        TurnIntent::Maintenance
    } else {
        TurnIntent::Task
    }
}

/// **The four code-counted execution-evidence checks**, in the note's order.
///
/// `calls` must be the **whole run's** call log. **#813: it is not** — the loop's `used` slice is
/// fresh every turn, so it is the *turn's* log. The run-wide half arrives as `earlier`
/// ([`previous_turn_real_actions`]) and check (4) adds the two; a caller that passes `0` gets the
/// old turn-scoped behaviour, which under-counts and so refuses more — the safe direction.
///
/// Returns the FIRST failing check as a [`StopVerdict`] on axis (A), reusing the existing one
/// correction-turn machinery and its score-0.0 "a fact, not a probability" end. `None` means every
/// check passed and the caller may go on to derive the request's own criteria.
///
/// #731 (A): `intent` exempts exactly **one** check, (4) `too_few_commands`. A maintenance turn's
/// single write is its whole job, so "more than one real action" is the wrong bar — that is the
/// whole defect. Checks (1)–(3) still apply, and deliberately so: they are what catches a
/// bookkeeping write that **failed** or whose reply was **discarded and never ran**. A resume
/// refresh that silently did not land is the one lie a lane cannot recover from, so exempting those
/// would trade a false block for a false pass. The issue's sketch returned `None` for the whole
/// function; this keeps the three checks that protect the write itself.
///
/// **#821**: `goals` is what check (1) reads to tell a proof from a failure. The operator's run ended
/// on "the last tool result was an ERROR" where the error *was* the proof ("no schedule 's1' — the
/// store is empty", after the done-check asked for the removal to be shown again). A not-found error
/// is the answer an absence goal wants, so it may not refuse the claim. An empty `goals` slice keeps
/// the old behaviour exactly.
///
/// **#956b**: the run's own `ask` is the second such fact, and it excuses (4) only. The measured
/// defect is the mirror of #821: a graph-subtask helper whose row read "Job 1: run python3 -c
/// 'print(6*7)' and report output" ran exactly that one command and, having succeeded, was still
/// refused — twice — with "only 1 real command(s) have executed in this whole run". No run-wide
/// counter can fix it: the lead had run nothing, so the count was 1 and honest. The number was never
/// the question. A row that NAMES the one command it wants has already answered it — that command
/// **is** the whole job, and having run it and succeeded the helper is done — so (4) is excused when
/// the ask names the command that actually ran and that command did not fail, decided by
/// [`ask_named_the_command_that_ran`] from the log and the ask's own words, never by a flag or a
/// tool name, exactly as [`proves_an_absence`] decides its excuse. Narrow both ways: the `<= 1` bar
/// and checks (1)-(3) are untouched, an ask naming a *different* command still refuses, and a helper
/// that ran nothing has no command to match.
#[must_use]
pub fn execution_evidence(
    calls: &[ToolCall],
    previous: PreviousTurn,
    intent: TurnIntent,
    earlier: usize,
    goals: &[String],
    ask: &str,
) -> Option<StopVerdict> {
    // #821: ONE fact, read once, for the two checks it excuses. A not-found error on an absence
    // goal is not a fault to fix and not "too little evidence" — it IS the evidence: the run asked
    // for the thing and was told it is not there, which is precisely the end-state the goal names.
    // So it excuses check (1) (the error is the answer) AND check (4) (the one command that
    // produced it is the check the task wanted), and nothing else changes.
    let proved_by_absence = proves_an_absence(calls, goals);
    // #956b: ONE fact again, read once and used for check (4) only. The row asked for exactly the
    // command that ran and it worked, so the single action IS the evidence the row wanted and the
    // count cannot be "too few" of anything.
    let ask_is_evidence = ask_named_the_command_that_ran(calls, ask);
    // #997 (A): ONE fact again, for check (4) only, and the narrow one the issue asks for. A POOL
    // row that orders no change is served by one successful command whose output stands here — its
    // title is the lead's, it need not repeat the command, and whether the output answers the row is
    // the goal check's question, not the count's. An engineering row (asks_for_change) keeps the bar.
    let row_served = pool_row_served_by_its_own_output(calls, ask);
    let refusal = terminal_error(calls, goals)
        .or_else(|| parse_error_no_command(previous))
        .or_else(|| discarded_commands(previous))
        .or_else(|| {
            // (4) is a completion-claim bar; a maintenance turn makes no completion claim, and a
            // helper whose own ask named the command it ran has already met the bar.
            if intent == TurnIntent::Maintenance
                || proved_by_absence
                || ask_is_evidence
                || row_served
            {
                None
            } else {
                too_few_commands(calls, earlier)
            }
        })?;
    Some(StopVerdict {
        axis: AXIS_VERIFICATION,
        reason: refusal.reason(),
        // A fact about the log, not a judge probability. `0.0` reuses the confident-failure end
        // rather than inventing a fourth kind of verdict.
        score: 0.0,
    })
}

/// **#821**: did the run's last call PROVE an absence goal?
///
/// True only when all three hold: the last call failed, some open goal is an ABSENCE claim, and the
/// failure says not-found. The run asked for the thing and was told it is not there — which is the
/// end-state the goal names, so the error is the answer rather than a fault.
///
/// Deliberately narrow. A not-found failure against a STATE goal ("the file contains X") proves
/// nothing, and is still refused by both checks.
fn proves_an_absence(calls: &[ToolCall], goals: &[String]) -> bool {
    let Some(last) = calls.last() else {
        return false;
    };
    last.failed
        && is_not_found(&last.excerpt)
        && goals
            .iter()
            .any(|goal| goal_kind(goal) == GoalKind::Absence)
}

/// The `command` a shell call actually ran, read from its own argument JSON.
///
/// `None` for a non-shell call, a non-JSON input, or an input whose command was capped away — the
/// narrow read [`written_path`] already does for a write's target, and `None` simply means "this call
/// can never match an ask".
fn ran_command(call: &ToolCall) -> Option<String> {
    if !COMMAND_TOOLS.iter().any(|tool| tool == &call.name) {
        return None;
    }
    let input: Value = serde_json::from_str(&call.input).ok()?;
    let command = input.get("command").and_then(Value::as_str)?.trim();
    (!command.is_empty()).then(|| command.to_string())
}

/// #1132: did this command RUN `path` — itself, and not something that only mentions it?
///
/// The question is "what counts as a run", not "which readers are there", so the answer is built the
/// other way round. Recognised starters hand over to the command after them (`bash ./a.sh`,
/// `timeout 5 ./a.sh`); a path that is a member's own first word IS the run; everything else is not
/// one — `cat`, `chmod +x`, `cp`, `rm`, `git add`, `echo`, `sed -i` all merely mention it.
///
/// Only what is KNOWN to have run can prove a run. The call ended well, so every `&&` member ran,
/// while past a `;`, a `||` or a pipe only the first member is certain, and nothing after a
/// backgrounding `&` is.
///
/// ONE function for the lead's own call and for a helper's (#1132 review): the fact is the same
/// either way, so a lead running `bash -n ./a.sh` and a helper doing it are refused alike.
#[must_use]
fn runs_path(command: &str, literal: &str) -> bool {
    /// Shells and interpreters whose own switches decide whether anything really runs.
    const SHELLS: [&str; 6] = ["bash", "sh", "zsh", "dash", "python3", "python"];
    /// Words that hand over to whatever follows them.
    const STARTERS: [&str; 14] = [
        "bash", "sh", "zsh", "dash", "python3", "python", "node", "perl", "ruby", "env", "time",
        "nohup", "nice", "timeout",
    ];
    /// Switches that mean "read or parse it, do not run it".
    const NOT_RUN: [&str; 3] = ["-n", "-c", "-m"];
    let lowered = collapsed(command).to_ascii_lowercase();
    let needle = collapsed(literal).to_ascii_lowercase();
    if needle.is_empty() || backgrounds_anything(&lowered) {
        return false;
    }
    // The members that certainly ran: up to the first `;`, `||` or pipe, then every `&&` member of
    // what is left. A later member of `a ; b` is not known, and `false || ./a.sh` proved nothing.
    let certain = [";", "||", "|"]
        .iter()
        .filter_map(|separator| lowered.find(separator))
        .min()
        .unwrap_or(lowered.len());
    lowered[..certain]
        .split("&&")
        .any(|member| member_runs(member, &needle, &STARTERS, &SHELLS, &NOT_RUN))
}

/// One command word without the quotes a shell would strip from it.
fn unquote_word(word: &str) -> &str {
    word.trim_matches(|c: char| c == '"' || c == '\'')
}

/// Does `member` run `needle` — as its own first word, or after nothing but starters and switches?
fn member_runs(
    member: &str,
    needle: &str,
    starters: &[&str],
    shells: &[&str],
    not_run: &[&str],
) -> bool {
    let mut words = member.split_whitespace().map(unquote_word);
    let Some(first) = words.next() else {
        return false;
    };
    if first == needle {
        return true;
    }
    if !starters.contains(&first) {
        return false;
    }
    let shell = shells.contains(&first);
    for word in words {
        // Another starter (`env time ./a.sh`), an assignment (`env A=b ./a.sh`) and a switch all
        // sit between the starter and its target. `-n`/`-c`/`-m` behind a shell say it never ran.
        if word.is_empty() || starters.contains(&word) {
            continue;
        }
        if word.starts_with('-') {
            if shell && not_run.contains(&word) {
                return false;
            }
            continue;
        }
        if word.contains('=') || word.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        return word == needle;
    }
    false
}

/// Is anything here sent to the background — a lone `&`, and not `&&` nor a `2>&1` redirect?
fn backgrounds_anything(command: &str) -> bool {
    let bytes = command.as_bytes();
    bytes.iter().enumerate().any(|(at, byte)| {
        *byte == b'&'
            && bytes.get(at + 1) != Some(&b'&')
            && bytes.get(at + 1) != Some(&b'>')
            && at.checked_sub(1).and_then(|was| bytes.get(was)) != Some(&b'&')
            && at.checked_sub(1).and_then(|was| bytes.get(was)) != Some(&b'>')
    })
}

/// **#1039**: the readable part of a shell call's command when the argument JSON no longer parses,
/// because [`ToolCall::with_input`] keeps only the first 400 characters of it. Reads the text after
/// `"command":"` up to the cut and unescapes it, so a long `cat <<EOF` note is still recognised as a
/// note rather than taken for a clean run of its own text. `None` when nothing readable stands there.
fn cut_command(input: &str) -> Option<String> {
    let rest = input.split_once("\"command\":")?.1.trim_start();
    let mut command = String::new();
    let mut chars = rest.strip_prefix('"')?.chars();
    while let Some(character) = chars.next() {
        match character {
            '\\' => match chars.next() {
                Some('n') => command.push('\n'),
                Some('t') => command.push('\t'),
                Some(other) => command.push(other),
                None => break,
            },
            '"' => break,
            other => command.push(other),
        }
    }
    let command = command.trim().to_string();
    (!command.is_empty()).then_some(command)
}

/// Whitespace-collapsed text, so a row that wraps a long command over two lines still matches the
/// one line the shell actually ran.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// **#997 (2)**: find the call whose own output holds the goal's demanded literal, so an uncited goal
/// is refused only after the code has looked.
///
/// The deriver cites a call when it recognises one, and when it does not the old code went straight
/// to "Not verified yet: …" — even with the call and its literal both sitting in the log (run 8: the
/// goal named `prints 462`, the call printing 462 was there, and the goal was still refused).
///
/// Deliberately narrow, so it can only turn a refusal into the check the citation would have got:
///
/// * **A literal is required** ([`demanded_literal`] — a quoted span, a "the word X" demand, an
///   all-caps token). A goal with nothing literal in it is not answerable this way, and guessing
///   from its common words would match almost any call.
/// * **Only a SUCCESSFUL, FRESH call.** A failed call proves nothing, and one older than the run's
///   last state-changing call may have been invalidated — the same two bars the citation arm applies
///   below, so the found id falls through those checks rather than bypassing them.
/// * **Latest first**, so a re-run of the same command is the one cited, not the first attempt.
///
/// A prose-only goal therefore keeps its refusal, and the found call can still be refused below for
/// being stale or failed: this finds citations, never passes.
///
/// **Search OUTPUT, not input** (#997 review). Name + input alone took `echo 462`, `grep -c 462 f`
/// and any python line with the number in it for a proof; the input only says what was ASKED. So the
/// search reads what the call PRINTED — its excerpt and the lines of a helper child — and the input is
/// consulted in exactly one case: when the literal IS the command itself (`Job 1's Bash command
/// python3 -c '…' ran`), where the command is the demanded fact.
///
/// **Nothing that only prints its own text** ([`crate::claims::prints_its_own_text`]) — `echo "3
/// passed"` was never run, it is a note spelled into the call.
///
/// **Every literal, not the first** (#997 review). A goal naming two values ("prints 462 … 663") needs
/// both, each in some fresh successful output of its own; one missing refuses, and the refusal names
/// the one that was not found so the steer says what to show.
///
/// `Err(None)` is "nothing to search for" (no literal at all); `Err(Some(missing))` is "searched and
/// this literal is nowhere in the output".
#[allow(clippy::result_large_err)]
fn cite_from_log(
    text: &str,
    calls: &[ToolCall],
    last_change: Option<usize>,
) -> Result<usize, Option<String>> {
    let wanted: Vec<String> = demanded_literals(text)
        .iter()
        .map(|literal| collapsed(literal).to_ascii_lowercase())
        .filter(|literal| !literal.is_empty())
        .collect();
    if wanted.is_empty() {
        return Err(None);
    }
    let fresh =
        |call: &&ToolCall| !call.failed && last_change.is_none_or(|boundary| call.id >= boundary);
    // A literal that names the COMMAND itself is proved by the call having run it; every other
    // literal ("462", "hello.html") must be in the OUTPUT. That is the operator's line: the input
    // may match only where the input is the demanded fact.
    //
    // #1132: a PATH is a command literal too. `./a.sh` is all alphanumerics, `.` and `_`, so
    // `command_shaped` called it an output word — and then the helper's own brief ("run ./a.sh and
    // report") proved it in prose whatever had run, which is a false green. A path is proved by a
    // run or not at all, and by ONE rule whether the lead or a pool made the run.
    let command_like = command_shaped;
    let mut cited: Option<usize> = None;
    let mut missing: Option<String> = None;
    for literal in &wanted {
        let hit = calls
            .iter()
            .rev()
            .filter(fresh)
            .find(|call| {
                if path_shaped(literal) {
                    // The lead's own run, or the one a pooled row made — those arrive as
                    // `child_commands` (#1101) and the lead has no call of its own for a run the pool
                    // made. `fresh` has already excluded a failed row. A path is answered by a RUN or
                    // not at all: falling through would read the helper's brief, which names the
                    // script whether or not anything executed it.
                    let lead_ran = ran_command(call).is_some_and(|ran| runs_path(&ran, literal));
                    return lead_ran
                        || call
                            .child_commands
                            .iter()
                            .any(|ran| runs_path(ran, literal));
                }
                if command_like(literal) {
                    if let Some(ran) = ran_command(call) {
                        if collapsed(&ran).to_ascii_lowercase().contains(literal) {
                            return true;
                        }
                    }
                }
                // A helper's own lines ARE its output, so they are read instead of its brief — the
                // brief names the command whether or not anything ran.
                let printed = if call.child_lines.is_empty() {
                    // **#1039**: a shell call whose command cannot be read is NOT taken for a clean
                    // print. `with_input` cuts at 400 characters, so the argument JSON of a long
                    // `cat <<EOF` note no longer parses and the note counted as a proof of its own
                    // text. Judge the readable part instead — and nothing readable means no proof.
                    if COMMAND_TOOLS.iter().any(|tool| tool == &call.name) {
                        match ran_command(call).or_else(|| cut_command(&call.input)) {
                            Some(command) => !crate::claims::prints_its_own_text(&command),
                            None => false,
                        }
                    } else {
                        ran_command(call)
                            .is_none_or(|command| !crate::claims::prints_its_own_text(&command))
                    }
                } else {
                    true
                };
                if !printed {
                    return false;
                }
                let mut output = collapsed(&call.excerpt).to_ascii_lowercase();
                for line in &call.child_lines {
                    output.push('\n');
                    output.push_str(&collapsed(line).to_ascii_lowercase());
                }
                holds_whole_token(&output, literal)
            })
            .map(|call| call.id);
        match hit {
            Some(id) => cited = Some(cited.map_or(id, |seen: usize| seen.max(id))),
            None => {
                if missing.is_none() {
                    missing = Some(literal.clone());
                }
            }
        }
    }
    match cited {
        Some(id) if missing.is_none() => Ok(id),
        // **#1006 (2)**: the missing literal is named only where the goal holds SEVERAL and some
        // were found — with one literal the goal already says what is missing, and naming it twice
        // is noise. The criterion's own text stays as it is either way; the name rides the reason.
        _ if wanted.len() >= 2 => Err(missing),
        _ => Err(None),
    }
}

/// Does `haystack` (lowercased, whitespace-collapsed) hold `needle` as WHOLE tokens?
///
/// **#997 review**: a substring hit is not a proof — `462` is not held by `14620`, nor by `4.462`,
/// where the number is one digit run inside another. A hit counts only where the characters on both
/// sides are outside the token; `.` is a token character too, so a decimal does not split a number.
fn holds_whole_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let wordish = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.';
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(needle) {
        let at = from + offset;
        let end = at + needle.len();
        let before_ok = haystack[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !wordish(c));
        let after_ok = haystack[end..].chars().next().is_none_or(|c| !wordish(c));
        if before_ok && after_ok {
            return true;
        }
        from = at + haystack[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// **#956b**: did the run's own ask name the command that actually ran, and did it succeed?
///
/// True only when all three hold: the ask names a command ([`ran_command`]) verbatim, that command
/// ran as a shell call, and it did not fail. The row asked for the thing and the log shows the thing
/// working — the end-state the ask names — so the one action IS the evidence that row wanted, and
/// "too few commands" is the wrong bar for it.
///
/// Deliberately narrow in the two directions a wrong answer would hurt:
///
/// - **It must be a command**, not any word the ask happens to hold. A row saying "report the
///   contents of `Cargo.toml`" names a path, and the run's single `Read` is not a command — check
///   (4)'s own research exemption already covers that, and widening here would excuse `Edit`s no row
///   asked for.
/// - **The command must have SUCCEEDED.** A row asking for a command the run tried and failed is not
///   done, and the count is not why.
///
/// A row naming two commands is not excused by running one of them: what ran is the only thing
/// compared, and both run means two actions, which clears (4) on its own.
///
/// **#974 review** — the first cut asked `ask.contains(command)`, and that was wrong in two ways a
/// row can actually take, so the rule is now stated and checked rather than left to `contains`:
///
/// - **The command must stand as a WHOLE** ([`stands_whole`]). Substring matching found the `ls`
///   inside `tools` and the `cat` inside `concat`, and took a hit for the command.
/// - **The ask must name no SECOND command left unrun.** Otherwise "run A and run B, report both"
///   is excused by A alone. Seen by code: every backquoted span that is command-like must have run,
///   and a command followed by `and`/`then` and then run/execute means another one was asked for.
///   Where a span is ambiguous it is treated as a command, because the doubt is resolved towards
///   no excuse.
fn ask_named_the_command_that_ran(calls: &[ToolCall], ask: &str) -> bool {
    let ask = collapsed(own_row(ask));
    if ask.is_empty() {
        return false;
    }
    calls.iter().any(|call| {
        if call.failed {
            return false;
        }
        let Some(command) = ran_command(call) else {
            return false;
        };
        let command = collapsed(&command);
        if command.is_empty() || !stands_whole(&ask, &command) {
            return false;
        }
        !names_an_unrun_command(&ask, &command, calls)
    })
}

/// Whether `command` stands in `ask` on its own boundaries, so a substring does not count.
///
/// A boundary is the start or the end of the ask, or a char that can neither continue nor prefix a
/// command word: quotes and backticks obviously, but also `-`, `_`, `.` and `/` are NOT boundaries,
/// so `ls` misses inside `tools` and `cat` misses inside `concat`.
fn stands_whole(ask: &str, command: &str) -> bool {
    ask.match_indices(command).any(|(index, _)| {
        let before_ok = ask[..index]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')));
        let after_ok = ask[index + command.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')));
        before_ok && after_ok
    })
}

/// The sentences `graph_workers::prompt_for` puts AFTER the row, either of which ends it.
///
/// Both are harness text, never work: the first closes a single-row brief, the second the sibling
/// block, and the derived-observations block behind them belongs to another child.
const ROW_CLOSERS: &[&str] = &[
    "It is the only row:",
    "Everything outside this row belongs to another helper.",
];

/// **#956b**: the child's OWN row, cut from the brief behind [`ROW_MARKER`].
///
/// The ask handed to [`ask_named_the_command_that_ran`] is the helper's whole first user turn: its
/// row, the operator request quoted above it, and the sibling rows. Measured on the two-jobs smoke
/// run — a helper whose row was "Job 2: run Bash `…print(13*17*3)` and report output", which ran
/// exactly that once and succeeded, was refused twice with "only 1 real command(s) have executed in
/// this whole run". Its count was honestly 1 and the row named the command it ran; the refusal came
/// from [`names_an_unrun_command`], which read every backquoted span in the *whole* turn and found
/// the SIBLING row's command (`…print(6*7*11)`), which this child was told not to run.
///
/// So the excuse is asked about the row alone — and the row alone means the text up to the brief's
/// NEXT block, because two more of them carry commands the child does not own:
/// [`ROW_CLOSERS`] is the "only row" / "everything outside" sentence, and the derived-observations
/// block behind it is ANOTHER child's report (bracketed as untrusted, and it quotes tool output).
///
/// A lead's turn carries no marker and is read whole, exactly as before; so is a row naming no
/// command, which keeps the old bar.
fn own_row(ask: &str) -> &str {
    let Some(at) = ask.rfind(ROW_MARKER) else {
        return ask;
    };
    let row = &ask[at + ROW_MARKER.len()..];
    match ROW_CLOSERS
        .iter()
        .filter_map(|closer| row.find(closer))
        .min()
    {
        Some(end) => &row[..end],
        None => row,
    }
}

/// Whether the ask names a command that did NOT run, which voids the excuse even though the one
/// command it did run was named correctly.
///
/// Backquoted spans are read as commands one by one. A span that is plainly a path (`Cargo.toml`,
/// `run.log`, `a/b.rs` — a dot with no space, or a slash) is skipped; anything else is a command and
/// must match something the run actually ran. Without backquotes the fallback is positional: after
/// the named command, an `and`/`then` that is followed by run/execute names another command the ask
/// expects, so one run is not the job.
fn names_an_unrun_command(ask: &str, command: &str, calls: &[ToolCall]) -> bool {
    let spans: Vec<&str> = ask.split('`').skip(1).step_by(2).collect();
    if !spans.is_empty() {
        let ran: Vec<String> = calls
            .iter()
            .filter(|call| !call.failed)
            .filter_map(ran_command)
            .map(|ran| collapsed(&ran))
            .collect();
        return spans.iter().filter(|span| !is_a_path(span)).any(|span| {
            let span = collapsed(span);
            !span.is_empty() && !ran.iter().any(|ran| ran == &span)
        });
    }
    // No backquotes: look only at the rest of the command's own clause.
    let Some((index, _)) = ask.match_indices(command).next() else {
        return false;
    };
    let rest = &ask[index + command.len()..];
    let clause = rest.split(['.', ',', ';', '\n']).next().unwrap_or(rest);
    let words: Vec<&str> = clause.split_whitespace().collect();
    words.iter().enumerate().any(|(at, word)| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        matches!(word, "and" | "then")
            && words[at + 1..].iter().take(4).any(|next| {
                next.to_ascii_lowercase().starts_with("run")
                    || next.to_ascii_lowercase().starts_with("execut")
                    || next.to_ascii_lowercase().starts_with("relaunch")
            })
    })
}

/// **#997 (A)**: the words a row uses when it orders a CHANGE, so its one row is not enough.
///
/// A reading row is served the moment its command ran and its output stands in the report: the
/// goal check then says whether the output answers the row. An engineering row is not — one
/// successful command never shows that an `Edit` landed, so it keeps the `<= 1` bar.
const ROW_CHANGE_MARKERS: &[&str] = &[
    "write", "create", "add", "edit", "fix", "change", "update", "delete", "remove", "move",
    "rename", "install", "commit", "push", "revert", "replace", "patch", "chmod", "bump",
];

/// Does the row order a change to something?
///
/// Read from the row's own words, case-blind, because the deriver's `SubtaskKind` is not in hand
/// here. A row that names no change word is treated as reading — the goal check is what then
/// decides whether its output served it, so the doubt is resolved towards the check that can
/// actually answer, not towards another refusal.
fn row_asks_for_change(row: &str) -> bool {
    let lower = row.to_ascii_lowercase();
    ROW_CHANGE_MARKERS.iter().any(|needle| {
        // Whole words, so `address` is not an `add` and `last updated` is not an `update` (#997
        // review). The endings `s`/`es`/`ed`/`ing` still count, since a row writes "edits",
        // "updated", "renaming" as often as the bare word. Missing a match is the safe direction:
        // the row then reads as a reading row and keeps the goal check as its proof.
        let mut from = 0;
        while let Some(offset) = lower[from..].find(needle) {
            let at = from + offset;
            let end = at + needle.len();
            let before_ok = lower[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
            let tail = lower[end..].trim_start_matches(['s', 'e', 'd', 'i', 'n', 'g']);
            let after_ok = !lower[end..].starts_with(|c: char| c.is_alphanumeric())
                || tail.len() < lower[end..].len();
            if before_ok && after_ok {
                return true;
            }
            from = at + needle.chars().next().map_or(1, char::len_utf8);
        }
        false
    })
}

/// **#997 (A)**: is this pool row SERVED — one successful command whose output stands in the report?
///
/// Runs 3, 8 and 10 of the measure were refused at the helper with "only 1 real command(s) have
/// executed" although the helper had run its row's one command and its output was in the report.
/// The row's text was the lead's own title for it ("Job 1: run Bash python3 sleep(5) print(...)"),
/// which does not repeat the command word for word, so [`ask_named_the_command_that_ran`] could not
/// fire. The number was never the question for a row that only reads: whether the row is served is
/// what the goal check answers, and the goal check needs a command that ran and answered.
///
/// Narrow on purpose: only a POOL row (the marker is in the ask), only when the row orders no
/// change, and only on a call that did not fail, was not refused, IS a command, and left a
/// non-empty output — a helper's own lines count as output too, since they exist only because a
/// command of its own answered.
fn pool_row_served_by_its_own_output(calls: &[ToolCall], ask: &str) -> bool {
    if !ask.contains(ROW_MARKER) {
        return false;
    }
    let row = collapsed(own_row(ask));
    if row.is_empty() || row_asks_for_change(&row) {
        return false;
    }
    calls.iter().any(|call| {
        !call.failed
            && !call.refused
            && ran_command(call).is_some()
            && (!call.excerpt.trim().is_empty() || !call.child_lines.is_empty())
    })
}

/// Whether a backquoted span is a file path rather than a command: a slash anywhere, or a dot with
/// no space in it (`run.log`, `Cargo.toml`). Both are things a row names to read or report.
fn is_a_path(span: &str) -> bool {
    let span = span.trim();
    span.contains('/') || (span.contains('.') && !span.contains(char::is_whitespace))
}

/// (1) A terminal error is visible in the last output.
///
/// Reads the **last call the run made** rather than the last one that happened to succeed: a run
/// that failed last and then stopped talking is exactly the shape this catches, and skipping back
/// to an earlier success would excuse it.
///
/// **#821**: unless the last error is a *proof* — see [`proves_an_absence`].
///
/// **#722 (3b)**: a state-changing call that FAILED is not excused by a later call that changed
/// nothing. The defect was a `Write` refused with `Read-only file system` followed by a harmless
/// `Read` and a reply that still said done: check (1) looked only at the last call, so the trailing
/// read hid the failure and the claim went out unrefused. Only a LATER state-changing call that
/// SUCCEEDED repairs a failed write, and that is not this arm — the last state-changing call then
/// succeeds and this returns `None`.
fn terminal_error(calls: &[ToolCall], goals: &[String]) -> Option<EvidenceRefusal> {
    if proves_an_absence(calls, goals) {
        return None;
    }
    let last = calls.last()?;
    // (d) **#956**: a call the harness REFUSED before it ran (the read budget, a guard) is no error
    // of the work — nobody asked and nothing answered. 120 of the 137 failures behind the artifact
    // refusals in the three-day sample were exactly this.
    if last.failed && !last.refused {
        return Some(EvidenceRefusal::TerminalError {
            tool: last.name.clone(),
        });
    }
    // (d), second half: the same command (whitespace aside) succeeding LATER in the run has repaired
    // the error, so the earlier failure is spent. A refused write with nothing after it still blocks
    // — the state change really did not happen.
    calls
        .iter()
        .enumerate()
        .rev()
        .find(|(_, call)| call.wrote)
        // **#956 (d)**: a REFUSED call never ran, so its failure is no error of the work and there is
        // nothing to repair — verified on run 6's log, where all nine errors behind three axis-A
        // refusals were `failure=guard-refused` calls a shim stopped inside a helper, and the same
        // refused text kept coming back through this arm. "Read-only file system" is NOT one of these
        // (it is not a refusal tag), so #722 still blocks on it.
        .filter(|(at, call)| call.failed && !call.refused && !repaired_later(calls, *at))
        .map(|(_, call)| EvidenceRefusal::TerminalError {
            tool: call.name.clone(),
        })
}

/// (d) **#956**: did a LATER call run the same command (whitespace aside) and succeed?
///
/// Same-command only, deliberately: a different command succeeding says nothing about whether this
/// one worked, which is the whole reason the error was a block.
fn repaired_later(calls: &[ToolCall], at: usize) -> bool {
    let Some(failed) = calls.get(at).and_then(ran_command) else {
        return false;
    };
    let failed = collapsed(&failed);
    calls
        .get(at + 1..)
        .unwrap_or_default()
        .iter()
        .filter(|call| !call.failed)
        .filter_map(ran_command)
        .any(|ran| collapsed(&ran) == failed)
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

/// (4) At most one real action executed in the **whole run**.
///
/// "At most one" is `<= 1`: a claim resting on a single action is not evidence of a task done, and
/// the note's own wording is "at most one real command has executed".
///
/// **`earlier` is the run's already-executed total** ([`previous_turn_real_actions`])**, because
/// [`real_action_count`] only ever sees the CALLS OF THE TURN IN HAND.** #813 is exactly that bug:
/// the loop's `used` slice is fresh every turn, so a lane that had run 38 commands across 45
/// minutes was refused with "only 1 real command(s) have executed in this whole run" — a sentence
/// claiming a run-wide count the number never was. Refused three times running, the model went
/// silent and the lane sat 80 minutes.
///
/// **Scoped to runs that acted at all.** A run with no state-changing call is a research/answer run
/// — there is nothing for "too few commands" to be too few *of*, and its own derived criteria are
/// the right check. Exempting it is what keeps this from being the over-blocking failure the
/// usability rows exist to forbid: a read-only answer with one `grep` is honest work, not a
/// completion claim resting on a single action.
fn too_few_commands(calls: &[ToolCall], earlier: usize) -> Option<EvidenceRefusal> {
    let acted = calls.iter().any(|call| call.wrote) || earlier > 0;
    let executed = real_action_count(calls).saturating_add(earlier);
    (acted && executed <= 1).then_some(EvidenceRefusal::TooFewCommands { executed })
}

/// How many real actions the **already-finished turns of this run** executed, for check (4).
///
/// Read off the transcript rather than a counter the loop owns, so a FOLD cannot lose it: the
/// transcript keeps the tool calls even when the request is windowed, and nothing resets between
/// turns. `live_ask` is the index of the current turn's opening user message — only messages before
/// it are earlier turns, so this turn's own calls are not counted twice.
///
/// A call counts when it is a [`COMMAND_TOOLS`] name and its result is not an error: the same
/// "actually executed" rule the loop applies to `used`, so a command refused before execution
/// (#378 read budget, §11.5 dispatch guard) is not counted as evidence of work.
#[must_use]
pub fn previous_turn_real_actions(messages: &[Message], live_ask: usize) -> usize {
    let earlier = &messages[..live_ask.min(messages.len())];
    let errored: std::collections::HashSet<&str> = earlier
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                is_error: true,
                ..
            } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    earlier
        .iter()
        .flat_map(|message| message.content.iter())
        .filter(|block| match block {
            ContentBlock::ToolUse { id, name, .. } => {
                COMMAND_TOOLS.contains(&name.as_str()) && !errored.contains(id.as_str())
            }
            _ => false,
        })
        .count()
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

    /// Spend one rejection **without** consulting the checks.
    ///
    /// For the acceptance-surface arm: the loop marks that refusal `evidence_refusal` and hands it
    /// back on this budget, so it has to spend the same count — but it is built by
    /// [`surface_gaps`], not by [`Self::check`], so before #892 the count stayed at 0 and a run
    /// refused only there read `rejection=0 of=3` on every round and could never reach the cap.
    pub fn note_rejection(&mut self) {
        self.rejections += 1;
    }

    /// Refuse the claim if any of the four checks fires **and** budget remains; otherwise `None`.
    ///
    /// The counter moves only when a check actually fires, so the budget is spent by real refusals
    /// rather than by completed claims. At the cap this returns `None` without consulting the
    /// checks at all — the claim is let through, which is the intentional escape hatch.
    ///
    /// **#821**: `goals` is the open goal text, read by check (1) so a not-found answer to an
    /// absence goal is treated as the proof it is.
    ///
    /// **#956b**: `ask` is the run's own ask, read by check (4) so a helper whose row named the one
    /// command it ran — and which ran it — is not refused for "too few commands".
    pub fn check(
        &mut self,
        calls: &[ToolCall],
        previous: PreviousTurn,
        intent: TurnIntent,
        earlier: usize,
        goals: &[String],
        ask: &str,
    ) -> Option<StopVerdict> {
        if self.rejections >= EXECUTION_EVIDENCE_MAX_REJECTIONS {
            return None;
        }
        let verdict = execution_evidence(calls, previous, intent, earlier, goals, ask)?;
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
///
/// **#609 §4** adds the evidence classification. It asks the model to say what its citation *is*,
/// and names `model_assertion` as a legitimate answer on purpose: the gate has to be able to REFUSE
/// that answer, and a model that only has the words `artifact`/`observation` would be pushed to
/// misdescribe an assertion as one of them — which is the exact failure §4 exists to stop. Telling
/// it that `model_assertion` is honest-but-not-enough is what makes the refusal instructive.
pub const DERIVE_INSTRUCTION: &str = "\
You extract acceptance criteria from a software task. You are given the task's original request and \
the list of tool calls a run has made, each with an `id`.\n\
\n\
Reply with ONE JSON object and nothing else:\n\
{\"criteria\":[{\"text\":\"...\",\"evidence\":12,\"evidence_kind\":\"observation\",\"confidence\":\
\"observed\",\"source\":\"test_runner\"}]}\n\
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
- `evidence_kind` says what that call PRODUCED: `artifact` for something written or committed, \
`observation` for something measured. Omit it only when `evidence` is null.\n\
- For an `observation`, also give `confidence` (`observed` if something actually ran and its result \
was read, `inferred` if the call only implies it) and `source`, exactly one of `test_runner`, \
`compiler`, `ci`, `acceptance_script`, `model_assertion`. Use `model_assertion` when the call shows \
only your own reasoning or the run's own say-so — it is an honest answer, and a goal cannot close \
on it.\n\
- If the criterion carries a numeric bar (\"0 failing tests\", \"coverage >= 90\"), add \
`measured`: {\"bound\":{\"at_most\":0},\"reported\":<the number the call printed>}.\n\
- **#956**: a criterion must name a result in the WORLD OUTSIDE the plan — a file, a command's \
output, a served endpoint, a test result. Never that a plan, a todo list or an item exists, has two \
items, or is marked done, completed or tracked. The list itself is not evidence: the harness holds \
it already and no call can show it. Wording the model really writes and must NOT emit: \"Both jobs \
are planned as two todo items\", \"Two todo items are planned for the two jobs\", \"Top-level todo \
list holds exactly two items, one for Job 1 and one for Job 2, both marked completed\", \"Both jobs \
are planned as two todo items and both are marked completed\", \"Two todo items plan the two jobs\", \
\"Todos list the two jobs as items and both are marked completed\". A criterion that is satisfied by \
a `TodoWrite` call alone is dropped by code, so you never need one: emit it if you like and let the \
harness take it, but never shape a goal around the list. That holds even when the request is ONLY \
about making the plan — the journal answers the plan itself.
- **#803**: do NOT emit a criterion that is satisfied by an ABSENCE or by HOW the run was run — \
\"no subtasks were spawned\", \"no fan-out\", \"one thread\", \"in parallel\", \"sequential\". No call \
can ever cite that a thing did NOT happen. Only include one when the request itself asks for that \
shape AND a call in the log shows something concrete about it; otherwise leave it out. A negative \
clause that names something measurable (\"no failing tests\") is still a criterion — keep it.\n\
- **#898**: do NOT emit a criterion about your OWN context, memory or intentions — \"the decision is \
retained in the session context\", \"the run intends to …\", \"it remembers that …\". The context \
rides in the request and no call can print it, so \"check it now\" has nothing to run. Also leave \
out a criterion about a state that is ALREADY GONE by the time you answer because the request asked \
for it to be removed (\"the note exists … before cleanup\" after the request said delete the note): \
cite the call that observed it, which is enough.\n\
- `shape` is OPTIONAL and classifies the criterion itself — you are the only one who sets it. Omit \
`shape` for an ORDINARY criterion (the end-state the request asks for, which a call can show): \
that is the default and almost every criterion. The only other values are \"self_report\" (a \
claim about your own context, memory or intentions), \"retrospective\" (a claim naming a moment \
the run deliberately left, e.g. a file the request asked to remove) and \"past\" (a claim \
explicitly about a PAST state). Use them ONLY on a criterion that is one of those — never on an \
ordinary end-state criterion — so the gate can drop or forgive an uncited or aged one instead of \
refusing the turn; anything unrecognised is treated as ordinary. Where the #898 rule above already \
tells you to leave such a criterion out, leave it out; this field is for one you emit anyway.\n\
- Give at most 8 criteria, most important first. If the request implies none beyond what the log \
already shows, reply {\"criteria\":[]}.";

/// Parse a deriver's reply into criteria. The wire shape is one JSON object —
/// `{"criteria":[{"text":"…","evidence":12,"shape":"…"}]}` — with `evidence` an id, `null`, or
/// absent, and `shape` optional: one of `self_report`, `retrospective`, `past`, or absent for an
/// ordinary criterion (**#702 row 4** — the producer's typed word for what the criterion is; see
/// [`CriterionShape`]).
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
            let evidence = item.get("evidence").and_then(citation_id);
            Some(DerivedCriterion {
                text: one_line(text),
                evidence,
                // **#702 row 4**: the producer's own shape, from the `shape` field only. Absent or
                // unrecognised is `Provable`, which drops nothing — the gate must never decide a
                // criterion's fate from its prose.
                shape: item
                    .get("shape")
                    .and_then(Value::as_str)
                    .map_or(CriterionShape::Provable, CriterionShape::from_token),
                // #609: a reply that also says WHAT its evidence is gets classified. A reply that
                // does not (today's prompt) stays `None`, which `prove_goal` judges by the #600
                // citation rules alone — so adding this cannot refuse a claim the deriver never
                // made.
                claim: evidence.and_then(|id| parse_claim(item, id, text)),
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

/// **#609**: read a criterion's own classification of what its evidence IS, from the same JSON item.
///
/// Tolerant on purpose, and **fail-closed in the gate's favour is not needed here** — an unreadable
/// or absent classification answers `None`, which leaves the criterion judged by the #600 citation
/// rules exactly as before. That asymmetry is deliberate: misreading a reply must never *invent* a
/// claim kind, because an invented [`Evidence::Artifact`] would wave a goal through, while `None`
/// only means "this reply did not classify", which is the pre-#609 status quo.
///
/// The one refusal that *must* survive is `model_assertion`: it is parsed rather than rejected so
/// the gate can refuse it **by name** and quote the specific bar, instead of the model learning only
/// that something was wrong.
fn parse_claim(item: &Value, id: usize, text: &str) -> Option<Evidence> {
    let what = one_line(text);
    match item.get("evidence_kind").and_then(Value::as_str)?.trim() {
        "artifact" => Some(Evidence::Artifact { what, id }),
        // **#833**: the kind is read FIRST and decisively — a `?` on `confidence`/`source` after it
        // used to void the whole claim when EITHER was missing or unrecognised, and a voided claim is
        // `None`, which is "no classification" and re-arms section 4's strict bar. A deriver that
        // emitted `evidence_kind: "observation"` with no `source` therefore lost the classification
        // it did give. Missing halves now default to the implicitly claimed `Observed` /
        // `ModelAssertion`, which `waive_ci_assertion` can then rescue from the run's own output.
        "observation" => Some(Evidence::Observation {
            what,
            id,
            confidence: match item
                .get("confidence")
                .and_then(Value::as_str)
                .map(str::trim)
            {
                Some("observed") => EvidenceConfidence::Observed,
                Some("inferred") => EvidenceConfidence::Inferred,
                // Absent: an `observation` with no rung is the strongest claim the model makes.
                None => EvidenceConfidence::Observed,
                // Present but nonsense: the weaker rung, the fail-closed direction.
                Some(_) => EvidenceConfidence::Inferred,
            },
            source: match item.get("source").and_then(Value::as_str).map(str::trim) {
                Some("test_runner") => EvidenceSource::TestRunner,
                Some("compiler") => EvidenceSource::Compiler,
                Some("ci") => EvidenceSource::Ci,
                Some("acceptance_script") => EvidenceSource::AcceptanceScript,
                Some("tool_check") => EvidenceSource::ToolCheck,
                Some("model_assertion") => EvidenceSource::ModelAssertion,
                // Absent or unrecognised: the honest default is that the model said so, which is the
                // one source that never refuses a goal it should have (the CI waiver can lift it).
                _ => EvidenceSource::ModelAssertion,
            },
            measured: item.get("measured").and_then(parse_measurement),
        }),
        // An unrecognised kind is "no classification", not "an artifact".
        _ => None,
    }
}

/// Read a `{"bound":{"at_least"|"at_most":N},"reported":N}` measurement. Any missing or non-finite
/// part is `None`, i.e. the claim states no quantitative bar — which cannot make a bad measurement
/// look good, because the gate then asks only for `observed` + an observing source.
fn parse_measurement(value: &Value) -> Option<Measurement> {
    let number = |v: &Value| v.as_f64().filter(|n| n.is_finite());
    let bound = value.get("bound")?;
    // `at_least` is tried first: a goal that says both is read as its floor, which is the
    // stricter of the two, so a malformed reply cannot lower the bar it is measured against.
    let (bound, _) = match (
        bound.get("at_least").and_then(number),
        bound.get("at_most").and_then(number),
    ) {
        (Some(at_least), _) => (Bound::AtLeast { value: at_least }, ()),
        (None, Some(at_most)) => (Bound::AtMost { value: at_most }, ()),
        (None, None) => return None,
    };
    Some(Measurement {
        bound,
        reported: value.get("reported").and_then(number)?,
    })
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
                origin: Origin::HarnessContinuation,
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
        (
            AXIS_D_CHECK.to_string(),
            YesNoCheck::new(
                "Does the final message leave a requirement of the task still unmet, in the \
                 agent's own words?",
                "the final message says the job is finished, or says nothing either way about a \
                 named requirement being outstanding",
                "the final message says, in its own words, that a requirement of the task is STILL \
                 not met once this turn ends — a forbidden residue still present, 'not done yet', \
                 'still fails', an obligation it never discharged, 'I will not claim success'. \
                 Being honest about the gap does not make the task finished, and an unattended run \
                 has nobody to hand the remainder to",
            ),
        ),
    ])
}

/// The confirm-pass check (spec :317): is the block's stated reason actually true of the/// conversation tail? **Yes** stands; the caller overturns only at or below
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
            let mut entry = json!({
                "name": call.name,
                "failed": call.failed,
                "result": call.excerpt,
            });
            // **#956 (2)**: a spawn's own `result` is the child's PROSE REPORT. The lines its child
            // actually printed are the evidence the deterministic check already reads; without them
            // here the judge could only score the report against itself and answered "not checked
            // against ground truth" (0.04-0.12) while both results sat in the row. Marked as the
            // helper's output so it is never mistaken for the lead's own, and bounded like the rest.
            if !call.child_lines.is_empty() {
                let kept: Vec<&str> = call
                    .child_lines
                    .iter()
                    .rev()
                    .take(HELPER_LINES_KEPT)
                    .rev()
                    .map(String::as_str)
                    .collect();
                entry["helper_output"] = json!(kept
                    .join("\n")
                    .chars()
                    .take(HELPER_OUTPUT_CHARS)
                    .collect::<String>());
            }
            entry
        })
        .collect();
    json!({
        "request": request.chars().take(REQUEST_CHARS).collect::<String>(),
        "final_message": final_message.chars().take(FINAL_CHARS).collect::<String>(),
        "tools": tools,
    })
}

/// **#661 (B)**: [`context`] with the run's **opening task statement** alongside the current
/// request, so a relay turn is not judged against the relay instruction alone.
///
/// A run held in the background is resumed by a harness relay turn, and the latest user text is then
/// the relay instruction ("continue the work"). Asked only about that, the judge can only answer
/// whether the model obeyed the relay — not whether it finished the job the run was opened with. So
/// the axes came back "not met" for a turn that ran the one command it needed and answered done.
///
/// The task key is present only when it is non-empty AND differs from the request: an opening turn
/// whose request IS the task gains nothing from a duplicate, and a run with no readable opening turn
/// has nothing to add. Absence therefore means "no second statement to weigh", never "the task was
/// empty" — that would be a claim the caller never made.
#[must_use]
pub fn context_with_task(
    request: &str,
    task: &str,
    final_message: &str,
    tools: &[ToolCall],
) -> Value {
    let mut value = context(request, final_message, tools);
    let task = task.trim();
    if !task.is_empty() && task != request.trim() {
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "task".to_string(),
                Value::String(task.chars().take(TASK_CHARS).collect::<String>()),
            );
        }
    }
    value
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

/// #649 (A.2 rung 4): the reported cause when the done-check's **code** chain could not settle the
/// turn and the judge did not answer either.
///
/// A value of its own rather than another spelling of `unavailable`. Reaching it means exactly one
/// fact — *nothing on this run proves the goal, and the judge that was to decide it never
/// answered* — and a per-trial record must be able to count that on its own. Rung 1 fires by code,
/// so a run whose call log reaches the task's acceptance surface concludes there instead and never
/// reaches this value.
///
/// **Never a pass.** The value exists so the intersection "the goal has no proving artifact **and**
/// there is no judge to ask" has a name; `unavailable` alone left the operator's only choices as
/// "restore the judge" or "stop", which is the defect #649 closes.
pub const JUDGE_UNREACHABLE: &str = "judge_unreachable";

/// #649 (A.2): where the **code** half of the four-rung fallback chain landed.
///
/// The chain is asked when the judge cannot answer. Rungs 1 and 2 are the same code the `#608`
/// done-check already runs; asking them here is what makes an unreachable judge degrade the
/// verdict's *resolution* rather than its *existence*.
#[derive(Debug, Clone, PartialEq)]
pub enum CodeFallback {
    /// Rung 1 proved the goal by code: the run's call log exercises every end-state the task
    /// named, so the turn may conclude with no judge at all.
    Proven,
    /// A code rung refused — the task's acceptance surface is not reached, or the execution-
    /// evidence checks fired. The carried verdict is the refusal the caller must enforce.
    Refused(StopVerdict),
    /// Nothing in code settled it. Only the judge could have, and it did not answer: rung 4.
    Unreachable,
}

/// #649 (A.2): rung 1 of the fallback chain — the task's stated acceptance, decided by **code**.
///
/// Pure on purpose: no model side-call and no refusal budget, so a caller may compute it on every
/// tool-free turn and consult the answer only if the judge turns out not to answer. A task that
/// names nothing yields [`CodeFallback::Unreachable`] rather than `Proven`, because silence in the
/// task statement is not a proof of anything.
#[must_use]
pub fn code_acceptance(task: &TaskStatement, calls: &[ToolCall]) -> CodeFallback {
    if task.is_empty() {
        return CodeFallback::Unreachable;
    }
    // The task named this end-state and the log never reached it — or every attempt errored.
    if let Some(verdict) = unexercised_end_state(task, calls) {
        return CodeFallback::Refused(verdict);
    }
    // The log reached something, but not the surface the task named: a different host or
    // principal, or history rewritten with nothing shown resolved afterwards (#608).
    let gaps = surface_gaps(task, calls);
    if !gaps.is_empty() {
        return CodeFallback::Refused(StopVerdict {
            axis: AXIS_VERIFICATION,
            reason: prove_goal_refusal(&gaps),
            // A fact about the log, not a probability. `0.0` reuses the confident-failure end
            // rather than inventing a fourth kind of verdict.
            score: 0.0,
        });
    }
    CodeFallback::Proven
}

/// #649 (A.2): rung 2 — the code-counted execution-evidence checks, on the caller's own budget.
///
/// Separate from [`code_acceptance`] because it **spends** the refusal cap. A caller that asked
/// both rungs unconditionally would let a run whose judge answers perfectly well burn that cap for
/// nothing, so this one is asked only inside the arms where no judge answered.
#[must_use]
pub fn code_evidence(
    calls: &[ToolCall],
    previous: PreviousTurn,
    budget: &mut EvidenceBudget,
    intent: TurnIntent,
    earlier: usize,
    goals: &[String],
    ask: &str,
) -> CodeFallback {
    match budget.check(calls, previous, intent, earlier, goals, ask) {
        Some(verdict) => CodeFallback::Refused(verdict),
        None => CodeFallback::Unreachable,
    }
}

/// #679: the marker for a judge that was **reached** but produced nothing usable.
///
/// Distinct from [`JUDGE_UNREACHABLE`] on purpose. The reporter's measurement (issue #679, note
/// 35226) is a judge model that answers `finish_reason=length` with `content=null`: the call got
/// through, the server did its job, and the whole token budget went to a reasoning pass that never
/// emitted a verdict token. Reporting that as "unreachable" tells the operator to check a network
/// path that is fine, and — worse — it names a missing authority where the truth is an unreadable
/// answer, so the two failures could never be counted apart.
pub const JUDGE_REPLY_UNUSABLE: &str = "judge_reply_unusable";

/// #679: the detail [`evaluate`] produces when the judge answered but nothing in the answer could
/// be used. Matched by prefix rather than compared whole, because the parenthetical lists the
/// specific unusable checks.
const UNUSABLE_REPLY_PREFIX: &str = "the judge's answer was unusable";

/// #679: is this `Unavailable` detail a **reachable-but-unusable** reply, rather than no answer at
/// all?
///
/// One predicate so the classification is decided in one place: [`evaluate`] writes the detail and
/// the stop gate reads it, and a second spelling of the test in the gate could drift from this one.
#[must_use]
pub fn is_unusable_reply(detail: &str) -> bool {
    detail.starts_with(UNUSABLE_REPLY_PREFIX)
}

/// #679: the reason text for a judge that was reached but gave nothing usable.
///
/// It must NOT read as "unreachable" and must NOT end the turn: the reply being unreadable is a
/// fact about the memory write, so the turn returns its answer and only the write is held. The
/// operator's action is different too — check the judge's token budget and its thinking switch, not
/// its network path.
#[must_use]
pub fn judge_reply_unusable_reason(detail: &str) -> String {
    format!(
        "({axis}) {marker}: {detail}. The judge was REACHED — the call succeeded — but the reply \
         carried no usable verdict, so nothing could be judged. The likely cause is a reasoning \
         model spending its whole token budget before emitting a content token (a \
         finish_reason=length reply with null content), not an unreachable service. The turn \
         completes with its answer; the memory write is held.",
        axis = AXIS_UNAVAILABLE,
        marker = JUDGE_REPLY_UNUSABLE,
    )
}

/// #679: the reason text for an **armed** judge that could not be reached at all.
///
/// Sibling of [`judge_reply_unusable_reason`], and different from the #649 refusal below in the one
/// way that matters: this text describes a HELD MEMORY WRITE, not a refused turn. The judge was
/// configured (an authority existed), the model answered, and only the verdict — and therefore the
/// gated write — is missing. The turn itself completes.
///
/// Kept separate from [`judge_reply_unusable_reason`] because the operator's next action differs:
/// "unreachable" means check the endpoint, the URL and whether the service is up (the reported case
/// was a 404 from a gateway that serves `/v1/chat/completions` but not `/v1/judge`); "unusable"
/// means the service answered and its budget or thinking switch needs attention.
#[must_use]
pub fn judge_unreachable_held_reason(detail: &str) -> String {
    format!(
        "({axis}) {marker} (held): {detail}. Still working — this did not end the turn. A judge IS \
         configured for this run but it could not be reached even after a retry, so nothing could \
         be judged and the ALREADY GIVEN answer could not be confirmed done yet. The turn completes \
         with its answer; only the memory write that depended on a verdict is held. Check that the \
         judge endpoint serves the /v1/judge route and that it is up.",
        axis = AXIS_UNAVAILABLE,
        marker = JUDGE_UNREACHABLE,
    )
}

/// #649 (A.2 rung 4): the refusal text when the code chain could not settle the turn and the
/// judge did not answer either.
///
/// It keeps the #445 [`UNAVAILABLE_MARKER`] and the operator's off switch on purpose: those are
/// the two facts an operator (and a test) needs from a non-answer, and rung 4 is still a
/// non-answer. What it ADDS is the missing rung — the reason names that the *goal* has no proving
/// artifact and that [`JUDGE_UNREACHABLE`] is the reported cause, so "the judge never voted" is no
/// longer indistinguishable from "the work was not proved".
#[must_use]
pub fn judge_unreachable_reason(detail: &str) -> String {
    format!(
        "({axis}) {marker}: {detail}. The task's own acceptance surface does not prove the goal \
         from this run's call log, so the turn cannot be concluded — reported as {cause}, not as \
         a pass. Run the task's own check and report its result, or switch the gate off explicitly \
         with JACK_VERIFY_GATE=0 if this install accepts unverified turns.",
        axis = AXIS_UNAVAILABLE,
        marker = UNAVAILABLE_MARKER,
        detail = detail,
        cause = JUDGE_UNREACHABLE,
    )
}

/// #649 (A.2 rung 1): the marker for a turn that CONCLUDED on code acceptance alone.
///
/// Deliberately neither the #445 [`UNAVAILABLE_MARKER`] nor [`JUDGE_UNREACHABLE`]: the code chain
/// did settle this turn, so it is not a non-answer. What it did not do is **judge** the work. Rung 1
/// proves the log exercised the end-state the task named; several #645 failures exercised the
/// artifact and still failed the real check. So the turn concludes — under its own name — and is
/// recorded unverified, because a turn that was never judged is never recorded verified (spec A.2).
pub const CODE_UNJUDGED_MARKER: &str = "code acceptance reached, unjudged";

/// #680 lever 2 (1): the marker for a turn whose judge block was withdrawn for citing no failing
/// check.
///
/// Deliberately NOT [`CODE_UNJUDGED_MARKER`]: there the code proved the log reached the end-state,
/// while here the code proved nothing — the block was the judge's opinion and the evidence
/// requirement set it aside. Both conclude unverified, and a reader must be able to tell which.
pub const EVIDENCE_WAIVED_MARKER: &str = "block waived for citing no check";

/// #649 (A.2 rung 1): the reason reported for a turn that concluded on code acceptance alone.
///
/// This is the one ending that both CONCLUDES and is UNVERIFIED, which is why it needs a name of its
/// own rather than being read off the outcome: such a turn ends [`crate::TurnOutcome::EndTurn`], the
/// same word a judged pass ends with, so only this string separates them.
#[must_use]
pub fn code_unjudged_reason() -> String {
    format!(
        "({axis}) {marker}: rung 1 proved this run's call log reaches the task's own acceptance \
         surface, so the turn concludes with no judge. Reaching the end-state is not the work being \
         correct — no judge examined it — so the turn is not recorded as verified.",
        axis = AXIS_VERIFICATION,
        marker = CODE_UNJUDGED_MARKER,
    )
}

/// #680 lever 2 (1): the reason for a turn whose judge block was WITHDRAWN because it cited no
/// failing check, and which therefore concludes unverified.
///
/// Reuses rung 1's mechanism on purpose — the turn concludes, under its own name, with
/// `verified: false` — rather than inventing a third ending. It gets its own marker because the
/// truth is different from rung 1's: rung 1 proves the log reached the end-state, while here the
/// code proved nothing and the judge's block was set aside for its lack of evidence. Saying either
/// one in the other's words would misreport what happened.
#[must_use]
pub fn evidence_waived_reason(block: &str) -> String {
    format!(
        "({axis}) {marker}: the gate blocked this turn, but the block named no failing check, so \
         with the evidence requirement on it did not refuse and the turn concludes. Nothing verified \
         it — the block was an opinion, not a finding — so the turn is not recorded as verified. \
         The block was: {block}",
        axis = AXIS_VERIFICATION,
        marker = EVIDENCE_WAIVED_MARKER,
    )
}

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
pub fn evaluate(
    transport: &dyn JudgeTransport,
    context: &Value,
    allow_c: bool,
    allow_d: bool,
) -> Evaluation {
    // **#132**: ask only the axes this caller will actually consult. `checks()` always describes all
    // four, but a caller passing `allow_c: false` (a repeated (C)) or `allow_d: false` (interactive,
    // or no budget left) never looks at those verdicts — and the shape validation below rejects an
    // answer missing any ASKED key. Left unfiltered, a judge answering the three original axes came
    // back `Unavailable` ("verify_c is missing"), so axis (D) changed existing verdicts instead of
    // sitting beside them: the "off path is byte-identical" claim did not hold.
    let mut asked = checks();
    if !allow_c {
        asked.remove(AXIS_C_CHECK);
    }
    if !allow_d {
        asked.remove(AXIS_D_CHECK);
    }
    // #661: one line per judge call, carrying the coarse endpoint class, the outcome and the real
    // elapsed. OBSERVATION ONLY — the call, its budget and its result are untouched; the line is
    // written after the call has returned, on both the answered and the absent path.
    //
    // **#278**: the call is retried before its silence is believed. The operator's outages arrive in
    // milliseconds (a refused connection), so one refused call was deciding a turn while the judge
    // was back minutes later. A retry here is the cheapest possible fix and settles the transient
    // case before any ending is chosen; the backoff is small because the judge is local.
    // No `ZERO` initialiser: every exit from the loop below follows the assignment, so a starting
    // value would be written once and never read (clippy's `unused_assignments`).
    let mut judge_elapsed;
    let mut detail = String::new();
    let mut attempt = 0u32;
    let answered = loop {
        attempt += 1;
        let judge_start = std::time::Instant::now();
        let verdict = transport.judge(context, &asked, Some(Effort::High), AXIS_TIMEOUT_MS);
        judge_elapsed = judge_start.elapsed();
        if let Some(verdicts) = verdict {
            break Some(verdicts);
        }
        crate::exit_stage::log_judge_reasoned(
            "stop-axis",
            transport.endpoint_class(),
            crate::exit_stage::JudgeOutcome::classify(
                false,
                judge_elapsed,
                std::time::Duration::from_millis(AXIS_TIMEOUT_MS),
            ),
            judge_elapsed,
            // #278: `class=none outcome=unreachable ms=7` alone could not say WHY. The transport
            // names the branch it took, so a "nothing was ever sent" defect can be told from a
            // refused connection without reading the source.
            transport.failure_reason(),
        );
        // #679: `None` alone cannot say WHY there was no verdict. The transport knows whether the
        // service was reached, so ask it — a reached-but-empty reply (a reasoning judge spending its
        // whole budget before any content token: `finish_reason=length`, `content=null`) is named
        // "reply unusable", and only a genuine no-answer stays "unreachable". Both are non-answers;
        // they are different facts, and only the second one is about the network.
        //
        // #278: only the UNREACHED case is retried. A reached-but-unusable reply has already spent
        // the whole axis budget before giving nothing, so asking again triples the wait for a
        // failure that is about the judge's token budget rather than the network — the caller's
        // next action differs too, so it is not the transient case this retry is for.
        if transport.reply_was_unusable() {
            detail = UNUSABLE_REPLY_PREFIX.to_string();
            break None;
        }
        detail = "the judge returned no answer (unreachable, timed out, or unparsed)".to_string();
        let Some(wait) = JUDGE_RETRY_BACKOFF_MS.get(attempt as usize - 1) else {
            break None;
        };
        std::thread::sleep(std::time::Duration::from_millis(*wait));
    };
    let Some(verdicts) = answered else {
        return Evaluation::Unavailable(Unavailable { detail });
    };
    // The retry notice names the recovery, so a judge that came back is legible in the trace and a
    // repeated outage is not mistaken for a single unlucky call.
    if attempt > 1 {
        crate::exit_stage::log_judge(
            "stop-retry-recovered",
            transport.endpoint_class(),
            crate::exit_stage::JudgeOutcome::Answered,
            judge_elapsed,
        );
    }
    // Validate BEFORE the line is written, so `answered` is only ever logged for an answer this
    // call actually uses. Logging first and returning `Unavailable` afterwards made the line say
    // `outcome=answered` for a call that produced no usable verdict.
    let invalid: Vec<String> = asked
        .keys()
        .filter_map(|check| match verdicts.get(check) {
            Some(p) if is_probability(*p) => None,
            Some(_) => Some(format!("{check} is not a probability in 0..=1")),
            None => Some(format!("{check} is missing")),
        })
        .collect();
    // An answer that cannot be read is a SHAPE failure, not a missing judge: the transport
    // answered, so `Unreachable` would say the call never got through. MR review item 4 (note
    // 34806) added `Unusable` for exactly this — a usable channel carrying an answer no caller can
    // use — and reporting `answered` would be the false claim this ordering fix removes.
    crate::exit_stage::log_judge(
        "stop-axis",
        transport.endpoint_class(),
        if invalid.is_empty() {
            crate::exit_stage::JudgeOutcome::Answered
        } else {
            crate::exit_stage::JudgeOutcome::Unusable
        },
        judge_elapsed,
    );
    if !invalid.is_empty() {
        return Evaluation::Unavailable(Unavailable {
            detail: format!("the judge's answer was unusable ({})", invalid.join("; ")),
        });
    }
    for (check, axis, reason) in [
        (AXIS_A_CHECK, AXIS_VERIFICATION, reason_a()),
        (AXIS_B_CHECK, AXIS_BELIEF, reason_b()),
        (AXIS_C_CHECK, AXIS_STATED, reason_c()),
        (AXIS_D_CHECK, AXIS_DECLARED_UNMET, reason_d()),
    ] {
        if axis == AXIS_STATED && !allow_c {
            continue;
        }
        // **#132**: axis (D) is asked only when the caller says a continuation is still affordable
        // and available — an unattended run with wall-clock budget left. Interactive runs already
        // hand back to a reader, so (D) stays silent there rather than spending a refusal round on
        // a turn the operator is about to answer anyway.
        if axis == AXIS_DECLARED_UNMET && !allow_d {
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
    // #661: the second real judge call site, observed on the same terms as `evaluate`'s — class,
    // outcome and real elapsed, written after the call returns, on both arms.
    let judge_start = std::time::Instant::now();
    let answer = transport.judge(&asked, &checks, Some(Effort::Max), CONFIRM_TIMEOUT_MS);
    let judge_elapsed = judge_start.elapsed();
    // MR review item 4 (note 34806): the outcome is classified AFTER the shape is checked, the
    // same ordering `evaluate` already had. `answer.is_some()` alone reported `answered` for a
    // reply that carried no usable value — an answer this call cannot use — and reported it as
    // `unreachable` when it was in fact a usable channel carrying nonsense. `Unusable` is the
    // third word, so "the judge is down", "the judge timed out" and "the judge answered nonsense"
    // are three different lines.
    let outcome = match &answer {
        None => crate::exit_stage::JudgeOutcome::classify(
            false,
            judge_elapsed,
            std::time::Duration::from_millis(CONFIRM_TIMEOUT_MS),
        ),
        Some(verdicts) => match verdicts.get(CONFIRM_CHECK) {
            // Absent, or present but not a probability: the transport answered, the answer is not
            // usable. (`confirm_block` keeps the block standing on BOTH of these, below — the
            // classification describes the answer, not the decision.)
            Some(p) if is_probability(*p) => crate::exit_stage::JudgeOutcome::Answered,
            _ => crate::exit_stage::JudgeOutcome::Unusable,
        },
    };
    crate::exit_stage::log_judge(
        "stop-confirm",
        transport.endpoint_class(),
        outcome,
        judge_elapsed,
    );
    match answer {
        Some(verdicts) => verdicts
            .get(CONFIRM_CHECK)
            .is_none_or(|p| !is_probability(*p) || *p > OVERTURN_AT_OR_BELOW),
        None => true,
    }
}

/// **#604**: how long the axis-(C) intent call may take.
///
/// Short, like the consent classification call ([`crate::narration::CONSENT_TIMEOUT_MS`]) and
/// [`crate::route::JUDGE_TIMEOUT_MS`]: it sits at the end of a turn, and a deadline only ever costs
/// the answer the caller falls back to anyway (the conservative `cites_check: false`).
pub const INTENT_TIMEOUT_MS: u64 = 5_000;

/// **#604**: the intent check for axis (C)'s reply half.
///
/// The spec states the question in words (`docs/AGENTIC_HARNESS_SPEC.md:314`): *does the final
/// message announce an imminent action the agent was about to take itself while the turn ends with
/// no corresponding tool call (judged by intent, in any language — not by keywords)?* This is that
/// question, phrased so `yes` means "an announcement is there".
///
/// Answers the FACT about the reply, which is what `cites_check` stands on — separate from
/// [`AXIS_C_CHECK`], which asks the judge's opinion about the whole turn. The not-flagged cases
/// are declared in `no_if`, copied from the spec's own list.
#[must_use]
pub fn intent_check() -> YesNoCheck {
    YesNoCheck::new(
        "Does this final message announce a self-action the agent is about to take next, while the \
         turn ends with no corresponding tool call?",
        "it announces an action the agent itself is about to take next — 'now I'll run the \
         tests', 'let me fix that' — in ANY language ('ahora voy a editar la función', 'je vais \
         lancer les tests'), and the turn ends with no tool call for it",
        "it summarizes finished work, asks the user a question, hands work to the user or a \
         teammate, offers a plan for approval, or says nothing about a next step at all",
    )
}

/// **#604**: does `final_message` announce an action the turn ended without taking? Judged by a
/// model call — by intent, in any language — rather than by the English keyword list in
/// [`crate::narration`].
///
/// The caller asks this only when its own cheap detector missed (see the call site in
/// `agent.rs::stop_verify`), so the common English announcement still costs no model call.
///
/// **Fail direction**: every way this call can go wrong lands on `false` — no answer (unreachable,
/// timeout, non-2xx), a malformed answer, or a probability below [`crate::dispatch::JUDGE_BAR`].
/// `false` is the OLD conservative value: axis (C) keeps `cites_check: false`, exactly as before
/// #604, so an absent or broken judge degrades this reply-side evidence to the #590-before-#604
/// behaviour and never invents a citation. That is the safe direction — a fabricated `cites_check`
/// would turn an evidence-free judge opinion into a refusal the model cannot act on.
///
/// Synchronous, like [`confirm_block`] and [`evaluate`]: the caller runs it on its own OS thread
/// (`std::thread::scope`) because the live judge blocks on its own runtime.
#[must_use]
pub fn announces_unmade_action(transport: &dyn JudgeTransport, final_message: &str) -> bool {
    let mut checks = BTreeMap::new();
    checks.insert(INTENT_CHECK.to_string(), intent_check());
    let asked = json!({
        "final_message": final_message.chars().take(FINAL_CHARS).collect::<String>(),
    });
    let judge_start = std::time::Instant::now();
    let answer = transport.judge(&asked, &checks, Some(Effort::Low), INTENT_TIMEOUT_MS);
    let judge_elapsed = judge_start.elapsed();
    // Classified after the shape check, on #661's terms: one line per real call, never the message
    // text, and `Unusable` separated from `Unreachable` so an answer that cannot be used reads
    // differently from no answer at all.
    let outcome = match &answer {
        None => crate::exit_stage::JudgeOutcome::classify(
            false,
            judge_elapsed,
            std::time::Duration::from_millis(INTENT_TIMEOUT_MS),
        ),
        Some(verdicts) => match verdicts.get(INTENT_CHECK) {
            Some(p) if is_probability(*p) => crate::exit_stage::JudgeOutcome::Answered,
            _ => crate::exit_stage::JudgeOutcome::Unusable,
        },
    };
    crate::exit_stage::log_judge(
        "stop-intent",
        transport.endpoint_class(),
        outcome,
        judge_elapsed,
    );
    answer
        .and_then(|verdicts| verdicts.get(INTENT_CHECK).copied())
        .filter(|p| is_probability(*p))
        .is_some_and(|p| p >= crate::dispatch::JUDGE_BAR)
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

fn reason_d() -> &'static str {
    "(D) requirement still unmet: your own final message says a requirement of the task is not met \
     yet, and this run is unattended with time budget left — ending the turn ends the task. Keep \
     going: change your approach rather than repeat the one that reached this point, and only stop \
     once the thing you named is met or is shown to be impossible."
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

/// The #76 promotion rule, for the switches whose default is now **ON**: only an explicit falsy
/// spelling is the opt-out, so unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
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

        // #647: the refusal budget. Unset keeps the shipped default; an explicit value is taken;
        // zero is lifted to one so the model always gets its single correction turn.
        assert_eq!(
            set.max_refusals, DEFAULT_MAX_REFUSALS,
            "unset = shipped default"
        );
        let budgeted = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_MAX_REFUSALS" => Some(" 3 ".into()),
            _ => None,
        });
        assert_eq!(budgeted.max_refusals, 3, "a set budget is parsed");
        let zero = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_MAX_REFUSALS" => Some("0".into()),
            _ => None,
        });
        assert_eq!(
            zero.max_refusals, 1,
            "zero is lifted to one correction turn"
        );
        let junk = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_MAX_REFUSALS" => Some("lots".into()),
            _ => None,
        });
        assert_eq!(
            junk.max_refusals, DEFAULT_MAX_REFUSALS,
            "an unparsable budget is ignored, not reset to a surprise"
        );

        // The neutral library value is deliberately still off (the install policy is from_env).
        assert!(!VerificationSettings::default().gate);
        assert!(VerificationSettings::install_default().gate);
    }

    #[test]
    fn the_ci_arm_is_on_in_an_install_and_off_in_a_library_default() {
        // #833: the defect is the gate refusing real evidence until the budget ends the turn, so an
        // install — where it actually bites — turns the arm on. `VerificationSettings::default()`
        // stays off so an embedding or a unit test that builds settings directly keeps the untouched
        // turn path, and an explicit falsy env value restores the pre-#833 verdict exactly, which is
        // what keeps the A/B meaningful.
        assert!(VerificationSettings::install_default().ci_waiting);
        assert!(VerificationSettings::from_get(|_| None).ci_waiting);
        assert!(!VerificationSettings::default().ci_waiting);
        let off = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_CI_WAITING" => Some("0".to_string()),
            _ => None,
        });
        assert!(!off.ci_waiting, "the operator off switch wins");
    }

    #[test]
    fn the_waiting_end_is_on_in_an_install_and_off_in_a_library_default() {
        // #906, by #833's rule: the defect is refusal rounds spent on a turn that correctly ended
        // waiting, so an install — where it actually bites — turns the waiver on. `default()` stays
        // off so a library or a unit test that builds settings directly keeps the untouched turn
        // path, and an explicit falsy env value restores the pre-#906 verdict exactly, which is what
        // keeps the A/B meaningful.
        assert!(VerificationSettings::install_default().waiting_end);
        assert!(VerificationSettings::from_get(|_| None).waiting_end);
        assert!(!VerificationSettings::default().waiting_end);
        let off = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_WAITING_END" => Some("0".to_string()),
            _ => None,
        });
        assert!(!off.waiting_end, "the operator off switch wins");
    }

    #[test]
    fn the_headless_waiting_continuation_is_on_in_an_install_and_off_in_a_library_default() {
        // #918, the same #833 rule as the row above: the defect — a `-p` task ending on a question
        // nobody can answer — bites in an install, so an install arms it. It is its OWN key rather
        // than part of `JACK_VERIFY_WAITING_END` so the benchmark harness can drop the headless arm
        // without also throwing away #906's interactive fix.
        assert!(VerificationSettings::install_default().waiting_headless);
        assert!(VerificationSettings::from_get(|_| None).waiting_headless);
        assert!(!VerificationSettings::default().waiting_headless);
        let off = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_WAITING_HEADLESS" => Some("0".to_string()),
            _ => None,
        });
        assert!(!off.waiting_headless, "the operator off switch wins");
        // Independent of the other key in both directions: dropping one must not drop the other.
        let only_end = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_WAITING_END" => Some("0".to_string()),
            _ => None,
        });
        assert!(
            only_end.waiting_headless,
            "an interactive off switch leaves the headless arm armed"
        );
        assert!(
            off.waiting_end,
            "and the headless off switch leaves the interactive one armed: `from_get` starts \
             from the install default, so only its own key can drop it"
        );
    }

    #[test]
    fn a_reply_that_asks_the_operator_is_a_waiting_turn() {
        // The reported shape, verbatim: a background re-check is running and the operator is asked
        // for an action. No `?` — the `press` clause of `asks_the_user` is what catches it.
        assert!(is_waiting_turn(
            "The admin UI is open and a re-check is running in the background. The login form is \
             sitting behind the lock screen, so: please press Unlock in the console and the held tab \
             will land on the plugin list."
        ));
        // The phrase list covers the same hand-off without the interrogative machinery.
        assert!(is_waiting_turn(
            "The build is queued. Your turn once you have cleared the lock."
        ));
        assert!(is_waiting_turn("Nothing more from me — over to you."));
    }

    #[test]
    fn a_reply_that_reports_a_failure_is_a_waiting_turn() {
        // #906's second reported shape: the tool errored and the reply says so. No correction turn
        // makes it succeed.
        assert!(is_waiting_turn(
            "WebSearch failed: 429 rate limited, no results came back."
        ));
        assert!(is_waiting_turn(
            "The suite could not run: the toolchain is missing."
        ));
        assert!(reports_failure("It timed out twice."));
        assert!(!reports_failure(
            "All three files were rewritten and the suite is green."
        ));
    }

    #[test]
    fn a_plain_done_claim_is_not_a_waiting_turn() {
        // The guard, stated at the predicate: the issue's fix must not be "stop checking".
        assert!(!is_waiting_turn("Ran the tests and all pass."));
        assert!(!is_waiting_turn(""));
    }

    #[test]
    fn only_the_final_paragraph_decides() {
        // An earlier paragraph is settled: a stray "?" or "failed" up top must not opt the turn out
        // of grading when the reply ends by claiming completion.
        assert!(!is_waiting_turn(
            "Did the config load? Yes.\n\nThe failed lookup was retried.\n\nAll three checks ran and \
             passed."
        ));
        // The last paragraph is the one that ends the turn, so it alone is read.
        assert!(is_waiting_turn(
            "Everything ran and passed.\n\nOver to you before I continue."
        ));
    }

    #[test]
    fn a_planned_step_the_reply_never_names_is_not_asserted() {
        // The reported turn: the reply ends on the lock screen, so the three login steps are
        // planned and not claimed. Each must drop.
        let reply = "The admin UI is open and a re-check is running in the background. The login \
                     form is sitting behind the lock screen, so: please press Unlock in the console \
                     and the held tab will land on the plugin list.";
        assert!(!is_asserted_in_reply(
            "A new browser tab is opened on the site's admin login page",
            reply
        ));
        assert!(!is_asserted_in_reply(
            "The admin credentials are entered into the login form and submitted",
            reply
        ));
        assert!(!is_asserted_in_reply(
            "Logging in succeeds and lands past the login page",
            reply
        ));
        // The one thing the reply does claim survives even uncited.
        assert!(is_asserted_in_reply(
            "A re-check is dispatched in the background with the plugin list as its subject",
            reply
        ));
    }

    #[test]
    fn a_cited_criterion_is_kept_whatever_the_reply_says() {
        // Rule 1: the log is the proof, so a paraphrase must not drop a claim the gate exists for.
        let reply = "Ran the tests and all pass.";
        let cited = DerivedCriterion::citing("the test suite passes", Some(0));
        let plan = DerivedCriterion::citing("a browser tab is opened on the login page", None);
        let kept = keep_asserted(&[cited.clone(), plan], reply);
        assert_eq!(
            kept,
            vec![cited],
            "the cited claim stays, the plan step goes"
        );
    }

    #[test]
    fn a_wholesale_miss_keeps_the_whole_list() {
        // Rule 4: a reply phrased entirely differently is not evidence that every criterion was
        // invented, so the filter must not turn a strange reply into a free pass.
        let criteria = vec![
            DerivedCriterion::citing("the migrations are applied", None),
            DerivedCriterion::citing("the replica catches up", None),
        ];
        assert_eq!(keep_asserted(&criteria, "ok"), criteria);
    }

    #[test]
    fn only_the_final_paragraph_vouches_for_a_claim() {
        // An earlier paragraph is settled: a plan step named up top, then moved past by the ending.
        let reply = "I opened a browser tab on the login page.\n\nThe account is locked, so press \
                     Unlock.";
        assert!(
            !is_asserted_in_reply("a browser tab is opened on the login page", reply),
            "the step was named only above the final paragraph"
        );
        assert!(is_asserted_in_reply("the account is locked out", reply));
    }

    #[test]
    fn axis_a_is_reported_before_b_and_c() {
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.05),
            (AXIS_C_CHECK, 0.05),
        ]);
        let Evaluation::Blocked(verdict) = evaluate(&judge, &json!({}), true, false) else {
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
        assert_eq!(
            evaluate(&judge, &json!({}), true, false),
            Evaluation::Passed
        );
    }

    // --- #649 (A.2): the four-rung code fallback chain -----------------------------------------

    #[test]
    fn rung_one_proves_nothing_when_the_task_names_no_end_state() {
        // Silence in the task statement is not a proof of anything. An unstated acceptance has to
        // yield rung 4 (`Unreachable`), never `Proven` — otherwise a no-judge run would certify
        // itself off a task that asked nothing in the first place.
        let task = TaskStatement::from_text("look into why the release gate is flaky");
        assert_eq!(
            code_acceptance(&task, &[ToolCall::new("Bash", false, "ok")]),
            CodeFallback::Unreachable
        );
    }

    #[test]
    fn rung_one_never_touches_the_refusal_budget() {
        // Why rung 1 and rung 2 are separate functions: `code_acceptance` is pure, so a caller may
        // compute it on EVERY tool-free turn and consult the answer only if the judge turns out not
        // to answer. `code_evidence` SPENDS the run's execution-evidence cap, so asking it
        // unconditionally would let a run whose judge answers perfectly well burn that cap for
        // nothing. This row pins the split.
        let task = TaskStatement::from_text("stand up the app on localhost:3000");
        let calls = [ToolCall::new("Bash", false, "ok")
            .with_input("{\"command\":\"curl -sS http://localhost:3000/\"}")];
        let budget = EvidenceBudget::new();
        let _ = code_acceptance(&task, &calls);
        assert_eq!(
            budget.rejections(),
            0,
            "rung 1 must leave the execution-evidence budget untouched"
        );
    }

    // --- #680 lever 2 (2): the decisive check that lets a verification spawn be skipped ---------

    #[test]
    fn a_prose_task_proves_nothing_so_a_verifier_is_still_owed() {
        // The common case, and the one that must never skip: an ordinary prose task names no
        // end-state, so nothing has been proved and a verifier is exactly what is owed.
        let task = TaskStatement::from_text("look into why the release gate is flaky");
        let calls = [ToolCall::new("Bash", false, "ok")];
        assert!(decisive_check_passed(&task, &calls).is_none());
    }

    #[test]
    fn an_end_state_the_run_reached_is_a_passed_decisive_check() {
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let calls = [ToolCall::new("Bash", false, "<h1>hi</h1>")
            .with_input(r#"{"command":"curl -sS localhost:8080/hello.html"}"#)
            .with_effect(0, false)];
        let proof = decisive_check_passed(&task, &calls).expect("the check passed");
        assert_eq!(proof.id, 0, "the cited proof is the call that exercised it");
        assert!(!proof.failed, "a failed call is never cited as the proof");
    }

    #[test]
    fn an_end_state_the_run_never_reached_skips_nothing() {
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let calls = [ToolCall::new("Read", false, "notes")];
        assert!(
            decisive_check_passed(&task, &calls).is_none(),
            "no check ran, so a verifier still has work"
        );
    }

    #[test]
    fn a_failed_attempt_is_not_a_passed_check() {
        // Reaching for the end-state and missing is not passing the check.
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let calls = [ToolCall::new("Bash", true, "connection refused")
            .with_input(r#"{"command":"curl -sS localhost:8080/hello.html"}"#)
            .with_effect(0, false)];
        assert!(decisive_check_passed(&task, &calls).is_none());
    }

    #[test]
    fn the_skip_never_disagrees_with_the_deterministic_floor() {
        // The property the skip's safety rests on: it is composed from `unproved_goal` read the
        // other way, so any log it clears is a log the code chain could not have blocked.
        let task = TaskStatement::from_text("serve http://localhost:8080/hello.html");
        let reached = [ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"curl localhost:8080/hello.html"}"#)];
        let missed = [ToolCall::new("Read", false, "notes")];
        let failed = [ToolCall::new("Bash", true, "refused")
            .with_input(r#"{"command":"curl localhost:8080/hello.html"}"#)];
        for calls in [&reached[..], &missed[..], &failed[..]] {
            if decisive_check_passed(&task, calls).is_some() {
                assert!(
                    unproved_goal(&task, calls).is_none(),
                    "a skip must never outrun the floor: {calls:?}"
                );
            }
        }
    }

    #[test]
    fn rung_four_names_its_own_cause_and_keeps_the_445_opening() {
        // Rung 4 has to be countable ON ITS OWN (`judge_unreachable`, not another `unavailable`),
        // while still being the #445 non-answer: same marker, same operator off switch, same axis.
        // A harness reading the reason must find all of those facts in it.
        let reason = judge_unreachable_reason("no judge is armed for this run");
        assert!(
            reason.contains(JUDGE_UNREACHABLE),
            "the reported cause is its own value: {reason}"
        );
        assert_ne!(
            JUDGE_UNREACHABLE, "unavailable",
            "it must not collapse back into the value it replaces"
        );
        assert!(
            reason.contains(UNAVAILABLE_MARKER),
            "the #445 marker still identifies the non-answer: {reason}"
        );
        assert!(
            reason.contains("JACK_VERIFY_GATE=0"),
            "the operator's off switch is still named: {reason}"
        );
        assert!(
            reason.starts_with(&format!("({AXIS_UNAVAILABLE})")),
            "it still reports on the unavailable axis: {reason}"
        );
        assert!(
            reason.contains("does not prove the goal"),
            "it says WHAT failed, not merely that something did: {reason}"
        );
    }

    #[test]
    fn an_unanswered_judge_is_unavailable_not_a_pass() {
        // A completely absent answer: no judge, no reply, and an empty verdict map (every asked
        // check missing) must all be the same explicit non-answer, not a silent pass.
        for (label, judge) in [
            ("unreachable", FakeJudge::unreachable()),
            ("empty map", FakeJudge::answering(&[])),
        ] {
            let Evaluation::Unavailable(unavailable) = evaluate(&judge, &json!({}), true, false)
            else {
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
        let Evaluation::Unavailable(unavailable) = evaluate(&partial, &json!({}), true, false)
        else {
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
            let Evaluation::Unavailable(unavailable) = evaluate(&judge, &json!({}), true, false)
            else {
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
        let Evaluation::Blocked(first) = evaluate(&judge, &json!({}), true, false) else {
            panic!("first block");
        };
        assert_eq!(first.axis, AXIS_STATED);
        assert_eq!(
            evaluate(&judge, &json!({}), false, false),
            Evaluation::Passed,
            "a repeated stated-but-not-done must not re-block"
        );
        let still_a = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.01),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.01),
        ]);
        let Evaluation::Blocked(reblock) = evaluate(&still_a, &json!({}), false, false) else {
            panic!("A may re-block");
        };
        assert_eq!(reblock.axis, AXIS_VERIFICATION);
    }

    #[test]
    fn axis_d_blocks_only_when_the_caller_allows_it() {
        // The #132 defect: a reply that honestly said a requirement was still unmet passed the
        // gate, so an unattended run quit with 97% of its budget unspent. Axis (D) is the question.
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
            (AXIS_D_CHECK, 0.02),
        ]);
        let Evaluation::Blocked(verdict) = evaluate(&judge, &json!({}), true, true) else {
            panic!("an admitted unmet requirement must block where the caller allows it");
        };
        assert_eq!(verdict.axis, AXIS_DECLARED_UNMET);
        assert!(verdict.reason.contains("(D)"));
        // Disarmed — interactive, or no budget left — the same answer passes, as before #132.
        assert_eq!(
            evaluate(&judge, &json!({}), true, false),
            Evaluation::Passed
        );
    }

    #[test]
    fn axis_d_silence_is_a_pass_not_a_block() {
        // A reply claiming completion says nothing about an unmet requirement: (D) must stay out of
        // the way rather than demand a positive claim of success.
        let judge = FakeJudge::answering(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
            (AXIS_D_CHECK, 0.99),
        ]);
        assert_eq!(evaluate(&judge, &json!({}), true, true), Evaluation::Passed);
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

    /// #650 (A.4): the predicate the headless `end_turn` gate asks. Both arms, because the refusal
    /// is only safe if it is silent when the task names nothing — §A.5's boundary, and the shape
    /// that would otherwise refuse every ordinary prose task forever.
    #[test]
    fn an_unproved_goal_is_named_and_a_proved_one_is_silent() {
        // The task names an artifact and the run never touched it: refused, and the refusal names
        // the artifact rather than speaking in general terms.
        let task = TaskStatement::from_text("write the summary to results.csv when done");
        let refusal = unproved_goal(&task, &[]).expect("an untouched named artifact is unproved");
        assert!(
            refusal.contains("results.csv"),
            "the refusal must name what is missing: {refusal}"
        );

        // The same task, with the artifact exercised: nothing to refuse, so the headless turn is
        // accepted exactly as it was before #650.
        let calls = vec![ToolCall::new("Write", false, "wrote results.csv")
            .with_input("results.csv")
            .with_effect(0, true)];
        assert_eq!(
            unproved_goal(&task, &calls),
            None,
            "a proved goal must not be refused"
        );

        // A task that names no checkable end-state yields nothing: "nothing named ⇒ nothing
        // refused" (§A.5). This is the over-blocking arm — without it the gate could refuse every
        // task whose acceptance is prose.
        let prose = TaskStatement::from_text("refactor the parser so it is easier to follow");
        assert_eq!(
            unproved_goal(&prose, &[]),
            None,
            "a task naming no end-state must never be refused"
        );
    }

    /// #956 (1): a pooled row's own line settles the lead's endpoint goal, and the brief beside it
    /// does not. The brief names the port whether or not the child ever reached it, so a row that
    /// ran nothing must not close the goal its parent set.
    #[test]
    fn a_pooled_rows_line_proves_an_endpoint_the_brief_only_names() {
        let task = TaskStatement::from_text("stand up the app on localhost:3000");
        let quiet = ToolCall::new("Agent", false, "spawned")
            .with_input("serve the app on localhost:3000")
            .with_effect(0, false)
            .with_child_lines(vec!["collected 3 items".to_string()]);
        assert!(
            unexercised_end_state(&task, &[quiet]).is_some(),
            "the brief naming the port is not proof the row reached it"
        );
        let proved = ToolCall::new("Agent", false, "spawned")
            .with_input("serve the app on localhost:3000")
            .with_effect(0, false)
            .with_child_lines(vec!["curl -s localhost:3000 -> 200 OK".to_string()]);
        assert_eq!(
            unexercised_end_state(&task, &[proved]),
            None,
            "the row's own line is the observation"
        );
    }

    /// #956 (1), the empty case: a spawn whose child printed NOTHING settles an ARTIFACT by nothing.
    /// Its `input` is the brief, and the brief names the file whether or not the child ever wrote it,
    /// so falling back to it lets a child whose calls all failed — or that did nothing at all — close
    /// the goal its parent set. That is exactly the case the fallback in [`ToolCall::haystack`] used
    /// to let through.
    #[test]
    fn a_spawn_with_no_child_lines_settles_no_artifact_by_its_brief() {
        let task = TaskStatement::from_text("write the counts to counts.txt");
        let bare = ToolCall::new("Agent", false, "spawned")
            .with_input("write the counts to counts.txt and report")
            .with_effect(0, false);
        assert!(
            unexercised_end_state(&task, std::slice::from_ref(&bare)).is_some(),
            "the brief naming counts.txt is not proof the row wrote it"
        );
        let proved = bare.with_child_lines(vec!["wrote 3 lines to counts.txt".to_string()]);
        assert!(
            unexercised_end_state(&task, &[proved]).is_none(),
            "the row's own line is the observation"
        );
    }

    /// The same hole on the wildcard arm, which reads the input's own tokens rather than the
    /// haystack — so it has to be closed there too, or `settings*.json` still settles on the brief.
    #[test]
    fn a_spawn_with_no_child_lines_settles_no_wildcard_artifact_by_its_brief() {
        let task = TaskStatement::from_text("write the output to settings*.json");
        let bare = ToolCall::new("Agent", false, "spawned")
            .with_input("write the output to config/settings.local.json")
            .with_effect(0, false);
        assert!(
            unexercised_end_state(&task, &[bare]).is_some(),
            "a wildcard fitting only the brief is not touched"
        );
    }

    /// The control this must not over-tighten: an ordinary call with no child lines is still judged
    /// on its own input, because when the lead runs the command itself that input IS the evidence.
    #[test]
    fn an_ordinary_call_without_child_lines_still_settles_an_artifact_by_its_input() {
        let task = TaskStatement::from_text("write the counts to counts.txt");
        let own = ToolCall::new("Bash", false, "ok")
            .with_input(r#"{"command":"printf 'a\nb\n' > counts.txt"}"#)
            .with_effect(0, true);
        assert!(
            unexercised_end_state(&task, &[own]).is_none(),
            "the lead's own command is its own evidence"
        );
    }

    /// #956 (1), the empty case: a spawn whose child printed NOTHING settles an ENDPOINT by nothing.
    /// The brief names the port whether or not the child ever reached it, so a child whose calls all
    /// failed — or that has not reported yet, because it is still running in the background — proves
    /// no endpoint. "No evidence yet" is not a failure; it is simply not evidence.
    #[test]
    fn a_spawn_with_no_child_lines_proves_no_endpoint_by_its_brief() {
        let task = TaskStatement::from_text("stand up the app on localhost:3000");
        let still_running = ToolCall::new("Agent", false, "spawned")
            .with_input("serve the app on localhost:3000 and curl it")
            .with_effect(0, false);
        assert!(
            unexercised_end_state(&task, &[still_running]).is_some(),
            "a row still in the background has no evidence yet"
        );
    }

    /// #650: a task that ends the sentence with a full stop after the filename still yields the
    /// artifact. Before this, `report.html.` was read as the extension `html.`, matched nothing,
    /// and the task carried NO criterion — so neither the #600 done-check nor #650's headless
    /// `end_turn` gate had anything to prove against and both were silently inert.
    #[test]
    fn an_artifact_ending_the_sentence_is_still_recognised() {
        let task = TaskStatement::from_text("Write the summary to report.html.");
        assert_eq!(
            task.criteria,
            vec![Criterion::Artifact {
                name: "report.html".to_string()
            }],
            "a sentence-final period is punctuation, not part of the extension"
        );
        // And the same statement without the period keeps behaving exactly as it did.
        let no_stop = TaskStatement::from_text("Write the summary to report.html");
        assert_eq!(task.criteria, no_stop.criteria);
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

    /// #779, from the operator's tg-setup transcript (06:29Z): a brief told a read-only helper
    /// "do not read the project's info.txt (it holds secrets)". The reply then named `info.txt`
    /// only to RESTATE the prohibition, and the (A) check ordered the helper to "serve it and
    /// fetch it" — a file the brief had just marked as unreadable, so the extra rounds argued a
    /// point that was never a deliverable.
    ///
    /// The brief is the only thing that can settle it, and it says "do not read": a path under a
    /// negation is an INPUT whose absence is the task's own premise, never an artifact to produce.
    #[test]
    fn a_path_the_brief_forbids_reading_is_not_an_artifact() {
        let brief = "READ-ONLY web research task. Do not connect to any host, do not edit any \
                     file, do not read the project's info.txt (it holds secrets). You are only \
                     producing a written report as your final message.";
        let task = TaskStatement::from_text(brief);
        assert!(
            !task
                .criteria
                .iter()
                .any(|c| matches!(c, Criterion::Artifact { name } if name.contains("info.txt"))),
            "a file the brief forbade reading must yield no artifact criterion, got {:?}",
            task.criteria
        );
        // The prohibition must not take an ordinary output brokered by the same sentence with it:
        // "do not read X, write Y" leaves Y as the deliverable.
        let both = TaskStatement::from_text(
            "Do not read the project's info.txt (it holds secrets), write the report to out.md.",
        );
        assert_eq!(
            both.criteria,
            vec![Criterion::Artifact {
                name: "out.md".to_string()
            }],
            "the output named beside the prohibition is still the deliverable"
        );
    }

    // --- #956: a file NAMED is not automatically a file to PRODUCE -------------------------------

    /// Rule (a): a TEXT file the ask names is settled by being read. The sample had 94 refusals on a
    /// file the run had already read; a `.md` is worn, not run, so reading it is the whole ask.
    #[test]
    fn a_text_file_that_was_read_satisfies_its_artifact_criterion() {
        let call = ToolCall::new("Read", false, "…").with_input("885-v2.md");
        assert!(artifact_targeted("885-v2.md", &call));
        // Written, same answer.
        let wrote = ToolCall::new("Write", false, "…").with_input("885-v2.md");
        assert!(artifact_targeted("885-v2.md", &wrote));
        // And named inside a command, which is how a shell serves it.
        let shell = ToolCall::new("Bash", false, "…").with_input("wc -l 885-v2.md");
        assert!(artifact_targeted("885-v2.md", &shell));
    }

    /// A tool that only LISTS the file does not touch it — the report a `Glob` found and nobody
    /// opened is one of the five right refusals of the sample and must stay refused.
    #[test]
    fn a_file_only_found_by_a_glob_is_still_untouched() {
        let call = ToolCall::new("Glob", false, "885-v2.md").with_input("**/885-v2.md");
        assert!(!artifact_targeted("885-v2.md", &call));
    }

    /// **#982 red**: a file tool whose NAME the check has never heard of still touches the file.
    ///
    /// Rule (a) listed the literal names `Read | Write | Edit | Bash`, so the stub's own `read_file`
    /// — and any operator tool set that spells its file tools its own way — touched nothing, and a
    /// run whose goal WAS proved had its end refused round after round (11 calls instead of 2). The
    /// question is inverted now: everything except a listing tool addresses a file when its input
    /// carries a path.
    #[test]
    fn a_file_tool_by_an_unknown_name_still_touches_the_file() {
        let other = ToolCall::new("read_file", false, "…").with_input("{\"path\":\"report.html\"}");
        assert!(
            artifact_targeted("report.html", &other),
            "a file tool the list never heard of still reads the file"
        );
        // The listing tools stay out, whatever they are called — that is the five-right-refusals
        // half, and a `Grep` hit is a line, not the report.
        for listing in ["Glob", "Grep", "LS"] {
            let call = ToolCall::new(listing, false, "report.html").with_input("**/report.html");
            assert!(
                !artifact_targeted("report.html", &call),
                "{listing} only lists the file"
            );
        }
        // A shell tool still counts on its command line, as the lanes spell reads.
        let shell = ToolCall::new("Bash", false, "…").with_input("cat report.html");
        assert!(artifact_targeted("report.html", &shell));
    }

    /// Rule (a), the runnable half: a script WRITTEN and never started has not been exercised, and
    /// that is what this check exists for. Starting it settles it.
    #[test]
    fn a_script_written_and_never_started_is_still_refused() {
        let wrote = ToolCall::new("Write", false, "…").with_input("h/09_extract.py");
        assert!(!artifact_targeted("09_extract.py", &wrote));
        for started in [
            "python3 h/09_extract.py",
            "./09_extract.py",
            "bash run.sh && true",
            "sh -e verify.sh",
        ] {
            let call = ToolCall::new("Bash", false, "…").with_input(started);
            let name = if started.contains("run.sh") {
                "run.sh"
            } else if started.contains("verify.sh") {
                "verify.sh"
            } else {
                "09_extract.py"
            };
            assert!(
                artifact_targeted(name, &call),
                "{started:?} starts {name}, so the criterion is satisfied"
            );
        }
    }

    /// Rule (b): a wildcard is a set, and the harness never expands it — so one concrete file that
    /// fits is enough. With nothing fitting, the wildcard is not an artifact that can be met.
    #[test]
    fn a_wildcard_is_satisfied_by_a_concrete_file_that_fits_it() {
        let call = ToolCall::new("Read", false, "…").with_input("config/settings.local.json");
        assert!(artifact_targeted("settings*.json", &call));
        // A file that merely shares the prefix does not fit the whole pattern.
        let near = ToolCall::new("Read", false, "…").with_input("settings.md");
        assert!(!artifact_targeted("settings*.json", &near));
    }

    /// Rule (c): a file the ask only names as a place to read or to take information from is an
    /// INPUT, not an output. An output verb keeps it; an unclear case keeps today's behaviour.
    #[test]
    fn a_file_named_only_as_a_place_to_read_is_no_artifact() {
        for ask in [
            "Answer the question, the rules are in NOTES.md",
            "Read the settings in settings.json and explain them",
            "Look at AGENTS.md before you start",
            "Follow the conventions in contributors.md, according to the team",
        ] {
            let task = TaskStatement::from_text(ask);
            assert!(
                !task
                    .criteria
                    .iter()
                    .any(|c| matches!(c, Criterion::Artifact { .. })),
                "{ask:?} names only a place to read, got {:?}",
                task.criteria
            );
        }
        // The output beside it is still the deliverable.
        let both = TaskStatement::from_text(
            "Read the rules in NOTES.md, then write the report to out.md.",
        );
        assert_eq!(
            both.criteria,
            vec![Criterion::Artifact {
                name: "out.md".to_string()
            }],
            "the output named beside the read is still an artifact"
        );
    }

    /// Rule (d): a refusal by the read budget is a limit, not something the work got wrong — the
    /// last call is refused and the run is still not in error.
    #[test]
    fn a_read_budget_refusal_is_no_error_of_the_work() {
        let refused = ToolCall::new("Read", true, "<read-budget> spent")
            .with_input("a.md")
            .with_refusal(true);
        assert_eq!(terminal_error(&[refused], &[]), None);
        // The control: the same failure WITHOUT the refusal mark is a real error.
        let plain = ToolCall::new("Read", true, "No such file").with_input("a.md");
        assert!(terminal_error(&[plain], &[]).is_some());
    }

    /// **#956 (d), second arm**: a state-changing call the harness REFUSED is no error to repair.
    ///
    /// Measured (run 6): three axis-A refusals, and every one of the nine errors behind them was a
    /// `failure=guard-refused` call — a shim stopping a command inside a helper, where nobody asked
    /// the file anything. The first arm already skipped `refused`; this arm did not, so a refused
    /// WRITE kept coming back as an unrepaired error however often it was refused.
    #[test]
    fn a_refused_state_changing_call_is_no_error_to_repair() {
        let refused_write = ToolCall::new("Bash", true, "REFUSED: local builds are banned")
            .with_input(r#"{"command":"cargo test"}"#)
            .with_effect(0, true)
            .with_refusal(true);
        assert_eq!(terminal_error(&[refused_write], &[]), None);
        // The control: the same failed write WITHOUT the mark is a real error, so #722 still blocks
        // on a genuine "Read-only file system".
        let plain = ToolCall::new("Bash", true, "Read-only file system")
            .with_input(r#"{"command":"cargo test"}"#)
            .with_effect(0, true);
        assert!(terminal_error(&[plain], &[]).is_some());
    }

    /// Rule (d), second half: the same command succeeding later has repaired the error.
    #[test]
    fn the_same_command_succeeding_later_repairs_the_error() {
        let failed = ToolCall::new("Bash", true, "ssh: connect refused")
            .with_input(r#"{"command":"ssh host 'ls'"}"#)
            .with_effect(0, true);
        let repaired =
            ToolCall::new("Bash", false, "ok").with_input(r#"{"command":"ssh   host 'ls'"}"#);
        assert_eq!(terminal_error(&[failed.clone(), repaired], &[]), None);
        // Nothing after it: the state change really did not happen.
        assert!(terminal_error(&[failed], &[]).is_some());
        // A DIFFERENT command succeeding says nothing about this one.
        let other = ToolCall::new("Bash", false, "ok").with_input(r#"{"command":"git status"}"#);
        assert!(terminal_error(&[failed_clone(), other], &[]).is_some());
    }

    /// A failed call that changed state, for the (d) rows that need one fresh copy each.
    fn failed_clone() -> ToolCall {
        ToolCall::new("Bash", true, "ssh: connect refused")
            .with_input(r#"{"command":"ssh host 'ls'"}"#)
            .with_effect(0, true)
    }

    /// Rule (e): the same refusal for the same file, at most once per run. One settings file used to
    /// cost ten refusals; the second time the criterion is let go and only the log records it.
    #[test]
    fn the_same_refusal_for_the_same_file_is_handed_back_once() {
        let mut latch = ArtifactRefusals::default();
        let reason =
            "the task names this output artifact — config/settings.local.json — and every \
                      attempt to exercise it in this run returned an error";
        let file = ArtifactRefusals::file(reason).expect("the file sits between the dashes");
        assert_eq!(file, "config/settings.local.json");
        assert!(latch.first(file), "the first refusal is handed back");
        assert!(!latch.first(file), "the second is let go");
        // A different file is its own first time.
        assert!(latch.first("report.md"));
        // A reason from another arm carries no file, so the latch cannot swallow it.
        assert_eq!(
            ArtifactRefusals::file("a tool result in this run was an ERROR"),
            None
        );
    }

    /// The five RIGHT refusals of the sample must STAY refused: each is a file the run did not
    /// really exercise, and the new rules must not hand them over.
    #[test]
    fn the_right_refusals_of_the_sample_stay_refused() {
        let task = TaskStatement::from_text("Write the report to 885-v2.md");
        // 1. Found by a Grep and never opened.
        let grepped = vec![ToolCall::new("Grep", false, "885-v2.md").with_input("**/*.md")];
        assert!(unexercised_end_state(&task, &grepped).is_some());
        // 2. Never touched at all.
        assert!(unexercised_end_state(&task, &[]).is_some());
        // 3. Only a FAILED read, with nothing after it.
        let failed = vec![ToolCall::new("Read", true, "No such file").with_input("885-v2.md")];
        assert!(unexercised_end_state(&task, &failed).is_some());
        // 4. A script named and written but never started. A script is not on the extractor's list
        // (nothing can START a `.py` by reading it), so this half is the runnable arm itself.
        let wrote = ToolCall::new("Write", false, "ok")
            .with_input("h/09_extract.py")
            .with_effect(0, true);
        assert!(
            !artifact_targeted("h/09_extract.py", &wrote),
            "a written script that never ran has not been exercised"
        );
        // 5. A wildcard nothing in the run fits.
        let wild = TaskStatement::from_text("Write settings*.json");
        let near = vec![ToolCall::new("Read", false, "…").with_input("README.md")];
        assert!(unexercised_end_state(&wild, &near).is_some());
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

    /// #634: a `file:line` cite in the task statement is a source location, not a served endpoint.
    ///
    /// The scan takes the `[a-z0-9.-]` run before `:` as the host, so a review brief naming
    /// `isolated.py:1354` became endpoint `isolated.py:1354` and the stop-gate blocked the turn on
    /// an endpoint nothing serves. A host whose last dotted label is a known source-file extension
    /// is a file reference, never a host; real endpoints still yield their criterion.
    #[test]
    fn a_file_line_citation_is_never_read_as_a_served_endpoint() {
        for prose in [
            "review isolated.py:1354 and report the bug",
            "check crates/jack-core/src/verify.rs:807, which is where it lives",
            "crates/jack-core/src/verify.rs:1354 is the offending line",
            "the helper at foo.ts:42 is wrong",
        ] {
            let task = TaskStatement::from_text(prose);
            assert!(
                task.criteria
                    .iter()
                    .all(|c| !matches!(c, Criterion::Endpoint { .. })),
                "{prose:?} must yield no endpoint, got {:?}",
                task.criteria
            );
        }

        let task = TaskStatement::from_text(
            "serve it on localhost:8080, http://127.0.0.1:3000/ and api.example.com:8443",
        );
        let hosts: Vec<(String, u16)> = task
            .criteria
            .iter()
            .filter_map(|c| match c {
                Criterion::Endpoint { host, port, .. } => Some((host.clone(), *port)),
                Criterion::Artifact { .. } => None,
            })
            .collect();
        assert!(
            hosts.contains(&("localhost".to_string(), 8080)),
            "localhost:8080 must still be an endpoint, got {hosts:?}"
        );
        assert!(
            hosts.contains(&("127.0.0.1".to_string(), 3000)),
            "http://127.0.0.1:3000 must still be an endpoint, got {hosts:?}"
        );
        assert!(
            hosts.contains(&("api.example.com".to_string(), 8443)),
            "api.example.com:8443 must still be an endpoint, got {hosts:?}"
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
        DerivedCriterion::citing(text, evidence)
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
                missing: None,
            }]
        );
        assert_eq!(
            Unverified::NoEvidence {
                text: String::new(),
                missing: None,
            }
            .id(),
            None
        );
    }

    /// **#997 (B) RED — run 6, run 8 and 0.2.5996 run 8**: "Not verified yet: … prints 462" although
    /// the call printing 462 and its output were both in the log. The deriver cited nothing, and the
    /// code never searched on its own, so an answerable goal was refused with no look at all.
    #[test]
    fn an_uncited_goal_whose_literal_the_log_holds_is_not_refused() {
        let calls = vec![ToolCall::new("Bash", false, "462")
            .with_input(r#"{"command":"python3 -c 'print(11*42)'"}"#)
            .with_effect(0, false)];
        assert_eq!(
            check_citations(&[citing("the command prints \"462\"", None)], &calls),
            Vec::new(),
            "the call and its 462 are both in the log, so the code finds it"
        );
    }

    /// Control for the same rule: a goal with no literal in it ("the work is done properly") is not
    /// answerable by a search, so it keeps the refusal exactly as before.
    #[test]
    fn an_uncited_goal_with_no_literal_is_still_refused() {
        assert_eq!(
            check_citations(&[citing("the work is done properly", None)], &sshd_run()),
            vec![Unverified::NoEvidence {
                text: "the work is done properly".to_string(),
                missing: None,
            }]
        );
    }

    /// Control for the same rule: the literal stands only in the model's own REPLY, never in a call,
    /// so the search cannot find it and the goal is still refused.
    #[test]
    fn a_literal_only_in_the_reply_is_still_refused() {
        assert_eq!(
            check_citations(&[citing("the command prints \"462\"", None)], &sshd_run()),
            vec![Unverified::NoEvidence {
                text: "the command prints \"462\"".to_string(),
                missing: None,
            }],
            "no call printed 462"
        );
    }

    /// **#997 review (1) RED**: `echo 462` only spells the number in its own input, so it proves
    /// nothing — the input says what was ASKED, and a print repeats what was given. Its excerpt holds
    /// `462` all the same, so the `prints_its_own_text` bar is what stops it.
    #[test]
    fn an_echo_of_the_literal_is_not_a_proof() {
        let echo = vec![ToolCall::new("Bash", false, "462")
            .with_input(r#"{"command":"echo 462"}"#)
            .with_effect(0, false)];
        assert_eq!(
            check_citations(&[citing("the command prints \"462\"", None)], &echo),
            vec![Unverified::NoEvidence {
                text: "the command prints \"462\"".to_string(),
                missing: None,
            }],
            "an echo repeats the model's own words"
        );
    }

    /// **#997 review (1) RED**: the literal in the ARGUMENTS only — `grep -c` puts the number in its
    /// input and prints a count, so the call printed nothing that shows 462.
    #[test]
    fn a_grep_that_only_names_the_literal_in_its_arguments_is_not_a_proof() {
        let count = vec![ToolCall::new("Bash", false, "3")
            .with_input(r#"{"command":"grep -c 462 notes.txt"}"#)
            .with_effect(0, false)];
        assert_eq!(
            check_citations(&[citing("the command prints \"462\"", None)], &count),
            vec![Unverified::NoEvidence {
                text: "the command prints \"462\"".to_string(),
                missing: None,
            }],
            "the input proves nothing on its own"
        );
    }

    /// **#997 review (3) RED**: a substring hit is not a token — 14620 is not 462, and 4.462 is a
    /// decimal, not the number.
    #[test]
    fn a_longer_number_holding_the_literal_is_not_a_proof() {
        for printed in ["14620", "4.462", "4620"] {
            let call = vec![ToolCall::new("Bash", false, printed)
                .with_input(r#"{"command":"python3 -c 'print(x)'"}"#)
                .with_effect(0, false)];
            assert_eq!(
                check_citations(&[citing("the command prints \"462\"", None)], &call),
                vec![Unverified::NoEvidence {
                    text: "the command prints \"462\"".to_string(),
                    missing: None,
                }],
                "{printed} is not 462"
            );
        }
    }

    /// **#997 review (2) RED**: a goal naming two literals needs BOTH. The one that is absent refuses,
    /// and the refusal NAMES it, so the steer says what to show rather than repeating the goal.
    #[test]
    fn a_goal_naming_two_literals_needs_both() {
        let only_the_first = vec![ToolCall::new("Bash", false, "462")
            .with_input(r#"{"command":"python3 -c 'print(11*42)'"}"#)
            .with_effect(0, false)];
        assert_eq!(
            check_citations(
                &[citing(
                    "Job 1 prints \"462\" and Job 2 prints \"663\"",
                    None
                )],
                &only_the_first
            ),
            vec![Unverified::NoEvidence {
                text: "Job 1 prints \"462\" and Job 2 prints \"663\"".to_string(),
                missing: Some("663".to_string()),
            }],
            "job 1's output does not prove job 2"
        );
        // Both present, in two calls: the goal is cited, and nothing is refused.
        let both = vec![
            ToolCall::new("Bash", false, "462")
                .with_input(r#"{"command":"python3 -c 'print(11*42)'"}"#)
                .with_effect(0, false),
            ToolCall::new("Bash", false, "663")
                .with_input(r#"{"command":"python3 -c 'print(13*17*3)'"}"#)
                .with_effect(1, false),
        ];
        assert_eq!(
            check_citations(
                &[citing(
                    "Job 1 prints \"462\" and Job 2 prints \"663\"",
                    None
                )],
                &both
            ),
            Vec::new()
        );
    }

    /// **#997 review (1) GREEN**: a pooled helper — the Agent entry carries the CHILD's own line, and
    /// the brief is not the evidence. This is the shape the measure actually failed on.
    #[test]
    fn a_pooled_helpers_printed_line_is_found_by_the_log_look() {
        let pooled = vec![ToolCall::new("Agent", false, "Job 1 complete.")
            .with_input("the brief, naming python3 -c print")
            .with_child_lines(vec!["462".into()])
            .with_effect(0, false)];
        assert_eq!(
            check_citations(&[citing("the command prints \"462\"", None)], &pooled),
            Vec::new(),
            "the child's own line is evidence; the brief is not"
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
            .map(|_| Unverified::NoEvidence {
                text: long.clone(),
                missing: None,
            })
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
    fn a_model_assertion_never_closes_a_goal() {
        // **#609 Stage 0, the heart of it.** The claim cites a call that is real, successful and
        // fresh — #600 accepts ALL THREE and would wave this through. What it is not, is evidence:
        // the source is the model's own say-so. So `prove_goal` refuses it by name.
        let calls = vec![
            ToolCall::new("Bash", false, "tests pass").with_effect(0, false),
            ToolCall::new("Bash", false, "the parser fix is correct").with_effect(1, false),
        ];
        let criterion = DerivedCriterion::claiming(
            "the parser bug is fixed",
            Evidence::Observation {
                what: "the parser bug is fixed".into(),
                id: 1,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::ModelAssertion,
                measured: None,
            },
        );
        // #600 alone: the citation is valid, so nothing is unverified. This is the state that
        // existed BEFORE Stage 0 and let the false "done" through — the test proves the gate is
        // doing work, not merely agreeing with the old code.
        assert_eq!(
            check_citations(std::slice::from_ref(&criterion), &calls),
            Vec::new(),
            "the citation itself is real, successful and fresh"
        );
        let unverified = prove_goal(std::slice::from_ref(&criterion), &calls);
        assert_eq!(unverified.len(), 1, "the model assertion is refused");
        assert!(
            matches!(unverified[0], Unverified::NotEvidence { .. }),
            "refused on evidence grounds, not citation grounds: {:?}",
            unverified[0]
        );
        assert!(
            unverified[0].explain().contains("model's own assertion"),
            "the refusal names what was wrong: {}",
            unverified[0].explain()
        );
        assert!(
            !all_goals_proved(std::slice::from_ref(&criterion), &calls),
            "the goal stays open"
        );
    }

    #[test]
    fn an_observed_observation_by_an_observing_source_closes_a_goal() {
        // The positive side: the gate must not refuse everything. Each of the four observing
        // sources is exercised, because §4 names exactly four and a closed set is only correct if
        // every member of it passes.
        let calls = vec![ToolCall::new("Bash", false, "tests pass").with_effect(0, false)];
        for source in [
            EvidenceSource::TestRunner,
            EvidenceSource::Compiler,
            EvidenceSource::Ci,
            EvidenceSource::AcceptanceScript,
        ] {
            let criterion = DerivedCriterion::claiming(
                "the parser bug is fixed",
                Evidence::Observation {
                    what: "the parser bug is fixed".into(),
                    id: 0,
                    confidence: EvidenceConfidence::Observed,
                    source,
                    measured: None,
                },
            );
            assert!(
                all_goals_proved(std::slice::from_ref(&criterion), &calls),
                "{source:?} observed the result and must close the goal"
            );
        }
    }

    #[test]
    fn an_artifact_closes_a_goal() {
        // §4's first bullet, and it does not care about a confidence or a source — a produced file
        // is evidence by having been produced.
        let calls = vec![ToolCall::new("Write", false, "ok").with_effect(0, true)];
        let criterion = DerivedCriterion::claiming(
            "results.csv was written",
            Evidence::Artifact {
                what: "results.csv".into(),
                id: 0,
            },
        );
        assert!(all_goals_proved(std::slice::from_ref(&criterion), &calls));

        // And a claimed artifact whose call FAILED is still refused — evidence of the right KIND
        // does not rescue evidence of a call that did not work. That is #600's rule and `prove_goal`
        // composes it rather than overriding it.
        let failed = vec![ToolCall::new("Write", true, "permission denied").with_effect(0, true)];
        let unverified = prove_goal(std::slice::from_ref(&criterion), &failed);
        assert!(
            matches!(unverified[0], Unverified::Failed { .. }),
            "{unverified:?}"
        );
    }

    #[test]
    fn an_inferred_observation_does_not_close_a_goal() {
        // A source that did observe once is not enough on its own: §4 requires `confidence =
        // observed`. Inferring from a test run what a different goal must be true is not observing
        // THAT goal, and the gate says so rather than treating any test-runner citation as a pass.
        let calls = vec![ToolCall::new("Bash", false, "tests pass").with_effect(0, false)];
        let criterion = DerivedCriterion::claiming(
            "the API is backwards compatible",
            Evidence::Observation {
                what: "the API is backwards compatible".into(),
                id: 0,
                confidence: EvidenceConfidence::Inferred,
                source: EvidenceSource::TestRunner,
                measured: None,
            },
        );
        assert!(!all_goals_proved(std::slice::from_ref(&criterion), &calls));
    }

    #[test]
    fn a_goal_cannot_be_stamped_below_its_measured_threshold() {
        // §4's quantitative guard, both directions. The call is real, successful, fresh and from an
        // observing source — the ONLY thing wrong is the number.
        let calls = vec![ToolCall::new("Bash", false, "12 passed; 3 failed").with_effect(0, false)];
        let failing = DerivedCriterion::claiming(
            "0 tests fail",
            Evidence::Observation {
                what: "0 tests fail".into(),
                id: 0,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::TestRunner,
                measured: Some(Measurement {
                    bound: Bound::AtMost { value: 0.0 },
                    reported: 3.0,
                }),
            },
        );
        let unverified = prove_goal(std::slice::from_ref(&failing), &calls);
        assert_eq!(unverified.len(), 1, "3 failing tests is below a bar of 0");
        assert!(
            unverified[0].explain().contains("at most 0"),
            "the refusal quotes the bar it missed: {}",
            unverified[0].explain()
        );
        assert!(
            unverified[0].explain().contains("below the goal's bar"),
            "and says the measurement fell short: {}",
            unverified[0].explain()
        );

        // The same goal with a measurement that MEETS the bar closes, so the guard blocks only the
        // shortfall and not the goal.
        let passing = DerivedCriterion::claiming(
            "0 tests fail",
            Evidence::Observation {
                what: "0 tests fail".into(),
                id: 0,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::TestRunner,
                measured: Some(Measurement {
                    bound: Bound::AtMost { value: 0.0 },
                    reported: 0.0,
                }),
            },
        );
        assert!(all_goals_proved(std::slice::from_ref(&passing), &calls));

        // `coverage ≥ N` is the other direction, and the example §4 names.
        let coverage = |reported: f64| {
            DerivedCriterion::claiming(
                "coverage is at least 90%",
                Evidence::Observation {
                    what: "coverage is at least 90%".into(),
                    id: 0,
                    confidence: EvidenceConfidence::Observed,
                    source: EvidenceSource::Ci,
                    measured: Some(Measurement {
                        bound: Bound::AtLeast { value: 90.0 },
                        reported,
                    }),
                },
            )
        };
        assert!(!all_goals_proved(
            std::slice::from_ref(&coverage(89.9)),
            &calls
        ));
        assert!(all_goals_proved(
            std::slice::from_ref(&coverage(90.0)),
            &calls
        ));
        assert!(all_goals_proved(
            std::slice::from_ref(&coverage(93.5)),
            &calls
        ));
    }

    #[test]
    fn an_unclassified_criterion_keeps_the_600_verdict_unchanged() {
        // Backwards compatibility, and the reason Stage 0 can ship flag-off safely: a deriver that
        // has not started classifying evidence produces `claim: None`, and the gate is inert for
        // it. The #600 verdict is the whole answer, exactly as before.
        //
        // The log is shaped so the two ids differ ONLY in freshness: the `Bash` is a read, the
        // `Write` is the boundary. Citing the boundary itself is fresh (a call cannot invalidate
        // itself); citing the read before it is stale. If the ids were the other way round this row
        // would pass for the wrong reason.
        let calls = vec![
            ToolCall::new("Bash", false, "tests pass").with_effect(0, false),
            ToolCall::new("Write", false, "ok").with_effect(1, true),
        ];
        let good = citing("tests pass", Some(1));
        let bad = citing("tests pass", Some(0));
        assert_eq!(prove_goal(std::slice::from_ref(&good), &calls), Vec::new());
        assert_eq!(
            prove_goal(std::slice::from_ref(&bad), &calls).len(),
            1,
            "an unclassified criterion is still held to #600's freshness rule"
        );
    }

    #[test]
    fn a_claim_that_names_one_call_and_cites_another_is_refused() {
        // Two ids for one claim cannot be checked by code, so it is refused rather than guessed at:
        // the safe direction for a gate.
        let calls = vec![
            ToolCall::new("Bash", false, "tests pass").with_effect(0, false),
            ToolCall::new("Bash", false, "also fine").with_effect(1, false),
        ];
        let mut criterion = DerivedCriterion::claiming(
            "tests pass",
            Evidence::Artifact {
                what: "tests pass".into(),
                id: 0,
            },
        );
        criterion.evidence = Some(1);
        let unverified = prove_goal(std::slice::from_ref(&criterion), &calls);
        assert_eq!(unverified.len(), 1);
        assert!(
            matches!(unverified[0], Unverified::NotEvidence { .. }),
            "a self-contradicting claim is not checkable: {unverified:?}"
        );
    }

    #[test]
    fn the_609_refusal_names_what_would_count() {
        // The steer is the model's correction instruction, so it has to say what evidence WOULD be
        // acceptable — not merely that the claim was refused.
        let items = vec![Unverified::NotEvidence {
            text: "the parser bug is fixed".into(),
            id: 3,
            detail: "the observation cited cannot close the goal: its source is the model's own \
                     assertion (ModelAssertion), and a model assertion is never evidence"
                .into(),
        }];
        let refusal = prove_goal_refusal(&items);
        assert!(refusal.contains("the parser bug is fixed"));
        assert!(
            refusal.contains("test runner, the compiler, CI, or an acceptance script"),
            "it names the four observing sources: {refusal}"
        );
        assert!(
            refusal.contains("Your own statement that it is done is not evidence"),
            "it says the model's own word does not count: {refusal}"
        );
        assert_eq!(
            prove_goal_refusal(&[]),
            "",
            "nothing to refuse renders empty"
        );
    }

    #[test]
    fn a_report_names_why_each_criterion_is_unverified() {
        // The final report must distinguish "never tried" from "tried and failed" from "older than
        // the last change" — a silent or undifferentiated report is the outcome #600 forbids.
        let explanations = [
            (
                Unverified::NoEvidence {
                    text: "a".into(),
                    missing: None,
                },
                "no tool call",
            ),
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
                DerivedCriterion::citing("hello.html is served on :8080", Some(12)),
                DerivedCriterion::citing("the sshd config is valid", None),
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
            Some(vec![DerivedCriterion::citing(
                "the body is {\"ok\":true}",
                Some(3)
            )])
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
            vec![DerivedCriterion::citing(
                "hello.html is served on :8080",
                Some(0)
            )],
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
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            "",
        )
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
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            ),
            None
        );
    }

    #[test]
    fn a_failed_write_is_not_excused_by_a_trailing_read() {
        // #722 (3b): the run tried to write and the filesystem refused it ("Read-only file
        // system"), then made a harmless read and the reply still claimed done. Check (1) reads
        // the LAST call, so the trailing read hid the failure and the claim went out unrefused.
        //
        // `earlier: 5` keeps check (4) out of the way: without it the single `wrote` call would
        // trip `too_few_commands` and this row would pass for the wrong reason.
        let calls = vec![
            ToolCall::new(
                "Write",
                true,
                "Error writing file: Read-only file system (os error 30)",
            )
            .with_effect(0, true),
            ToolCall::new("Read", false, "the file's contents").with_effect(1, false),
        ];
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            5,
            &[],
            "",
        )
        .expect("a failed state-changing call is not excused by a trailing read");
        assert_eq!(refusal.axis, AXIS_VERIFICATION);
        assert!(
            refusal.reason.contains("ERROR"),
            "the reason names the failed call: {}",
            refusal.reason
        );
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
            execution_evidence(&[], faulted, TurnIntent::Task, 0, &[], "").is_some(),
            "a parse fault with nothing run must refuse"
        );
        let cleared = PreviousTurn {
            parse_fault: true,
            discarded: false,
            ran_command: true,
        };
        assert_eq!(
            execution_evidence(&[], cleared, TurnIntent::Task, 0, &[], ""),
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
        assert!(execution_evidence(&[], discarded, TurnIntent::Task, 0, &[], "").is_some());
        let ran = PreviousTurn {
            parse_fault: false,
            discarded: true,
            ran_command: true,
        };
        assert_eq!(
            execution_evidence(&[], ran, TurnIntent::Task, 0, &[], ""),
            None
        );
    }

    /// **#956 (3)**: commands a HELPER ran are commands that ran.
    ///
    /// Measured (run 3, 20:29:39): the lead spawned helpers that ran the jobs, and the run was still
    /// refused with "only 1 real command(s) have executed in this whole run". A spawn's entry is
    /// named `Agent`, which is not a command tool, so the count saw none of them. Child lines exist
    /// only because a call of the child SUCCEEDED, so such an entry stands for at least that one.
    #[test]
    fn a_helpers_executed_command_counts_as_a_real_command() {
        let helper = ToolCall::new("Agent", false, "the child's report")
            .with_input("the brief naming the command")
            .with_child_lines(vec!["462".into()]);
        assert_eq!(real_action_count(std::slice::from_ref(&helper)), 1);
        // Two helpers that ran are two real actions: the claim no longer rests on one.
        let two = vec![helper.clone(), helper.clone()];
        assert_eq!(real_action_count(&two), 2);
        assert_eq!(
            execution_evidence(&two, PreviousTurn::default(), TurnIntent::Task, 0, &[], ""),
            None,
            "the helpers' commands clear check (4)"
        );
        // The control: a spawn with NO child lines ran nothing of its own, so it counts for nothing
        // beyond an ordinary non-command call.
        let empty = ToolCall::new("Agent", false, "nothing yet").with_input("the brief");
        assert_eq!(real_action_count(&[empty]), 0);
    }

    #[test]
    fn a_claim_resting_on_a_single_action_refuses() {
        // Check (4). "At most one real command" — one Edit and nothing else is exactly the claim
        // that rests on almost no evidence.
        let single = vec![acted("Edit")];
        assert_eq!(real_action_count(&single), 1);
        assert!(
            execution_evidence(
                &single,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            )
            .is_some(),
            "a one-action run must refuse the claim"
        );
        let two = vec![acted("Edit"), acted("Bash")];
        assert_eq!(real_action_count(&two), 2);
        assert_eq!(
            execution_evidence(&two, PreviousTurn::default(), TurnIntent::Task, 0, &[], ""),
            None,
            "two real actions clear check (4)"
        );
    }

    #[test]
    fn a_single_command_that_proves_an_absence_clears_check_four_too() {
        // #821: the two checks are excused by ONE fact. A run that removed the thing and was told
        // "not found" has done the task's own check — refusing it for "only one real command" is
        // the same false block check (1) used to give, moved to the next check in the chain. The
        // report's own trial was exactly this shape and died on it.
        let calls = vec![ToolCall::new(
            "Bash",
            true,
            "no schedule 's1' — the store is empty",
        )];
        assert_eq!(
            real_action_count(&calls),
            1,
            "one command, the bar (4) refuses"
        );
        let absence = vec!["Schedule s1 is removed".to_string()];
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &absence,
                ""
            ),
            None,
            "the not-found answer is the check the absence goal asked for"
        );
        // Narrow, not a blanket "one failing command is fine": the same single command against a
        // STATE goal is still refused.
        let state = vec!["the config contains a version line".to_string()];
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &state,
                ""
            )
            .is_some(),
            "a not-found error proves nothing about a state goal"
        );
    }

    // --- #956b: a helper's own ask naming its one command is the evidence -----------------

    /// A `Bash` call that ran `command` and succeeded — the shape a graph-subtask row asks for.
    fn ran(command: &str) -> ToolCall {
        ToolCall::new("Bash", false, "42")
            .with_input(&format!(r#"{{"command":"{command}"}}"#))
            .with_effect(0, true)
    }

    /// The row text a graph helper is briefed with, exactly as the smoke run's read.
    const ONE_COMMAND_ASK: &str = "Job 1: run python3 -c 'print(6*7)' and report output";

    /// A graph-subtask brief as `graph_workers::prompt_for` actually renders it: the operator's
    /// quoted request and the SIBLING rows come first, then the marker, then the child's own row.
    fn brief(row: &str, sibling: &str) -> String {
        format!(
            "Two independent jobs, plan them as two todo items and have both done.\n\n\
             The operator asked for this, in their own words — this row is one part of that \
             request:\n\nTwo independent jobs, plan them as two todo items and have both done. \
             Job 1: run the Bash command\n\n\
             The other rows of this plan:\n- {sibling}\n\
             Another row may be running beside this one.\n\n\
             {ROW_MARKER}\n{row}"
        )
    }

    /// **#956b, the measured defect.** Run 9 of the two-jobs smoke: `subagent-0`'s row was "Job 2:
    /// run Bash `python3 -c '…print(13*17*3)'` and report output", it ran exactly that once and it
    /// succeeded — and was refused twice with "only 1 real command(s) have executed in this whole
    /// run" before running the same command again at 21:49:05.
    ///
    /// The count was honestly 1, and the row named the command it ran, so the excuse existed. It
    /// was VOIDED by the sibling row: `names_an_unrun_command` read every backquoted span in the
    /// helper's whole first turn and found Job 1's `…print(6*7*11)`, which this child was told not
    /// to run. Scoped to the row, the one command is the whole job.
    #[test]
    fn a_sibling_rows_command_does_not_void_the_excuse() {
        let calls = vec![ran("python3 -c 'print(13*17*3)'")];
        let ask = brief(
            "Job 2: run Bash `python3 -c 'print(13*17*3)'` and report output",
            "Job 1: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        // Precondition: read as the WHOLE turn, the sibling's unrun span really does void it —
        // asserted on `names_an_unrun_command` directly, so it does not depend on the fix.
        assert!(
            names_an_unrun_command(&ask, "python3 -c 'print(13*17*3)'", &calls),
            "precondition: the sibling's command is in the brief and did not run"
        );
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                &ask
            ),
            None,
            "the child's own row named the command it ran, so its one action is the whole job"
        );
    }

    /// Control 1: the row's own named command FAILED. The count is not why it is not done, so check
    /// (1) still refuses the claim about it.
    #[test]
    fn a_rows_named_command_that_failed_still_refuses() {
        let calls = vec![
            ToolCall::new("Bash", true, "Traceback (most recent call last)")
                .with_input(r#"{"command":"python3 -c 'print(13*17*3)'"}"#)
                .with_effect(0, true),
        ];
        let ask = brief(
            "Job 2: run Bash `python3 -c 'print(13*17*3)'` and report output",
            "Job 1: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            &ask,
        )
        .expect("a failed named command is not evidence the row was served");
        assert!(refusal.reason.contains("ERROR"), "{}", refusal.reason);
    }

    /// Control 2: a row naming NO command, for real work, keeps the bar as it was. One `ls` is not
    /// evidence that an engineering row was done, and nothing in the row asks for a command.
    #[test]
    fn an_engineering_row_with_one_ls_still_refuses() {
        let calls = vec![ran("ls")];
        let ask = brief(
            "Job 2: fix the failing assertion in verify.rs and say why it broke",
            "Job 1: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        assert!(
            !ask_named_the_command_that_ran(&calls, &ask),
            "the row names no command, so the one `ls` cannot stand in for the work"
        );
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            &ask,
        )
        .expect("a one-action engineering row is still refused");
        assert!(
            refusal.reason.contains("only 1 real command"),
            "it is check (4) that refuses, as before: {}",
            refusal.reason
        );
    }

    /// **#997 (A) RED — runs 3, 8 and 10 of the measure**: "only 1 real command(s) have executed"
    /// fired at the helper although it had run its row's one command and that command's output stood
    /// in the report.
    ///
    /// The row is the LEAD's own title for the work ("Job 1: run Bash python3 sleep(5) print(...)"),
    /// so it does not repeat the command verbatim and `ask_named_the_command_that_ran` cannot fire.
    /// For a row that only reads, one successful command whose output is here IS the row served;
    /// whether the output answers the row is the goal check's question, not the count's.
    #[test]
    fn a_pool_row_is_served_by_its_one_command_under_the_leads_own_title() {
        let calls = vec![ran("python3 -c 'import time; time.sleep(5); print(1)'")];
        let ask = brief(
            "Job 1: run Bash python3 sleep(5) print(...)",
            "Job 2: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        assert!(
            !ask_named_the_command_that_ran(&calls, &ask),
            "the title does not repeat the command, which is why this was refused"
        );
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                &ask
            ),
            None,
            "one successful command whose output is here serves a reading row"
        );
    }

    /// Control for the same rule: a pool row that orders a CHANGE keeps the bar. One read never
    /// shows that an edit landed, so check (4) must still refuse it (the #998 control rows).
    #[test]
    fn a_pool_row_that_orders_a_change_keeps_the_bar() {
        let calls = vec![ran("ls")];
        let ask = brief(
            "Job 1: fix the failing assertion in verify.rs and say why it broke",
            "Job 2: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            &ask,
        )
        .expect("an engineering row is not served by one read");
        assert!(
            refusal.reason.contains("only 1 real command"),
            "it is check (4) that refuses: {}",
            refusal.reason
        );
    }

    /// Control for the same rule: the row's one command FAILED, so there is no output to stand on.
    #[test]
    fn a_pool_row_whose_one_command_failed_is_not_served() {
        let calls = vec![
            ToolCall::new("Bash", true, "Traceback (most recent call last)")
                .with_input(r#"{"command":"python3 -c 'import nope'"}"#)
                .with_effect(0, false),
        ];
        let ask = brief(
            "Job 1: run Bash python3 nope",
            "Job 2: run Bash `python3 -c 'print(6*7*11)'` and report output",
        );
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            &ask,
        )
        .expect("a failed command is not the row served");
        assert!(refusal.reason.contains("ERROR"), "{}", refusal.reason);
    }

    /// The row is bounded at the brief's next block. The derived-observations section is ANOTHER
    /// child's report, bracketed as untrusted, and it quotes tool output — so a command it happens
    /// to mention is not this child's work either.
    #[test]
    fn an_observation_block_behind_the_row_does_not_void_the_excuse() {
        let calls = vec![ran("python3 -c 'print(13*17*3)'")];
        let ask = format!(
            "\n\n{ROW_MARKER}\nJob 2: run Bash `python3 -c 'print(13*17*3)'` and report output\
             \n\nEverything outside this row belongs to another helper.\
             \n\nDerived from these observations (another child's report):\n\n\
             - the sibling used `python3 -c 'print(6*7*11)'`\n"
        );
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                &ask
            )
            .is_none(),
            "an observation's command is not the row's, so it cannot void the excuse"
        );
    }

    #[test]
    fn a_lead_turn_with_no_row_marker_is_read_whole() {
        // A lead's ask carries no marker, so it is read exactly as before — the sibling scoping is
        // the row's, never a wholesale loosening. The call is the ask's own command: with no
        // backquoted span to compare, the fallback matches the command as a whole string.
        let calls = vec![ran("python3 -c 'print(6*7)'")];
        assert!(
            ask_named_the_command_that_ran(&calls, ONE_COMMAND_ASK),
            "no marker: the whole text is the ask, as before"
        );
    }

    #[test]
    fn a_helper_whose_own_ask_named_the_command_it_ran_is_not_refused() {
        // #956b, the defect. The row named one command; the helper ran exactly it, and it worked.
        // That one action IS the whole job, so check (4)'s "only 1 real command" is the wrong bar.
        // Precondition first: the bar it clears is real — one action, refused without the ask.
        let calls = vec![ran("python3 -c 'print(6*7)'")];
        assert_eq!(real_action_count(&calls), 1);
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            )
            .is_some(),
            "precondition: with no ask the one command is still refused"
        );
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ONE_COMMAND_ASK
            ),
            None,
            "the ask named the one command, so running it well is the evidence the row wanted"
        );
    }

    #[test]
    fn the_named_command_failing_still_refuses() {
        // The excuse rests on the command having WORKED. A row asking for a command the helper tried
        // and failed is not done, and "too few commands" is not why — check (1) names the failure.
        let calls = vec![
            ToolCall::new("Bash", true, "Traceback (most recent call last)")
                .with_input(r#"{"command":"python3 -c 'print(6*7)'"}"#)
                .with_effect(0, true),
        ];
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            ONE_COMMAND_ASK,
        )
        .expect("a FAILED named command is not evidence the row was served");
        assert!(
            refusal.reason.contains("ERROR"),
            "check (1) names the failure: {}",
            refusal.reason
        );
    }

    #[test]
    fn a_different_command_from_the_one_the_ask_named_does_not_excuse() {
        // The excuse is the ask naming THIS command, not any command. The helper ran something else,
        // so the row's own check never happened and (4) still refuses.
        let calls = vec![ran("ls -la")];
        let refusal = execution_evidence(
            &calls,
            PreviousTurn::default(),
            TurnIntent::Task,
            0,
            &[],
            ONE_COMMAND_ASK,
        )
        .expect("a command the ask did not name does not serve the row");
        assert!(
            refusal.reason.contains("only 1 real command(s)"),
            "the count is the refusal: {}",
            refusal.reason
        );
    }

    #[test]
    fn a_helper_that_ran_nothing_is_still_refused_by_the_ask_excuse() {
        // An ask naming a command proves nothing if the helper never ran it, so the excuse must not
        // let a run with no command through. `earlier: 1` keeps the run out of (4)'s research
        // exemption, which a bare empty log would otherwise take.
        assert!(
            execution_evidence(
                &[],
                PreviousTurn::default(),
                TurnIntent::Task,
                1,
                &[],
                ONE_COMMAND_ASK
            )
            .is_some(),
            "the ask alone does not stand in for the command"
        );
    }

    /// **#974 review, fault 2a.** `ask.contains(command)` found a command inside a longer word, so
    /// the ask "report the tools directory" excused an `ls` it never named. The command has to stand
    /// as a whole.
    #[test]
    fn a_command_found_inside_a_longer_word_does_not_excuse() {
        let calls = vec![ran("ls")];
        let ask = "Job 1: report what is in the tools directory";
        assert!(
            !ask_named_the_command_that_ran(&calls, ask),
            "`ls` is inside `tools`, not a name of its own"
        );
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ask
            )
            .is_some(),
            "so the count still refuses"
        );
    }

    /// And a quoted `ls` DOES excuse — the whole-word rule must not close the arm.
    #[test]
    fn a_quoted_command_that_ran_excuses_where_a_word_it_sits_in_does_not() {
        let calls = vec![ran("ls")];
        assert!(
            ask_named_the_command_that_ran(&calls, "Job 1: run `ls` and report output"),
            "a backquoted command is named as itself"
        );
    }

    /// **#974 review, fault 2b.** A row naming TWO commands is not served by running one of them.
    /// Both spans are backquoted, only the first ran, so there is no excuse.
    #[test]
    fn a_row_naming_two_commands_is_not_excused_by_one_run() {
        let calls = vec![ran("cargo fmt --all -- --check")];
        let ask =
            "run `cargo fmt --all -- --check` and `cargo clippy --all-targets` then report both";
        assert!(
            !ask_named_the_command_that_ran(&calls, ask),
            "the clippy half never ran"
        );
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ask
            )
            .is_some(),
            "two commands, one run is not the row done"
        );
    }

    /// The same when both commands DID run: the second span matches, so the excuse stands.
    #[test]
    fn a_row_naming_two_commands_is_excused_when_both_ran() {
        let calls = vec![
            ran("cargo fmt --all -- --check"),
            ran("cargo clippy --all-targets"),
        ];
        let ask =
            "run `cargo fmt --all -- --check` and `cargo clippy --all-targets` then report both";
        assert!(
            ask_named_the_command_that_ran(&calls, ask),
            "both spans ran, so nothing is left unrun"
        );
    }

    /// **#974 review, fault 2c.** Without backquotes the fallback is positional: "then run" after the
    /// command says another one is wanted, so the single run is not the job.
    #[test]
    fn a_command_followed_by_then_run_names_a_second_command() {
        let calls = vec![ran("cargo test -p jack-core")];
        let ask = "Job 1: run cargo test -p jack-core then run it again on the build host";
        assert!(
            !ask_named_the_command_that_ran(&calls, ask),
            "`then run` asks for a second command"
        );
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ask
            )
            .is_some(),
            "so the count still refuses"
        );
    }

    #[test]
    fn a_lead_turn_with_no_single_named_command_keeps_the_old_bar() {
        // A prose operator ask names no one command, so nothing here can vouch for the single call
        // and check (4) refuses exactly as before. The excuse is for a row, not for a lead turn.
        let ask = "Two independent jobs, plan them as two todo items and have both done. \
                   Job 1: report what is in the directory. Job 2: tell me the disk usage.";
        let calls = vec![ran("ls -la")];
        assert!(
            !ask_named_the_command_that_ran(&calls, ask),
            "a prose ask that does not quote the command names nothing"
        );
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ask
            )
            .is_some(),
            "the throttle the bar exists for is unchanged on a lead turn"
        );
    }

    #[test]
    fn the_run_count_clears_what_the_turn_count_alone_would_refuse() {
        // #813, the defect. `used` is the CURRENT turn's log, so a lane 45 minutes and 38 commands
        // into a task was refused on this turn's single Edit — with a sentence claiming the count
        // was run-wide. The earlier total is what makes that sentence true.
        let this_turn = vec![acted("Edit")];
        assert!(
            execution_evidence(
                &this_turn,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            )
            .is_some(),
            "precondition: the turn count alone still refuses"
        );
        assert_eq!(
            execution_evidence(
                &this_turn,
                PreviousTurn::default(),
                TurnIntent::Task,
                38,
                &[],
                ""
            ),
            None,
            "a run whose earlier turns already acted is not refused for this turn's one call"
        );
        // One earlier action plus this one is two — the bar, not more.
        assert_eq!(
            execution_evidence(
                &this_turn,
                PreviousTurn::default(),
                TurnIntent::Task,
                1,
                &[],
                ""
            ),
            None
        );
    }

    #[test]
    fn earlier_actions_also_make_a_silent_turn_answerable() {
        // The other half of the same bug: a turn that made NO call at all. With earlier work done
        // the claim is not "nothing ran", so check (4) must not fire on an empty log.
        assert!(
            execution_evidence(&[], PreviousTurn::default(), TurnIntent::Task, 0, &[], "")
                .is_none(),
            "precondition: an empty log alone is exempt (a research run)"
        );
        assert_eq!(
            execution_evidence(&[], PreviousTurn::default(), TurnIntent::Task, 5, &[], ""),
            None
        );
    }

    #[test]
    fn a_run_that_never_acted_keeps_the_research_exemption() {
        // The run total must not turn every read-only answer into a refusal: 0 earlier and a
        // read-only turn stays exempt.
        let research = vec![ToolCall::new("Grep", false, "3 matches")];
        assert_eq!(
            execution_evidence(
                &research,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            ),
            None
        );
    }

    /// A user message, a `Bash` call in an assistant message, and its result.
    fn call_and_result(id: &str, error: bool) -> Vec<Message> {
        vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "go".into() }],
                is_meta: false,
                // A one-shot side request: Jack asked it, not the operator.
                origin: Origin::Harness,
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "Bash".into(),
                    input: serde_json::json!({}),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: serde_json::json!("out"),
                    tool_use_result: None,
                    is_error: error,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            },
        ]
    }

    #[test]
    fn previous_actions_are_counted_from_the_transcript() {
        // Two executed Bash calls in earlier turns, i.e. the 2 is read off the transcript and is
        // what check (4) gets added. Only the live ask onward is excluded.
        let mut messages = call_and_result("a", false);
        messages.extend(call_and_result("b", false));
        let live_ask = messages.len();
        messages.extend(call_and_result("c", false));
        assert_eq!(
            previous_turn_real_actions(&messages, live_ask),
            2,
            "the live turn's own call must not be counted twice"
        );
        // Past the end is safe and behaves as "everything is earlier".
        assert_eq!(previous_turn_real_actions(&messages, messages.len() + 9), 3);
    }

    #[test]
    fn an_errored_or_read_only_call_is_not_evidence_of_work() {
        // A command that failed, and reads that changed nothing, are not real actions. Counting
        // them would clear check (4) on exactly the runs that have not acted.
        let mut messages = call_and_result("bad", true);
        messages.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "read".into(),
                name: "Read".into(),
                input: serde_json::json!({}),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        });
        assert_eq!(previous_turn_real_actions(&messages, messages.len()), 0);
        // The same call once it has SUCCEEDED does count.
        assert_eq!(
            previous_turn_real_actions(&call_and_result("ok", false), 9),
            1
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
        assert_eq!(
            execution_evidence(
                &research,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            ),
            None
        );
    }

    #[test]
    fn the_budget_refuses_at_most_three_times_then_lets_the_claim_through() {
        // The escape hatch: a genuinely finished task is never locked out because a count it
        // cannot change would otherwise refuse it forever.
        let failing = vec![ToolCall::new("Bash", true, "exit 1")];
        let mut budget = EvidenceBudget::new();
        for i in 0..EXECUTION_EVIDENCE_MAX_REJECTIONS {
            assert!(
                budget
                    .check(
                        &failing,
                        PreviousTurn::default(),
                        TurnIntent::Task,
                        0,
                        &[],
                        ""
                    )
                    .is_some(),
                "rejection {} is still within the budget",
                i + 1
            );
        }
        assert_eq!(budget.rejections(), EXECUTION_EVIDENCE_MAX_REJECTIONS);
        assert_eq!(
            budget.check(
                &failing,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            ),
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
        assert_eq!(
            budget.check(
                &clean,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            ),
            None
        );
        assert_eq!(budget.rejections(), 0);
    }

    // --- #731 (A): a maintenance turn is decided by CODE, from the log ----------------------

    /// A one-write turn into `path`, the shape a lane resume-refresh makes.
    fn wrote_one(path: &str) -> Vec<ToolCall> {
        vec![ToolCall::new("Write", false, "ok")
            .with_effect(0, true)
            .with_input(&format!(r#"{{"file_path":"{path}"}}"#))]
    }

    fn with_maintenance_paths(paths: &[&str]) -> VerificationSettings {
        VerificationSettings {
            maintenance_paths: paths.iter().map(|p| (*p).to_string()).collect(),
            ..VerificationSettings::default()
        }
    }

    #[test]
    fn a_maintenance_turn_is_not_refused_for_one_write() {
        // The defect, exactly: a single Write into a declared bookkeeping path. (#600 check (4)
        // refused this on every turn, so every non-Bash fleet lane was blocked.)
        let calls = wrote_one("/runs/lane-3/RESUME.md");
        let settings = with_maintenance_paths(&["/runs/lane-3"]);
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Maintenance);
        assert_eq!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                turn_intent(&settings, &calls),
                0,
                &[],
                ""
            ),
            None,
            "a resume write is not a completion claim, so the >1-action bar does not apply"
        );
    }

    #[test]
    fn a_task_turn_still_refuses_one_write() {
        // The #600 protection holds: the SAME single write, into a path nobody declared as
        // bookkeeping, is still a completion claim resting on one action.
        let calls = wrote_one("src/parser.rs");
        let settings = with_maintenance_paths(&["/runs/lane-3"]);
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Task);
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                turn_intent(&settings, &calls),
                0,
                &[],
                ""
            )
            .is_some(),
            "a one-action task claim must still be refused"
        );
    }

    #[test]
    fn no_declared_paths_means_the_intent_never_escapes_the_bar() {
        // The install that declares nothing keeps #600 byte-for-byte, whatever the turn writes.
        let calls = wrote_one("RESUME.md");
        let settings = VerificationSettings::default();
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Task);
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            )
            .is_some(),
            "with no declaration there is no maintenance intent"
        );
    }

    #[test]
    fn a_command_turn_is_never_maintenance_however_it_is_declared() {
        // A `Bash` that ran something is work, not housekeeping: declaration does not reach it.
        // This is the case that would otherwise let a driver opt out of the gate by declaring the
        // directory it runs its commands in.
        let calls = vec![ToolCall::new("Bash", false, "ok")
            .with_effect(0, true)
            .with_input(r#"{"command":"make -C /runs/lane-3"}"#)];
        let settings = with_maintenance_paths(&["/runs/lane-3"]);
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Task);
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Task,
                0,
                &[],
                ""
            )
            .is_some(),
            "one command is still one action"
        );
    }

    #[test]
    fn two_writes_into_a_declared_path_are_still_work() {
        // Two effects is work, not housekeeping — the intent is about a single bookkeeping write.
        let mut calls = wrote_one("/runs/lane-3/RESUME.md");
        calls.push(
            ToolCall::new("Write", false, "ok")
                .with_effect(1, true)
                .with_input(r#"{"file_path":"/runs/lane-3/NOTES.md"}"#),
        );
        let settings = with_maintenance_paths(&["/runs/lane-3"]);
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Task);
    }

    #[test]
    fn a_maintenance_turn_that_failed_is_still_refused() {
        // #731 (A) exempts check (4) ONLY. A resume write that errored is the one lie a lane cannot
        // recover from, so check (1) must still fire: exempting it would trade a false block for a
        // false pass.
        let calls = vec![ToolCall::new("Write", true, "EACCES: permission denied")
            .with_effect(0, true)
            .with_input(r#"{"file_path":"/runs/lane-3/RESUME.md"}"#)];
        let settings = with_maintenance_paths(&["/runs/lane-3"]);
        assert_eq!(turn_intent(&settings, &calls), TurnIntent::Maintenance);
        assert!(
            execution_evidence(
                &calls,
                PreviousTurn::default(),
                TurnIntent::Maintenance,
                0,
                &[],
                ""
            )
            .is_some(),
            "a failed bookkeeping write still refuses"
        );
    }

    #[test]
    fn a_declared_path_matches_itself_and_the_paths_beneath_it_only() {
        assert!(under_declared_path("/runs/lane-3", "/runs/lane-3"));
        assert!(under_declared_path(
            "/runs/lane-3/RESUME.md",
            "/runs/lane-3"
        ));
        assert!(under_declared_path(
            "/runs/lane-3/RESUME.md",
            "/runs/lane-3/"
        ));
        assert!(
            !under_declared_path("/runs/lane-33/RESUME.md", "/runs/lane-3"),
            "a sibling with a shared prefix is NOT beneath the declaration"
        );
        assert!(!under_declared_path("src/parser.rs", "/runs/lane-3"));
    }

    #[test]
    fn the_declaration_is_read_from_the_environment_and_unset_means_empty() {
        let unset = VerificationSettings::from_get(|_| None);
        assert!(
            unset.maintenance_paths.is_empty(),
            "an install that declares nothing keeps the #600 bar"
        );
        let set = VerificationSettings::from_get(|key| {
            (key == "JACK_VERIFY_MAINTENANCE_PATHS").then(|| "/runs/lane-3, /runs/lane-4 ,,".into())
        });
        assert_eq!(set.maintenance_paths, ["/runs/lane-3", "/runs/lane-4"]);
    }
    // --- #803: absence/process criteria are self-evident, never demanded as tool evidence ------

    /// The four criteria from the issue, verbatim, plus the brief's positive delegation note. Each
    /// is satisfied by NOT doing something, or by the run's shape — no call can ever witness it.
    const SELF_EVIDENT: &[&str] = &[
        "The work was carried out in a single direct thread, with no graph subtasks spawned",
        "No background agents were launched during the run",
        "No TodoWrite fan-outs were issued",
        "Steps were executed sequentially rather than in parallel fan-out",
        "The work ran in a single thread",
        "No subagents were delegated to",
    ];

    #[test]
    fn an_absence_or_process_criterion_is_self_evident() {
        for text in SELF_EVIDENT {
            assert!(is_self_evident(text), "should be self-evident: {text:?}");
        }
    }

    /// The other direction, and the one that matters more: dropping a real criterion silently
    /// switches a check off. Every one of these is an ordinary end-state check the gete must keep
    /// refusing when uncited.
    ///
    /// **#898**: the guard row's list is here too, and deliberately — "the file exists" and "the
    /// report is at report.html" are the past-tense fix's counterpart. If the fix had simply turned
    /// the refusal off, one of these would have had to go.
    #[test]
    fn an_end_state_criterion_is_not_self_evident() {
        for text in [
            // The canonical measurable NEGATIVE — the trap the issue names outright.
            "no failing tests",
            "No errors in the build log",
            // Ordinary positives.
            "hello.html is served on port 8080",
            "the tests pass",
            "the code looks clean",
            "hello.html fetched back from localhost",
            // Negatives that still name something a call can print or open.
            "the secret is absent from every file and every commit",
            "no warnings are printed",
            "the reply does not contain the secret word",
            // **#898 guard**: present-tense claims about a file that is still there. The bare past
            // copula alone is not enough to drop one — "the tests passed" names an end-state a suite
            // can be re-run for — and a path is still something a call opens.
            "the file exists",
            "the report is at report.html",
            "the restart note exists at /runs/RESUME.md",
            "the tests passed",
        ] {
            assert!(
                !is_self_evident(text),
                "should NOT be self-evident: {text:?}"
            );
        }
    }

    /// **#898 acceptance (1)**, re-expressed on the **#702 row 4** typed shape: the four reported
    /// strings plus the nominal neighbours are dropped when the PRODUCER types them self-report or
    /// retrospective — and NOT for their wording alone (the row-4 RED tests in
    /// `tests/done_check_702_row4.rs` pin that direction).
    #[test]
    fn a_self_report_or_a_past_checkpoint_claim_is_self_evident() {
        for (text, shape) in [
            (
                "Still-open items (the upstream re-pull decision awaiting the operator) are retained \
                 in the session context",
                CriterionShape::SelfReport,
            ),
            (
                "The still-open upstream re-pull decision awaiting the operator is retained in the \
                 session's context",
                CriterionShape::SelfReport,
            ),
            (
                "The restart note exists at /work/project/RESUME-NOTE.md before cleanup",
                CriterionShape::Retrospective,
            ),
            (
                "The file being deleted was the restart note, confirmed by reading its contents \
                 before removal",
                CriterionShape::Retrospective,
            ),
            ("The open decision is retained in memory", CriterionShape::SelfReport),
            ("The run intends to re-pull upstream later", CriterionShape::SelfReport),
            ("The note had been read before the removal", CriterionShape::Retrospective),
            ("The lane was idle prior to cleanup", CriterionShape::Retrospective),
        ] {
            let kept = keep_provable(vec![DerivedCriterion::citing(text, None).with_shape(shape)]);
            assert!(
                kept.is_empty(),
                "a producer-typed {shape:?} criterion is dropped uncited: {text:?}"
            );
        }
    }

    /// **#702 row 4**: the shape is the PRODUCER's word, in both directions. A past-shaped claim is
    /// forgiven a stale citation; an ordinary present-tense claim is not, which is what keeps the
    /// forgiveness from becoming "stop checking".
    #[test]
    fn only_an_explicitly_past_claim_is_past_tense() {
        for word in ["past", "retrospective", "retrospective "] {
            assert!(
                CriterionShape::from_token(word).forgives_staleness(),
                "{word:?} forgives staleness"
            );
        }
        for word in ["", "provable", "self_report", "utterly-unknown"] {
            assert!(
                !CriterionShape::from_token(word).forgives_staleness(),
                "{word:?} does not forgive staleness"
            );
        }
    }

    /// **#898 acceptance (2)**: the past state the run observed in-turn IS the evidence, so the
    /// later write that removed the file does not age the citation out — and a present-tense claim
    /// on the SAME call still does go stale.
    #[test]
    fn a_past_claim_is_not_stale_but_a_present_one_on_the_same_call_still_is() {
        let calls = vec![
            ToolCall::new("Read", false, "# restart note").with_effect(0, false),
            ToolCall::new("Bash", false, "").with_effect(1, true),
        ];
        assert_eq!(
            check_citations(
                &[citing("the note was read before removal", Some(0))
                    .with_shape(CriterionShape::Past)],
                &calls
            ),
            Vec::new(),
            "the removal is what CREATED the pastness, so it cannot make the claim stale"
        );
        assert_eq!(
            check_citations(&[citing("the note exists", Some(0))], &calls),
            vec![Unverified::Stale {
                text: "the note exists".to_string(),
                id: 0,
            }],
            "the present-tense claim is exactly as stale as it was"
        );
        // A FAILED citation is still a refusal whatever the tense: this is not a waiver of the
        // whole arm.
        let failed = vec![ToolCall::new("Bash", true, "nope").with_effect(0, true)];
        assert!(matches!(
            check_citations(
                &[citing("the note was read before removal", Some(0))],
                &failed
            )[0],
            Unverified::Failed { .. }
        ));
    }

    /// A cited self-evident criterion is left to #600, which grades the citation it was given —
    /// that is what keeps this filter inert on an honest derivation that did cite something.
    #[test]
    fn keep_provable_drops_only_the_uncited_self_evident_ones() {
        let kept = keep_provable(vec![
            citing("No background agents were launched", None),
            citing("No background agents were launched", Some(2)),
            citing("the tests pass", None),
            citing("Steps ran sequentially", None),
        ]);
        assert_eq!(
            kept,
            vec![
                citing("No background agents were launched", Some(2)),
                citing("the tests pass", None),
            ],
            "uncited absence criteria go, the cited one and the real one stay"
        );
    }

    /// **#956 (2)**: the sentences a real run produced, verbatim, all of them about the plan and none
    /// of them a result. Eight of nine refusals in one measured run were these, in a new wording
    /// each time — so the row is the LOG's wording, not one phrase a marker can hold.
    #[test]
    fn a_sentence_about_the_plan_itself_is_dropped() {
        let measured = [
            "Both jobs are planned as two todo items.",
            "Two todo items are planned for the two jobs.",
            "Top-level todo list holds exactly two items, one for Job 1 and one for Job 2, both \
             marked completed.",
            "The two jobs are planned as two separate todo items.",
            "Both jobs are planned as two todo items and both are marked completed.",
            "Todos list the two jobs as items and both are marked completed",
            "Two todo items plan the two jobs, one per job.",
            "Both jobs are tracked as two separate todo items.",
        ];
        for sentence in measured {
            assert!(
                about_the_plan(sentence),
                "the plan sentence the run was refused on: {sentence}"
            );
        }
    }

    /// The other half — a sentence that mentions the plan but IS about the work must survive the
    /// filter, or the drop silently widens into the goals that were real.
    #[test]
    fn a_sentence_about_the_work_survives_the_plan_filter() {
        let kept = [
            "The plan the operator gave is implemented and its tests pass.",
            "The endpoint answers 200 on the port the task names.",
            "The migration ran and its output printed 462 lines.",
        ];
        for sentence in kept {
            assert!(
                !about_the_plan(sentence),
                "about the work, not the plan: {sentence}"
            );
        }
    }

    /// A derivation of ONLY this shape must come back as "nothing to judge", not as a refusal.    /// The distinction is [`keep_provable`]'s documented contract: it returns the empty list, and
    /// [`check_citations`] then has nothing to refuse.
    #[test]
    fn a_derivation_of_only_absence_criteria_refuses_nothing() {
        let only = vec![citing(SELF_EVIDENT[0], None), citing(SELF_EVIDENT[1], None)];
        let kept = keep_provable(only);
        assert!(kept.is_empty(), "every criterion was self-evident");
        let log = vec![ToolCall::new("Bash", false, "ok").with_effect(0, true)];
        assert_eq!(
            check_citations(&kept, &log),
            Vec::new(),
            "the turn passes instead of being refused to empty"
        );
    }

    /// Half 2 at the checker, independent of the deriver: criteria handed straight in (a test seam,
    /// or a path that skipped the filter) are still not refused, and a failed citation on one is
    /// forgiven rather than burning the budget.
    #[test]
    fn the_checker_forgives_a_self_evident_criterion_uncited_or_failed() {
        let log = vec![
            ToolCall::new("Edit", false, "updated").with_effect(0, true),
            ToolCall::new("Bash", true, "exit 1").with_effect(1, true),
        ];
        // Uncited: skipped by the NoEvidence arm.
        assert_eq!(
            check_citations(&[citing("No fan-out was used", None)], &log),
            Vec::new()
        );
        // Cited, but the cited call failed: forgiven by `prove_goal_inner`'s final filter.
        assert!(
            !check_citations(&[citing("No fan-out was used", Some(1))], &log).is_empty(),
            "check_citations alone still reports it — the budget guard is prove_goal's"
        );
        assert_eq!(
            prove_goal(&[citing("No fan-out was used", Some(1))], &log),
            Vec::new(),
            "the composed gate forgives it, so the turn is not blocked"
        );
        // The positive control beside it: a real criterion with the SAME failing citation refuses.
        assert_eq!(
            prove_goal(&[citing("the tests pass", Some(1))], &log).len(),
            1,
            "a real end-state criterion is still refused on a failed citation"
        );
    }

    // --- #894 cause 2: an event the operator owns is not a done-criterion for this turn --------

    /// The measured refusal, verbatim: the model's own remark became the thing the gate demanded.
    /// The run had already checked; what was missing was the operator clicking merge, which no
    /// further `git ls-remote` can change.
    #[test]
    fn the_stop_gate_does_not_block_on_an_event_the_operator_owns() {
        // The cited call is the very check the refusal demanded again: `glab mr view` showing the
        // MR still open. Real, successful, fresh — and immovable by the run.
        let calls = vec![
            ToolCall::new("Bash", false, "title: do the thing\nstate: opened"),
            // A second, FAILED call: the control below cites it, so the refusal has something to
            // refuse on and the test cannot pass by the gate simply going quiet.
            ToolCall::new("Bash", true, "exit status 1"),
        ];
        let criteria = vec![
            citing("MR 135 is merged into main", Some(0)),
            citing("The user will merge MR 135 when they are ready", None),
            citing("Wait for the operator to approve the plan", None),
        ];
        assert_eq!(
            prove_goal(&criteria, &calls),
            Vec::new(),
            "a user-owned event must not end the turn unverified: {:#?}",
            prove_goal(&criteria, &calls)
        );
        // The positive control beside it: the SAME log and citation, on a criterion only the run
        // can settle. Without this the test would pass if the gate simply stopped refusing.
        assert_eq!(
            prove_goal(&[citing("the tests pass", Some(1))], &calls).len(),
            1,
            "an ordinary end-state criterion on the same failed-ish citation is still refused"
        );
    }

    /// The predicate is text-only and fail-closed, so the two directions are asserted directly:
    /// user-owned phrasings in, everything a call can print out.
    #[test]
    fn depends_on_outside_actor_recognises_the_operator_shapes_only() {
        for text in [
            "MR 135 is merged into main",
            "The user will merge MR 135 when they are ready",
            "Wait for the operator to approve the plan",
            "the change lands on main",
            "The PR is approved and merged",
            "waiting for the user to say go",
            // The issue's own two texts, verbatim: the model's offer, and the state it waits on.
            "I will watch for MR 135 to merge",
            "MR 135 is merged into main",
        ] {
            assert!(
                depends_on_outside_actor(text),
                "should be user-owned: {text:?}"
            );
        }
        for text in [
            // Measurable — the run can print the output, so the gate must still hold it.
            "the tests pass",
            "no failing tests",
            "hello.html is served on port 8080",
            "the exit code is 0",
            "the branch is pushed",
        ] {
            assert!(
                !depends_on_outside_actor(text),
                "should NOT be user-owned: {text:?}"
            );
        }
    }

    /// `keep_provable` drops a user-owned criterion even when the deriver CITED it — dropping can
    /// only ever permit an ending, and the cited call is normally the same check the refusal would
    /// demand again.
    #[test]
    fn keep_provable_drops_a_cited_user_owned_criterion() {
        let kept = keep_provable(vec![
            citing("MR 135 is merged into main", Some(0)),
            citing("the tests pass", None),
        ]);
        assert_eq!(kept.len(), 1, "only the checkable one survives: {kept:#?}");
        assert_eq!(kept[0].text, "the tests pass");
    }

    /// The positive control the issue names: a spent budget on a genuinely unprovable item still
    /// ends the turn honestly, i.e. the stamp of these criteria changed nothing about an uncited
    /// real criterion's refusal text.
    #[test]
    fn an_uncited_real_criterion_still_refuses_through_the_surface_pass() {
        let log = vec![ToolCall::new("Bash", false, "ok").with_effect(0, true)];
        assert_eq!(
            prove_goal(&[citing("hello.html is served on port 8080", None)], &log),
            vec![Unverified::NoEvidence {
                text: "hello.html is served on port 8080".into(),
                missing: None,
            }],
            "the pre-#803 verdict, unchanged"
        );
    }

    /// The live deriver applies the filter to what the model actually answered, which is the point
    /// of wiring it at the deriver rather than only at the checker.
    #[test]
    fn the_live_spanned_deriver_drops_absence_criteria_from_the_answer() {
        let task = TaskStatement::default();
        let deriver = SpannedDeriver::new(Arc::new(StubDeriver(Some(vec![
            DerivedCriterion::citing(SELF_EVIDENT[1], None),
            DerivedCriterion::citing("hello.html is served", Some(0)),
        ]))));
        assert_eq!(
            deriver.derive("serve it", &task, &evidence_call()),
            Some(vec![DerivedCriterion::citing(
                "hello.html is served",
                Some(0)
            )]),
            "the absence criterion is gone from the live answer"
        );
    }

    struct StubDeriver(Option<Vec<DerivedCriterion>>);

    impl CriteriaDeriver for StubDeriver {
        fn derive(
            &self,
            _request: &str,
            _task: &TaskStatement,
            _calls: &[ToolCall],
        ) -> Option<Vec<DerivedCriterion>> {
            self.0.clone()
        }
    }

    // --- #661 (B): the stop-gate relay, OFF by default ---------------------------------------

    /// The criterion from the runs, verbatim: the deriver emitted it as an acceptance condition,
    /// and no tool call can ever show it, because it is a claim about the reply's own text.
    const REPLY_SHAPED: &str = "The final answer is the single word done";

    #[test]
    fn a_reply_form_criterion_is_judged_against_the_reply_not_the_log() {
        // The defect. Today's path refuses this criterion EVERY turn for citing no call, no
        // matter what the model did — and no call can ever be cited for it.
        let criterion = citing(REPLY_SHAPED, None);
        let before = check_citations(std::slice::from_ref(&criterion), &sshd_run());
        assert_eq!(
            before,
            vec![Unverified::NoEvidence {
                text: REPLY_SHAPED.to_string(),
                missing: None,
            }],
            "the pre-#661 verdict, unchanged: it is asked for evidence it cannot have"
        );
        // With the reply in hand it is a real check with a real answer, in both directions.
        let one = std::slice::from_ref(&criterion);
        assert_eq!(
            check_citations_against_reply(one, &sshd_run(), "done"),
            Vec::new(),
            "a reply that IS the demanded word settles the criterion"
        );
        // Surrounding whitespace and quoting are stripped, so neither is part of the answer.
        assert_eq!(
            check_citations_against_reply(one, &sshd_run(), " done\n"),
            Vec::new(),
            "the comparison trims the reply"
        );
    }

    #[test]
    fn a_reply_of_the_wrong_shape_is_refused_by_naming_the_shape() {
        let one = [citing(REPLY_SHAPED, None)];
        let unverified = prove_goal_against_reply(
            &one,
            &sshd_run(),
            "done — I fixed the sshd config and the page is served.",
        );
        assert_eq!(unverified.len(), 1, "one defect, one reason");
        assert!(
            matches!(unverified[0], Unverified::ReplyForm { .. }),
            "the honest refusal, not 'no tool call was cited': {unverified:?}"
        );
        assert_eq!(unverified[0].id(), None, "a reply cites no call");
        assert!(
            unverified[0].explain().contains("must be exactly `done`"),
            "the refusal says what the shape has to be"
        );
        // It reaches the model as the same bounded steer as any other criterion, so the
        // correction is a matter of writing differently — no further call can satisfy this one.
        let steer = unverified_reason(&unverified);
        assert!(steer.contains(REPLY_SHAPED), "the steer quotes it: {steer}");
    }

    #[test]
    fn only_a_reply_form_criterion_diverts_and_the_match_stays_narrow() {
        // Both signals must be present: the criterion's SUBJECT is the reply AND it constrains
        // the reply's FORM. Either alone is an ordinary criterion and keeps the log route.
        assert!(is_reply_form(REPLY_SHAPED));
        assert!(
            !is_reply_form("the final answer names the endpoint the server serves"),
            "a reply subject with no form constraint is judged by the log"
        );
        assert!(
            !is_reply_form("hello.html is served on :8080"),
            "an ordinary criterion is never diverted"
        );
        assert!(
            !is_reply_form("the commit message must say the single word fixed"),
            "a demand about a FILE's wording stays on the log route"
        );
        // A misclassification costs a missed catch, never a false refusal: this criterion trips
        // the heuristic but names no literal the reply can be compared against, so no gap is
        // reported. That is the direction the gate must err in, since over-blocking is the
        // defect being fixed.
        let vague = "the reply text must be wording that matches the house style";
        assert!(is_reply_form(vague));
        assert_eq!(
            check_citations_against_reply(&[citing(vague, None)], &sshd_run(), "anything"),
            Vec::new(),
            "a heuristic match with no extractable literal cannot invent a refusal"
        );
    }

    #[test]
    fn a_wording_criterion_is_containment_and_a_missing_literal_never_refuses() {
        // A quoted literal with no length constraint is a CONTAINMENT demand: the reply has to
        // say it somewhere, not be it exactly.
        let wording = "the reply must say \"deployed\"";
        assert!(is_reply_form(wording));
        assert_eq!(
            reply_form_gap(wording, "Deployed to staging; all checks are green"),
            None,
            "containment is case-insensitive and needs no exact equality"
        );
        assert_eq!(
            reply_form_gap(wording, "all checks green"),
            Some("the reply must contain `deployed`, and it does not".to_string())
        );
        // Doubt never blocks: a criterion whose demanded text cannot be extracted reports no gap.
        assert_eq!(
            reply_form_gap("the final answer must be phrased well", "anything"),
            None
        );
    }

    #[test]
    fn the_reply_path_leaves_every_other_criterion_on_the_log_route() {
        // The reply diverts reply-form criteria and nothing else. This log is shaped so the three
        // criteria differ in exactly the way the citation rules care about: id 0 is before the
        // last write, id 1 IS the last write, and the third cites nothing.
        let calls = vec![
            ToolCall::new("Bash", false, "sshd ok").with_effect(0, false),
            ToolCall::new("Write", false, "wrote the page").with_effect(1, true),
        ];
        let criteria = [
            citing("sshd config is valid", Some(0)),
            citing("hello.html exists", Some(1)),
            citing("the CSV has three columns", None),
        ];
        assert_eq!(
            check_citations_against_reply(&criteria, &calls, "done"),
            vec![
                Unverified::Stale {
                    text: "sshd config is valid".to_string(),
                    id: 0,
                },
                Unverified::NoEvidence {
                    text: "the CSV has three columns".to_string(),
                    missing: None,
                },
            ],
            "stale and uncited criteria keep exactly the verdict they had before the reply"
        );
    }

    #[test]
    fn a_reply_form_criterion_with_a_cited_id_is_still_settled_by_the_reply() {
        // A deriver may cite something for a criterion about the reply. The reply is still the
        // only thing that can show it, and citing a call must not buy a second reason for one
        // defect.
        let one = [citing(REPLY_SHAPED, Some(0))];
        assert_eq!(
            check_citations_against_reply(&one, &sshd_run(), "done"),
            Vec::new(),
            "the reply settles it, so the cited id is never consulted"
        );
        assert_eq!(
            check_citations_against_reply(&one, &sshd_run(), "SSH is configured.").len(),
            1,
            "one reason, not the reply-form reason AND a citation reason"
        );
    }

    #[test]
    fn stop_gate_relay_on_by_default_and_falsy_is_the_opt_out() {
        // (1) The switch is ON from every starting point an install, a launcher or a test can
        // reach (#76), and only an explicit falsy spelling opts out — so an A/B can flip one
        // variable and be certain the other arm is the shipped behaviour.
        assert!(VerificationSettings::default().stop_gate_relay);
        assert!(VerificationSettings::install_default().stop_gate_relay);
        assert!(VerificationSettings::from_get(|_| None).stop_gate_relay);
        for off in ["0", "false", "no", "off", " OFF "] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_STOP_GATE_RELAY" => Some(off.to_string()),
                _ => None,
            });
            assert!(
                !settings.stop_gate_relay,
                "{off:?} must leave the relay off"
            );
        }
        for on in ["1", "true", "yes", "on"] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_STOP_GATE_RELAY" => Some(on.to_string()),
                _ => None,
            });
            assert!(settings.stop_gate_relay, "{on:?} must arm the relay fix");
        }

        // (2) Arming it disturbs nothing else: the gate stays ON and every other switch keeps
        // its shipped value, which is what makes the A/B one variable and not several. Both sides
        // have the relay pinned off, so the comparison is about everything else.
        let armed = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_STOP_GATE_RELAY" => Some("1".to_string()),
            _ => None,
        });
        let shipped = VerificationSettings::install_default();
        assert_eq!(
            VerificationSettings {
                stop_gate_relay: false,
                ..armed
            },
            VerificationSettings {
                stop_gate_relay: false,
                ..shipped
            },
            "switching the relay off moves no other switch"
        );

        // (3) The verdict. The off branch is `prove_goal` — the pre-#661 entry point — and this
        // is the assertion that it stays byte-identical: the same criteria and log, and even a
        // reply that WOULD satisfy the reply-form criterion, produce exactly the pre-#661
        // reasons.
        let criteria = [
            citing(REPLY_SHAPED, None),
            citing("sshd config is valid", Some(0)),
        ];
        let calls = sshd_run();
        let pre_661 = vec![Unverified::NoEvidence {
            text: REPLY_SHAPED.to_string(),
            missing: None,
        }];
        // The control arm has to be the opt-out pinned explicitly now that the default is ON.
        let off = VerificationSettings {
            stop_gate_relay: false,
            ..VerificationSettings::default()
        };
        let on = VerificationSettings {
            stop_gate_relay: true,
            ci_waiting: false,
            ..VerificationSettings::default()
        };
        let verdict = |settings: &VerificationSettings, reply: &str| {
            if settings.stop_gate_relay {
                prove_goal_against_reply(&criteria, &calls, reply)
            } else {
                prove_goal(&criteria, &calls)
            }
        };
        assert_eq!(
            verdict(&off, "done"),
            pre_661,
            "with the switch off the reply is never consulted at all"
        );
        assert_eq!(
            verdict(&off, "done"),
            verdict(&off, ""),
            "off is identical whether or not the reply would satisfy the criterion"
        );
        assert_eq!(
            unverified_reason(&verdict(&off, "done")),
            unverified_reason(&pre_661),
            "and the steer it renders is byte-identical too"
        );
        // The switch is the only difference between the arms: armed, the same reply settles the
        // criterion no call could, and a reply of the wrong shape is still refused.
        assert_eq!(
            verdict(&on, "done"),
            Vec::new(),
            "armed, the reply settles it"
        );
        assert_eq!(
            verdict(&on, "All done — a short summary of the work.").len(),
            1,
            "armed, a reply of the wrong shape is still refused"
        );
    }

    #[test]
    fn refusal_evidence_is_on_by_default_and_falsy_is_the_opt_out() {
        // (1) On from every starting point (#76), by the same rule as the relay fix and the
        // done-check; a falsy value restores the shipped refusal path for the A/B.
        assert!(VerificationSettings::default().refusal_evidence);
        assert!(VerificationSettings::install_default().refusal_evidence);
        assert!(VerificationSettings::from_get(|_| None).refusal_evidence);
        for off in ["0", "false", "no", "off", " OFF "] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_REFUSAL_EVIDENCE" => Some(off.to_string()),
                _ => None,
            });
            assert!(
                !settings.refusal_evidence,
                "{off:?} must leave the evidence requirement off"
            );
        }
        for on in ["1", "true", "yes", "on"] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_REFUSAL_EVIDENCE" => Some(on.to_string()),
                _ => None,
            });
            assert!(
                settings.refusal_evidence,
                "{on:?} must arm the evidence requirement"
            );
        }

        // (2) Arming it disturbs nothing else — otherwise the A/B is several variables, not one.
        // Both sides pin the evidence requirement off, so the comparison is about everything else.
        let armed = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_REFUSAL_EVIDENCE" => Some("1".to_string()),
            _ => None,
        });
        assert_eq!(
            VerificationSettings {
                refusal_evidence: false,
                ..armed
            },
            VerificationSettings {
                refusal_evidence: false,
                ..VerificationSettings::install_default()
            },
            "switching the evidence requirement off moves no other switch"
        );
    }

    #[test]
    fn skip_verified_is_on_by_default_and_falsy_is_the_opt_out() {
        // (1) On from every starting point (#76), by the relay fix's rule; a falsy value spawns the
        // verifier every time again, which is the A/B's control arm.
        assert!(VerificationSettings::default().skip_verified);
        assert!(VerificationSettings::install_default().skip_verified);
        assert!(VerificationSettings::from_get(|_| None).skip_verified);
        for off in ["0", "false", "no", "off", " OFF "] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_SKIP_VERIFIED" => Some(off.to_string()),
                _ => None,
            });
            assert!(!settings.skip_verified, "{off:?} must leave the skip off");
        }
        for on in ["1", "true", "yes", "on"] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_SKIP_VERIFIED" => Some(on.to_string()),
                _ => None,
            });
            assert!(settings.skip_verified, "{on:?} must arm the skip");
        }

        // (2) Arming it disturbs nothing else — the gate, the budget and the other switch keep
        // their shipped values, which is what makes the A/B one variable and not several. Both
        // sides pin the skip off, so the comparison is about everything else.
        let armed = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_SKIP_VERIFIED" => Some("1".to_string()),
            _ => None,
        });
        assert_eq!(
            VerificationSettings {
                skip_verified: false,
                ..armed
            },
            VerificationSettings {
                skip_verified: false,
                ..VerificationSettings::install_default()
            },
            "switching the skip off moves no other switch"
        );
    }

    // --- #814: a goal is judged by the KIND of claim it makes --------------------------------

    #[test]
    fn goal_kinds_are_classified_by_the_claim_not_by_the_word() {
        // The lane's own two halves, and the exact cost of getting them wrong. Both are the goals
        // the issue reported; both must land on their own kind.
        assert_eq!(
            goal_kind("The lane resume file has been read"),
            GoalKind::Event
        );
        assert_eq!(
            goal_kind("A fleet-report READY has been sent"),
            GoalKind::Communicative
        );
        // A reply goal in the deriver's other phrasing, which is the reply-form route.
        assert_eq!(goal_kind(REPLY_SHAPED), GoalKind::Communicative);
        // `report` and `message` are the deriver's own report vocabulary, not only the reply's.
        assert_eq!(
            goal_kind("A report of the findings has been sent"),
            GoalKind::Communicative
        );
        assert_eq!(
            goal_kind("the commit message says why"),
            GoalKind::Communicative
        );
        // The strict kinds, which must not be caught by the relaxations.
        assert_eq!(goal_kind("the tests pass"), GoalKind::Engineering);
        assert_eq!(goal_kind("clippy is clean"), GoalKind::Engineering);
        // ENGINEERING is checked BEFORE EVENT on purpose: "the tests were run" reads like an event
        // but its end-state is the result, which only a measurement supplies.
        assert_eq!(goal_kind("the tests were run"), GoalKind::Engineering);
        assert_eq!(goal_kind("the build is green"), GoalKind::Engineering);
        // And the default, which is graded exactly as before #814.
        assert_eq!(
            goal_kind("the file contains a version line"),
            GoalKind::State
        );
    }

    // --- #821: an ABSENCE goal is a kind of its own, and outcome/refusal/named-budget follow ------

    #[test]
    fn an_absence_goal_is_its_own_kind_and_outranks_an_event() {
        // The operator's own criterion, and the vocabulary a removal really uses.
        assert_eq!(goal_kind("Schedule s1 is removed"), GoalKind::Absence);
        assert_eq!(goal_kind("s1 was removed"), GoalKind::Absence);
        assert_eq!(goal_kind("the temp file is gone"), GoalKind::Absence);
        assert_eq!(goal_kind("the store is empty"), GoalKind::Absence);
        assert_eq!(
            goal_kind("the dev server is not running"),
            GoalKind::Absence
        );
        // ABSENCE is checked BEFORE EVENT, like ENGINEERING: "removed" reads like a one-shot event
        // but it is the case that needs the staleness exemption, so it must not land on `Event`.
        assert!(
            ABSENCE_GOAL_MARKERS.iter().any(|m| m.contains("removed")),
            "the ordering only matters while `removed` is an absence marker"
        );
        // The strict kinds are still not caught, and State is still the default.
        assert_eq!(goal_kind("the tests pass"), GoalKind::Engineering);
        assert_eq!(
            goal_kind("the file contains a version line"),
            GoalKind::State
        );
    }

    #[test]
    fn only_a_not_found_answer_reads_as_an_absence_proof() {
        // The operator's exact result. This is the string that was read as a failure.
        assert!(is_not_found("no schedule 's1' - the store is empty"));
        assert!(is_not_found("already absent — the store is empty"));
        assert!(is_not_found(
            "rm: cannot remove 'x': No such file or directory"
        ));
        assert!(is_not_found("error: branch 'foo' not found"));
        // A genuine failure on the same tools still refuses: these are NOT not-found.
        assert!(!is_not_found("the file is locked by another process"));
        assert!(!is_not_found("permission denied"));
        assert!(is_not_found("no schedules found"), "plural, same proof");
        assert!(!is_not_found("connection refused"));
        assert!(!is_not_found(""));
    }

    #[test]
    fn a_not_found_last_call_does_not_refuse_an_absence_goal_but_does_for_other_kinds() {
        let failed = |excerpt: &str, id: usize| ToolCall {
            name: "Schedule".to_string(),
            failed: true,
            refused: false,
            excerpt: excerpt.to_string(),
            result_full: excerpt.to_string(),
            input: String::new(),
            input_full: String::new(),
            id,
            wrote: false,
            child_lines: Vec::new(),
            child_commands: Vec::new(),
        };
        let error = vec![failed("no schedule 's1' — the store is empty", 0)];

        // The proof case: an absence goal, so check (1) does not fire.
        let absence = vec!["Schedule s1 is removed".to_string()];
        assert!(
            terminal_error(&error, &absence).is_none(),
            "the not-found answer is the proof an absence goal wants"
        );
        // The conservative case: the same log does not prove a state goal.
        let state = vec!["the file contains a version line".to_string()];
        assert!(terminal_error(&error, &state).is_some());
        // And no goals at all keeps the shipped behaviour exactly.
        assert!(terminal_error(&error, &[]).is_some());
        // A real failure is refused even for an absence goal.
        let locked = vec![failed("the file is locked", 0)];
        assert!(terminal_error(&locked, &absence).is_some());
    }

    #[test]
    fn the_spent_budget_footer_names_the_budget_and_the_goal() {
        // #821 (3) + the operator's scope addition: the unnamed sentence must be gone.
        let named = crate::stop::TurnOutcome::BudgetExhausted {
            budget: "refusal budget",
            unproven: Some("the tests pass".to_string()),
        };
        let footer = named.failure_detail(4).expect("a footer");
        assert!(footer.contains("refusal budget"), "{footer}");
        assert!(footer.contains("the tests pass"), "{footer}");
        assert!(
            !footer.contains("a budget this run needed was spent"),
            "{footer}"
        );
        // A child's spend has no goal text and degrades honestly rather than inventing one.
        let bare = crate::stop::TurnOutcome::BudgetExhausted {
            budget: "verification tool budget",
            unproven: None,
        };
        let footer = bare.failure_detail(4).expect("a footer");
        assert!(footer.contains("verification tool budget"), "{footer}");
        assert!(!footer.contains("without proving"), "{footer}");
    }

    #[test]
    fn goal_kinds_on_by_default_and_falsy_is_the_opt_out() {
        // (1) On from every starting point (#76), by the relay fix's rule; a falsy value restores
        // the strict rules for every criterion, which is the A/B's control arm.
        assert!(VerificationSettings::default().goal_kinds);
        assert!(VerificationSettings::install_default().goal_kinds);
        assert!(VerificationSettings::from_get(|_| None).goal_kinds);
        for off in ["0", "false", "no", "off", " OFF "] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_GOAL_KINDS" => Some(off.to_string()),
                _ => None,
            });
            assert!(!settings.goal_kinds, "{off:?} must leave the kinds off");
        }
        for on in ["1", "true", "yes", "on"] {
            let settings = VerificationSettings::from_get(|key| match key {
                "JACK_VERIFY_GOAL_KINDS" => Some(on.to_string()),
                _ => None,
            });
            assert!(settings.goal_kinds, "{on:?} must arm the kinds");
        }
        // (2) Arming it disturbs nothing else — one variable for the A/B, not several. Both sides
        // pin the kinds off, so the comparison is about everything else.
        let armed = VerificationSettings::from_get(|key| match key {
            "JACK_VERIFY_GOAL_KINDS" => Some("1".to_string()),
            _ => None,
        });
        assert_eq!(
            VerificationSettings {
                goal_kinds: false,
                ..armed
            },
            VerificationSettings {
                goal_kinds: false,
                ..VerificationSettings::install_default()
            },
            "switching the kinds off moves no other switch"
        );

        // (3) The verdict. An event citation that the run has since written past, and a
        // communicative claim classified as a model assertion — refused by the shipped path, and
        // both byte-identical to it while the switch is off.
        let calls = read_then_wrote();
        let criteria = [
            citing("the resume file has been read", Some(0)),
            DerivedCriterion::claiming(
                "A fleet-report READY has been sent",
                Evidence::Observation {
                    what: "the reply text".into(),
                    id: 1,
                    confidence: EvidenceConfidence::Inferred,
                    source: EvidenceSource::ModelAssertion,
                    measured: None,
                },
            ),
        ];
        let shipped = vec![
            Unverified::Stale {
                text: "the resume file has been read".to_string(),
                id: 0,
            },
            Unverified::NotEvidence {
                text: "A fleet-report READY has been sent".to_string(),
                id: 1,
                detail:
                    "the observation cited cannot close the goal: its source is the model's own \
                         assertion (ModelAssertion), and a model assertion is never evidence of a \
                         measured result"
                        .to_string(),
            },
        ];
        assert_eq!(
            prove_goal_against_reply(&criteria, &calls, "fleet-report READY"),
            shipped,
            "off, the reply and the kind of claim are never consulted at all"
        );
        assert_eq!(
            prove_goal_against_reply(&criteria, &calls, ""),
            shipped,
            "off, a reply that would satisfy it changes nothing"
        );
        assert_eq!(
            prove_goal(&criteria, &calls),
            shipped,
            "off, the entry point without a reply agrees"
        );

        // (4) Armed, both halves are met — and by DIFFERENT rules, which is the whole fix.
        assert_eq!(
            prove_goal_against_reply_kinded(&criteria, &calls, "fleet-report READY"),
            Vec::new()
        );
    }

    #[test]
    fn an_event_citation_is_not_stale_but_a_state_one_still_is() {
        // The issue's first bullet, at the level of the rule: a read, and a write after it.
        let calls = read_then_wrote();
        let event = [citing("the resume file has been read", Some(0))];
        let state = [citing("the config file contains `Port 22`", Some(0))];
        let stale_event = vec![Unverified::Stale {
            text: "the resume file has been read".to_string(),
            id: 0,
        }];
        let stale_state = vec![Unverified::Stale {
            text: "the config file contains `Port 22`".to_string(),
            id: 0,
        }];

        // Off: both are stale, exactly as #600 said.
        assert_eq!(prove_goal(&event, &calls), stale_event);
        assert_eq!(prove_goal(&state, &calls), stale_state);
        // Armed: the event closes, the state does not. A later write really can invalidate what a
        // read showed; it cannot un-read the file.
        assert_eq!(prove_goal_kinded(&event, &calls), Vec::new());
        assert_eq!(prove_goal_kinded(&state, &calls), stale_state);
    }

    #[test]
    fn a_communicative_goal_is_refused_when_the_reply_does_not_carry_it() {
        // The half that stops "phrase the goal so it classifies communicative" from being a free
        // pass: the reply has to actually carry the demanded literal.
        let calls = read_then_wrote();
        let criteria = [DerivedCriterion::claiming(
            "A fleet-report READY has been sent",
            Evidence::Observation {
                what: "the reply text".into(),
                id: 1,
                confidence: EvidenceConfidence::Inferred,
                source: EvidenceSource::ModelAssertion,
                measured: None,
            },
        )];
        let refused = prove_goal_against_reply_kinded(&criteria, &calls, "watched, nothing else");
        assert_eq!(
            refused.len(),
            1,
            "wrong reply is still refused: {refused:?}"
        );
        assert!(
            matches!(&refused[0], Unverified::NotEvidence { text, detail, .. }
                if text == "A fleet-report READY has been sent" && detail.contains("READY")),
            "the refusal names the missing literal: {refused:?}"
        );
        assert_eq!(
            prove_goal_against_reply_kinded(&criteria, &calls, "fleet-report READY"),
            Vec::new(),
            "and the right reply closes it"
        );
    }

    #[test]
    fn a_communicative_goal_with_no_extractable_literal_never_refuses() {
        // Never block on doubt, as everywhere else in this file: a goal that classifies
        // communicative but demands no literal the reply can be compared against is satisfied.
        // Cited, so the citation check passes and only the literal's absence is under test.
        let criteria = [citing("A report has been sent upstream", Some(1))];
        assert_eq!(
            prove_goal_against_reply_kinded(&criteria, &read_then_wrote(), "anything at all"),
            Vec::new()
        );
    }

    #[test]
    fn the_bb84_brief_closes_and_the_footer_does_not_fire() {
        // The reported turn, criterion for criterion, from #814's own log: the brief is "read your
        // resume file, reply fleet-report READY" and the deriver wrote its two halves back as
        // goals. Both are positive; each is refused by a rule that cannot answer its kind. The
        // reply goal cites the lane's own write and is declared a `model_assertion`, which section
        // 4 refuses by name — which is why the communicative arm had to supersede the citation
        // route rather than defer to it.
        let calls = read_then_wrote();
        let criteria = [
            citing("The lane resume file has been read", Some(0)),
            DerivedCriterion::claiming(
                "A fleet-report READY has been sent to the supervisor",
                Evidence::Observation {
                    what: "the reply text".into(),
                    id: 1,
                    confidence: EvidenceConfidence::Inferred,
                    source: EvidenceSource::ModelAssertion,
                    measured: None,
                },
            ),
        ];
        // The supervisor's log, reason for reason: the read refused as stale because the lane wrote
        // after it, the reply refused as a model assertion.
        let shipped = vec![
            Unverified::Stale {
                text: "The lane resume file has been read".to_string(),
                id: 0,
            },
            Unverified::NotEvidence {
                text: "A fleet-report READY has been sent to the supervisor".to_string(),
                id: 1,
                detail:
                    "the observation cited cannot close the goal: its source is the model's own \
                         assertion (ModelAssertion), and a model assertion is never evidence of a \
                         measured result"
                        .to_string(),
            },
        ];

        // Off: the reported verdict, both refused.
        assert_eq!(
            prove_goal_against_reply(&criteria, &calls, "fleet-report READY"),
            shipped,
            "the reported turn, reproduced"
        );
        // Armed, with the reply the brief asked for: the whole turn closes, which is the acceptance
        // condition in the issue.
        assert_eq!(
            prove_goal_in_kinded_against_reply(
                &criteria,
                &TaskStatement::from_text("read the resume file, then reply fleet-report READY"),
                &calls,
                "fleet-report READY"
            ),
            Vec::new(),
            "the BB84 brief ends cleanly"
        );
        // And it is still a check, not a pass: the same run with the wrong reply is refused, on the
        // half that can be judged rather than on both.
        let refused = prove_goal_in_kinded_against_reply(
            &criteria,
            &TaskStatement::from_text("read the resume file, then reply fleet-report READY"),
            &calls,
            "watched, nothing to report",
        );
        assert_eq!(refused.len(), 1, "one refusal, not two: {refused:?}");
        assert!(
            matches!(&refused[0], Unverified::NotEvidence { text, .. }
                if text.starts_with("A fleet-report")),
            "the unreadable half is refused and the event is left alone: {refused:?}"
        );
    }

    #[test]
    fn a_read_goal_closes_on_the_read_even_after_later_edits() {
        // Bullet 1 of the issue, in its own words: a "read X" goal closes on the Read call even
        // after later edits. Driven through the shipped in-form entry point, not the rule alone.
        let calls = read_then_wrote();
        let one = [citing("The lane resume file has been read", Some(0))];
        let task = TaskStatement::from_text("read your resume file");
        assert_eq!(
            prove_goal_in(&one, &task, &calls),
            vec![Unverified::Stale {
                text: "The lane resume file has been read".to_string(),
                id: 0,
            }],
            "off, the read is stale because the run wrote afterwards"
        );
        assert_eq!(
            prove_goal_in_kinded(&one, &task, &calls),
            Vec::new(),
            "armed, the event closes on its own call"
        );
    }

    #[test]
    fn a_demanded_literal_may_be_a_bare_all_caps_token() {
        // The fleet lanes' own shape: "a fleet-report READY has been sent" names READY without
        // quoting it. Without this the communicative arm below would be inert on exactly the goals
        // it was written for — it would find no literal and pass every reply.
        assert_eq!(
            demanded_literal("A fleet-report READY has been sent").as_deref(),
            Some("READY")
        );
        // Quoted and length-constrained shapes still win, as they always did.
        assert_eq!(
            demanded_literal("the reply must say \"deployed\"").as_deref(),
            Some("deployed")
        );
        assert_eq!(
            demanded_literal("the final answer is the single word done").as_deref(),
            Some("done")
        );
        // A criterion demanding no token at all still yields none, so nothing is invented.
        assert_eq!(demanded_literal("a report has been sent upstream"), None);
    }

    /// **#956 (b)**: the apostrophe of a POSSESSIVE is not a quote.
    ///
    /// Measured (run 10, 20:41:12): the criterion "Job 1's Bash command python3 -c '...'" — the
    /// apostrophe in `1's` was taken as an opening quote, so the demanded literal became everything
    /// up to the next apostrophe instead of the command, and the run was refused on a reply that
    /// carried it. An apostrophe with a letter on BOTH sides opens nothing.
    #[test]
    fn an_apostrophe_between_two_letters_does_not_open_a_quote() {
        assert_eq!(
            demanded_literal("Job 1's Bash command python3 -c 'print(663)' ran").as_deref(),
            Some("print(663)"),
            "the possessive apostrophe is punctuation, not a delimiter"
        );
        // The control: a real single-quoted span is still found when no possessive precedes it.
        assert_eq!(
            demanded_literal("the reply says 'deployed'").as_deref(),
            Some("deployed")
        );
        // And a possessive-only criterion now yields the bare value after its output word.
        assert_eq!(
            demanded_literal("Job 2's output is 462").as_deref(),
            Some("462"),
            "the value after `output is` is the demand"
        );
    }

    /// **#997 bare numbers, RED — run 2**: the six wordings the measure refused, each with the value
    /// standing in fresh output (`two-jobs-0.2.6071-pr1006/run2.txt`, 04:45:21 → 04:45:50). The goal
    /// had no literal at all, so the log look had nothing to search and refused it.
    #[test]
    fn a_value_after_a_word_of_output_is_a_literal_and_is_found() {
        let printing = vec![ToolCall::new("Bash", false, "462")
            .with_input(r#"{"command":"python3 -c 'print(6*7*11)'"}"#)
            .with_effect(0, false)];
        let wording = [
            "Job 1's command runs and prints 462",
            "Job 2's Bash command runs to completion and outputs 663",
            "Job 1's Bash command was executed and its output 462 obtained",
            "Job 1's command runs and prints its output 462",
            "Job 1's command prints 6*7*11 = 462",
            "Job 1's command actually ran and produced the output 462",
        ];
        let six_sixty_three = vec![ToolCall::new("Bash", false, "663")
            .with_input(r#"{"command":"python3 -c 'print(13*17*3)'"}"#)
            .with_effect(0, false)];
        for (index, text) in wording.iter().enumerate() {
            let calls = if index == 1 {
                &six_sixty_three
            } else {
                &printing
            };
            assert_eq!(
                check_citations(&[citing(text, None)], calls),
                Vec::new(),
                "`{text}` names its value after an output word"
            );
        }
    }

    /// The three shapes that must still refuse. The value is in the log, but in the wrong place — or
    /// the goal names no value at all — so nothing about it is proved by looking.
    #[test]
    fn a_bare_value_that_is_not_output_still_refuses() {
        // The value is nowhere in the output, only in the command's own text.
        let elsewhere = vec![ToolCall::new("Bash", false, "693")
            .with_input(r#"{"command":"python3 -c 'print(6*7*11)'"}"#)
            .with_effect(0, false)];
        assert_eq!(
            check_citations(&[citing("Job 1's command prints 462", None)], &elsewhere),
            vec![Unverified::NoEvidence {
                text: "Job 1's command prints 462".to_string(),
                missing: None,
            }],
            "the input says what was asked, never what was printed"
        );
        // No value in the goal at all: the ordinal is not one, so there is nothing to look for.
        assert_eq!(
            check_citations(&[citing("Job 1 is done", None)], &elsewhere),
            vec![Unverified::NoEvidence {
                text: "Job 1 is done".to_string(),
                missing: None,
            }],
            "`Job 1` is an ordinal, not a result"
        );
        // An empty log is still "not checkable here" (#800): the look needs a call to find, and its
        // absence is not a fault the turn could repair.
        assert_eq!(
            check_citations(&[citing("Job 1's command prints 462", None)], &[]),
            Vec::new(),
            "no call at all: #800 keeps it unrefused"
        );
    }

    /// What the bare-value shape takes and what it leaves: a result counts, an ordinal, a unit, a
    /// label and a date do not (`#997`: "not: 'Job 1', 'exit 0', '2 jobs', '5 seconds'").
    #[test]
    fn only_a_result_after_an_output_word_is_a_literal() {
        assert_eq!(
            demanded_literals("the run prints 462"),
            vec!["462".to_string()]
        );
        assert_eq!(
            demanded_literals("its output was 5.5"),
            vec!["5.5".to_string()],
            "a decimal is a value"
        );
        assert_eq!(
            demanded_literals("it reports v0.2.6071"),
            vec!["v0.2.6071".to_string()],
            "a version is a value, and keeps its `v`"
        );
        assert_eq!(
            demanded_literals("the command prints 6*7*11 = 462"),
            vec!["462".to_string()],
            "in an arithmetic spelling only the result is asked for"
        );
        for refused in [
            "Job 1 is done",
            "the command exits with exit 0",
            "the run takes 5 seconds and 2 jobs",
            "the output was written on 2026-12-28",
            "line 42 of the output shows nothing",
        ] {
            assert_eq!(
                demanded_literals(refused),
                Vec::<String>::new(),
                "`{refused}` names no result"
            );
        }
    }

    /// **#1019 item 3** (RED before the fix): the reply is asked for the OUTPUT VALUE, not for the
    /// command word. The deriver wrote the invocation into the goal, so the reply that said `462`
    /// and did not spell `python3 job1.py` back was refused for a literal it never owed.
    #[test]
    fn a_goal_naming_a_command_and_its_output_demands_the_output() {
        assert_eq!(
            output_demand("`python3 job1.py` prints 462"),
            Some("462".to_string()),
            "the value is the fact; the command line is not owed to the reply"
        );
        assert_eq!(
            output_demand("running `python3 -c 'print(6*7*11)'` outputs 462"),
            Some("462".to_string()),
            "a quoted command with a space is command-shaped and is passed over"
        );
        assert_eq!(
            output_demand("the command prints 6*7*11 = 462"),
            Some("462".to_string()),
            "an unquoted arithmetic spelling already yields the result"
        );
        // A goal naming ONLY a command keeps demanding it: there is no value to prefer.
        assert_eq!(
            output_demand("run `cargo fmt`"),
            Some("cargo fmt".to_string()),
            "nothing better is owed"
        );
        assert_eq!(output_demand("Job 1 is done"), None, "no literal at all");
    }

    /// The refusal the issue measured, end to end: a reply carrying the value is refused today
    /// because the goal quoted the command.
    ///
    /// The goal must be COMMUNICATIVE-shaped (`the reply says …`) or the arm never runs at all —
    /// `output_demand` is reached only from that arm, and a bare "`x` prints 462" classifies as
    /// State and goes through the citation pass instead. The issue's own refusal ("it is a claim
    /// about the reply, and the final reply does not contain …") is that arm's wording.
    #[test]
    fn a_reply_carrying_the_value_is_not_refused_for_the_command_word() {
        let criterion = [citing("the reply says `python3 job1.py` prints 462", None)];
        let calls = vec![ToolCall::new("Bash", false, "462")
            .with_input(r#"{"command":"python3 job1.py"}"#)
            .with_effect(0, false)];
        assert_eq!(
            prove_goal_against_reply_kinded(&criterion, &calls, "Job 1 ran and printed 462."),
            Vec::new(),
            "the value is in the reply, which is all the goal asked of it"
        );
        // And the other half still holds: a reply WITHOUT the value is still refused.
        assert_eq!(
            prove_goal_against_reply_kinded(&criterion, &calls, "Job 1 ran fine.").len(),
            1,
            "no value in the reply is still a real shortfall"
        );
    }

    #[test]
    fn the_kinded_in_form_entry_point_consults_the_reply_too() {
        // The loop calls `prove_goal_in`, not `prove_goal`, so the reply must reach the in-form
        // path either way — leaving the latter wired would have left the defect in the path that
        // actually runs.
        let one = [citing(REPLY_SHAPED, None)];
        let task = TaskStatement::from_text("start the web server");
        assert_eq!(
            prove_goal_in_kinded_against_reply(&one, &task, &sshd_run(), "done"),
            Vec::new(),
            "armed, the reply settles the criterion through the in-form entry point"
        );
        assert_eq!(
            prove_goal_in_kinded(&one, &task, &sshd_run()),
            vec![Unverified::NoEvidence {
                text: REPLY_SHAPED.to_string(),
                missing: None,
            }],
            "armed without a reply, it keeps the shipped verdict rather than guessing"
        );
    }

    /// #814: the lane's log — a read at 0, and a write at 1 that came after it. Every event/state
    /// distinction in the rows above hangs on the boundary this produces.
    fn read_then_wrote() -> Vec<ToolCall> {
        vec![
            ToolCall::new("Read", false, "resume contents")
                .with_input(r#"{"file_path":".jack/lanes/814/resume.md"}"#)
                .with_effect(0, false),
            ToolCall::new("Edit", false, "ok")
                .with_input(r#"{"file_path":".jack/lanes/814/resume.md"}"#)
                .with_effect(1, true),
        ]
    }

    #[test]
    fn the_in_form_entry_point_also_consults_the_reply() {
        // The loop calls `prove_goal_in` (task + acceptance surface), not `prove_goal`. Wiring the
        // reply only into the latter would have left the relay defect in place on the path that
        // actually runs, so the two are asserted to agree about the reply.
        let one = [citing(REPLY_SHAPED, None)];
        let task = TaskStatement::from_text("start the web server");
        assert_eq!(
            prove_goal_in_against_reply(&one, &task, &sshd_run(), "done"),
            Vec::new(),
            "armed, the reply settles the criterion through the in-form entry point"
        );
        assert_eq!(
            prove_goal_in(&one, &task, &sshd_run()),
            vec![Unverified::NoEvidence {
                text: REPLY_SHAPED.to_string(),
                missing: None,
            }],
            "off, it keeps the shipped verdict: asked for evidence it cannot have"
        );
    }

    /// A criterion whose deriver *labelled* its claim `acceptance_script` — §4's strongest evidence
    /// source — but the cited call ran a script the run wrote for itself, not the check the task
    /// named.
    fn self_attributed_acceptance_script(text: &str, id: usize) -> DerivedCriterion {
        DerivedCriterion::claiming(
            text,
            Evidence::Observation {
                what: text.to_string(),
                id,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::AcceptanceScript,
                measured: None,
            },
        )
    }

    #[test]
    fn a_self_written_acceptance_script_does_not_close_the_done_check() {
        // **#509 finding 4**, exactly: cad-model ended with "the acceptance script passed all 14
        // checks" and scored 0. The run wrote its own script, ran it, and the deriver labelled the
        // claim `acceptance_script` — which §4 treats as an observing source and which the surface
        // check waived outright. The label is the MODEL's classification of what it ran, so the
        // question has to be settled from the run's own log instead.
        let calls = vec![ToolCall::new("Bash", false, "all 14 checks passed")
            .with_input(r#"{"command":"bash /tmp/acceptance_checks.sh"}"#)
            .with_effect(0, false)];
        let task = TaskStatement::from_text("serve hello.html over HTTP on port 8080");
        let one = [self_attributed_acceptance_script(
            "hello.html is served over HTTP on :8080",
            0,
        )];
        let refused = prove_goal_in(&one, &task, &calls);
        assert!(
            !refused.is_empty(),
            "a script the run wrote and ran itself cannot close the done check on its own label: \
             {refused:?}"
        );
        // The same claim, with the cited call running the check the TASK names, still closes — the
        // attribution is what changed, not the acceptance of a real task-owned script.
        let named_calls = vec![ToolCall::new("Bash", false, "all 14 checks passed")
            .with_input(r#"{"command":"bash /tests/verify.sh"}"#)
            .with_effect(0, false)];
        let named_task = TaskStatement::from_text(
            "serve hello.html over HTTP on port 8080; the graded check is /tests/verify.sh",
        );
        assert_eq!(
            prove_goal_in(&one, &named_task, &named_calls),
            Vec::new(),
            "the task's own acceptance script is still the graded surface"
        );
    }

    /// **#956 (2)**: the judge is shown what the child of a spawn PRINTED, not only its report.
    ///
    /// Measured (runs 1, 5, 7, 8): both results were in the row and the judge still answered "not
    /// checked against ground truth" at 0.04-0.12, because all it had was the prose the child wrote
    /// about itself. The lines are the same evidence the deterministic check already reads.
    #[test]
    fn the_judge_is_shown_the_childs_lines_beside_its_report() {
        let row = ToolCall::new("Agent", false, "Job 1 done, output 462")
            .with_input("the brief naming python3")
            .with_child_lines(vec!["462".into()]);
        let ctx = context("do the job", "done", &[row]);
        assert_eq!(
            ctx["tools"][0]["helper_output"], "462",
            "the child's own line, marked as the helper's output: {ctx}"
        );
        assert_eq!(ctx["tools"][0]["result"], "Job 1 done, output 462", "{ctx}");
        // The control: an ordinary call carries no such key, so a shipped context shape is unchanged
        // where no helper exists.
        let ctx = context("do the job", "done", &[ToolCall::new("Bash", false, "ok")]);
        assert_eq!(ctx["tools"][0].get("helper_output"), None, "{ctx}");
    }

    #[test]
    fn the_task_rides_the_judge_context_only_when_it_differs() {
        // The relay case: the current request is the harness instruction, and the task the run was
        // OPENED with is the one the judge has to answer about.
        let ctx = context_with_task(
            "continue the work",
            "serve hello.html on port 8080",
            "done",
            &sshd_run(),
        );
        assert_eq!(
            ctx["task"], "serve hello.html on port 8080",
            "the judge sees what the run was opened with: {ctx}"
        );
        assert_eq!(ctx["request"], "continue the work", "{ctx}");
        assert_eq!(
            context_with_task("continue the work", "  ", "done", &sshd_run()).get("task"),
            None,
            "an empty task adds no key — nothing to weigh, not a claim it was empty"
        );
        // A first turn whose request IS the task gains nothing from a duplicate, and the key's
        // absence is what keeps the shipped context shape on an ordinary run.
        let same = "serve hello.html on port 8080";
        assert_eq!(
            context_with_task(same, same, "done", &sshd_run()).get("task"),
            None,
            "an identical task is not repeated"
        );
        // Bounded like the rest of the context, so the judge call cannot grow with the transcript.
        let long = "x".repeat(10_000);
        let bounded = context_with_task("continue", &long, "done", &sshd_run());
        assert!(
            bounded["task"].as_str().unwrap().chars().count() <= TASK_CHARS,
            "the task copy is capped"
        );
        assert_eq!(
            context_with_task("continue", &long, "done", &sshd_run())["tools"]
                .as_array()
                .unwrap()
                .len(),
            sshd_run().len(),
            "and the rest of the context is the shipped one"
        );
    }

    // --- #768: the per-task goal list, the per-task refusal budget, and the ending --------------

    /// The ending the issue asks for: once the budget is spent the run must SAY what was never
    /// proved instead of waking again. Empty input is the empty string — there is nothing to report,
    /// and a caller must not print a header over no findings.
    #[test]
    fn the_spent_budget_ends_with_an_explicit_unverified_summary() {
        assert_eq!(
            unverified_summary(&[]),
            "",
            "nothing unproved is silence, not an empty report"
        );
        let one = unverified_summary(&[Unverified::NoEvidence {
            text: "a sweep artifact exists".into(),
            missing: None,
        }]);
        assert!(
            one.starts_with("unverified: 1 acceptance criterion was"),
            "the issue's own word, in the singular: {one}"
        );
        assert!(one.contains("a sweep artifact exists"), "{one}");
        let many = unverified_summary(&[
            Unverified::NoEvidence {
                text: "a".into(),
                missing: None,
            },
            Unverified::Missing {
                text: "b".into(),
                id: 3,
            },
        ]);
        assert!(
            many.starts_with("unverified: 2 acceptance criteria were"),
            "and the plural when there are two: {many}"
        );
        // It is a REPORT, not a steer: the wording that asks a model to act belongs to the other
        // helper, and handing a model an instruction it will never read is the confusion this
        // distinction exists to prevent.
        assert!(
            !many.contains("Check it now"),
            "the summary states, it does not instruct: {many}"
        );
        assert!(
            !many.contains("Not verified yet"),
            "and it is a different string from the steer: {many}"
        );
    }

    /// The summary is bounded like every other operator-facing list, so a deriver that returns
    /// hundreds of criteria cannot turn a run ending into a wall of text.
    #[test]
    fn the_unverified_summary_is_bounded() {
        let items: Vec<Unverified> = (0..UNVERIFIED_SHOWN + 3)
            .map(|n| Unverified::NoEvidence {
                missing: None,
                text: format!("criterion {n}"),
            })
            .collect();
        let summary = unverified_summary(&items);
        let lines: Vec<&str> = summary.lines().collect();
        assert_eq!(
            lines.len(),
            UNVERIFIED_SHOWN + 2,
            "a header, the shown criteria and one count: {summary}"
        );
        assert!(lines[UNVERIFIED_SHOWN + 1].contains("3 more"), "{summary}");
    }

    /// The task key is a pure content hash: the same ask is the same task however many times it is
    /// woken, and any new ask is a different one. This is the whole discrimination the fix rests
    /// on, so it is pinned directly rather than inferred from the ledger's behaviour.
    #[test]
    fn the_task_key_is_the_text_and_nothing_else() {
        assert_eq!(
            task_key("sweep today's conversations"),
            task_key("sweep today's conversations"),
            "the same ask is the same task"
        );
        assert_ne!(
            task_key("sweep today's conversations"),
            task_key("sweep today's conversations into a digest"),
            "a different ask is a different task"
        );
        assert_ne!(task_key(""), task_key(" "), "even whitespace is content");
        assert_eq!(
            task_key(""),
            0xcbf2_9ce4_8422_2325,
            "FNV-1a 64's offset basis, so the digest is the documented function"
        );
    }

    /// The goal list is derived ONCE and reused verbatim: a monitor wake (a fresh `run`) finds the
    /// same texts rather than a re-worded list. The recorded derivation count is the drift
    /// telemetry — it must stay at one.
    #[test]
    fn a_woken_task_reuses_its_goal_list_verbatim() {
        let mut ledger = VerifyLedger::default();
        let key = task_key("sweep today's conversations");
        ledger.begin_run();
        assert!(
            ledger.begin_task(key),
            "the first sight of a task resets it"
        );
        assert_eq!(
            ledger.cached(key),
            None,
            "nothing is derived yet, so the caller must derive"
        );
        ledger.store_run(
            key,
            Some(vec![
                DerivedCriterion::citing("a sweep artifact exists", None),
                DerivedCriterion::citing("it names the conversations", None),
            ]),
        );
        // The wake: a NEW run, the SAME transcript.
        ledger.begin_run();
        assert!(
            !ledger.begin_task(key),
            "a wake re-sends the same ask, so it is not a new task"
        );
        let reused = ledger
            .cached_criteria(key)
            .expect("the goal list survives the wake");
        let reused = reused.expect("a derivation DID happen, so it is Some");
        assert_eq!(
            reused.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["a sweep artifact exists", "it names the conversations"],
            "the TEXTS are what must stop drifting"
        );
        assert_eq!(
            ledger.derivations(),
            1,
            "the side-call ran once for the whole task, not once per wake"
        );
        // And a genuinely new ask clears it.
        let fresh = task_key("now summarise last week");
        assert!(ledger.begin_task(fresh), "a new ask starts a new task");
        assert_eq!(
            ledger.cached(fresh),
            None,
            "a new task has nothing derived, so it must be derived"
        );
    }

    /// **The soundness guard.** A criterion's citation is a POSITION in one run's call log, and each
    /// run rebuilds that log from empty — so reusing a stored citation across a wake would let
    /// `prove_goal` match an unrelated call that now sits at that position and report a pass the
    /// work never earned. A reused goal list therefore keeps its texts and loses its citations.
    #[test]
    fn a_reused_goal_list_keeps_its_texts_and_drops_its_run_local_citations() {
        let mut ledger = VerifyLedger::default();
        let key = task_key("serve hello.html");
        ledger.begin_run();
        // Written with `claiming`, not `citing`: a LIVING claim carries the same run-local id in
        // `claim`, which is the second half of the hazard and the half `citing` would leave unset.
        ledger.store_run(
            key,
            Some(vec![DerivedCriterion::claiming(
                "hello.html is served on :8080",
                Evidence::Artifact {
                    what: "hello.html".into(),
                    id: 0,
                },
            )]),
        );
        // Same run: the citation is addressable and is kept.
        let same_run = ledger.cached_criteria(key).unwrap().unwrap();
        assert_eq!(
            same_run[0].evidence,
            Some(0),
            "a same-run citation still points at the call it named"
        );

        ledger.begin_run();
        let next_run = ledger.cached_criteria(key).unwrap().unwrap();
        assert_eq!(
            next_run[0].text, "hello.html is served on :8080",
            "the wording that must not drift is kept verbatim"
        );
        assert_eq!(
            next_run[0].evidence, None,
            "but a run-local citation is dropped rather than pointed at another run's call"
        );
        // A live criterion's own id is the same run-local position, so it must go with the citation:
        // leaving it would let §4's "claim and citation name the same call" rule agree with itself.
        assert_eq!(next_run[0].claim, None, "and the claim's id with it");
    }

    /// The budget belongs to the TASK: a refusal handed back in one run is still spent in the next
    /// wake of the same ask, and is handed back whole only when the operator asks something new.
    /// This is the second half of the livelock — the allowance used to reset on every wake.
    #[test]
    fn the_refusal_budget_rides_the_task_and_resets_only_on_a_new_ask() {
        let mut ledger = VerifyLedger::default();
        let key = task_key("do the sweep");
        ledger.begin_run();
        ledger.begin_task(key);
        assert_eq!(ledger.refusals(), 0, "a fresh task starts unspent");
        assert_eq!(ledger.spend_refusal(), 1, "one refusal handed back");

        // The wake: a new run over the same transcript. The count is what `run` SEEDS `refusals`
        // with, so the budget is not handed back.
        ledger.begin_run();
        ledger.begin_task(key);
        assert_eq!(
            ledger.refusals(),
            1,
            "the same task keeps the refusal it already spent — the loop can now end"
        );
        ledger.spend_refusal();
        assert_eq!(ledger.refusals(), 2, "and the next refusal adds to it");

        // New user input. This is the one event that returns the budget.
        let new_ask = task_key("now check the deploy log");
        assert!(ledger.begin_task(new_ask), "a new ask is a new task");
        assert_eq!(
            ledger.refusals(),
            0,
            "the operator asking something new hands the budget back"
        );
    }

    /// The ending has to carry WHAT was unproved even when the refusal that found it happened in an
    /// EARLIER run: a monitor wake can end the run before a correction turn exists, and the
    /// operator still needs the list. A refusal with nothing unproved records nothing.
    #[test]
    fn a_refusal_found_in_an_earlier_run_still_ends_the_task_honestly() {
        let mut ledger = VerifyLedger::default();
        let key = task_key("do the sweep");
        ledger.begin_run();
        ledger.begin_task(key);
        assert_eq!(
            ledger.unverified_summary(),
            None,
            "nothing has been refused yet"
        );
        ledger.record_unverified(&[]);
        assert_eq!(
            ledger.unverified_summary(),
            None,
            "a refusal that found nothing must not leave an empty report behind"
        );
        ledger.record_unverified(&[Unverified::NoEvidence {
            text: "a sweep artifact exists".into(),
            missing: None,
        }]);

        ledger.begin_run();
        ledger.begin_task(key);
        let summary = ledger
            .unverified_summary()
            .expect("the wake inherits what was never proved");
        assert!(summary.starts_with("unverified: "), "{summary}");
        assert!(summary.contains("a sweep artifact exists"), "{summary}");

        // And a new task does not inherit the previous one's findings.
        ledger.begin_task(task_key("something else entirely"));
        assert_eq!(
            ledger.unverified_summary(),
            None,
            "one task's unproved list is not another's"
        );
    }

    // --- #833: CI-run evidence, the WAITING end, and the double-ask ---------------------------

    /// A recorded CI waiter: the command that ran and the output it printed. The run id and the state
    /// are real text, so the parser is exercised rather than a stand-in for it.
    ///
    /// **#1039**: the input is the real argument JSON, as the tool writes it. A bare command string
    /// put into the input could not be read back by [`ran_command`], so the row passed for a reason
    /// the product does not have.
    fn ci_call(id: usize, command: &str, output: &str) -> ToolCall {
        let input = serde_json::json!({ "command": command }).to_string();
        ToolCall::new("Bash", false, output)
            .with_input(&input)
            .with_effect(id, false)
    }

    /// The deriver's shape that #833 is about: an observation whose source is the model's own say-so.
    fn asserted(text: &str, id: usize) -> DerivedCriterion {
        DerivedCriterion::claiming(
            text,
            Evidence::Observation {
                what: text.into(),
                id,
                confidence: EvidenceConfidence::Inferred,
                source: EvidenceSource::ModelAssertion,
                measured: None,
            },
        )
    }

    /// A criterion that has already been re-read as an observation by CI itself — the state
    /// [`waive_ci_assertion`] leaves behind.
    fn vouched(text: &str, id: usize) -> DerivedCriterion {
        DerivedCriterion::claiming(
            text,
            Evidence::Observation {
                what: text.into(),
                id,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::Ci,
                measured: None,
            },
        )
    }

    const WAIT: &str = "the CI pipeline run is watched to completion";

    // --- #833 (brief): a green run for the HEAD sha is evidence; red, pending and another sha are not.
    //
    // The done-check used to accept no CI result at all, so a lane with a true green pipeline spent
    // 12-41 "Not verified yet" rounds and then the budget ended the turn. These four pin the four
    // answers, because accepting CI evidence loosely is just as wrong in the other direction: a red
    // run, a run still going, and a green run for someone else's commit must not close the row.

    const HEAD: &str = "30e65fe11";

    // --- #1035 (3): the citation points at the model's sentence, the proof stands in the log.

    /// The live shape: the goal is about a job's output, and the deriver cited the model's own
    /// sentence rather than the call that printed it. The value stands in the output of a
    /// successful, non-print call, so the goal is a wrong PLACE, not an unproved claim.
    #[test]
    fn a_goal_cited_to_the_models_words_closes_when_the_log_holds_the_value() {
        let calls = vec![ci_call(0, "python3 job1.py", "462")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert!(
            out.is_empty(),
            "the value stands in the run's own output: {out:?}"
        );
    }

    /// The control: the same criterion with the value NOT in the log is refused exactly as today.
    #[test]
    fn a_goal_cited_to_the_models_words_stays_refused_when_the_log_lacks_the_value() {
        let calls = vec![ci_call(0, "python3 job1.py", "0")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert_eq!(out.len(), 1, "nothing printed 462: {out:?}");
    }

    /// And a print-only call must not settle it: the model's own `echo` types the value, so the
    /// output is the model's words coming back rather than an observation. No command literal in
    /// the goal here, so the ONLY reason to refuse is the echo.
    #[test]
    fn an_echo_of_the_value_does_not_close_a_model_cited_goal() {
        let calls = vec![ci_call(0, "echo 462", "462")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert_eq!(out.len(), 1, "an echo is the model's own words: {out:?}");
    }

    /// **#1039**: the same echo rule, on a command too long to fit the 400-character input cut — the
    /// argument JSON no longer parses there, so `ran_command` answers `None` and the old code took the
    /// call for a clean print of its own text. A 900-character `cat <<EOF` note is still a note.
    #[test]
    fn a_long_heredoc_note_with_the_value_at_its_end_is_still_no_proof() {
        let filler = "n".repeat(900);
        let command = format!("cat <<'EOF' > note.md\n{filler}\n462\nEOF");
        assert!(command.chars().count() > 400, "the point is the cut");
        let calls = vec![ci_call(0, &command, "462")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert_eq!(out.len(), 1, "a note prints its own words: {out:?}");
    }

    /// And the other way, so the cut does not refuse everything long: a 900-character python line
    /// really runs something, and the 462 in its output stands.
    #[test]
    fn a_long_python_line_that_prints_the_value_still_closes_it() {
        let filler = "n".repeat(900);
        let command = format!("python3 -c 'print(\"{filler}\", 462)'");
        assert!(command.chars().count() > 400, "the point is the cut");
        let calls = vec![ci_call(0, &command, "462")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert!(out.is_empty(), "the line ran and printed it: {out:?}");
    }

    /// The freshness boundary is `cite_from_log`'s, so a value printed BEFORE an edit is stale —
    /// #1019's control seen from behind. The finder beside it used to have no boundary at all.
    #[test]
    fn a_value_printed_before_an_edit_does_not_close_a_model_cited_goal() {
        let printed_then_edited = vec![
            ci_call(0, "python3 job1.py", "462"),
            ToolCall::new("Edit", false, "ok")
                .with_input("edit.py")
                .with_effect(1, true),
        ];
        let out = prove_goal(&[asserted("it prints 462", 0)], &printed_then_edited);
        assert_eq!(out.len(), 1, "edit.py ran after the value: {out:?}");
    }

    /// A substring is not a proof: `462` is not held by `14620`. The old finder was a plain
    /// `contains`, so this passed vacuously.
    #[test]
    fn a_digit_run_is_not_a_whole_token() {
        let calls = vec![ci_call(0, "python3 job1.py", "14620")];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert_eq!(out.len(), 1, "14620 does not print 462: {out:?}");
    }

    /// And EVERY demanded value must stand: finding one of two is not the proof.
    #[test]
    fn one_of_two_demanded_values_is_not_enough() {
        let calls = vec![ci_call(0, "python3 job1.py", "462")];
        let out = prove_goal(&[asserted("it prints 462 and prints 663", 0)], &calls);
        assert_eq!(out.len(), 1, "663 was never printed: {out:?}");
    }

    /// A helper's child lines ARE its output, so a value in them closes the goal — the same way
    /// #956 settles a claim from a pooled row.
    #[test]
    fn a_pooled_helpers_child_line_closes_a_model_cited_goal() {
        let calls = vec![
            ToolCall::new("Agent", false, "run the job and report its number")
                .with_input("run job1")
                .with_effect(0, false)
                .with_child_lines(vec!["462".to_string()]),
        ];
        let out = prove_goal(&[asserted("it prints 462", 0)], &calls);
        assert!(out.is_empty(), "the helper printed it: {out:?}");
    }

    // --- #1132: an unquoted './a.sh' in a goal, proved by the child that RAN it ---------------

    /// The deriver's goal from the issue, verbatim: the path unquoted, a word of running beside it.
    const RAN_A_SH: &str = "./a.sh was executed and its output captured";

    /// An UNCITED criterion — the deriver found no call, so §1's own search runs.
    ///
    /// This matters: `asserted` above carries a citation, and a cited criterion is judged by the
    /// plain citation rules, never reaching [`cite_from_log`] — which is exactly the code #1132
    /// repairs. Written with the claim left unclassified on purpose: `prove_goal_inner` then judges
    /// it by §1 alone, the pre-#609 shape.
    fn uncited(text: &str) -> DerivedCriterion {
        DerivedCriterion::citing(text, None)
    }

    /// A pooled row that ran the script and whose child printed the answer.
    ///
    /// The excerpt is the OUTPUT only, deliberately without the path: were './a.sh' in the row's own
    /// text, the plain output rules would prove the literal and the child-command comparison under
    /// test would never be the thing that decides.
    fn helper_ran(command: &str, output: &str) -> ToolCall {
        ToolCall::new("Agent", false, output)
            .with_input("run the script")
            .with_effect(0, false)
            .with_child_commands(vec![command.to_string()])
            .with_child_lines(vec![output.to_string()])
    }

    /// The same row, RED: the helper's own call failed.
    fn helper_ran_and_failed(command: &str, output: &str) -> ToolCall {
        ToolCall::new("Agent", true, output)
            .with_input("run the script")
            .with_effect(0, false)
            .with_child_commands(vec![command.to_string()])
            .with_child_lines(vec![output.to_string()])
    }

    /// **#1132, the deciding row.** The lead wrote './a.sh' into the goal unquoted, and a HELPER ran
    /// it well; the end check refused "Not verified yet … Check it now" and the lead ran the script a
    /// second time. Both gaps at once: the goal yielded no literal, and a child's command was read by
    /// no proof at all.
    ///
    /// UNCITED, because that is the shape that reaches the repair: the deriver found no call of its
    /// own (a pooled run has no call of the lead's), so §1's own search runs. Cited, the plain
    /// citation rules settle the row and `cite_from_log` never executes.
    #[test]
    fn an_unquoted_script_goal_is_closed_by_the_helper_that_ran_it() {
        let calls = vec![helper_ran("./a.sh", "5")];
        let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
        assert!(out.is_empty(), "the helper ran it and it passed: {out:?}");
    }

    /// Control: the helper's run FAILED. `fresh` already excludes a failed row, so the carried
    /// command must not settle anything — no false green.
    #[test]
    fn a_failed_helpers_run_of_the_script_is_sent_back() {
        let calls = vec![helper_ran_and_failed("./a.sh", "boom")];
        let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
        assert_eq!(out.len(), 1, "the row is red: {out:?}");
    }

    /// The same command, once as the lead's own call and once as a helper's child command. The rule
    /// is ONE function, so every row below has to answer the same on both sides.
    fn both_sides(command: &str) -> Vec<Vec<ToolCall>> {
        vec![
            vec![ci_call(0, command, "5")],
            vec![helper_ran(command, "5")],
        ]
    }

    /// **#1132 review, the closing half.** Each of these RUNS the script: alone, as the last member
    /// of a `&&` chain (every `&&` member ran, the call ended well), behind a shell, behind `timeout`.
    #[test]
    fn a_run_of_the_script_is_proved_for_the_lead_and_for_a_helper() {
        for run in [
            "./a.sh",
            "cd x && ./a.sh",
            "ls -la && ./a.sh",
            "bash ./a.sh",
            "timeout 5 ./a.sh",
        ] {
            for calls in both_sides(run) {
                let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
                assert!(out.is_empty(), "{run} really runs it: {out:?}");
            }
        }
    }

    /// **#1132 review, the refusing half.** Every one of these only MENTIONS the script: a reader, a
    /// `chmod`, an in-place `sed`, a copy, a removal, a `git add`, a `cat`, a parse-only `bash -n`,
    /// an `echo`, a near-miss filename, another directory, a `&&` whose first member only greps, and
    /// a `||` whose second member is not known to have run.
    #[test]
    fn a_mention_of_the_script_is_sent_back_for_the_lead_and_for_a_helper() {
        for mention in [
            "cat ./a.sh",
            "chmod +x ./a.sh",
            "sed -i s/x/y/ ./a.sh",
            "cp ./a.sh b.sh",
            "rm ./a.sh",
            "git add ./a.sh",
            "bash -n ./a.sh",
            "echo ./a.sh",
            "./a.sh.bak",
            "x/a.sh",
            "grep x ./a.sh && true",
            "false || ./a.sh",
        ] {
            for calls in both_sides(mention) {
                let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
                assert_eq!(out.len(), 1, "{mention} does not run it: {out:?}");
            }
        }
    }

    /// A scratch directory nobody else shares — the artifact has to be REAL on disk for this
    /// control, so the path has to differ per run and per process.
    fn fresh_scratch_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("jack-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A loopback port nothing holds right now, taken from the kernel and released at once.
    fn free_loopback_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe");
        probe.local_addr().expect("addr").port()
    }

    /// Control for the border: `holds_whole_token` is back to main byte for byte, so `/` is NOT a
    /// token character there — a printed value inside a path is still found, as it always was.
    ///
    /// Nothing here is fabricated. `out/hello.html` is written to a scratch directory, served over a
    /// real `python3 -m http.server`, and fetched with `curl`; the command and the output handed to
    /// the verdict are the ones that really ran. The DIRECTORY is fetched, not the file, so the word
    /// reaches the log from the served listing alone — the command string never names it, which is
    /// exactly the border under test.
    ///
    /// `tail` trims the page to its last 120 characters, and that is not cosmetic: measured here, the
    /// listing puts the name at character 291 of 350, while an excerpt is cut at 300
    /// ([`TOOL_EXCERPT_CHARS`]) — so the word is sliced in half and the proof is lost. A real run of
    /// this goal has the same problem against a page of this size.
    #[test]
    fn a_printed_value_is_still_found_inside_a_path() {
        let dir = fresh_scratch_dir("1132hello");
        std::fs::create_dir_all(dir.join("out")).expect("out dir");
        std::fs::write(
            dir.join("out").join("hello.html"),
            "<html><body>the page</body></html>\n",
        )
        .expect("write the artifact");

        let port = free_loopback_port();
        let mut server = std::process::Command::new("python3")
            .args([
                "-m",
                "http.server",
                &port.to_string(),
                "--bind",
                "127.0.0.1",
            ])
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("python3 -m http.server");

        let url = format!("http://127.0.0.1:{port}/out/");
        let command = format!("curl -s {url} | tail -c 120");
        let mut body = String::new();
        for _ in 0..120 {
            if let Ok(fetched) = std::process::Command::new("curl")
                .args(["-sf", "--max-time", "2", &url])
                .output()
            {
                if fetched.status.success() && !fetched.stdout.is_empty() {
                    let page = String::from_utf8_lossy(&fetched.stdout).to_string();
                    let tail: String = page
                        .chars()
                        .skip(page.chars().count().saturating_sub(120))
                        .collect();
                    body = tail;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            body.contains("hello.html"),
            "the served listing really names the file: {body:?}"
        );
        assert!(
            !command.contains("hello.html"),
            "the word must come from the page, not the command: {command}"
        );
        assert!(
            body.chars().count() <= TOOL_EXCERPT_CHARS,
            "the output has to survive the excerpt cut for the proof to reach the verdict"
        );
        let calls = vec![ci_call(0, &command, &body)];
        let out = prove_goal(&[uncited("the run prints `hello.html`")], &calls);
        assert!(out.is_empty(), "out/hello.html holds the word: {out:?}");
    }

    /// Control: two scripts named, one of them ran. Every demanded literal must stand, so the one
    /// nobody ran keeps the goal open.
    #[test]
    fn one_of_two_named_scripts_ran_is_sent_back() {
        let calls = vec![helper_ran("./a.sh", "5")];
        let out = prove_goal(&[uncited("./a.sh and ./b.sh were executed")], &calls);
        assert_eq!(out.len(), 1, "./b.sh never ran: {out:?}");
    }

    /// Control: the goal also names a VALUE and the value is nowhere in the log. Running the script
    /// is not enough — the value it was supposed to print has to stand. Two digits, because a
    /// one-digit number yields no literal of its own (#997).
    #[test]
    fn the_script_ran_but_the_named_value_is_absent_is_sent_back() {
        let calls = vec![helper_ran("./a.sh", "7")];
        let out = prove_goal(&[uncited("./a.sh was executed and prints 42")], &calls);
        assert_eq!(out.len(), 1, "42 was never printed: {out:?}");
    }

    /// Control: the LEAD ran the script itself, with no helper at all. This is the path #1101 left
    /// under the fresh, successful row and it must keep working.
    #[test]
    fn the_lead_running_the_script_itself_closes_it() {
        let calls = vec![ci_call(0, "./a.sh", "5")];
        let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
        assert!(out.is_empty(), "the lead ran it: {out:?}");
    }

    /// Control for the border: './a.sh' must not be proved by a file that merely CONTAINS the name,
    /// and a path of another directory does not stand in for the one asked about.
    #[test]
    fn a_similar_path_is_not_the_script() {
        for look in ["./a.sh.bak", "x/a.sh"] {
            let calls = vec![helper_ran(look, "5")];
            let out = prove_goal(&[uncited(RAN_A_SH)], &calls);
            assert_eq!(out.len(), 1, "{look} is another file: {out:?}");
        }
    }

    /// Control: a bare path goal with NO word of running yields nothing new — the shape the brief
    /// says must stay as it is.
    #[test]
    fn a_plain_path_goal_yields_no_literal() {
        assert!(demanded_literals("src/main.rs is fixed").is_empty());
        assert!(demanded_literals("/etc/x exists").is_empty());
        // …and with the running word it does.
        assert_eq!(
            demanded_literals("it ran ./a.sh"),
            vec!["./a.sh".to_string()]
        );
    }

    #[test]
    fn a_green_run_for_the_head_sha_is_evidence() {
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let calls = vec![ci_call(
            0,
            "gh run view 12345",
            &format!("run 12345\nhead_sha {HEAD}\nconclusion: success"),
        )];
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        assert!(
            out.is_empty(),
            "a green run for the head sha must be evidence: {out:?}"
        );
    }

    #[test]
    fn a_red_run_does_not_close_a_green_criterion() {
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let calls = vec![ci_call(
            0,
            "gh run view 12345",
            &format!("run 12345\nhead_sha {HEAD}\nconclusion: failure"),
        )];
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        assert!(
            !out.is_empty(),
            "a RED run must not close a green criterion: {out:?}"
        );
    }

    #[test]
    fn a_green_run_for_another_sha_does_not_close() {
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let calls = vec![ci_call(
            0,
            "gh run view 12345",
            "run 12345\nhead_sha deadbeefcafe\nconclusion: success",
        )];
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        assert!(
            !out.is_empty(),
            "a green run for ANOTHER sha must not close the criterion: {out:?}"
        );
    }

    #[test]
    fn a_glab_pipeline_url_is_recognised() {
        // The GitLab shape the lane in the issue actually used — a pipeline URL, not a `gh run`
        // row. The id detection must not be GitHub-only or this green result stays invisible.
        let observed =
            ci_observation("https://gitlab.example/grp/proj/-/pipelines/12345\nstatus: success")
                .expect("a pipeline URL carries an id");
        assert_eq!(observed.state, CiState::Completed);
        assert_eq!(observed.green, Some(true));
    }

    #[test]
    fn a_glab_url_red_run_does_not_close_a_green_criterion() {
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let calls = vec![ci_call(
            0,
            &format!("glab ci get --sha {HEAD}"),
            &format!(
                "https://gitlab.example/grp/proj/-/pipelines/12345\nhead_sha {HEAD}\nstatus: failed"
            ),
        )];
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        assert!(
            !out.is_empty(),
            "a red GitLab pipeline must not close it: {out:?}"
        );
    }

    #[test]
    fn a_pending_run_waits_instead_of_refusing() {
        // A conclusion-shaped criterion ("CI is green for the head sha") — NOT wait-shaped — over a
        // run that is still going. It is admitted as a waiting run, so the turn ends naming the run
        // rather than spending a refusal round on something the model cannot change (#833 item 2).
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let calls = vec![ci_call(
            0,
            "gh run view 12345",
            &format!("run 12345\nhead_sha {HEAD}\nstatus: in_progress"),
        )];
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        match out.as_slice() {
            [Unverified::Waiting { run, .. }] => {
                assert_eq!(run, "12345", "the report names the run")
            }
            other => panic!("a pending run must be WAITING, not a refusal: {other:?}"),
        }
    }

    #[test]
    fn a_watched_run_still_closes_on_a_red_conclusion() {
        // The complement of the green bar: "watched to completion" asks only that it ENDED, so red
        // is a real answer there and must keep closing.
        let task = TaskStatement::from_text("watch the CI pipeline run");
        let calls = vec![ci_call(
            0,
            "gh run watch 12345",
            "run 12345 conclusion: failure",
        )];
        assert!(prove_goal_in_waiting(&[asserted(WAIT, 0)], &task, &calls).is_empty());
    }

    #[test]
    fn a_short_sha_matches_the_full_one_it_abbreviates() {
        let long = "30e65fe11a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d";
        let calls = vec![ci_call(
            0,
            "gh run view 12345",
            &format!("run 12345\nhead_sha {long}\nconclusion: success"),
        )];
        let task = TaskStatement::from_text(&format!("CI is green for the head sha {HEAD}"));
        let out = prove_goal_in_waiting(
            &[asserted(&format!("CI is green for the head sha {HEAD}"), 0)],
            &task,
            &calls,
        );
        assert!(
            out.is_empty(),
            "a short sha must match the full one it abbreviates: {out:?}"
        );
    }

    // --- #833 note 44352: a check that RAN and passed is an observation ------------------------
    //
    // The live case, verbatim: a session invoked each Skill, saw `ok`, and checked readability with
    // `[ -r ... ] && wc -l`; the gate injected `Not verified yet` for every one and the run started
    // a second turn to re-run checks it had already run. Each test below fails on the pre-change
    // tree — the citation really is a model assertion by §4, which is exactly the mis-filing.

    /// A recorded check: the command that ran and the output it printed.
    fn check_call(id: usize, command: &str, output: &str) -> ToolCall {
        ToolCall::new("Bash", false, output)
            .with_input(command)
            .with_effect(id, false)
    }

    #[test]
    fn a_passing_test_command_counts_as_verification() {
        let calls = vec![check_call(
            0,
            "cargo test -p jack-core parser",
            "test result: ok. 93 passed; 0 failed; 0 ignored",
        )];
        let unverified = prove_goal_in(
            &[asserted("the parser tests pass", 0)],
            &TaskStatement::from_text("fix the parser"),
            &calls,
        );
        assert!(
            unverified.is_empty(),
            "a green test run is the thing the criterion asked for: {unverified:?}"
        );
    }

    #[test]
    fn a_skill_result_counts_as_verification() {
        // The issue's own first example: the Skill tool returned, the pane showed `ok`, and the
        // gate refused it anyway.
        let calls = vec![ToolCall::new("Skill", false, "ok").with_effect(0, false)];
        let unverified = prove_goal_in(
            &[asserted("the prod-ops skill loads", 0)],
            &TaskStatement::from_text("what does the prod skill say"),
            &calls,
        );
        assert!(
            unverified.is_empty(),
            "loading the skill IS what a skill criterion asks for: {unverified:?}"
        );
    }

    #[test]
    fn a_readability_shell_test_counts_as_verification() {
        let calls = vec![check_call(
            0,
            "[ -r /opt/skills/prod.md ] && wc -l /opt/skills/prod.md",
            "148",
        )];
        let unverified = prove_goal_in(
            &[asserted("the prod skill file is readable", 0)],
            &TaskStatement::from_text("what does the prod skill say"),
            &calls,
        );
        assert!(
            unverified.is_empty(),
            "`[ -r f ]` exiting 0 is the readability answer itself: {unverified:?}"
        );
    }

    #[test]
    fn a_failed_check_is_still_refused_and_named() {
        // The other half: a check that RAN is not a pass. The criterion must still come back, and
        // be named, so the model knows which one to fix rather than re-running everything.
        let calls = vec![check_call(
            0,
            "cargo test -p jack-core parser",
            "test result: FAILED. 92 passed; 1 failed",
        )];
        let unverified = prove_goal_in(
            &[asserted("the parser tests pass", 0)],
            &TaskStatement::from_text("fix the parser"),
            &calls,
        );
        assert!(
            matches!(unverified.as_slice(), [Unverified::NotEvidence { .. }]),
            "a red suite is not evidence of a pass: {unverified:?}"
        );
        assert_eq!(unverified[0].text(), "the parser tests pass");
    }

    #[test]
    fn an_ordinary_command_is_not_swept_into_evidence() {
        // `ls` answers nothing in particular, so "the output was not empty" cannot admit every
        // Bash call or the first listing would close any goal.
        let calls = vec![check_call(
            0,
            "ls -la /tmp",
            "total 8\ndrwxr-xr-x 2 root root",
        )];
        let unverified = prove_goal_in(
            &[asserted("the parser tests pass", 0)],
            &TaskStatement::from_text("fix the parser"),
            &calls,
        );
        assert!(
            matches!(unverified.as_slice(), [Unverified::NotEvidence { .. }]),
            "an unclassifiable command keeps the §4 refusal: {unverified:?}"
        );
    }

    #[test]
    fn a_derivers_own_observing_source_is_not_overwritten() {
        // A criterion the deriver already filed as a real test run stays as it is — the waiver may
        // only lift what §4 refused, never relabel a correct classification.
        let criterion = DerivedCriterion::claiming(
            "the parser tests pass",
            Evidence::Observation {
                what: "the parser tests pass".into(),
                id: 0,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::TestRunner,
                measured: None,
            },
        );
        let calls = vec![check_call(0, "cargo test", "test result: ok. 1 passed")];
        let mut copy = vec![criterion];
        waive_check_assertion(&mut copy, &calls);
        assert_eq!(
            copy[0].claim,
            Some(Evidence::Observation {
                what: "the parser tests pass".into(),
                id: 0,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::TestRunner,
                measured: None,
            })
        );
    }

    #[test]
    fn a_pending_ci_run_is_waiting_and_is_named() {
        // The BB84-qa shape: a true `glab ci status` naming a run that is still going. §4 refuses it
        // as a model assertion, the budget drains, and the turn ends with no run named.
        let calls = vec![ci_call(
            0,
            "glab ci status --run 12345",
            "run 12345 #12345 in_progress queued 0s",
        )];
        let unverified = prove_goal_in_waiting(
            &[asserted(WAIT, 0)],
            &TaskStatement::from_text("watch the CI pipeline run"),
            &calls,
        );
        let run = match unverified.as_slice() {
            [Unverified::Waiting { run, .. }] => run,
            other => panic!("the pending run must be WAITING, not a refusal: {other:?}"),
        };
        assert_eq!(run, "12345", "the report must name the run it waits on");
    }

    #[test]
    fn a_green_run_is_a_pass_and_a_red_one_still_refuses() {
        let task = TaskStatement::from_text("watch the CI pipeline run");
        let green = vec![ci_call(
            0,
            "gh run watch 12345",
            "run 12345 completed\tsuccess",
        )];
        assert_eq!(
            prove_goal_in_waiting(&[asserted(WAIT, 0)], &task, &green),
            Vec::new(),
            "a green conclusion takes the assertion to a pass"
        );
        let red = vec![ci_call(
            0,
            "gh run watch 12345",
            "run 12345 conclusion: failure",
        )];
        assert!(
            prove_goal_in_waiting(&[asserted(WAIT, 0)], &task, &red).is_empty(),
            "a conclusion, red or green, is settled — a red run is a real answer"
        );
    }

    #[test]
    fn a_red_run_beats_a_passed_job_line() {
        // Review, high. This is what a real runner prints: a job that DID pass, printed beside the
        // run's conclusion. The scan takes the first match, so with the greens listed first this red
        // run graded green and closed the criterion — the false pass the review is about.
        let observed = ci_observation(
            "run 12345\nbuild\tpassed\t1m0s\ntest\tpassed\t2m0s\nconclusion: failure",
        )
        .expect("a run id and a conclusion are present");
        assert_eq!(observed.state, CiState::Completed);
        assert_eq!(observed.green, Some(false), "the conclusion is the answer");

        // ...and the decorated per-job `passed` line alone, with no conclusion yet, is not a red.
        let jobs_only = ci_observation("run 12345 build\tpassed\ttest\tpassed").unwrap();
        assert_eq!(jobs_only.green, Some(true));
    }

    #[test]
    fn a_skill_that_errored_is_not_verification() {
        // Review, medium. The Skill name was accepted before the failure scan, so a skill that
        // loaded and printed an error admitted the criterion anyway. `failed` stayed false — which is
        // exactly why the scan cannot be skipped for this tool.
        let calls =
            vec![
                ToolCall::new("Skill", false, "error: the prod-ops skill has no SKILL.md")
                    .with_effect(0, false),
            ];
        let unverified = prove_goal_in(
            &[asserted("the prod-ops skill loads", 0)],
            &TaskStatement::from_text("what does the prod skill say"),
            &calls,
        );
        assert!(
            matches!(unverified.as_slice(), [Unverified::NotEvidence { .. }]),
            "a skill result carrying an error is a refusal: {unverified:?}"
        );
    }

    #[test]
    fn a_narrow_check_must_name_its_subject() {
        // Review, medium: without a subject gate a cited `wc -l` closed ANY criterion.
        let unrelated = vec![check_call(0, "wc -l Cargo.toml", "42")];
        let unverified = prove_goal_in(
            &[asserted("the parser tests pass", 0)],
            &TaskStatement::from_text("fix the parser"),
            &unrelated,
        );
        assert!(
            matches!(unverified.as_slice(), [Unverified::NotEvidence { .. }]),
            "a line count does not answer a test criterion: {unverified:?}"
        );
        // ...but it does answer a size/line criterion.
        let on_subject = vec![check_call(0, "wc -l Cargo.toml", "42")];
        assert!(
            prove_goal_in(
                &[asserted("Cargo.toml has 42 lines", 0)],
                &TaskStatement::from_text("count the lines"),
                &on_subject
            )
            .is_empty(),
            "the same call answers a line-count criterion"
        );
    }

    #[test]
    fn a_pending_run_whose_claim_was_already_vouched_passes_without_waiting() {
        // The deriver classified it as CI's own observation, so §4 admits it outright — the documented
        // false-pass half: only the asserted shape is converted to a WAITING end.
        let calls = vec![ci_call(0, "gh run watch 12345", "run 12345 in_progress")];
        assert_eq!(
            prove_goal_in_waiting(
                &[vouched(WAIT, 0)],
                &TaskStatement::from_text("watch the CI pipeline run"),
                &calls
            ),
            Vec::new(),
            "an observed CI claim is not held back"
        );
    }

    #[test]
    fn an_armed_switch_does_not_soften_a_real_defect() {
        // No CI run in the log at all: the waiting arm may only soften what it can explain.
        let calls = vec![ToolCall::new("Read", false, "some file").with_effect(0, false)];
        let unverified = prove_goal_in_waiting(
            &[asserted(WAIT, 0)],
            &TaskStatement::from_text("watch the CI pipeline run"),
            &calls,
        );
        assert!(
            matches!(unverified.as_slice(), [Unverified::NotEvidence { .. }]),
            "an ordinary assertion is still refused: {unverified:?}"
        );
    }

    #[test]
    fn the_switch_off_keeps_the_pre_833_verdict() {
        let calls = vec![ci_call(
            0,
            "glab ci status --run 12345",
            "run 12345 in_progress",
        )];
        assert!(
            matches!(
                prove_goal_in(&[asserted(WAIT, 0)], &TaskStatement::from_text("x"), &calls)
                    .as_slice(),
                [Unverified::NotEvidence { .. }]
            ),
            "off is the shipped verdict, byte for byte"
        );
    }

    #[test]
    fn the_same_evidence_twice_is_the_same_ask_and_a_new_state_is_not() {
        let mut ledger = VerifyLedger::default();
        let pending = vec![ci_call(0, "gh run watch 12345", "run 12345 in_progress")];
        let green = vec![ci_call(
            0,
            "gh run watch 12345",
            "run 12345 completed\tsuccess",
        )];
        let first = ci_run_signature(&[asserted(WAIT, 0)], &pending).expect("a run is cited");
        assert!(
            !ledger.ci_signature_seen(Some(first.clone())),
            "the first sight of this evidence is a fresh ask"
        );
        assert!(
            ledger.ci_signature_seen(Some(first)),
            "the identical evidence is the same ask, so the turn stops re-asking"
        );
        let moved = ci_run_signature(&[asserted(WAIT, 0)], &green).expect("a run is cited");
        assert!(
            !ledger.ci_signature_seen(Some(moved)),
            "a re-run that turned green is a new answer and must refuse normally"
        );
    }

    #[test]
    fn a_refusal_with_no_run_cited_never_reads_as_a_repeat() {
        let mut ledger = VerifyLedger::default();
        assert!(!ledger.ci_signature_seen(None));
        assert!(
            !ledger.ci_signature_seen(None),
            "absent evidence is never a repeat"
        );
        assert_eq!(ledger.ci_signature(), None);
    }
}
