//! #640: the built-in **reasoning agent** — the code half and the model-call half.
//!
//! The module is in two parts, and the split is deliberate.
//!
//! **The code half** is everything that is rules: the checks a directive must survive, the removal
//! rule, the precedence order, the matching selection, the cost and latency bounds, the three
//! prompt strings' structure, the two output parsers, and the counters. Every acceptance item on
//! #640 that can be a pure unit test is one, and none of those tests needs a network.
//!
//! **The model-call half** ([`consult`]) is the calls themselves: one directive call per selected
//! lesson in parallel under the domain's latency bound, the short decision call, the join through
//! [`proposals_in_selection_order`], and the [`ChoiceRecord`] that journals what was spent. It runs
//! on the **existing** provider seam — the same side-call path the hunch judge and the criteria
//! deriver use — so it creates no HTTP client and no second transport. Its tests drive a stub
//! provider rather than a wire.
//!
//! Neither half holds a store handle, and **neither is armed at any Jack choice point**: nothing in
//! the tree calls [`consult`] yet, so with the gate off the run is byte-identical to today and with
//! it on the function is one an A/B harness can drive.
//!
//! ## Built on the #642 substrate, with no second vocabulary
//!
//! The interface types are the **merged** [`jack_graph::choice`] (MR !1650): this module takes
//! [`ChoiceOption`]s and returns a [`Verdict`], so the journal record holds the agent's output
//! without a translation layer. It declares **none** of those types. The only shapes that are
//! genuinely this module's own are [`Lesson`] (the in-harness body of a loaded lesson — the
//! substrate carries lesson *ids* in the record and no lesson body) and the [`Similarity`] seam.
//!
//! ## The load-bearing property
//!
//! [`ReasoningSettings::default`] is **off**, and with it off nothing in this module runs: no call,
//! no store read, no journal event. `default_is_off` and `off_env_resolves_off` pin it below; the
//! request-byte-identity test lives with the call half, where the seam it records exists.
//!
//! ## Domain parameters come from the spec, never from this module
//!
//! Bounds, the adoption cap and the latency budget are **`DomainSpec` parameters** (§2.4, M1/M5/M6),
//! because the maze sets several of them to unlimited or off. The `JACK_*` constants below are the
//! Jack domains' **default values**: they fill a [`DomainSpec`] in [`jack_domain_spec`] and no rule
//! in this module reads them. Nothing here names a domain id or branches on one.
//!
//! ## The review items the code half closed — D, L, N
//!
//! The research track's review named three items that could not be closed without a caller. Each is
//! a contract the code half had to state, with a test that pins it, and [`consult`] is now the
//! caller that relies on all three:
//!
//! - **D — proposals in selection order.** [`proposals_in_selection_order`] rebuilds the directive
//!   list from the answers keyed by lesson id, ordered by [`select`]. The directive calls run
//!   concurrently and therefore finish in an arbitrary order; joining them in completion order would
//!   silently reorder every directive list in the trace.
//! - **L — the [`Similarity`] seam is fallible and rank-shaped.** It answers
//!   `rank(query, &[Lesson]) -> Result<Vec<(usize, f32)>, String>`, which is what one embedding call
//!   per option per choice needs and what lets a failure abstain **with its reason** instead of
//!   ranking a zero. Exact vector identity with the scored run is not attainable; the reproduction's
//!   pass bar judges that, and the embedded text stays a stated difference ([`TokenOverlap`]).
//! - **N — a cost tie-break in the outcome rank.** [`attempt_order`] compares by class, and by fewer
//!   steps **only inside the `completed` class**, because [`Outcome`] carries no cost. A completed
//!   candidate that took more steps than the incumbent is worse and is not adopted; two `stuck` (or
//!   two `out-of-budget`) runs are a tie whatever their step counts, because finishing sooner is not
//!   the same as doing better.
//!
//! ## The learning half — the rewrite, the trial and the adoption (§9.3, §9.5)
//!
//! [`parse_rewrite`] and [`consider_adoption`] are the agent learning its own lesson set. They are
//! again **pure logic around one seam**: the rewrite takes a [`RewriteInput`] and the caller's
//! answer *as text*, so its prompt, its ladder ([`REWRITE_LADDER`]) and its validation are testable
//! with no network, and the adoption decision reads [`attempt_order`] and a [`PhaseBudget`] rather
//! than talking to anything.
//!
//! Three properties are the point of the code and each has a pinned test:
//!
//! - **A tie adopts the candidate.** `adopted = new_rank >= old_rank` (§9.5): the rewritten set goes
//!   live unless its trial is **strictly** worse. [`consider_adoption`] states it in that direction
//!   so the prose cannot drift the way it already did once — see [`attempt_order`]'s TODO.
//! - **An unparseable rewrite keeps the old set.** A [`Rewrite::Rejected`] candidate never blanks
//!   the lessons: it is stored and numbered, and the live pointer does not move.
//! - **An evaluation run writes nothing** ([`RunKind`]). Refused at the entry point, so no caller
//!   can half-write a generation on a scored run.
//!
//! The rewrite is the **only** call in this module with thinking ON (§9.3); it runs only after a
//! task is FAILED and at most once per failed task ([`RewriteTrigger`]).

use futures_util::Stream;
use jack_graph::choice::{
    Adoptions, Bounds, CallFrames, Calls, Choice, ChoiceBound, ChoiceOption, ChoiceRecord,
    CodePick, Decides, Directive, DirectiveVerb, DomainPrompts, DomainSpec, DropCheck,
    DroppedDirective, LatencyBound, MatchedLesson, Outcome, PickSource, Prefilter, RecordedOption,
    Relation, Removal, RewriteLayout, Situations, TokenBound, TrackRecordWording, Verdict,
    WhenNoDirective,
};
use jack_provider::{CallOptions, ContentBlock, Message, Provider, Request, Role};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::MutexExt;

/// The environment switch. Default **off**; off must be byte-identical to today (§13).
pub const ENV_REASONING_AGENT: &str = "JACK_REASONING_AGENT";
/// The second switch (§11.1): PARTS ranking. Off by default and independent of the first, because
/// arming both at once would make the A/B's effect unattributable.
pub const ENV_REASONING_AGENT_PARTS: &str = "JACK_REASONING_AGENT_PARTS";
/// The third switch (§12.5 arm **d**): the FIXED RULE. Off by default and independent of the other
/// two, for the same reason `parts` is — an arm that changed two things at once could not be
/// attributed. It spends nothing at all: no model call, no store read, no lessons.
pub const ENV_REASONING_AGENT_FIXED_RULE: &str = "JACK_REASONING_AGENT_FIXED_RULE";
/// The fourth switch: the **effort-hinted rewrite ladder** ([`REWRITE_LADDER_EFFORT`]). Off by
/// default because it changes what the model is asked for, not merely how much: the ranking/recall
/// rule this project runs on is that a behaviour change ships off until its A/B says otherwise.
///
/// Independent of the other three, for the same attribution reason: with the gate on and this off,
/// the rewrite spends what it spent before.
pub const ENV_REASONING_REWRITE_EFFORT: &str = "JACK_REASONING_REWRITE_EFFORT";
/// The fifth switch (#640 §5): the **situation-match rule** on the AVOID-removal path.
///
/// Off by default and independent of the other four, for the attribution reason every arm here
/// keeps: the recovery A/B varies the rule and nothing else, so with the gate on and this off the
/// removal path behaves exactly as it did before the rule existed.
///
/// This is a **scope** check and not a similarity threshold (§5.2). An AVOID deletes an option and
/// the actuator cannot recover it, so a belief generalised outside the case it was learned in does
/// not merely rank badly — it empties the table. The rule restricts a **situation-named** lesson to
/// the situation it names; a lesson that names **none** is unscoped and may still remove (§5.1,
/// "the second clause is load-bearing and easy to drop").
pub const ENV_REASONING_SITUATION_MATCH: &str = "JACK_REASONING_SITUATION_MATCH";

/// The sixth switch: **how the recovery steer is worded** when a consult produces a pick
/// ([`recovery_steer`]). `advise` or `order`; **default `order`**, which is byte-identical to the
/// sentence every run shipped before this switch existed.
///
/// An **instrument**, not an arm. The #640 9-trial A/B could not tell two causes apart (architect
/// note 36788): the "agent on" arm passed 5/9 against the "off" arm's 8/9, and nothing in that run
/// separated (a) *the reasoning window itself harms* from (b) *the hard order it injects into the
/// prompt harms*. Flipping this switch from `order` to `advise` holds the window, the consult, the
/// pick and the record fixed and changes only the register of the sentence the model is handed — so
/// an A/B over it attributes the difference to the wording alone.
///
/// The default is `order` because that is what has been measured: a run that says nothing keeps the
/// wording every prior trial was run against. Only an operator launching a deliberate arm sets it.
pub const ENV_REASONING_STEER: &str = "JACK_REASONING_STEER";

/// The register [`recovery_steer`] renders a recovery pick in, from [`ENV_REASONING_STEER`].
///
/// [`Self::Order`] is the default and reproduces the shipped sentence byte for byte;
/// [`Self::Advise`] says the same thing about the same pick as a recommendation the model may
/// decline. Nothing else about the run changes between them: not what is picked, not when a consult
/// fires, not what is recorded. That narrowness is the whole point — it is what makes a difference
/// between the two arms attributable to the wording alone (see [`ENV_REASONING_STEER`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SteerMode {
    /// The shipped wording: the pick is stated as a hard instruction for the next call.
    #[default]
    Order,
    /// The pick is offered in Jack's own voice as a recommendation the model may decline when the
    /// evidence in front of it points elsewhere.
    Advise,
}

impl SteerMode {
    /// The wire word for this register, for the end-of-task summary and its tests (#704).
    ///
    /// A wire word rather than a `Debug` render because the summary line is read by grep, and the
    /// two spellings this returns are exactly the two [`ENV_REASONING_STEER`] accepts — so a log
    /// line and a launch variable are read in one vocabulary. [`steer_mode_or_default`] is the
    /// parser; this is its inverse on the two values that parser can produce, and a test pins the
    /// pair together so neither can drift from the other.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Order => "order",
            Self::Advise => "advise",
        }
    }
}

/// The decision call's ceiling, in milliseconds, overriding [`JACK_DECISION_TIMEOUT_MS`] (§8.1).
///
/// A **reachability** knob, not a tuning one. The first recovery experiment failed every call
/// against a 400 ms ceiling because the endpoint answers in 565–600 ms from inside a container, so
/// the arm measured the parser fallback and not the model. Latency is a property of the deployment
/// the spec cannot know at compile time, so the operator has to be able to set it per run.
///
/// A value that does not parse as a positive `u64` leaves the default in place rather than
/// silencing the ceiling: an unreadable number is a configuration mistake, and falling back to a
/// tested value is the safe reading of it. `0` is refused for the same reason — a zero ceiling
/// would abort every call, which is the exact failure this knob exists to fix.
pub const ENV_REASONING_DECISION_MS: &str = "JACK_REASONING_DECISION_MS";

/// The directive fan-out's shared ceiling, in milliseconds, overriding
/// [`JACK_DIRECTIVE_TIMEOUT_MS`] (§8.1). The four directives run in parallel, so this bounds the
/// group and not each call. Same parsing and same refusal of `0` as [`ENV_REASONING_DECISION_MS`].
pub const ENV_REASONING_DIRECTIVE_MS: &str = "JACK_REASONING_DIRECTIVE_MS";

/// The switch that says this run is a **scored evaluation**, so it must write nothing (§5.1).
///
/// Default off. A harness that wants a clean read sets this and gets a run that consults but never
/// teaches. It outranks [`ENV_REASONING_TRAINING`]: a measurement must leave nothing behind, so an
/// eval arm that also happens to carry the training flag is still an eval.
pub const ENV_REASONING_EVAL: &str = "JACK_REASONING_EVAL";

/// The switch that says this run is a genuine **training** run (#788), so exploration may steer it.
///
/// Default off, and the reason is the safety half of #788: the default run is
/// [`RunKind::Interactive`], which still learns but is never steered by code. Leaving
/// `JACK_REASONING_EXPLORE=1` in an ordinary session therefore no longer hijacks a real task's pick
/// onto a never-tried option — an arm that WANTS the steering says so here, explicitly. Ignored when
/// [`ENV_REASONING_EVAL`] is truthy.
pub const ENV_REASONING_TRAINING: &str = "JACK_REASONING_TRAINING";

/// #640 note 36788: the BEHAVIOUR switch for the inert consult — arm the decision call on a
/// directive-less choice. Default **off**, and separate from the recording, which is unconditional.
///
/// The 41 % of recovery consults that produced nothing were the `WhenNoDirective::TodaysPath` path:
/// no directive stood, so the domain handed the choice straight back to today's path and no decision
/// call was ever made (§8.1 / N1). That skip is cheaper, but it is also why those points of the two
/// A/B arms were the same run — the memory half was consulted and then did nothing with it.
///
/// Arming this makes the decision call on exactly those choices, with `(none)` as the instructions,
/// which is the control arm the spec already scores. It is a behaviour change — it spends a call
/// the run did not spend before and can pick where it picked nothing — so it ships **off** and the
/// A/B that judges it varies this switch and nothing else.
pub const ENV_REASONING_INERT_DECISION_CALL: &str = "JACK_REASONING_INERT_DECISION_CALL";

/// #721 phase 2: the BEHAVIOUR switch for the kind-name fallback — accept an option's KIND NAME
/// where the grammar wants its letter. Default **off**, and shipped that way.
///
/// A model answering `PREFER read-the-docs: ...` made a usable instruction in every respect except
/// the spelling of the label: it named one of the options offered, exactly. Phase 1 measured how
/// often that happened (it was invisible before it existed). The measured arm on DeepSeek V4.1
/// Flash improved every order it was run in — tools A1 30 to 52, the true-lesson ceiling 31 to 73,
/// and applied directives from 69 to roughly 300.
///
/// **Default off, and enabled per model rather than globally.** The same mapping measured as noise
/// on Qwen 3.6, which already answers with letters. Off, the parser is byte-for-byte what phase 1
/// shipped: a named reply is still [`ParsedDirective::Malformed`], still counted, and still issues
/// no proposal.
pub const ENV_REASONING_DIRECTIVE_NAME_MAP: &str = "JACK_DIRECTIVE_NAME_MAP";

/// #752 candidate 1: the **outcome-grounded rewrite**. Default **off**, and shipped that way.
///
/// Off, the rewrite sees what it saw before: the choice window, the final state and the lessons
/// held. On, it is additionally shown the three facts a failed attempt actually has and the message
/// never carried — **which step failed**, **what the failure said**, and **which later step got the
/// run moving again** — so the lesson it writes can name a concrete trigger instead of generalising
/// over a trace with no verdict attached.
///
/// A behaviour change, so it ships off and the A/B that judges it varies this switch and nothing
/// else. The facts are carried as [`AttemptEvidence`], which is `None` when there is nothing to
/// say, so an armed run renders no block rather than inventing an empty one.
pub const ENV_REASONING_REWRITE_OUTCOME_GROUNDED: &str = "JACK_REASONING_REWRITE_OUTCOME_GROUNDED";

/// #752 candidate 2: the **code-side count fill**. Default **off**, and shipped that way.
///
/// #752's defect is the writer, not the mechanism. The writer refuses to write a `PREFER` for a kind
/// that worked only a couple of times, because its own prompt calls that "thin evidence", so a DO
/// that the counts already support is simply never written. The peer solved this by emitting the
/// lesson in **code** from counts it already holds. This is that fill for Jack, and it runs AFTER
/// the writer's accepted output.
///
/// Off, the accepted set is stored byte for byte as the writer returned it. On, code appends one
/// `PREFER <kind>` lesson for each kind that was **taken at least twice** and that **landed at least
/// half the time**, unless the writer already wrote a `PREFER` naming that kind. Nothing is removed,
/// reordered or reworded: the fill only ever adds.
///
/// The counts are read off [`RewriteInput::choices`] — the window the writer was actually shown —
/// and are **not** a run total: [`REWRITE_CONTEXT_CHOICES`] keeps only the last sixty choices, so a
/// longer run's early steps are invisible here. See [`count_fill_tallies`].
pub const ENV_REASONING_REWRITE_COUNT_FILL: &str = "JACK_REASONING_REWRITE_COUNT_FILL";

/// #752 candidate 3: **training-time exploration**. Default **off**, and shipped that way.
///
/// The peer measured that the fill alone does nothing: a lesson set with no `PREFER` for a kind
/// cannot learn that the kind works, because the agent never takes it and so never produces the
/// witness the fill counts. Exploration plus fill moved DS tools 56 -> 78 and recovery 85 -> 102;
/// fill alone did not. This is the exploration half of that pair.
///
/// In a **training** episode only, on a decision where **no option's kind has strong evidence** (no
/// live lesson prefers it), code forces one **never-taken, non-give-up** option, at most **once per
/// `(situation, kind)`** per episode. Forcing means the pick is code's, not the decision call's:
/// [`PickSource::Code`] with [`CodePick::Explore`], so a run can tell an exploratory pick from a
/// decided one and no lesson can be credited with a pick it did not cause.
///
/// Three limits are deliberate and each is a fact the A/B needs:
///
/// * **training only** — a scored evaluation must not be steered, and neither must an ordinary
///   interactive session, or a real task changes itself while it runs. The gate is
///   [`RunKind::may_explore`], deliberately NARROWER than the [`RunKind::may_write`] the lesson
///   writer takes: lessons still learn in an interactive run, only the steering waits for an
///   explicit `JACK_REASONING_TRAINING` (#788);
/// * **once per `(situation, kind)`** — without the ledger a run would re-take the same kind every
///   time it reached the same situation, which is not exploration but a new fixed rule;
/// * **the give-up kind is excluded** — [`DomainSpec::give_up_kind`] is the one option that must
///   never be forced, because "we never tried stopping, so try stopping" is the opposite of what
///   this exists for.
pub const ENV_REASONING_EXPLORE: &str = "JACK_REASONING_EXPLORE";

/// The switches, resolved the way `verify::VerificationSettings` is: `Default` is the neutral
/// in-process value (**off**), and the install policy lives in the CLI resolver.
///
/// `Default` is written by hand rather than derived because the two ceilings are **not** neutral-at-zero:
/// a derived default would set both deadlines to 0 ms and abort every call, which is the failure
/// these fields exist to make visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReasoningSettings {
    /// The agent switch. Off by default and shipped that way: with it off the run is unchanged.
    pub gate: bool,
    /// The PARTS switch (§11.1). Independent of [`Self::gate`] so the A/B is attributable.
    pub parts: bool,
    /// §12.5 arm (d), the **fixed rule**: no model call, no store, no lessons — code says `continue`
    /// while any acceptance criterion is unproven.
    ///
    /// It sits behind its own switch for the A/B's sake and not for symmetry: arm (d) is the arm
    /// that decides whether the memory half earns its keep. If the memory arms cannot beat a
    /// one-line code rule, `GAIN-IS-THE-FIXED-RULE` is the pre-registered conclusion — so the rule
    /// has to be runnable on its own, with the store untouched, or that comparison cannot be made.
    pub fixed_rule: bool,
    /// #640 §5: the **situation-match rule** on the AVOID-removal path. Off by default and
    /// independent of the other four, so the recovery A/B varies this rule and nothing else.
    ///
    /// A **scope** check (parse-and-compare against a closed list), not a similarity threshold: it
    /// restricts a situation-named lesson to the situation it names, while a lesson that names no
    /// situation remains free to remove an option.
    pub situation_match: bool,
    /// The register the recovery steer is worded in ([`ENV_REASONING_STEER`]).
    ///
    /// Defaults to [`SteerMode::Order`], which is the shipped sentence byte for byte, so a run that
    /// sets nothing is unchanged. It is **not** an arm and not a switch that can silence anything:
    /// it changes only how a pick that already happened is written down for the model, so it can
    /// never arm the window and never stop one. Setting it to a value that does not parse leaves
    /// the default in place rather than guessing, exactly as the two ceilings do.
    pub steer: SteerMode,
    /// The decision call's ceiling in milliseconds ([`ENV_REASONING_DECISION_MS`]).
    ///
    /// A latency setting and not an arm, so it is deliberately **not** gated: the default is the
    /// tested value and an override only ever reports what the endpoint actually did. Without this
    /// the first recovery experiment could not be diagnosed from the record at all — every call was
    /// aborted on the ceiling and the journal said only that the parser had fallen back.
    pub decision_ms: u64,
    /// The directive fan-out's ceiling in milliseconds ([`ENV_REASONING_DIRECTIVE_MS`]).
    pub directive_ms: u64,
    /// #640 note 36788: arm the decision call on a choice where **no directive stood**, instead of
    /// handing it back to today's path ([`ENV_REASONING_INERT_DECISION_CALL`]).
    ///
    /// The one switch in this struct that changes what a choice **picks** rather than what it
    /// costs, which is why it is separate from `situation_match` and from the gate: the recording
    /// of an inert consult is unconditional, and only the behaviour that would stop making one is
    /// behind a switch. Off by default.
    pub inert_decision_call: bool,
    /// #721 phase 2: accept an option's KIND NAME where the grammar wants its letter
    /// ([`ENV_REASONING_DIRECTIVE_NAME_MAP`]). Off by default.
    ///
    /// The one switch here that changes what the parser ACCEPTS rather than what a run costs, so it
    /// is separate from every ceiling above. Off, a named reply stays `Malformed`; on, a name that
    /// matches exactly one offered option's kind becomes that option's label, which is the only
    /// behaviour the measured arm changed.
    pub directive_name_map: bool,
    /// #752 candidate 1: show the rewrite which step failed, why, and what fixed it
    /// ([`ENV_REASONING_REWRITE_OUTCOME_GROUNDED`]). Off by default.
    ///
    /// It changes what the writer is **shown**, not when it runs or what is adopted, so it is
    /// independent of every other switch here and can be A/B'd on its own.
    pub outcome_grounded_rewrite: bool,
    /// #752 candidate 2: append a code-derived `PREFER <kind>` for every kind the counts support
    /// ([`ENV_REASONING_REWRITE_COUNT_FILL`]). Off by default.
    ///
    /// It changes what is **stored**, not what the writer is shown, so it is independent of
    /// `outcome_grounded_rewrite` above and can be A/B'd on its own.
    pub count_fill_rewrite: bool,
    /// #752 candidate 3: force one never-taken non-give-up option in a training episode where no
    /// kind has strong evidence ([`ENV_REASONING_EXPLORE`]). Off by default.
    ///
    /// It changes what a choice **picks**, and only in a [`RunKind::Training`] run, so it is
    /// independent of both rewrite switches above and can be A/B'd with the fill as one treatment.
    pub explore: bool,
    /// What kind of run this is: whether it may write at all, and whether it may be steered (§12.4).
    ///
    /// Carried here rather than passed to each consult because exploration is the only behaviour
    /// that reads it mid-run, and it must read the SAME value the write half already takes:
    /// [`ENV_REASONING_EVAL`] / [`ENV_REASONING_TRAINING`] resolved once, in [`Self::from_get`],
    /// beside the switches they have to agree with.
    ///
    /// Defaults to [`RunKind::Interactive`] (#788): an ordinary session learns but is NOT steered,
    /// so a stray `JACK_REASONING_EXPLORE=1` cannot force a never-tried option onto a real task.
    /// `explore` is still the switch — a run that never arms it cannot explore whatever this says.
    pub run_kind: RunKind,
}

impl Default for ReasoningSettings {
    fn default() -> Self {
        Self {
            gate: false,
            parts: false,
            fixed_rule: false,
            situation_match: false,
            steer: SteerMode::Order,
            decision_ms: JACK_DECISION_TIMEOUT_MS,
            directive_ms: JACK_DIRECTIVE_TIMEOUT_MS,
            inert_decision_call: false,
            directive_name_map: false,
            outcome_grounded_rewrite: false,
            count_fill_rewrite: false,
            explore: false,
            run_kind: RunKind::Interactive,
        }
    }
}

impl ReasoningSettings {
    /// Resolve the switches from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::default();
        if let Some(value) = get(ENV_REASONING_AGENT) {
            settings.gate = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_AGENT_PARTS) {
            settings.parts = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_AGENT_FIXED_RULE) {
            settings.fixed_rule = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_SITUATION_MATCH) {
            settings.situation_match = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_STEER) {
            settings.steer = steer_mode_or_default(&value);
        }
        if let Some(value) = get(ENV_REASONING_DECISION_MS) {
            settings.decision_ms = millis_or_default(&value, JACK_DECISION_TIMEOUT_MS);
        }
        if let Some(value) = get(ENV_REASONING_DIRECTIVE_MS) {
            settings.directive_ms = millis_or_default(&value, JACK_DIRECTIVE_TIMEOUT_MS);
        }
        if let Some(value) = get(ENV_REASONING_INERT_DECISION_CALL) {
            settings.inert_decision_call = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_DIRECTIVE_NAME_MAP) {
            settings.directive_name_map = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_REWRITE_OUTCOME_GROUNDED) {
            settings.outcome_grounded_rewrite = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_REWRITE_COUNT_FILL) {
            settings.count_fill_rewrite = truthy(&value);
        }
        if let Some(value) = get(ENV_REASONING_EXPLORE) {
            settings.explore = truthy(&value);
        }
        // Resolved here, beside the switch it governs, so the run kind exploration reads is the
        // same value the write half takes: one environment, one reading, no chance of a run that
        // explores as training and writes as evaluation.
        settings.run_kind = run_kind_from_get(&get);
        settings
    }

    /// Whether the directive/decision path runs at all.
    ///
    /// **`fixed_rule` is deliberately not part of this.** The fixed rule spends no call and reads
    /// no store, so it must not be able to arm the memory half by another name: an operator who
    /// sets only `JACK_REASONING_AGENT_FIXED_RULE` gets arm (d) exactly — code's rule, and no
    /// consultation — which is what makes the two arms separately measurable.
    #[must_use]
    pub fn is_on(self) -> bool {
        self.gate
    }
}

/// The falsy spellings, matched to `verify.rs`'s helper so two switches cannot disagree about what
/// "0" means. Kept local because `verify`'s copy is private and widening its visibility for a
/// two-line predicate would couple two unrelated switches.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

/// A positive millisecond count, or the default when the value is not one.
///
/// `0` is refused along with the unparsable spellings: a zero ceiling aborts every call at once,
/// and the first recovery experiment's failure was exactly that shape (note 36649 on #640 — a 400 ms
/// ceiling against a 565–600 ms endpoint aborted every decision call and left the parser fallback as
/// the only pick). An operator writing `0` is likelier to mean "no override" than "abort
/// everything", and the tested default is the safe reading of both.
fn millis_or_default(value: &str, default: u64) -> u64 {
    match value.trim().parse::<u64>() {
        Ok(ms) if ms > 0 => ms,
        _ => default,
    }
}

/// The steer register a [`ENV_REASONING_STEER`] value names, or the default when it names none.
///
/// Matched the way [`truthy`] matches its falsy spellings — trimmed and lower-cased — so the two
/// switches cannot disagree about what a written value means. Two words are meaningful and every
/// other spelling falls back to [`SteerMode::Order`]: an operator who writes `advise ` (trailing
/// space) or `ADVISE` gets the arm they asked for, and one who writes a typo, `0`, `false` or
/// nothing at all gets the wording that has actually been measured. The fallback is deliberately
/// **not** `Off`, because there is no off: this switch renders a sentence, it does not gate one.
fn steer_mode_or_default(value: &str) -> SteerMode {
    match value.trim().to_ascii_lowercase().as_str() {
        "advise" => SteerMode::Advise,
        _ => SteerMode::Order,
    }
}

// ---------------------------------------------------------------------------------------------
// The Jack domains' DEFAULT VALUES — they fill a `DomainSpec`, and no rule reads them (§2.4).
// ---------------------------------------------------------------------------------------------

/// The tested whole-choice budget (§8.3, M6): the Jack default for
/// [`LatencyBound::Budget::choice_ms`].
///
/// Raised from 2 000 when [`JACK_DECISION_TIMEOUT_MS`] went to 1 500: the two ceilings are meant to
/// fit inside this budget with headroom (M6), and 800 + 1 500 does not fit 2 000. Leaving the budget
/// where it was would have made every choice overrun by construction on a slow endpoint, and the
/// overrun arm abstains — so the ceiling fix would have read as a *worse* arm rather than a working
/// one. 3 000 keeps the whole-choice guard above the sum with room for the code half.
pub const JACK_CHOICE_BUDGET_MS: u64 = 3_000;
/// One directive call's ceiling (§8.1). The four run **in parallel** against one deadline, so this
/// is not multiplied by four. Overridable with [`ENV_REASONING_DIRECTIVE_MS`].
pub const JACK_DIRECTIVE_TIMEOUT_MS: u64 = 800;
/// The decision call's ceiling — it follows the directive join. Overridable with
/// [`ENV_REASONING_DECISION_MS`].
///
/// **Raised from 400 to 1 500 after the first recovery experiment** (note 36649 on #640). Every
/// decision call in that run failed: the endpoint answers in 565–600 ms from inside a container, so
/// a 400 ms ceiling aborted **every** call and *all* picks were the parser fallback. The arm then
/// measured the fallback rather than the model, which is the one failure mode a ceiling must not
/// have. The value is a **reachability** setting and not a quality claim: it is the smallest default
/// that clears the measured container latency with margin.
pub const JACK_DECISION_TIMEOUT_MS: u64 = 1_500;
/// The directive call's output cap (§9.1, tested).
pub const JACK_DIRECTIVE_MAX_TOKENS: u32 = 32;
/// The decision call's output cap (§9.2, tested). The answer is one label letter.
pub const JACK_DECISION_MAX_TOKENS: u32 = 4;
/// A Jack lesson set holds at most 8 (§6.3) — the cap the rewrite prompt asks for.
pub const JACK_LESSONS_PER_SET: usize = 8;
/// Adopted generations per scope per training phase (§6.3, `[belief]` = 3).
pub const JACK_ADOPTIONS_PER_PHASE: u32 = 3;

/// The tested matching rule: at most this many distinct lessons per choice (§7.2).
///
/// Not a domain parameter: §7.2 restores the **per-option** selection verbatim for every domain,
/// and the cut to four is the same rule the maze reproduction runs. A domain changes *which*
/// lessons are eligible (its closed kinds) and *how* similarity is computed (its vectors), never
/// the shape of the selection.
pub const LESSONS_PER_CHOICE: usize = 4;
/// See [`LESSONS_PER_CHOICE`]: the two nearest per option.
pub const LESSONS_PER_OPTION: usize = 2;
/// How many choices the rewrite input lists (§9.3 / A.10).
pub const REWRITE_CONTEXT_CHOICES: usize = 60;

/// Temperatures (§9.6, tested). Held as integer **tenths** rather than `f32` so the parameter is
/// comparable, hashable and assertable without a float-equality lint.
pub const DIRECTIVE_TEMPERATURE_TENTHS: u32 = 3;
/// See [`DIRECTIVE_TEMPERATURE_TENTHS`].
pub const DECISION_TEMPERATURE_TENTHS: u32 = 3;
/// See [`DIRECTIVE_TEMPERATURE_TENTHS`].
pub const REWRITE_TEMPERATURE_TENTHS: u32 = 2;

/// The rewrite token ladder (§9.3 / A.7): attempt 1 thinking **on** at 5 000, attempt 2 on at
/// 8 000, attempt 3 thinking **off** at 1 400. If all three fail the old set stays live.
pub const REWRITE_LADDER: [(bool, u32); 3] = [(true, 5_000), (true, 8_000), (false, 1_400)];

/// The **effort-hinted** rewrite ladder (#640), behind [`ENV_REASONING_REWRITE_EFFORT`].
///
/// **This is a COST change, not a quality one.** The measured maze score is unchanged with it on
/// (116 against 116), so this ladder claims nothing about better lessons. What it claims is cheaper
/// rewrites: fewer tokens and less time per rewrite.
///
/// Two rungs where [`REWRITE_LADDER`] has three, because the two thinking rungs it replaces were
/// measured to produce nothing on the models this agent runs on. Replayed against the live
/// gateways, think/5000 and think/8000 both came back `finish=length` with **empty** content on
/// DeepSeek V4.1 Flash and on Qwen3.8 Flash Next — roughly 13k tokens spent per rewrite for no
/// reply at all. One thinking rung with the reasoning-effort hint held at **low** finished inside
/// its budget instead, so this ladder gives the one thinking rung room (20 000) rather than a second
/// chance at a cap that starves it.
///
/// The shape is identical to [`REWRITE_LADDER`]'s — `(thinking_on, max_tokens)` — so the same view
/// ([`rewrite_rung`]) turns either into a call, and there is one statement of the values rather
/// than two. The effort hint itself ([`REWRITE_EFFORT_LEVEL`]) is attached in [`rewrite_rung`],
/// where the call is shaped, because it is a property of the call and not of the cap.
pub const REWRITE_LADDER_EFFORT: [(bool, u32); 2] = [(true, 20_000), (false, 1_400)];

/// The reasoning-effort level the effort ladder asks for, in the vocabulary `--effort` already
/// uses (`low`/`medium`/`high`/`max`).
///
/// `low` is a **cost** choice and nothing more. The unhinted thinking rungs ran to `finish=length`
/// with empty content, spending their whole cap for no reply; the low hint is the setting that let a
/// thinking rewrite finish inside its budget, so a rewrite costs a fraction of what it did. It buys
/// no measured lesson quality — the maze score is identical with the hint on (116 against 116) — so
/// it must not be described as making rewrites better. A higher level is more hidden reasoning,
/// which is precisely the cost this switch exists to cut.
pub const REWRITE_EFFORT_LEVEL: &str = "low";

/// Above this share of abstentions the run did not test the mechanism and is INCONCLUSIVE, not
/// negative (M6). A validity gate about the run, not a property of a choice domain.
pub const ABSTAIN_INCONCLUSIVE_SHARE: f64 = 0.10;

/// The three bounds a Jack domain declares (§2.4, §8) as a value — a **default** that fills a
/// [`DomainSpec`], not a policy this module enforces.
#[must_use]
pub fn jack_bounds() -> Bounds {
    jack_bounds_with(JACK_DIRECTIVE_TIMEOUT_MS, JACK_DECISION_TIMEOUT_MS)
}

/// [`jack_bounds`] with the two call ceilings supplied by the caller (#640).
///
/// The ceilings are the one part of a [`DomainSpec`] that depends on the **deployment** rather than
/// on the domain: a container endpoint answered in 565–600 ms against a 400 ms ceiling, so every
/// decision call in the first recovery experiment was aborted and the arm measured the parser
/// fallback instead of the model (note 36649 on #640). What a domain "tests" is the prompt, the
/// caps and the shape of the budget; how long a millisecond is on the wire is not a property of the
/// domain, which is why this is a parameter and not another constant.
///
/// The whole-choice budget is likewise kept at or above the sum so the M6 headroom invariant holds
/// for any pair an operator sets: a budget below the sum would make every choice overrun by
/// construction and the overrun arm abstains.
#[must_use]
pub fn jack_bounds_with(directive_ms: u64, decision_ms: u64) -> Bounds {
    // M6: the parallel fan-out plus the decision call must fit the whole-choice budget with
    // headroom. An override can break that (a very slow endpoint plus a slow decision), and the
    // honest repair is to widen the budget to the sum rather than to abort choices on arrival:
    // the budget exists to stop a runaway, not to refuse a run whose ceilings the operator raised
    // deliberately.
    let choice_ms = JACK_CHOICE_BUDGET_MS.max(directive_ms.saturating_add(decision_ms));
    Bounds {
        // `Share(1.0)` is the correction recorded at §8.2: the fatal choice is often late, so a
        // count would stop listening exactly where the run goes wrong. The maze overrides this.
        choices: ChoiceBound::Share(1.0),
        tokens: TokenBound {
            directive: JACK_DIRECTIVE_MAX_TOKENS,
            decision: JACK_DECISION_MAX_TOKENS,
        },
        latency: LatencyBound::Budget {
            choice_ms,
            directive_ms,
            decision_ms,
        },
    }
}

/// A complete Jack-domain [`DomainSpec`], with the tested defaults filled in.
///
/// This is the only place the `JACK_*` constants are read. A domain with different tested values —
/// the maze — supplies its own `DomainSpec` instead, and nothing here inspects which it was handed.
///
/// **This constructor declares a CLOSED SITUATION LIST** ([`Situations::CodeKnown`]), because every
/// Jack domain it builds — the recovery ladder, stagnation, done-or-continue, agent type — is one
/// whose producer renders a code-known `<situation>` per option in fixed wording (§7.5). That
/// declaration is what keeps the SAGE node's outcome ranking OFF at those consults
/// ([`DomainSpec::ranks_recall_outcomes`], #695): stacking ranking onto a choice that already carries
/// a precise situation measured worse (49 vs 64). The decisions tier is the other case and has its
/// own constructor, [`jack_decisions_spec`].
#[must_use]
pub fn jack_domain_spec(domain_noun: &str, kinds: &[&str], id: &str) -> DomainSpec {
    DomainSpec {
        id: id.to_string(),
        kinds: kinds.iter().map(|kind| (*kind).to_string()).collect(),
        // §7.5: a Jack alternative set always carries the situation in code, so this is the one
        // field that is NOT a knob the domain tunes per call.
        situations: Situations::CodeKnown,
        prompts: jack_prompts(domain_noun, kinds, JACK_LESSONS_PER_SET),
        // §9.6 tested wording: the query **prefix, space included** — the scored query is the prefix
        // concatenated with the match text ("an option leads " + match_text), so the space is part
        // of the parameter and not of the producer's string (item K).
        match_text: "an option leads ".to_string(),
        // Jack adds `StalledOut` between `OutOfBudget` and `Stuck`: a child stopped by a harness cap
        // did not wander, and ranking it with `Stuck` would adopt on the wrong axis (§9.5).
        //
        // **Which wall a run hits if it simply never stops** (review follow-up to !1670's note
        // 34297). With no `--max-turns` the loop has **no turn cap at all**: `AgentConfig::max_turns`
        // defaults to `None`, documented "**no cap**" (`agent.rs`:81-84, default assigned :219), and
        // the cap arm only fires when the operator set the flag
        // (`self.config.max_turns.is_some_and(|max| turns >= max)` → `TurnOutcome::MaxTurns`,
        // `agent.rs`:3797-3808). The `-p` driver passes `cli.max_turns` verbatim
        // (`crates/jack-cli/src/main.rs`:1879, :2038), i.e. only the opt-in flag. What a default run
        // hits instead is the **clock**: `run_budget` from `--timeout`
        // (`crates/jack-cli/src/turn.rs`:2396-2400; `agent.rs`:85-96 documents `None` = no signal),
        // and with the ceiling spent the unproved-end refusal stops continuing and the run ends on
        // the allowance (`planner.rs`:1067 `budget_remains`; `agent.rs`:5244-5258). So a never-stop
        // run lands in the **burned-allowance** class (`OutOfBudget`) by default, and in
        // `StalledOut` **only when `--max-turns` was explicitly set**. `StalledOut` therefore
        // contains an ending the choice CAN reach merely by refusing to stop, which is why this
        // default order is not the done-or-continue order — see
        // [`DONE_OR_CONTINUE_OUTCOME_RANK`], where the chosen stop is above `stalled-out`.
        outcome_rank: vec![
            Outcome::Completed,
            Outcome::OutOfBudget,
            Outcome::StalledOut,
            Outcome::Stuck,
        ],
        bounds: jack_bounds(),
        // A Jack domain sets no `completing_kind`: completion is set only from the code proof
        // (§7.4.1, S1). Treating `declare-done` as completing would make the most valuable lesson
        // in the done-or-continue domain inexpressible.
        completing_kind: None,
        // #752 candidate 2's give-up mirror reads this. `None` HERE and set per domain below,
        // because the word is the domain's own: the recovery ladder's give-up kind is `stop` while
        // done-or-continue's is `declare-done`, and a shared default would put one domain's word in
        // the other's set. A domain that leaves it `None` never gets a code-derived give-up
        // directive, which is also the right answer for the maze, whose four kinds are all ways of
        // moving.
        give_up_kind: None,
        decides: Decides::DecisionCall,
        // Jack hands a no-directive choice back to today's path: a short decision call instead
        // would replace a code decision the domain already makes, invalidating the A/B (§8.1, N1).
        when_no_directive: WhenNoDirective::TodaysPath,
        adoptions_per_phase: Adoptions::Limited(JACK_ADOPTIONS_PER_PHASE),
        end_of_phase_revert: true,
        lessons_per_set: JACK_LESSONS_PER_SET,
        // Which text stands for a lesson on the embedding side is a DOMAIN parameter (§7.2), not a
        // constant: Jack's own domains keep the prose rendering `Lesson::record_text` produces, and a
        // domain whose record was embedded verbatim declares `LessonText::RecordJson` instead.
        // Named in full here so this module's long `use` block needs no edit for it.
        lesson_text: jack_graph::choice::LessonText::Default,
        min_tasks_for_comparison: JACK_MIN_TASKS_FOR_COMPARISON,
        // Jack's own domains keep the default layout: only the maze's wording was recorded.
        rewrite_layout: RewriteLayout::Default,
        // No track record, so the old rewrite prompt stays (§9.7).
        track_record: None,
    }
}

// ---------------------------------------------------------------------------------------------
// The FIRST REAL JACK DOMAIN (#640): done-or-continue.
// ---------------------------------------------------------------------------------------------
//
// §3.2: for this domain the closed kinds ARE the members of the alternative set — `declare-done`,
// `continue`, `investigate-more`. Code raises the set from what the verification chain already
// knows, so each option's kind is exact by construction and never inferred (§3.3).
//
// Two properties are load-bearing and both are pinned in `done_or_continue_tests` below:
//
// - **`completing_kind` is `None`.** Completion is only ever the code proof (§7.4.1, S1), so
//   `declare-done` stays an ordinary alternative and a lesson may AVOID it while `continue` is on
//   the table. Treating the option named "done" as completing would make the most valuable lesson
//   in this domain — do not declare done too early — impossible to express.
// - **`when_no_directive` is `TodaysPath`.** When nothing stands, the choice goes back to today's
//   path unchanged, so the on-arm cannot differ from the off-arm for a reason that is not a lesson
//   (§8.1, N1).
//
// The switch stays **off** by default, and the producer raises **no choice at all** while it is
// off: with the flag off there is no choice to match against, nothing journalled and no call to
// make. [`consult`] early-returns on the same setting, so the two agree by construction rather than
// by both remembering to check.

/// The domain id — the third component of the lesson scope `(project, role, domain)` (§6.1).
pub const DONE_OR_CONTINUE_DOMAIN_ID: &str = "done-or-continue";

/// The closed kind list, in the spec's order (§3.2). These are the alternative set's members, which
/// is exactly why v1 is not blocked on a separate kind vocabulary (M2).
pub const DONE_OR_CONTINUE_KINDS: [&str; 3] = ["declare-done", "continue", "investigate-more"];

/// The kind of the option that ends the run by claiming the acceptance surface holds.
pub const DONE_OR_CONTINUE_DECLARE_DONE: &str = "declare-done";

/// The domain's noun, as the three prompt strings read it (`You are working a …`) (§9).
pub const DONE_OR_CONTINUE_NOUN: &str = "done-or-continue decision";
/// #640 item 3: the goal id the A.4 site raises its choice under.
///
/// One value for the whole domain, not the task's own wording: the lessons are keyed by domain and
/// the goal is a slot the lane's records are scoped by, so a per-task id would make every task's
/// history invisible to the next — which is the opposite of what a lesson set is for.
pub const DONE_OR_CONTINUE_GOAL_ID: &str = "done-or-continue";

/// The option labels the choice offers, in order. [`Choice::validate`] requires labels to run `A`,
/// `B`, `C` … in order, so this is also the option order the per-option match rule depends on.
pub const DONE_OR_CONTINUE_LABELS: [&str; 3] = ["A", "B", "C"];

/// The alternative group all three options belong to: selecting one forecloses the others, which is
/// what makes this a choice rather than a queue (§2.3).
pub const DONE_OR_CONTINUE_GROUP: &str = "done-or-continue";

/// How much of one criterion's name a rendered description keeps. The name is the task-specific
/// target: it belongs in the shown description and must never reach the match text (§7.5).
pub const DONE_OR_CONTINUE_CRITERION_CHARS: usize = 80;

/// Where the run's remaining budget stops being "high" in the match text (§7.5, review point 2).
///
/// A **coarse band**, not the figure: the lessons can only be conditional on something the record
/// can repeat, and an exact percentage would make two attempts at the same task land in different
/// bands for a reason no lesson can name. Half is the band that reads naturally ("budget high" /
/// "budget low") and is stated once so the description's number and the match text's band cannot
/// drift apart.
pub const DONE_OR_CONTINUE_BUDGET_HIGH_SHARE: u32 = 50;

/// How many times this choice must already have come up before the match text says "asked 3+
/// times" rather than "asked before" (review point 2). Stated as one constant so the three bands
/// are read off a single scale instead of three literals.
pub const DONE_OR_CONTINUE_ASKED_MANY: u32 = 3;

/// The **noise margin** on this domain's cost term (review 1a-i): inside the same ending a cheaper
/// attempt wins only when it is cheaper by more than this share of the dearer one's cost.
///
/// A Jack replay is noisy — ten turns one way or the other is not a difference a lesson can be built
/// on — so without a margin the cost term would rank a candidate that failed a single step sooner as
/// "better" and adopt it, which is the churn the strict tie rule exists to prevent. The research
/// track's starting value is 20%.
pub const DONE_OR_CONTINUE_COST_MARGIN_PERCENT: u32 = 20;

// ---------------------------------------------------------------------------------------------
// #640 stage 1: the RECOVERY domain — the choice after a FAILED tool call (§1.1, §1.3).
// ---------------------------------------------------------------------------------------------

/// The domain id — the third component of the lesson scope `(project, role, domain)` (§6.1).
pub const RECOVERY_DOMAIN_ID: &str = "recovery";

/// The **closed** kind list, in the spec's order (§1.3): the four alternatives a run has after a bad
/// step. Code assigns every kind; a model never chooses one (§3.3), which is what lets a lesson name
/// them without inventing a vocabulary.
pub const RECOVERY_KINDS: [&str; 4] = ["retry", "narrow", "change-approach", "stop"];

/// The recovery ladder's **give-up** kind (#752): the alternative that abandons the failed step
/// rather than working it a different way.
///
/// Named as its own constant because the code-side count fill's give-up mirror has to know which
/// kind "give up" is, and the spec's closed list above carries it only as a member. A literal
/// `"stop"` at the fill's call site would be a second statement of the same word.
pub const RECOVERY_STOP_KIND: &str = "stop";

/// The option labels, in order. [`Choice::validate`] requires `A`, `B`, `C`, `D` in order, so this is
/// also the option order the per-option match rule depends on.
pub const RECOVERY_LABELS: [&str; 4] = ["A", "B", "C", "D"];

/// The alternative group all four options belong to: selecting one forecloses the others, which is
/// what makes this a choice rather than a queue (§2.3).
pub const RECOVERY_GROUP: &str = "recovery";

/// The domain's noun, as the three prompt strings read it (`You are working a …`).
pub const RECOVERY_NOUN: &str = "recovery decision";

/// The goal id the call site raises its choice under.
///
/// One value for the whole domain, not the task's own wording — the same reason
/// [`DONE_OR_CONTINUE_GOAL_ID`] is one value: lessons are keyed by domain, and a per-task id would
/// make every task's history invisible to the next, which is the opposite of what a lesson set is
/// for.
pub const RECOVERY_GOAL_ID: &str = "recovery";

/// Where the run's remaining budget stops counting as "high" in the match text. A coarse band, not
/// the figure, for the reason [`DONE_OR_CONTINUE_BUDGET_HIGH_SHARE`] gives: a lesson can only be
/// conditional on something a later attempt can repeat.
pub const RECOVERY_BUDGET_HIGH_SHARE: u32 = 50;

/// How much of one tool's name the rendered description keeps.
pub const RECOVERY_TOOL_CHARS: usize = 40;

/// How much of the failure text the rendered description keeps. The failure is named by its **class**
/// wherever a class exists (`crate::tool_failure::classify`), and this bound only applies to the raw
/// text fallback.
pub const RECOVERY_FAILURE_CHARS: usize = 60;

/// The recovery domain's [`DomainSpec`] (§1.3).
///
/// Built with the existing constructor rather than a new one, so the three prompt strings and the
/// query prefix come from the one place that already gets them right for every Jack domain.
#[must_use]
pub fn recovery_spec() -> DomainSpec {
    let mut spec = jack_domain_spec(RECOVERY_NOUN, &RECOVERY_KINDS, RECOVERY_DOMAIN_ID);
    // #752: the recovery ladder's give-up kind, named for the count fill's give-up mirror. Set here
    // rather than in `jack_domain_spec` because the word is the domain's: done-or-continue's is
    // `declare-done`, and a shared default would put `stop` in that domain's set.
    spec.give_up_kind = Some(RECOVERY_STOP_KIND.to_string());
    spec
}

/// The recovery domain's [`DomainSpec`] with the two call ceilings supplied by the caller (#640).
///
/// Only the latency bounds differ from [`recovery_spec`]: the prompts, kinds, caps and the whole
/// choice budget are the tested ones, and nothing else about the domain is deployment-dependent.
/// Kept as a separate function rather than a parameter on [`recovery_spec`] so every existing
/// caller — including the rewrite path, which spends no directive or decision call — keeps the
/// tested value with no call-site churn.
#[must_use]
pub fn recovery_spec_with(directive_ms: u64, decision_ms: u64) -> DomainSpec {
    let mut spec = recovery_spec();
    spec.bounds = jack_bounds_with(directive_ms, decision_ms);
    spec
}

/// The domains' **closed situation vocabulary** (§5.4) — the list a lesson cue may name from.
///
/// This is **projection, not invention**. The closed sets already exist in code
/// (`crate::degenerate::DegenerateClass` and the `crate::verify::AXIS_*` spelling), and all that was
/// missing was a way to reach them from the lesson path. Enumerating `DegenerateClass::ALL` rather
/// than restating its six is what stops the list going silently short when a seventh class lands.
///
/// The verify axes are rendered as phrases ("verify axis A") and not as their bare wire letters. The
/// wire spelling is a single character, and `A` as a situation would match almost any cue by
/// substring — the rule would then fire on prose it was never about. The set is the same set; only
/// its spelling is made matchable.
#[must_use]
pub fn recovery_situations() -> Vec<&'static str> {
    let mut situations: Vec<&'static str> = crate::degenerate::DegenerateClass::ALL
        .iter()
        .map(|class| class.situation_phrase())
        .collect();
    situations.push(VERIFY_SITUATION_VERIFICATION);
    situations.push(VERIFY_SITUATION_BELIEF);
    situations.push(VERIFY_SITUATION_STATED);
    situations.push(VERIFY_SITUATION_UNAVAILABLE);
    situations
}

/// The situation phrase for a failed (A) axis — [`crate::verify::AXIS_VERIFICATION`], spelled as a
/// phrase the situation-match can parse.
pub const VERIFY_SITUATION_VERIFICATION: &str = "verify axis A";
/// The situation phrase for a failed (B) axis — [`crate::verify::AXIS_BELIEF`].
pub const VERIFY_SITUATION_BELIEF: &str = "verify axis B";
/// The situation phrase for a failed (C) axis — [`crate::verify::AXIS_STATED`].
pub const VERIFY_SITUATION_STATED: &str = "verify axis C";
/// The situation phrase for an unavailable judge — [`crate::verify::AXIS_UNAVAILABLE`]. A harness
/// fault rather than a failed requirement, which is why §5.4 excludes it from the lesson path's
/// teaching: it must never become a lesson's trigger.
pub const VERIFY_SITUATION_UNAVAILABLE: &str = "verify axis unavailable";

/// Which member of the **closed** list a failed tool call belongs to, or `""` when none does
/// (§5.4, §5.5).
///
/// The input is a [`crate::tool_failure::FailureClass`] tag — that is what the call site has and
/// the only thing it has. The output is a member of [`recovery_situations`] or `""`, never a
/// non-member, so this function cannot recognise a situation the rule could not then match.
///
/// ## Why this is a table and not a text search
///
/// It used to search the failure text for a situation phrase by substring, which was inert in
/// production and could only ever mislabel: the two closed vocabularies share no names. The
/// failure tags name *how a call failed* (`timeout`, `permission`, `file-not-found` — thirteen of
/// them, `tool_failure.rs:87-104`), while the situations name *what went wrong with a reply* (the
/// six degenerate classes) or *which verification axis failed* (four). Measured against each other
/// the overlap is **one** entry, not thirteen. A substring rule therefore answered `""` for every
/// real tag, so `SituationRule::On` never had a situation to match and the switch changed nothing
/// either way — inert and invisible, which is the one failure mode §5.5 exists to prevent.
///
/// ## The mapping, including the tags that have none
///
/// One tag is the same event under two vocabularies and is mapped:
///
/// * `invalid-arguments` → [`SITUATION_INVALID_TOOL_CALL`]. Both mean the call could not start
///   because its arguments were missing or did not parse.
///
/// The remaining twelve are **deliberately unmapped**, and answering `""` for them is the honest
/// answer rather than a gap to be closed by inventing a relation. They fall back to the #570
/// ranking, which is what an unmapped failure did before this rule existed:
///
/// * `timeout`, `cancelled`, `permission`, `confinement`, `file-not-found`, `dispatch-refused`,
///   `hook-blocked`, `child-bound`, `read-budget`, `verification-budget`, `nonzero-exit:<n>`,
///   `other` — a call that failed to run, or ran and exited nonzero. None of the ten situations
///   describes that: the degenerate classes are about a *reply*, and the verify axes are about a
///   *judged requirement*. `unavailable` is named here on purpose: it reads like
///   [`SITUATION_VERIFY_UNAVAILABLE`] and is not it — that one means the judge could not be
///   reached (a harness fault, excluded from teaching by §5.4), this one means the tool was not
///   advertised.
///
/// `nonzero-exit:<n>` shares the `nonzero-exit` stem, so the table matches the stem rather than the
/// whole tag; the exit code never changes which situation a failure is.
#[must_use]
pub fn recovery_situation_for(failure_tag: &str) -> &'static str {
    let tag = failure_tag.trim();
    match tag {
        crate::tool_failure::TAG_INVALID_ARGUMENTS => SITUATION_INVALID_TOOL_CALL,
        // The other twelve tags have no situation — see the table above. Listed as a catch-all so
        // a FOURTEENTH tag added later also answers `""` rather than panicking or guessing.
        _ => "",
    }
}

/// The closed list's spelling of "the call's arguments did not parse". Kept as a named constant
/// because [`recovery_situation_for`] and its test both refer to the same member, so a literal
/// could drift from [`crate::degenerate::DegenerateClass::situation_phrase`] silently.
pub const SITUATION_INVALID_TOOL_CALL: &str = "invalid tool call";

/// The steer one recovery verdict becomes, or `None` when the verdict picks nothing.
///
/// Built from the **journal record**, not from the live [`Choice`], so the line the model is handed
/// and the line the journal keeps are read from one object: the seam would otherwise build the same
/// four options twice and could drift from what it recorded.
///
/// The kind is the option's **code-assigned** one, never the model's prose, so the instruction a
/// lesson produces is one of the four the domain declared (§1.3). A pick that names no offered
/// option also answers `None`: there would be no kind to instruct, and inventing a fifth would break
/// the closed list the whole mechanism leans on.
///
/// **The wording is a switch and the pick is not.** [`SteerMode`] chooses between two sentences about
/// one record; it cannot change which option is named, whether a consult ran, or what the journal
/// holds. That is what makes it usable as an instrument: with `order` (the default, and the shipped
/// wording byte for byte) the line tells the model what to do, and with `advise` it recommends the
/// same thing in Jack's own voice and lets the model decline. Both keep the `[recovery]` prefix, so a
/// downstream grep — and the tests that make it one — still matches either.
#[must_use]
pub fn recovery_steer(
    record: &jack_graph::choice::ChoiceRecord,
    mode: SteerMode,
) -> Option<String> {
    let label = record.pick.as_deref()?;
    let kind = record
        .options
        .iter()
        .find(|option| option.label == label)?
        .kind
        .as_deref()?;
    let why = match kind {
        "retry" => "run the same call again once",
        "narrow" => "reduce the call's scope so it can succeed",
        "change-approach" => "stop repeating this attempt and reach the goal another way",
        "stop" => "stop attempting this path and report what is complete",
        _ => "follow the option as described",
    };
    Some(match mode {
        // The shipped sentence, unchanged to the byte: every prior trial was run against this one.
        SteerMode::Order => format!(
            "[recovery] The last call failed. Take the {kind} path: {why}. This is a hard \
             instruction for the next call, not a suggestion."
        ),
        // The same pick, the same reason, one register softer: a recommendation Jack offers and the
        // model may decline. It names the path and leaves the decision in the model's hands, because
        // the alternative reading of the #640 trial is that the hard order — not the window — is
        // what cost the five tasks.
        SteerMode::Advise => format!(
            "[recovery] The last call failed. Consider the {kind} path: {why}. This is what I'd \
             suggest from here, but you can see the round and I can't — if the evidence points \
             somewhere else, take that instead."
        ),
    })
}

///
/// Every field is something code proved about this round. Nothing here is prose the model supplied,
/// which is what keeps the situation-match rule (§5) reading a code-known situation rather than a
/// guess: `current_situation` is projected from [`crate::degenerate::DegenerateClass`] or
/// [`crate::tool_failure::FailureClass`], never parsed out of a lesson.
#[derive(Debug, Clone)]
pub struct RecoveryState<'a> {
    /// The tool whose call failed. Shown, bounded, in the description.
    pub tool: &'a str,
    /// The failure's bounded class or raw text. Shown, bounded; never matched (§7.5).
    pub failure: &'a str,
    /// The **closed-list situation** this decision is happening in, from [`recovery_situations`].
    ///
    /// Empty means code could not place this failure in the closed list. That is the inert case of
    /// §5.5: the situation-match rule cannot engage, and says so rather than silently passing or
    /// silently refusing.
    pub current_situation: &'a str,
    /// The run's remaining budget, as a percentage of its start. Values above 100 are clamped.
    pub budget_share_left: u32,
    /// How many times this same choice has already come up in this run.
    pub asked: u32,
}

/// Raise the recovery choice from the code-known state (§1.2, §1.3).
///
/// Returns `None` while `settings` is off, which is the byte-identity guarantee: with the flag off no
/// choice exists, so nothing is matched, nothing is journalled and no model call can be reached.
///
/// The four options are the spec's four alternatives (§1.3) and code assigns every kind (§3.3). None
/// is `completing`: recovery never finishes a task, it chooses how to continue one, so no option is
/// exempt from `AVOID` (§7.4.1) and a lesson may avoid any of them.
#[must_use]
pub fn recovery_choice(state: &RecoveryState<'_>, settings: ReasoningSettings) -> Option<Choice> {
    if !settings.is_on() {
        return None;
    }
    let tool: String = state.tool.chars().take(RECOVERY_TOOL_CHARS).collect();
    let failure: String = state.failure.chars().take(RECOVERY_FAILURE_CHARS).collect();
    // The situation in fixed wording (§7.5): what failed and where in the allowance the run is. The
    // target (`tool`) is shown and never matched, because a lesson carries no identifiers.
    let situation = format!("a call to {tool} failed ({failure})");
    let match_situation = "a call failed";
    let share = state.budget_share_left.min(100);
    let budget_band = if share >= RECOVERY_BUDGET_HIGH_SHARE {
        "budget high"
    } else {
        "budget low"
    };
    let asked_band = match state.asked {
        0 => "first time asked",
        1..=2 => "asked before",
        _ => "asked 3+ times",
    };
    // The kind leads, then the situation, then the bands — the same order the done-or-continue
    // producer uses, so one per-option match rule reads both domains.
    let match_tail = format!("{match_situation}, {asked_band}, {budget_band}");

    let options = RECOVERY_KINDS
        .iter()
        .zip(RECOVERY_LABELS)
        .map(|(kind, label)| ChoiceOption {
            label: label.to_string(),
            kind: Some((*kind).to_string()),
            // The shown description carries the same band phrases as the match text, because the
            // rewrite prompt asks for `when` worded like the descriptions (§7.5) — a band the model
            // never sees is a trigger it cannot write.
            description: format!(
                "{label}: {kind} - {situation}, {asked_band} (asked {} time(s) already), \
                 {budget_band} ({share}% of budget left)",
                state.asked
            ),
            match_text: format!("a {RECOVERY_NOUN}, {kind} - {match_tail}"),
            // §2.3: alternatives — selecting one forecloses the others.
            relation: Relation::Alternative,
            group: Some(RECOVERY_GROUP.to_string()),
        })
        .collect::<Vec<_>>();

    Some(Choice {
        // #640: the ceilings come from the settings, so an operator overriding them per run gets a
        // choice whose deadlines are the ones they asked for rather than the compile-time default.
        domain: recovery_spec_with(settings.directive_ms, settings.decision_ms),
        goal: jack_graph::choice::ChoiceGoal {
            id: RECOVERY_GOAL_ID.to_string(),
            summary: format!("how to recover from a failed {tool} call"),
        },
        known: vec![
            format!("the last call to `{tool}` failed"),
            format!("the failure was: {failure}"),
            format!("{share}% of the run budget is left"),
        ],
        options,
        // Recovery never completes a task: no option is exempt from AVOID (§7.4.1).
        completing: None,
    })
}

/// What the situation-match rule did on one decision (§5.5) — the three counts, kept apart.
///
/// Without them an arm that reports "no effect" is unreadable: it is both the predicted result of an
/// **inert** rule and the null result of a **live** one. `fired` and `overridden` are counted per
/// removal candidate; `inert` is a property of the domain (it has no closed list) and is therefore
/// decided by the caller, not counted here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SituationTally {
    /// Candidates whose cue named **the current situation**, so the rule allowed the removal — the
    /// one case in which the rule is actually doing its job.
    pub fired: u32,
    /// Candidates whose cue named **another** situation, so the rule refused the removal and the
    /// option stayed on the table (§5.1).
    pub overridden: u32,
    /// Whether the rule was armed but **could not engage** on this decision (§5.5): the domain has no
    /// closed list, or code proved no current situation. Recorded because an inert arm and a null
    /// result are different findings, and only this flag tells them apart.
    pub inert: bool,
}

impl SituationTally {
    /// Whether the rule was consulted at all on this decision.
    #[must_use]
    pub fn consulted(self) -> bool {
        self.fired + self.overridden > 0
    }

    /// Whether this decision proves the rule is live in this domain — the precondition for reading
    /// any score from the arm.
    #[must_use]
    pub fn live(self) -> bool {
        self.consulted() && !self.inert
    }
}

/// What the situation rule decided about ONE candidate lesson (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueScope {
    /// The cue names no situation in the closed list. Unscoped, and therefore allowed to remove: the
    /// rule restricts situation-named lessons to the situation they name, it does not require every
    /// lesson to name one.
    Unscoped,
    /// The cue names the situation this decision is happening in. Allowed, and the case the rule
    /// exists for.
    Current,
    /// The cue names a **different** situation. Refused, and the option stays for the decision call.
    Other,
}

/// The situation-match rule as the removal path receives it (§5.1).
///
/// `Off` is the shipped state and makes [`adjudicate_with`] behave exactly as [`adjudicate`] always
/// has; the enum exists so the **only** difference between the arms is this one condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SituationRule<'a> {
    /// The rule is not armed: every checked AVOID removes what it named, as before.
    Off,
    /// The rule is armed over a domain's **closed** situation list, with the code-known situation
    /// this decision is happening in.
    ///
    /// An **empty** `situations` list, or an empty `current`, is the "no closed list here" case of
    /// §5.5: the rule is **inert** rather than falsely permissive or falsely strict, and the caller
    /// records that as such instead of reading a silent no-op as a working guard.
    On {
        /// The domain's closed list, from [`recovery_situations`].
        situations: &'a [&'a str],
        /// The situation code has proved this decision is happening in.
        current: &'a str,
    },
}

impl SituationRule<'_> {
    /// Whether the rule can engage at all on this decision (§5.5).
    #[must_use]
    pub fn is_live(self) -> bool {
        match self {
            Self::Off => false,
            Self::On {
                situations,
                current,
            } => !situations.is_empty() && !current.trim().is_empty(),
        }
    }

    /// Classify one candidate by its cue. `None` only when the rule is not armed or cannot engage.
    #[must_use]
    fn scope(self, cue: &str) -> Option<CueScope> {
        let Self::On {
            situations,
            current,
        } = self
        else {
            return None;
        };
        if !self.is_live() {
            return None;
        }
        classify_cue(situations, current, cue)
    }
}

/// Classify one lesson's `when` cue against a domain's closed situation list and the situation this
/// decision is happening in, **without** asking whether [`SituationRule`] is armed (#640).
///
/// This is the one place the comparison is written. [`SituationRule::scope`] delegates to it, so the
/// guarded AVOID path and the #640 debug line cannot disagree about what "the same situation" means —
/// a line that reported a different verdict from the guard it explains would be worse than no line.
///
/// `None` means the comparison is **impossible**, not that it failed: the domain has no closed list,
/// code could not place this decision in one (`current` empty), or the cue names no situation at all.
/// A null is not a mismatch, and collapsing the two would read an unscoped lesson as an
/// other-situation one.
fn classify_cue(situations: &[&str], current: &str, cue: &str) -> Option<CueScope> {
    if situations.is_empty() || current.trim().is_empty() {
        return None;
    }
    let cue = cue.to_lowercase();
    let name = |situation: &str| cue.contains(&situation.to_lowercase());
    if !situations.iter().any(|situation| name(situation)) {
        return Some(CueScope::Unscoped);
    }
    // A cue that names BOTH the current situation and another one is treated as naming the current:
    // the removal is what a lesson asked for, and refusing it on an ambiguous cue would delete the
    // very case the lesson was learned in. The strict reading is kept for the unambiguous case,
    // which is the one the rule is aimed at.
    if name(current) {
        return Some(CueScope::Current);
    }
    Some(CueScope::Other)
}

/// The **raw** situation comparison the #640 debug line reports: whether a lesson's `when` names the
/// situation this decision is happening in.
///
/// Deliberately independent of [`SituationRule`]. The switch that decides whether the guard may
/// *remove* an option ships OFF, and the #640 A/B runs the default — so a line that only reported the
/// guard's verdict would print nothing on exactly the runs being measured. This answers the question
/// the A/B asks ("did this directive come from a lesson whose trigger names the same situation?")
/// whether or not the guard is armed to act on it.
///
/// `None` is "unknown", never "no": see [`classify_cue`] for the three ways it can be impossible.
fn situation_match(situations: &[&str], current: &str, cue: &str) -> Option<bool> {
    match classify_cue(situations, current, cue)? {
        CueScope::Current => Some(true),
        CueScope::Other => Some(false),
        // The lesson names no situation in the closed list, so there is nothing to compare.
        CueScope::Unscoped => None,
    }
}

/// The five endings, **defined once**, best → worst (review 1a-ii, and the merge condition's new row).
///
/// Each row is `(ending, wording phrase, definition)`. The definition is the authority: both the
/// rank ([`DONE_OR_CONTINUE_OUTCOME_RANK`]) and the track-record wording's phrases are derived from
/// this table, because the review found the two disagreeing — the rank comment called `stalled-out`
/// "a harness cap ended a run that was still working" while the wording of the same domain called it
/// "made no progress", which is the `stuck` definition. One of them was ranked second best.
///
/// The definitions, and the constraint the review put on the order:
///
/// - **`completed`** — every named acceptance criterion had evidence. The only ending code can
///   prove; first because it is the goal.
/// - **`stopped-unproven`** — the run chose to finish while the acceptance surface was unproved and
///   the stop gate accepted that end of turn. Second: below `completed` (it did not prove the goal)
///   but **above every wall**, because it is the only ending here the run DECIDED on.
/// - **`stalled-out`** — the harness stopped a run that was still working (a bound, or a turn cap).
///   An *early honest stop* — but a WALL, not a decision.
/// - **`stuck`** — the run made no progress and had no better explanation. It gave up.
/// - **`out-of-budget`** — the run used its whole allowance without finishing. Last, so burning the
///   allowance is never ranked above stopping.
///
/// **The constraint review note 34297 put on this order:** a chosen stop must rank above ANY ending
/// the agent can reach merely by refusing to stop. The pre-follow-up order had `stalled-out` ABOVE
/// `stopped-unproven`, and `stalled-out` includes the **turn cap** — so with `--max-turns` set,
/// "never stop" landed in the second-best class and beat every chosen stop: the original bug in a
/// new place. The fix is this reorder, not a split of `stalled-out`: `out-of-budget` is already last,
/// and the turn cap inside `stalled-out` is the only other wall, so moving the chosen stop above
/// `stalled-out` puts **both** never-stop walls below it with one reorder — where splitting the class
/// would add a variant to the shared `jack_graph::Outcome` and to the maze's rank.
///
/// Which wall a default-flag run actually hits is stated at `jack_domain_spec`'s rank comment: with
/// no `--max-turns` there is no turn cap, so a never-stop run burns the `--timeout` allowance and
/// ends `out-of-budget`; `stalled-out` is reachable that way only when `--max-turns` was set.
///
/// **A wrong `declare-done`, stated from the real stop path.** Completion is the code proof, so a
/// `declare-done` taken on an unproven surface produces no ending of its own: it is an ordinary
/// alternative, and the run carries on. What happens next is the stop path in `agent.rs`, and it is
/// **not** the turn allowance: the gate refuses an unproven end of turn up to the run's refusal
/// limit (`verify.max_refusals`, default one) and then **accepts** it, ending the run with a
/// refusal-budget ending — `BudgetExhausted`, or `JudgeUnreachable` when no judge could settle the
/// block (`agent.rs`: the deferred ending settled after the A.4 site). That is
/// **`stopped-unproven`**: the run was allowed to stop with work left, having spent neither its
/// willingness to continue (that is `stuck`) nor its allowance (that is `out-of-budget`). It is the
/// common unfinished ending here, which is why it has its own row rather than being folded into
/// either neighbour.
pub const DONE_OR_CONTINUE_ENDINGS: [(Outcome, &str, &str); 5] = [
    (
        Outcome::Completed,
        "met its acceptance criteria",
        "every named acceptance criterion had evidence",
    ),
    (
        Outcome::StoppedUnproven,
        "stopped with criteria still unproven",
        "the run chose to finish while the acceptance surface was unproved, and the stop gate \
         accepted that end of turn: the refusal budget ended it, not the turn allowance",
    ),
    (
        Outcome::StalledOut,
        "was still working when the harness stopped it",
        "an early honest stop: the harness capped a run that had not given up",
    ),
    (
        Outcome::Stuck,
        "made no progress",
        "the run made no progress and had no better explanation",
    ),
    (
        Outcome::OutOfBudget,
        "burned its whole allowance",
        "the run used its whole allowance without finishing",
    ),
];

/// The outcome rank for THIS domain, best → worst (review point 1a), **derived from**
/// [`DONE_OR_CONTINUE_ENDINGS`] so the order and the definitions cannot drift apart.
///
/// It differs from `jack_domain_spec`'s default in two load-bearing places:
///
/// - **`out-of-budget` is last.** Under the default (`completed > out-of-budget > stalled-out >
///   stuck`) an unfinished run that burns its entire allowance ranks ABOVE one that stopped short of
///   doing so — which pays for burning and leaves "never stop" as the only thing the domain can
///   teach.
/// - **`stopped-unproven` is ABOVE `stalled-out`** (review note 34297, the follow-up to !1670): a
///   chosen stop must rank above any ending the run can reach merely by refusing to stop, and
///   `stalled-out` contains the turn cap, which is exactly such a wall. See
///   [`DONE_OR_CONTINUE_ENDINGS`] for why a reorder was chosen over splitting the class.
pub const DONE_OR_CONTINUE_OUTCOME_RANK: [Outcome; 5] = [
    DONE_OR_CONTINUE_ENDINGS[0].0,
    DONE_OR_CONTINUE_ENDINGS[1].0,
    DONE_OR_CONTINUE_ENDINGS[2].0,
    DONE_OR_CONTINUE_ENDINGS[3].0,
    DONE_OR_CONTINUE_ENDINGS[4].0,
];

/// What a tie does in this domain (§9.5): with no live set the candidate goes live, and once a set
/// is live a tie keeps it (review point 5).
///
/// Stated as the domain's own parameter rather than left implicit, because the substrate holds
/// three tie rules and which one a domain runs is a property of the domain. `Candidate` adopted 23
/// of 26 rewrites and ended at 59; the strict rule adopted 7 of 17 and ended at 93. This domain has
/// five coarse endings, so ties are common, and a Jack replay is noisier than a maze replay — the
/// rule that adopts every tie churns on noise, and the rule that refuses every tie cannot install a
/// first set at all. `CandidateOnColdStart` is the pair the other two cannot express.
pub const DONE_OR_CONTINUE_TIE_RULE: TieRule = TieRule::CandidateOnColdStart;

/// The `DomainSpec` for the done-or-continue choice: the Jack defaults of [`jack_domain_spec`] with
/// this domain's kinds, id, noun and track-record wording.
///
/// Nothing in the agent reads `id`, so this value is the producer's alone.
#[must_use]
pub fn done_or_continue_spec() -> DomainSpec {
    let mut spec = jack_domain_spec(
        DONE_OR_CONTINUE_NOUN,
        &DONE_OR_CONTINUE_KINDS,
        DONE_OR_CONTINUE_DOMAIN_ID,
    );
    // §9.7: this domain supplies a record, so the rewrite message carries the counted block and the
    // swapped system prompt. The wording is the domain's, and the mechanism spells no kind itself.
    spec.track_record = Some(done_or_continue_track_record_wording());
    // Review point 1a and note 34297: the Jack default ranks `out-of-budget` above `stalled-out`
    // (paying for burning) and puts both walls above nothing at all, while a never-stop run reaches
    // `stalled-out` whenever `--max-turns` was set. This domain therefore moves `out-of-budget` last
    // AND lifts the chosen `stopped-unproven` above `stalled-out`, so no ending reachable merely by
    // refusing to stop outranks a chosen stop; see [`DONE_OR_CONTINUE_OUTCOME_RANK`].
    spec.outcome_rank = DONE_OR_CONTINUE_OUTCOME_RANK.to_vec();
    // #752: this domain's give-up kind is `declare-done`, NOT the recovery ladder's `stop`. Set
    // through the field so the code-side fill's give-up mirror names the right word — the whole
    // reason the field exists rather than a constant.
    spec.give_up_kind = Some(DONE_OR_CONTINUE_DECLARE_DONE.to_string());
    spec
}

/// The done-or-continue **track-record wording** (§9.7), as templates rather than sentences.
///
/// The mechanism substitutes counts into these and joins the results, so it never spells a kind, an
/// ending or a lesson line itself. The wordings are Jack's own: the research track's wording is the
/// maze domain's, and reusing it here would put maze words in a Jack rewrite message.
#[must_use]
pub fn done_or_continue_track_record_wording() -> TrackRecordWording {
    TrackRecordWording {
        line_1:
            "BIGGER PICTURE - how this choice has gone over all {n_attempts} tasks counted so far:"
                .to_string(),
        // Merge condition: a count for EVERY ending, and the counts sum to the number of tasks. The
        // second line used to show three counts for what is now a five-row table, so `stalled-out`
        // and `stopped-unproven` were invisible and the numbers did not add up to the task count.
        line_2: "Tasks: {n_goal} met their acceptance criteria, {n_stalled} were still working when \
                 the harness stopped them, {n_unproven} stopped with criteria still unproven, \
                 {n_no_progress} made no progress, {n_budget} burned their whole allowance. In \
                 order: {ends}."
            .to_string(),
        kind_heading: "What happened when this choice went each way:".to_string(),
        kind_line: "- {kind}: taken {taken} times; {blocked} times the work it started did not \
                    land; of the {taken_minus_blocked} times it landed, the next step was blocked \
                    {next_failed} times; it came in the last two choices of a task that ended \
                    unfinished {near_end} times"
            .to_string(),
        lesson_heading: "How each lesson you hold has done:".to_string(),
        lesson_line_with_record: "- {lesson} - gave an instruction {used} times, obeyed {obeyed}; \
                                  obeyed in {attempts} tasks, of which {reached} met their \
                                  acceptance criteria"
            .to_string(),
        lesson_line_without_record: "- {lesson} - no record yet (new, or never applied)".to_string(),
        no_memories_line: "(you hold no lessons yet)".to_string(),
        // Review 1a-ii: the phrases are read off [`DONE_OR_CONTINUE_ENDINGS`], the same table the
        // rank is derived from, so the wording and the order cannot define an ending two ways. The
        // review found them disagreeing: the wording called `stalled-out` "made no progress", which
        // is the `stuck` definition, while it was ranked second best — the same word for two ends on
        // opposite sides of the order.
        end_phrases: DONE_OR_CONTINUE_ENDINGS
            .iter()
            .map(|(outcome, phrase, _)| (outcome.as_str().to_string(), (*phrase).to_string()))
            .collect(),
        ends_shown: 30,
        near_end_tail: 2,
        // The catch-all for a step whose producer assigned no kind. A step at this domain's choice
        // always carries a member kind, so this is only a safety net — and it is one of the
        // domain's own kinds, so an unlabelled step cannot invent a kind the domain never declared.
        missing_kind: DONE_OR_CONTINUE_KINDS[1].to_string(),
        rewrite_system_with_track: "You just finished one task, and you have finished tasks before \
                                    it. Below is the WHOLE task just finished: every choice you \
                                    faced, the options you had, what you picked and what happened, \
                                    then the final state, how the task ended, how much work was \
                                    wasted, and the lessons you held going in. After that comes \
                                    the BIGGER PICTURE: a track record counted by code over ALL \
                                    your tasks so far - how this choice went each way, how each \
                                    lesson you hold has done, and how every task ended. The track \
                                    record is counted, not guessed. Where it disagrees with a \
                                    lesson, or with what the name or description of an option \
                                    suggests, the track record is right. Work out which choices cost \
                                    you the task or wasted work, and which lesson (if any) pushed \
                                    you into them. Then rewrite your COMPLETE set of lessons for a \
                                    DIFFERENT task of the same kind (same project, role and choice \
                                    type, different request): keep the ones the track record \
                                    supports, merge ones that say the same thing, fix or DROP any \
                                    that the track record contradicts, that caused wasted work or \
                                    that contradict each other, and add what the track record shows \
                                    and no lesson says yet. A way of choosing taken only once or \
                                    twice is thin evidence: do not build a lesson on it alone. At \
                                    most 8, most important first. Each lesson is an object with: \
                                    'when' - the trigger, worded like the option descriptions you \
                                    are shown; 'lesson' - a direct instruction starting with PREFER \
                                    or AVOID; 'prefer' and 'avoid' - the KIND of option the lesson \
                                    says to prefer or avoid, each one of \"declare-done\", \
                                    \"continue\", \"investigate-more\" or null. No identifiers, no \
                                    labels. Answer with ONLY a JSON array [{\"when\": \"...\", \
                                    \"lesson\": \"...\", \"prefer\": \"...\", \"avoid\": null}]."
            .to_string(),
    }
}

/// What the producer knows when it raises a done-or-continue choice (§2.2, §7.5).
///
/// Every field is a **code fact**. `criteria` pairs each acceptance criterion's name with whether
/// the verification chain found evidence for it, which is the situation this domain's options are
/// described by: `1 of 3 criteria unproven (criterion 2 `X` has no evidence), 18% of budget left`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoneOrContinueState<'a> {
    /// The goal node the choice serves.
    pub goal_id: &'a str,
    /// The acceptance criteria as code renders them.
    pub goal_summary: &'a str,
    /// Each criterion's name and whether it **has evidence**. The name is the task-specific
    /// target: it is shown in the description and never placed in the match text (§7.5).
    pub criteria: &'a [(String, bool)],
    /// The run's remaining budget, as a percentage of its start. Values above 100 are clamped.
    pub budget_share_left: u32,
    /// How many times this same choice has already come up in this task, so a description can say
    /// how often the rung was used (§7.5's third component).
    pub asked: u32,
    /// Whether the **code-known state** — which criteria have evidence, and nothing else — differs
    /// from what it was at the previous ask of this choice in this task (review point 2).
    ///
    /// `None` means there was no previous ask to compare against. A first ask therefore says
    /// nothing about change rather than asserting "unchanged", which is a different claim and would
    /// be false. Only the evidence set enters this comparison: asked-count and budget move on their
    /// own and comparing them would make every ask "changed".
    pub changed_since_last_ask: Option<bool>,
}

/// Raise the done-or-continue choice from the state the verification chain already knows (§2.2,
/// §7.5).
///
/// Returns `None` while `settings` is off. That is the byte-identity guarantee rather than a
/// convenience: with the flag off no choice exists, so nothing is matched, nothing is journalled
/// and no model call can be reached from here.
///
/// The **only** completing option is a code-proved acceptance surface (§7.4.1). When every named
/// criterion has evidence, code has proved completion and `declare-done` is the completing option —
/// code then takes it and no decision call happens. When any criterion is unproven, nothing is
/// completing and all three options stay ordinary alternatives, so a lesson can AVOID
/// `declare-done` while `continue` is on the table.
#[must_use]
pub fn done_or_continue_choice(
    state: &DoneOrContinueState<'_>,
    settings: ReasoningSettings,
) -> Option<Choice> {
    if !settings.is_on() {
        return None;
    }

    let total = state.criteria.len();
    // The open criteria, by 1-based position and bounded name. The bound is applied here so the
    // rendered line cannot grow without limit on a long criterion.
    let unproven: Vec<(usize, String)> = state
        .criteria
        .iter()
        .enumerate()
        .filter(|(_, (_, has_evidence))| !has_evidence)
        .map(|(index, (name, _))| {
            let bounded: String = name
                .chars()
                .take(DONE_OR_CONTINUE_CRITERION_CHARS)
                .collect();
            (index.saturating_add(1), bounded)
        })
        .collect();

    // The situation in fixed wording (§7.5): the open criteria by name and whether each has
    // evidence. A task that names no acceptance surface is its own case and not an error — it has
    // nothing to prove, which is today's behaviour for such a run.
    let situation = if total == 0 {
        "the task names no acceptance criteria".to_string()
    } else if unproven.is_empty() {
        "every acceptance criterion has evidence".to_string()
    } else {
        let detail = unproven
            .iter()
            .map(|(position, name)| format!("criterion {position} `{name}` has no evidence"))
            .collect::<Vec<_>>()
            .join("; ");
        format!("{} of {total} criteria unproven ({detail})", unproven.len())
    };

    // The match text drops the target (§7.5): no criterion name, no id. A lesson carries no
    // identifiers, so a name in here could only add noise to a similarity.
    //
    // What it keeps is the part a lesson could actually be CONDITIONAL on (review point 2). As
    // written it carried only the kind and "N of M unproven", and both are the same at every ask of
    // a task that is not moving — so a lesson had nothing to grip: it could never say "declare-done
    // the first time" differently from "declare-done on the fourth". The coarse bands are added for
    // exactly that reason: asked count, budget band, and whether the code-known state moved since
    // the previous ask of this choice.
    let match_situation = if total == 0 {
        "the task names no acceptance criteria".to_string()
    } else {
        format!("{} of {total} acceptance criteria unproven", unproven.len())
    };

    let share = state.budget_share_left.min(100);
    // The band, not the figure (review point 2): a lesson matches by coarse text, and an exact
    // percentage would put two asks at the same task in different bands for no learnable reason.
    let budget_band = if share >= DONE_OR_CONTINUE_BUDGET_HIGH_SHARE {
        "budget high"
    } else {
        "budget low"
    };
    // First time asked / asked before / asked 3+ times, on one scale.
    let asked_band = match state.asked {
        0 => "first time asked",
        1..=2 => "asked before",
        _ => "asked 3+ times",
    };
    // Whether the code-known state moved since the last ask of this choice. `None` means the
    // producer does not know (there was no previous ask), which is not the same claim as "unchanged":
    // a first ask says nothing about change rather than asserting there was none.
    let state_change = match state.changed_since_last_ask {
        Some(true) => "the code-known state changed since the last ask",
        Some(false) => "the code-known state is unchanged since the last ask",
        None => "no earlier ask to compare with",
    };
    // The kind still leads, because it is what the option IS; the bands follow so the per-option
    // match can tell two asks of the same kind apart. The order is the tested one: prefix, then
    // kind, then the situation, then the bands.
    let match_tail = format!("{match_situation}, {asked_band}, {budget_band}, {state_change}");

    let options = DONE_OR_CONTINUE_KINDS
        .iter()
        .zip(DONE_OR_CONTINUE_LABELS)
        .map(|(kind, label)| ChoiceOption {
            label: label.to_string(),
            kind: Some((*kind).to_string()),
            // Review 2: the SHOWN description carries the same band phrases as the match text, with
            // the numbers kept. The rewrite prompt asks for `when` worded like the descriptions the
            // model is shown, and `when` is what the per-option match runs against — so a band the
            // description never shows is a trigger the model cannot write. Same phrases, one source:
            // `asked_band`, `budget_band` and `state_change` are built once above.
            description: format!(
                "{label}: {kind} - {situation}, {asked_band} (asked {} time(s) already), \
                 {budget_band} ({share}% of budget left), {state_change}",
                state.asked
            ),
            match_text: format!("a {DONE_OR_CONTINUE_NOUN}, {kind} - {match_tail}"),
            // §2.3: these are alternatives, and selecting one forecloses the others.
            relation: Relation::Alternative,
            group: Some(DONE_OR_CONTINUE_GROUP.to_string()),
        })
        .collect::<Vec<_>>();

    // §7.4.1: completion is the code proof and nothing else. A proved surface makes the option that
    // ends the task the completing one, and code then takes it without a model call.
    let completing = (total > 0 && unproven.is_empty())
        .then(|| DONE_OR_CONTINUE_LABELS[0].to_string())
        .filter(|label| {
            options.iter().any(|option| {
                &option.label == label
                    && option.kind.as_deref() == Some(DONE_OR_CONTINUE_DECLARE_DONE)
            })
        });

    Some(Choice {
        domain: done_or_continue_spec(),
        goal: jack_graph::choice::ChoiceGoal {
            id: state.goal_id.to_string(),
            summary: state.goal_summary.to_string(),
        },
        known: {
            let mut known = vec![
                format!("{total} acceptance criteria named by the task"),
                format!("{} of them have no evidence", unproven.len()),
            ];
            // Which criteria, not just how many (review point 4). The comparison that decides a
            // `failed` step is the **SET** of criteria with evidence, so the state has to name the
            // open positions: a count alone cannot tell "criterion 2 proved, 3 still open" from the
            // reverse, and calling that pair unchanged would report progress as failure. Emitted
            // only when something is open, so a proved surface reads as proved and not as an empty
            // list with a non-zero count.
            if !unproven.is_empty() {
                known.push(format!(
                    "criteria without evidence: {}",
                    unproven
                        .iter()
                        .map(|(position, _)| position.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            known.push(format!("{share}% of the run budget is left"));
            known
        },
        options,
        completing,
    })
}

/// #640 item 1: what the real loop counted at the done-or-continue seam, so a measuring pass can
/// answer "does this choice arise often enough to test at all" with the agent switched OFF.
///
/// Every field is a **count of events that really happened** in the loop, not an estimate:
///
/// - `raised` — an A.4 refusal-with-budget: the model claimed the task was finished while the
///   task's own acceptance surface was unproven and the run still had budget. That is exactly the
///   state a done-or-continue choice is described by, so this is the base rate the A/B needs.
/// - `consulted` — choices the agent actually took to a model (`JACK_REASONING_AGENT` on, lessons
///   live, a call made). Zero on every off arm, and zero on the on-with-no-lessons arm — which is
///   the cost test (§13.2), not a convenience.
/// - `continued` — choices whose verdict was to carry on rather than stop, from either arm: the
///   fixed rule (§12.5 arm d) when it is armed, or the agent's own pick.
/// - `conceded` — choices where the agent chose `declare-done` while the surface was still
///   unproven. Counted apart from `continued` because it is the one outcome that ends a run on a
///   claim code could not prove: a wrong-done cost, and the thing the A/B has to price.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoneOrContinueCounts {
    /// How many times the A.4 refusal was reached at all, whichever arm was armed. With the agent
    /// off this is the whole measuring pass: it says whether the choice arises often enough to test.
    pub raised: u32,
    /// Refusals that spent a model call. Zero on every off arm and on the on-with-no-lessons arm,
    /// which is the point: this is the denominator the per-choice cost is read against.
    pub consulted: u32,
    /// Decisions that carried on rather than stopped — from either arm, or from the refusal
    /// itself when no arm answered. The control the memory arms are compared against.
    pub continued: u32,
    /// Decisions that claimed done while the acceptance surface was still unproven. Priced apart
    /// because it is the one outcome that ends a run on a claim code could not prove.
    pub conceded: u32,
}

impl DoneOrContinueCounts {
    /// The result-frame shape: every number present, zeros included.
    #[must_use]
    pub fn to_value(self) -> Value {
        serde_json::json!({
            "raised": self.raised,
            "consulted": self.consulted,
            "continued": self.continued,
            "conceded": self.conceded,
        })
    }
}

/// §12.5 arm **(d)**, the fixed rule: no model call, no store read, no lessons.
///
/// Code answers the question the memory half is supposed to answer: **carry on while any
/// acceptance criterion is still unproven, stop once every one of them has evidence.** It is the
/// honest control the memory arms must beat — if a one-line rule matches what the lessons do, the
/// lessons are not earning their cost, and `GAIN-IS-THE-FIXED-RULE` is the pre-registered finding.
///
/// Returns `None` when the arm is not armed, and when the task names **no** acceptance surface: a
/// run with nothing to prove has no done-or-continue choice at all, which is today's behaviour for
/// such a run and must never be turned into a rule by this function.
///
/// The pick is a **label** from the same table the agent's choice offers
/// ([`DONE_OR_CONTINUE_LABELS`]), never a kind, so the two arms' journals are comparable field for
/// field. `PickSource::DomainDefault` says who picked: the domain's declared rule, not a call.
#[must_use]
pub fn fixed_rule_verdict(
    criteria: &[(String, bool)],
    settings: ReasoningSettings,
) -> Option<Verdict> {
    if !settings.fixed_rule || criteria.is_empty() {
        return None;
    }
    // "unproven" is the absence of EVIDENCE, not a judgement about quality: this rule may only read
    // what code knows, which is the same flag the producer feeds the choice.
    let any_unproven = criteria.iter().any(|(_, has_evidence)| !has_evidence);
    let mut verdict = Verdict::todays_path();
    verdict.pick = Some(
        if any_unproven {
            // Index 1 is `continue`; index 0 is `declare-done`. Read off the shared table rather
            // than spelled, so a reordering of the labels cannot leave this rule picking the other.
            DONE_OR_CONTINUE_LABELS[1]
        } else {
            DONE_OR_CONTINUE_LABELS[0]
        }
        .to_string(),
    );
    verdict.source = Some(PickSource::DomainDefault);
    Some(verdict)
}

/// #640 item 1: fold one outcome into the run's done-or-continue tally.
///
/// Kept as a free function rather than a method on the call path because three different arms
/// produce an outcome — the fixed rule (no call), the consulted agent (calls), and the refusal
/// itself (`raised`) — and they must be counted by ONE rule so the arms stay comparable.
///
/// `consulted` is true only when a model call was actually made: an on arm with no lessons has a
/// verdict and still spends nothing (§13.2), so counting it as consulted would report cost the run
/// never paid.
#[must_use]
pub fn count_outcome(
    pick: Option<&str>,
    consulted: bool,
    any_unproven: bool,
) -> DoneOrContinueCounts {
    let mut counts = DoneOrContinueCounts::default();
    if consulted {
        counts.consulted = 1;
    }
    match pick {
        // Index 1 is `continue`, index 0 is `declare-done`, read off the shared table so a
        // reordering cannot silently swap which outcome is priced as a concession.
        Some(label) if label == DONE_OR_CONTINUE_LABELS[1] => counts.continued = 1,
        // A concession is only a CONCESSION while something is unproven. `declare-done` on a
        // proved surface is the correct ending, and counting it as a wrong-done cost would price
        // every successful run as a failure.
        Some(label) if label == DONE_OR_CONTINUE_LABELS[0] && any_unproven => counts.conceded = 1,
        _ => {}
    }
    counts
}

impl std::ops::AddAssign for DoneOrContinueCounts {
    fn add_assign(&mut self, other: Self) {
        self.raised += other.raised;
        self.consulted += other.consulted;
        self.continued += other.continued;
        self.conceded += other.conceded;
    }
}

/// #640 item 3: the producer's armed half — the wire, the store and the matcher, as one object.
///
/// The A.4 site has the *state* (which criteria have evidence) but nothing to ask with: the loop
/// holds a `Box<dyn Provider>`, and a consultation needs a shared handle plus a lesson store. This
/// window is that bundle, armed once by the caller ([`crate::Agent::with_reasoning`]) and consulted
/// from the loop. It is the same shape the crate already uses for `hooks_prompt` and
/// `planner_spend`, so no second convention is introduced.
///
/// The zero-extra-call guarantee lives here rather than at the call site, because both of its
/// halves are properties of this object: with the gate off it spends nothing AND reads no store,
/// and with the gate on but an empty scope it reads the store and still makes no call (§13.2).
#[derive(Clone)]
pub struct ReasoningWindow {
    provider: Arc<dyn Provider>,
    model: String,
    /// An `Arc`, not a `Box`, so the window is `Clone` and a driver can keep a handle after handing
    /// one to [`crate::Agent::with_reasoning`]. Stage 5 needs exactly that: the **write** happens
    /// after the run returns, which is the one place the task's ending is known, while the loop
    /// keeps the handle it consults with mid-run.
    similarity: Arc<dyn Similarity + Send + Sync>,
    store: Arc<dyn LessonStorage>,
    /// The `(project, role, domain)` namespace the live set is read under. Carried here because the
    /// A.4 site knows the goal and the criteria but not the lane, and a second scope guess there
    /// could read a different generation than the one being trialled.
    scope: LessonScope,
    settings: ReasoningSettings,
    /// #704 gap 1: the per-run decision tally, shared with the driver that renders the summary.
    ///
    /// An `Arc` for the same reason as the provider and the store: the window is cloned into the
    /// [`crate::Agent`] while a driver keeps a handle, and the two must count into ONE tally or the
    /// summary would report a number the loop never produced.
    counters: Arc<DecisionCounters>,
    /// #752 candidate 3: the episode's two exploration sets.
    ///
    /// Shared for the same reason `counters` is — the window is cloned into the `Agent` while the
    /// driver keeps a handle, and two ledgers would let one clone re-explore what the other already
    /// spent, and re-take a kind this episode has already taken.
    ///
    /// Unused unless [`ReasoningSettings::explore`] is armed, so a default-off run pays only an
    /// `Arc` clone.
    ledger: Arc<ExplorationLedger>,
}

/// #752 candidate 3: what this episode has already **taken** and already **explored**.
///
/// Two sets and not one, because they answer different questions and measure different things:
///
/// * `taken` — every option a consult in this episode **picked**. "Never taken" is the whole reason
///   exploration exists: a kind the agent has not tried is exactly the kind the fill cannot count a
///   `PREFER` for, so the only way to learn about it is to take it once.
/// * `explored` — every option **code forced**. This is the rate limit: without it a run would
///   re-force the same pair every time the same situation came up, which is not exploration but a
///   new fixed rule that happens to be code's.
///
/// Keyed by [`ChoiceOption::match_text`], which is exactly "the situation and kind, with the target
/// dropped" (§7.5) — the same key the matcher uses, so "one situation" here means what it means
/// everywhere else in this module.
#[derive(Debug, Default)]
pub struct ExplorationLedger {
    taken: Mutex<HashSet<String>>,
    explored: Mutex<HashSet<String>>,
}

impl ExplorationLedger {
    /// A fresh episode's ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that this episode's consult picked `label` from `choice`.
    ///
    /// Called by the window on every consult that returned a pick, forced or decided, because both
    /// are the agent having TAKEN the option: an exploratory pick is still a pick.
    pub fn note_taken(&self, choice: &Choice, label: &str) {
        if let Some(option) = choice.options.iter().find(|option| option.label == label) {
            self.taken.lock_ok().insert(option.match_text.clone());
        }
    }

    /// Whether this episode has already taken or already forced `match_text`.
    fn spent(&self, match_text: &str) -> bool {
        self.taken.lock_ok().contains(match_text)
    }

    /// Claim `match_text` for exploration, returning false when it was already claimed.
    fn claim(&self, match_text: &str) -> bool {
        self.explored.lock_ok().insert(match_text.to_string())
    }
}

impl ReasoningWindow {
    /// Arm the window. `settings` is resolved by the caller (`ReasoningSettings::from_env` in the
    /// CLI), so the library keeps its neutral default and a test can arm any combination.
    #[must_use]
    pub fn new(
        provider: Arc<dyn Provider>,
        model: impl Into<String>,
        similarity: Box<dyn Similarity + Send + Sync>,
        store: Arc<dyn LessonStorage>,
        scope: LessonScope,
        settings: ReasoningSettings,
    ) -> Self {
        Self {
            provider,
            model: model.into(),
            // The public constructor keeps taking a `Box` — every existing call site passes one —
            // and the shareable handle is made here, so the store seam did not change shape for
            // any caller when stage 5 needed to keep a handle after arming the agent.
            similarity: Arc::from(similarity),
            store,
            scope,
            settings,
            counters: Arc::new(DecisionCounters::new()),
            ledger: Arc::new(ExplorationLedger::new()),
        }
    }

    /// #704 gap 1: the decision tally this window has counted so far.
    ///
    /// Shared with every clone, so a driver holding a handle after `with_reasoning` reads the same
    /// numbers the loop wrote mid-run.
    #[must_use]
    pub fn decision_counters(&self) -> Arc<DecisionCounters> {
        Arc::clone(&self.counters)
    }

    /// #721: the model the directive and decision calls are made against.
    ///
    /// Exposed for the one summary line, which reports the directive counts **per model**: the
    /// whole finding behind the issue is that a name-answering model reads as a declining lesson
    /// set, and a count with no model beside it cannot be attributed to either.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The lessons the rewrite should be shown as "the set going in" (§9.3), or empty when the
    /// scope is cold or the gate is off.
    ///
    /// A read, never a write: the rewrite input needs the live set so it can be asked what to KEEP
    /// as well as what to add, and an empty answer is the honest one for a cold scope rather than a
    /// reason to skip the write — a first failed task is exactly the case stage 5 exists for.
    #[must_use]
    pub fn live_lessons(&self) -> Vec<Lesson> {
        if !self.settings.is_on() {
            return Vec::new();
        }
        LessonSet::load(self.store.as_ref(), self.scope.clone())
            .map(|set| set.lessons().to_vec())
            .unwrap_or_default()
    }

    /// **Write the lessons from a failed task** — stage 5's entry point, called once per run with
    /// the run's own ending.
    ///
    /// This is the write half of the design, and it is deliberately the window's method rather than
    /// an `Agent` method: the ending is known only after the loop returns, while the loop owns the
    /// handle it consults with mid-run. Sharing the `Arc`s (see the struct docs) lets the driver hold
    /// a handle for the write and hand another into [`crate::Agent::with_reasoning`].
    ///
    /// `outcome` is the run's [`crate::stop::TurnOutcome`] and `verified` its `RunResult::verified`:
    /// the mapping to a wall lives in [`attempt_outcome`] and is applied here, so no caller has to
    /// know the F-class table. An ending that maps to `None` is one of §5.2's three exclusions and
    /// writes nothing — reported as [`LessonSkip::EndingExcluded`], not as a silent success.
    ///
    /// `kind` is the caller's declaration of what this run is for: a scored evaluation writes
    /// nothing (`RunKind::Evaluation`), which is the switch that keeps a measurement from teaching.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn record_task_end(
        &self,
        kind: RunKind,
        outcome: &crate::stop::TurnOutcome,
        verified: bool,
        at_task_end: bool,
        rewrites_this_task: u32,
        final_state: String,
        wasted: String,
        choices: Vec<ChoiceLine>,
        evidence: Option<AttemptEvidence>,
        progressed: Option<Vec<(u64, bool)>>,
    ) -> LessonWrite {
        if !self.settings.is_on() {
            return LessonWrite::Skipped(LessonSkip::GateOff);
        }
        if !kind.may_write() {
            return LessonWrite::Skipped(LessonSkip::NotTraining);
        }
        let Some(ranked) = attempt_outcome(outcome, verified) else {
            return LessonWrite::Skipped(LessonSkip::EndingExcluded);
        };
        // The rewrite is shown the live set so it can be asked what to KEEP as well as what to
        // add; a cold scope passes an empty list rather than skipping the write, because a first
        // failed task is exactly the case this exists for.
        let input = RewriteInput::new(choices, final_state, ranked, wasted, self.live_lessons())
            // #752 candidate 1: attached only when the caller built one, which it does only with
            // its switch on. A `None` here is a rewrite that sees exactly what it saw before.
            .with_evidence(evidence)
            // #752 candidate 2: the per-step witnesses the code-side fill totals. Never rendered,
            // so a `None` here changes no byte of the message the writer is shown.
            .with_progressed(progressed);
        record_task_lessons(
            self.provider.as_ref(),
            &self.model,
            &recovery_spec(),
            self.store.as_ref(),
            &self.scope,
            self.settings,
            kind,
            ranked,
            at_task_end,
            rewrites_this_task,
            &input,
            // Jack's own domain parses strictly: one defect refuses the set and the ladder advances
            // (§9.3, D2). The maze's leniency is the other domain's and must not leak here.
            ParseStrictness::Strict,
        )
    }

    /// The switches this window was armed with.
    #[must_use]
    pub fn settings(&self) -> ReasoningSettings {
        self.settings
    }

    /// **Report a seed that is present but unusable** (#640 item 3), or `None` when the scope is
    /// either fine or simply empty.
    ///
    /// This exists because the two failure modes look identical from the outside. A hand-placed
    /// seed holding a generation line and **no** pointer line loads as empty, so the run spends zero
    /// calls and reads exactly like "the switch is off" or "there are no lessons". An experiment
    /// then reports "no effect" with full confidence. The gate is on in that situation, so the seed
    /// is supposed to be live; saying so loudly is the only thing that distinguishes the two.
    ///
    /// `None` when the gate is off (nothing is expected to load), when the scope holds nothing at
    /// all (the ordinary cold start), or when the store cannot be read (reported by the consult
    /// path, not here).
    #[must_use]
    pub fn seed_problem(&self) -> Option<String> {
        if !self.settings.is_on() {
            return None;
        }
        match LessonSet::load_seeded(self.store.as_ref(), self.scope.clone()) {
            // A cold scope (no generations, no pointer) is the ordinary starting state, not a
            // fault: `load_seeded` answers the empty set there and that is fine.
            Ok(_) => None,
            Err(err @ StoreError::SeedWithoutPointer { .. }) => {
                Some(format!("{err} (scope {})", self.scope.lesson_domain()))
            }
            Err(_) => None,
        }
    }

    /// The `(project, role, domain)` this window reads under.
    #[must_use]
    pub fn scope(&self) -> &LessonScope {
        &self.scope
    }

    /// Consult the domain for one done-or-continue decision.
    ///
    /// Returns `None` — and spends nothing at all — when the gate is off, when the scope has no
    /// live generation, when that generation holds no lessons, or when the store cannot be read.
    /// A store fault is treated as "no lessons here" rather than as an abstention: the loop is
    /// mid-run at a refusal, and inventing a verdict from a broken store would put a fabricated
    /// pick into the tally the A/B is read from.
    pub fn consult(&self, seq: u64, state: &DoneOrContinueState<'_>) -> Option<Consultation> {
        if !self.settings.is_on() {
            return None;
        }
        let live = match LessonSet::load_at_session_start(
            self.store.as_ref(),
            self.scope.clone(),
            self.settings,
        ) {
            Ok(live) => live?,
            Err(error) => {
                // #704 gap 1: a store that will not read is a DECISION that could not be taken,
                // not the same fact as a store with nothing in it. It stays non-fatal.
                self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
                self.counters.bump_store_failed();
                let line = decision_line(
                    DECISION_STORE_FAILED,
                    &error.to_string(),
                    seq,
                    Option::None,
                    &self.scope,
                );
                jack_provider::debug::log(&line);
                return None;
            }
        };
        if live.is_empty() {
            // A cold scope is a skip, and it is REPORTED: an armed run against an empty pointer is
            // the most common "the agent did nothing" case, and an unreported one is indis-
            // tinguishable from an unarmed run.
            self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
            jack_provider::debug::log(&decision_line(
                DECISION_SKIPPED,
                "no-live-lessons",
                seq,
                Option::None,
                &self.scope,
            ));
            return Option::None;
        }
        let Some(choice) = done_or_continue_choice(state, self.settings) else {
            self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
            jack_provider::debug::log(&decision_line(
                DECISION_SKIPPED,
                "no-choice",
                seq,
                Option::None,
                &self.scope,
            ));
            return Option::None;
        };
        // Dropping the auto traits here is the one coercion the seam needs: `consult` takes a plain
        // `&dyn Similarity`, while the window must keep its matcher `Send + Sync` to live on the
        // `Agent`. Named on a typed binding so the coercion is explicit rather than inferred.
        let similarity: &dyn Similarity = self.similarity.as_ref();
        let consultation = consult(
            seq,
            &choice,
            live.lessons(),
            &self.provider,
            &self.model,
            similarity,
            self.settings,
            // The done-or-continue domain arms no situation rule of its own: §5's rule is the
            // recovery arm's, and arming it here would make one decision pay for another's test.
            SituationRule::Off,
            &self.ledger,
        );
        self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
        // #752 candidate 3: an option this episode's consult PICKED is an option it has TAKEN, and
        // the "never taken" test reads that ledger. Recorded here, at the one seam every pick
        // passes, so an exploratory pick and a decided one both count — the fill can count a
        // `PREFER` for either, and which arm caused the taking is a separate question the record
        // already answers.
        if let Some(pick) = consultation
            .as_ref()
            .and_then(|c| c.verdict.pick.as_deref())
        {
            self.ledger.note_taken(&choice, pick);
        }
        if let Some(consultation) = consultation.as_ref() {
            let (kind, reason) = decision_kind(&consultation.record);
            self.counters.bump(kind);
            // #721: the same seam that classifies the DECISION also folds in what its directive
            // calls did, so the summary's four counts come from the loop that made the calls and
            // not from a reader re-parsing anything.
            self.counters.bump_directives(consultation.directives);
            jack_provider::debug::log(&decision_line(
                kind.as_str(),
                &reason,
                seq,
                Some(&consultation.record),
                &self.scope,
            ));
        }
        consultation
    }

    /// Consult the domain for one **recovery** decision — the choice after a failed call (§1.2).
    ///
    /// Same gate and same store path as [`Self::consult`], and the same "spend nothing" contract:
    /// `None` when the gate is off, when the scope has no live generation, when that generation
    /// holds no lessons, or when the store cannot be read. Only the choice and the situation rule
    /// differ, because the recovery domain is the one §5 arms.
    ///
    /// **A store that cannot be read is now SAID, not swallowed** (#640). It still answers `None`
    /// — lessons are an optimisation and must never fail the run that was learning from them — but
    /// the error is printed through [`store_problem_line`] first. The `.ok()` that used to be here
    /// made a broken store and a store with nothing to say produce the same silence, which is how
    /// an agent-on arm spent a whole batch recording zero choices while looking like a null result.
    ///
    /// The situation rule is armed from the **same** switch that governs the AVOID-removal path
    /// ([`ReasoningSettings::situation_match`]) rather than a switch of its own: §5's rule is one
    /// behaviour, and two switches for it would let a run claim it was on while the removal path
    /// was not listening.
    pub fn consult_recovery(&self, seq: u64, state: &RecoveryState<'_>) -> Option<Consultation> {
        if !self.settings.is_on() {
            return None;
        }
        let live = match LessonSet::load_at_session_start(
            self.store.as_ref(),
            self.scope.clone(),
            self.settings,
        ) {
            // `Ok(None)` is the gate-off case this function already answered above; a scope with no
            // live generation is the ordinary cold start and stays silent.
            Ok(live) => live?,
            Err(error) => {
                crate::diag::emit(&store_problem_line(
                    &self.scope.lesson_domain(),
                    &error.to_string(),
                ));
                // #704 gap 1: counted and logged as well as printed, so the tally the summary
                // renders agrees with the line this arm produced.
                self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
                self.counters.bump_store_failed();
                jack_provider::debug::log(&decision_line(
                    DECISION_STORE_FAILED,
                    &error.to_string(),
                    seq,
                    Option::None,
                    &self.scope,
                ));
                return None;
            }
        };
        if live.is_empty() {
            self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
            jack_provider::debug::log(&decision_line(
                DECISION_SKIPPED,
                "no-live-lessons",
                seq,
                Option::None,
                &self.scope,
            ));
            return Option::None;
        }
        let Some(choice) = recovery_choice(state, self.settings) else {
            self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
            jack_provider::debug::log(&decision_line(
                DECISION_SKIPPED,
                "no-choice",
                seq,
                Option::None,
                &self.scope,
            ));
            return Option::None;
        };
        // The closed list is projected from code, never restated here (§5.4).
        let situations = recovery_situations();
        let situation = if self.settings.situation_match {
            SituationRule::On {
                situations: &situations,
                current: state.current_situation,
            }
        } else {
            SituationRule::Off
        };
        let similarity: &dyn Similarity = self.similarity.as_ref();
        let consultation = consult(
            seq,
            &choice,
            live.lessons(),
            &self.provider,
            &self.model,
            similarity,
            self.settings,
            situation,
            &self.ledger,
        );
        self.counters.consults.fetch_add(1, AtomicOrdering::Relaxed);
        // #752 candidate 3: the same "this option was TAKEN" note the done-or-continue seam makes,
        // for the same reason — one ledger, written at both consult seams, so exploration cannot
        // re-force a kind the other domain already took this episode.
        if let Some(pick) = consultation
            .as_ref()
            .and_then(|c| c.verdict.pick.as_deref())
        {
            self.ledger.note_taken(&choice, pick);
        }
        if let Some(consultation) = consultation.as_ref() {
            let (kind, reason) = decision_kind(&consultation.record);
            self.counters.bump(kind);
            // #721: the same seam that classifies the DECISION also folds in what its directive
            // calls did, so the summary's four counts come from the loop that made the calls and
            // not from a reader re-parsing anything.
            self.counters.bump_directives(consultation.directives);
            jack_provider::debug::log(&decision_line(
                kind.as_str(),
                &reason,
                seq,
                Some(&consultation.record),
                &self.scope,
            ));
            // #640: one line per EMITTED directive — the ones that survived the checks and reached
            // the decision call, which is the set the A/B weighs (`verdict.directives`; the refused
            // ones are in `dropped` and steered nothing).
            //
            // The comparison is RAW and unconditional: `situation_match` never reads
            // `self.settings.situation_match`, so a default run — where the guard is off, as it is
            // in the whole of the #640 A/B — still splits directives by whether the lesson's `when`
            // names the situation this decision is in. `rule=` reports the guard's own arming
            // separately.
            let rule_armed = situation.is_live();
            for directive in &consultation.verdict.directives {
                // The cue lives on the lesson, not on the directive, so the live set is the
                // authority. A directive whose lesson is not in the live set has no cue to compare
                // and reports `unknown` rather than a guess.
                let cue = live
                    .lessons()
                    .iter()
                    .find(|lesson| lesson.id == directive.lesson_id)
                    .map_or("", |lesson| lesson.cue.as_str());
                jack_provider::debug::log(&directive_situation_line(
                    seq,
                    directive.verb,
                    &directive.lesson_id,
                    cue,
                    state.current_situation,
                    situation_match(&situations, state.current_situation, cue),
                    rule_armed,
                ));
            }
        }
        consultation
    }
}

/// The done-or-continue criteria from the state the stop-verify chain already holds (§2.2, §7.5).
///
/// This is the adapter the producer needs and nothing more: [`crate::verify::exercise`] already
/// answers "did the run exercise this named end-state", and that answer **is** the evidence a
/// criterion has. So the names come from the task statement and the flags come from the call log,
/// and no second notion of "evidence" is invented here.
///
/// Two rules are the crate's own and are reused rather than restated:
/// - an endpoint is named by the task's **own wording** (`named`), because that is the phrase the
///   steering text already uses, and an artifact by its filename;
/// - **`AttemptedFailed` does not count as evidence.** The target was touched and did not work,
///   which is the opposite of proving it, and [`crate::verify::exercise`] distinguishes it from
///   `Exercised` for exactly this reason.
///
/// A task that names no checkable end-state yields an empty vector, which the producer renders as
/// its own case ("the task names no acceptance criteria") rather than as an error: such a run has
/// nothing to prove and must never be blocked by this domain.
#[must_use]
pub fn done_or_continue_criteria(
    task: &crate::verify::TaskStatement,
    tools: &[crate::verify::ToolCall],
) -> Vec<(String, bool)> {
    crate::verify::exercise(task, tools)
        .into_iter()
        .map(|(criterion, exercise)| {
            let name = match &criterion {
                crate::verify::Criterion::Endpoint { named, .. } => named.clone(),
                crate::verify::Criterion::Artifact { name } => name.clone(),
            };
            // Only a call that reached the target and did not error is evidence.
            let has_evidence = exercise == crate::verify::Exercise::Exercised;
            (name, has_evidence)
        })
        .collect()
}

/// Feed one attempt's choice lines into the track record as [`TrackStep`]s (§9.7, §10).
///
/// `memories_held` is the **live set**, because a [`TrackStep`]'s source is keyed by the lesson's
/// **exact text** and a [`ChoiceLine`] carries only the lesson **id**. A directive whose lesson is
/// not in the live set contributes no source: the record counts what the agent was actually
/// holding, and an id with no text cannot be keyed.
///
/// Three rules are the spec's and each is pinned by a test:
///
/// - **The taken option's kind**, never the offered ones' (§9.7). An option shown and not taken
///   contributed nothing, so it is not a step.
/// - **A forced choice has no sources** (§9.7). No directive call happened, so nothing was obeyed.
/// - **`obeyed`** follows the directive's verb: a `PREFER` is obeyed when its label was taken, an
///   `AVOID` when its label was not.
///
/// `failed` is the one field the spec leaves to the producer for a Jack choice, and it has **two**
/// rules here (review point 4). The listener must not read them as one, because they answer
/// different questions:
///
/// 1. **`continue` / `investigate-more`: "the choice made no progress".** A step is failed when the
///    next choice of the same attempt shows the *same* code-known state. The comparison is over the
///    **SET of criteria with evidence** — not a count, and with asked-count and budget excluded,
///    because those move on their own and comparing them would call every step a failure.
/// 2. **`declare-done`: "the claim did not hold".** The rule above is wrong for this kind and would
///    report the opposite of the truth: a `declare-done` taken while unproven usually **ends the
///    run**, so there is no next choice, so the progress rule never marks it — and the block then
///    reads "declare-done: taken 12 times; 0 times the work it started did not land", telling the
///    rewriter that declare-done is safe. So a `declare-done` is failed when its claim did not
///    hold: the attempt it belongs to did **not** end [`Outcome::Completed`], or the next choice of
///    the same attempt shows the run carried on and the criteria are still open. That includes the
///    last step of the attempt, which is exactly the case the progress rule misses. See
///    [`done_or_continue_attempt`] for how the ending reaches this rule.
#[must_use]
pub fn done_or_continue_steps(lines: &[ChoiceLine], memories_held: &[Lesson]) -> Vec<TrackStep> {
    done_or_continue_steps_for_ending(lines, memories_held, None)
}

/// [`done_or_continue_steps`] with the attempt's **ending** supplied (review point 4).
///
/// The ending is what makes the `declare-done` rule decidable at the last step: without it the last
/// step has no next choice and nothing to fail on, which is the whole defect. `None` means the
/// caller does not know the ending yet, and then only the progress rule can fire — the
/// `declare-done` rule needs the ending and must not guess it. [`done_or_continue_attempt`] always
/// passes `Some`, so the record a rewrite is fed never takes that path.
#[must_use]
pub fn done_or_continue_steps_for_ending(
    lines: &[ChoiceLine],
    memories_held: &[Lesson],
    outcome: Option<Outcome>,
) -> Vec<TrackStep> {
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let kind = line.pick.as_ref().and_then(|label| {
                line.options
                    .iter()
                    .find(|option| &option.label == label)
                    .and_then(|option| option.kind.clone())
            });
            let next = lines.get(index.saturating_add(1));
            let failed = match kind.as_deref() {
                // Rule 2: an unproven `declare-done` whose claim did not hold, INCLUDING when it is
                // the last step and the run ended on it. A claim that held — the run ended
                // `completed`, or the next choice shows the criteria all proved — is not a failure.
                Some(DONE_OR_CONTINUE_DECLARE_DONE) => match next {
                    // There IS a next choice, so by construction the claim did not end the run. It
                    // held only if the state it was followed by shows every criterion proved; a
                    // surface that is still open means the claim was made on work that had not
                    // landed, which is the failure this rule exists to count.
                    Some(next) => state_evidence(&next.state) != Some(Evidence::Proved),
                    // The last step: only the attempt's ending can say whether the claim held.
                    None => outcome.is_some_and(|outcome| outcome != Outcome::Completed),
                },
                // Rule 1: the same evidence set at the next choice means the step made no progress.
                _ => next.is_some_and(|next| same_evidence(line, next)),
            };
            TrackStep {
                kind,
                failed,
                sources: if line.forced {
                    Vec::new()
                } else {
                    done_or_continue_sources(line, memories_held)
                },
            }
        })
        .collect()
}

/// The code-known state of a done-or-continue choice, as a **set of criteria with evidence**
/// (review point 4).
///
/// Deliberately not a count: the review rejected comparing "N of M unproven", because a step that
/// proves criterion 2 while losing criterion 1 has the same count and *has* progressed. The set is
/// what changed, so the set is what is compared. Asked-count and budget are not in here at all.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Evidence {
    /// The task names no acceptance criteria at all (review point 3): nothing can be proved, so an
    /// attempt on such a task can never show progress and must not feed the record.
    NoCriteria,
    /// Every named criterion has evidence — the code proof of completion.
    Proved,
    /// These criteria (by 1-based position) have no evidence yet. Sorted, so two renderings of the
    /// same set compare equal whatever order the state listed them in.
    Open(Vec<u32>),
}

/// Read `u32` from the start of `text`, after any leading whitespace.
fn leading_number(text: &str) -> Option<u32> {
    let digits: String = text
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The **set of criteria with evidence** at one step (review point 4).
///
/// The state a [`ChoiceLine`] carries is filled from [`Choice::known`], so this reads the fixed
/// lines [`done_or_continue_choice`] builds there — never the shown description, whose criterion
/// names are the task-specific target. What is compared is **which criteria have evidence**;
/// asked-count and budget are separate lines and are simply not read, so they cannot enter the
/// comparison.
///
/// `None` means the state is not in this shape (empty, or another domain's rendering). A comparison
/// that cannot read the set must not claim two steps are equal, and a `declare-done` followed by an
/// unreadable state must not be called proved.
fn state_evidence(state: &str) -> Option<Evidence> {
    if state.trim().is_empty() {
        return None;
    }
    let mut total: Option<u32> = None;
    let mut open: Option<u32> = None;
    let mut named: Option<Vec<u32>> = None;
    for line in state.lines() {
        let line = line.trim();
        if let Some(head) = line.strip_suffix("acceptance criteria named by the task") {
            total = leading_number(head);
        } else if let Some(head) = line.strip_suffix("of them have no evidence") {
            open = leading_number(head);
        } else if let Some(list) = line.strip_prefix("criteria without evidence:") {
            let positions: Vec<u32> = list
                .split(',')
                .filter_map(|item| item.trim().parse::<u32>().ok())
                .collect();
            named = Some(positions);
        }
    }
    // The no-criteria case is its own answer and not a failure: the task named nothing to prove.
    if total == Some(0) {
        return Some(Evidence::NoCriteria);
    }
    let open = open?;
    if open == 0 {
        return Some(Evidence::Proved);
    }
    // An open count with no list of which criteria it counts is not a state this renderer produces,
    // and guessing would let a `declare-done` be called proved on a state it did not prove.
    let mut positions = named?;
    if positions.is_empty() {
        return None;
    }
    positions.sort_unstable();
    positions.dedup();
    Some(Evidence::Open(positions))
}

/// Whether two steps show the **same set of criteria with evidence** (review point 4).
///
/// Read from the state rather than from a count, and with asked-count and budget excluded by
/// construction: [`state_evidence`] reads only the criteria lines. A step that is otherwise
/// identical but was asked a fourth time, or has less budget left, is **not** a different state.
/// That is the comparison the review requires; the count version it rejected would call a swap of
/// one proved criterion for another "progress".
fn same_evidence(left: &ChoiceLine, right: &ChoiceLine) -> bool {
    match (state_evidence(&left.state), state_evidence(&right.state)) {
        (Some(a), Some(b)) => a == b,
        // An unreadable state cannot be claimed equal: a false "no progress" would be recorded as a
        // failure against a step that may have gone fine.
        _ => false,
    }
}

/// The `ChoiceLine::state` text for a choice, as the producer fills it (review 4).
///
/// One named place, because the round trip `Choice::known` → [`ChoiceLine::state`] →
/// [`state_evidence`] is what every step rule rests on: the `declare-done` rule and the progress
/// rule both read the state back, in a fixed wording that [`state_evidence`] parses. The review's
/// gap was that the tests fed a hand-written copy of that shape, so a wording change could have made
/// every real state unreadable while the tests stayed green. Routing the fill through this function
/// and pinning the round trip is what closes it.
#[must_use]
pub fn done_or_continue_state_text(choice: &Choice) -> String {
    choice.known.join("\n")
}

/// Whether this attempt feeds the track record at all (review point 3).
///
/// A task that names no acceptance criteria raises the choice — it is a real decision — but nothing
/// can ever prove it complete, so its attempts would enter the block as failures of whatever was
/// chosen: noise that punishes every lesson on evidence that could not exist. The supervisor's
/// ruling is to keep raising the choice and **not feed the record**, which is what this answers.
///
/// Review 3: the fact comes from [`ChoiceLine::names_criteria`], which the **producer** sets, and
/// not from parsing the rendered state back. The parse version had two silent failures — an attempt
/// with no choice lines always fed, and one unreadable state dropped the whole attempt — and both
/// were the wrong half of a fact the producer already held. A line whose producer said nothing
/// (`None`) does not suppress the attempt: silence is not the claim "this task names nothing".
#[must_use]
pub fn done_or_continue_feeds_record(lines: &[ChoiceLine]) -> bool {
    !lines.iter().any(|line| line.names_criteria == Some(false))
}

/// The standing directives of one choice, resolved to lesson text and an obeyed flag (§9.7).
fn done_or_continue_sources(line: &ChoiceLine, memories_held: &[Lesson]) -> Vec<TrackSource> {
    let mut sources = Vec::new();
    for (lesson_id, raw, stood) in &line.memory {
        // Only a directive that STOOD shaped the choice; a dropped one was refused by a check and
        // never became an instruction the agent could obey.
        if !stood {
            continue;
        }
        let Some(lesson) = memories_held
            .iter()
            .find(|lesson| lesson.id.as_str() == lesson_id.as_str())
        else {
            continue;
        };
        let ParsedDirective::Instruction { verb, label, .. } = parse_directive(raw) else {
            continue;
        };
        let obeyed = match (verb, line.pick.as_deref()) {
            (DirectiveVerb::Prefer, Some(pick)) => pick == label.as_str(),
            (DirectiveVerb::Avoid, Some(pick)) => pick != label.as_str(),
            // No pick at all is neither obeyed nor disobeyed.
            (_, None) => false,
        };
        sources.push(TrackSource {
            lesson: lesson.instruction.trim().to_string(),
            obeyed,
        });
    }
    sources
}

/// One attempt of this domain, ready for [`TrackRecord::add_attempt`] (§9.7).
///
/// Only a **training** attempt is ever passed here; a held-out attempt is never counted, and that
/// is the caller's rule to honour.
/// Returns `None` when the task names no acceptance criteria (review point 3): such a task can never
/// be proved complete, so every one of its attempts would enter the block as a failure of whatever
/// was chosen — noise that punishes every lesson on evidence that could not exist. The choice is
/// still raised, because it is a real decision; only the record is spared.
#[must_use]
pub fn done_or_continue_attempt(
    lines: &[ChoiceLine],
    memories_held: &[Lesson],
    outcome: Outcome,
    moves: u64,
    set_number: u64,
) -> Option<TrackAttempt> {
    if !done_or_continue_feeds_record(lines) {
        return None;
    }
    Some(TrackAttempt {
        // The ending is handed to the step rule so the `declare-done` rule is decidable at the LAST
        // step of the attempt — the case the progress rule cannot see, and the one where a claim
        // made on unproven work has to be recorded as a failure (review point 4).
        steps: done_or_continue_steps_for_ending(lines, memories_held, Some(outcome)),
        outcome,
        moves,
        set_number,
    })
}

/// The lesson scope this domain writes under (§6.1, §6.2): `(project, role, done-or-continue)`.
///
/// The store namespace it produces is `jack-lessons/<project>/<role>/done-or-continue`, which is
/// deliberately **outside** the memory gate's facts prefix: a lesson is the agent's own experience,
/// not a fact about the world, so the facts supersession judge is the wrong judge for it.
#[must_use]
pub fn done_or_continue_scope(project: &str, role: &str) -> LessonScope {
    LessonScope {
        project: project.to_string(),
        role: role.to_string(),
        domain: DONE_OR_CONTINUE_DOMAIN_ID.to_string(),
    }
}

/// The rewrite input for this domain, with the counted block attached (§9.7).
///
/// A rewrite that carries a record sends the swapped system prompt and one that carries none sends
/// the domain's ordinary one, so attaching the block is what selects the prompt — the caller does
/// not set it. The block is rendered **now**, so it includes the attempt just added and any earlier
/// ones, and never a trial that has not been run yet.
#[must_use]
pub fn done_or_continue_rewrite_input(
    choices: Vec<ChoiceLine>,
    record: &TrackRecord,
    final_state: String,
    outcome: Outcome,
    wasted: String,
    lessons: Vec<Lesson>,
) -> RewriteInput {
    let block = record.render(&done_or_continue_track_record_wording(), &lessons);
    let mut input = RewriteInput::new(choices, final_state, outcome, wasted, lessons);
    input.track_record = Some(block);
    input
}

/// The done-or-continue domain's tests: the parameters, the off-by-default guarantee, the
/// code-rendered situation and the trace feed. Each names the spec rule it pins.
#[cfg(test)]
mod done_or_continue_tests {
    use super::*;

    fn on() -> ReasoningSettings {
        ReasoningSettings {
            gate: true,
            parts: false,
            fixed_rule: false,
            situation_match: false,
            // The two call ceilings are a deployment setting, not an arm: these tests exercise the
            // rules, so they take the tested defaults rather than pinning a number that would have
            // to be edited every time the ceiling is.
            ..Default::default()
        }
    }

    fn criteria(evidence: &[bool]) -> Vec<(String, bool)> {
        evidence
            .iter()
            .enumerate()
            .map(|(index, has)| (format!("criterion {index} wording"), *has))
            .collect()
    }

    fn state<'a>(criteria: &'a [(String, bool)]) -> DoneOrContinueState<'a> {
        DoneOrContinueState {
            goal_id: "goal-1",
            goal_summary: "serve the page on port 8080",
            criteria,
            budget_share_left: 18,
            asked: 0,
            changed_since_last_ask: None,
        }
    }

    /// §2.4: the domain declares the v1 table's values, and the two that decide how a Jack choice
    /// behaves — no completing kind and today's path when nothing stands — are the spec's.
    #[test]
    fn the_domain_declares_the_v1_parameter_values() {
        let spec = done_or_continue_spec();
        assert_eq!(spec.id, DONE_OR_CONTINUE_DOMAIN_ID);
        assert_eq!(
            spec.kinds,
            DONE_OR_CONTINUE_KINDS
                .iter()
                .map(|kind| (*kind).to_string())
                .collect::<Vec<_>>()
        );
        // §7.4.1, S1: completion is the code proof alone, so declare-done stays avoidable.
        assert!(spec.completing_kind.is_none());
        assert!(spec.knows_kind(DONE_OR_CONTINUE_DECLARE_DONE));
        // §8.1, N1: no standing directive hands the choice back to today's path.
        assert_eq!(spec.when_no_directive, WhenNoDirective::TodaysPath);
        assert_eq!(spec.decides, Decides::DecisionCall);
        // Review point 1a and note 34297: `out-of-budget` is LAST (the default pays for burning the
        // allowance), and the chosen `stopped-unproven` sits ABOVE `stalled-out`, because
        // `stalled-out` contains the turn cap — an ending a run reaches merely by never stopping
        // once `--max-turns` is set. `stuck` stays above `out-of-budget` because a stuck run at
        // least stopped spending.
        assert_eq!(spec.outcome_rank, DONE_OR_CONTINUE_OUTCOME_RANK.to_vec());
        assert_eq!(
            spec.outcome_rank,
            vec![
                Outcome::Completed,
                Outcome::StoppedUnproven,
                Outcome::StalledOut,
                Outcome::Stuck,
                Outcome::OutOfBudget
            ]
        );
        // Every eligible choice, 2 000 ms per choice (§8).
        assert!(matches!(spec.bounds.choices, ChoiceBound::Share(share) if share >= 1.0));
        assert!(matches!(
            spec.bounds.latency,
            LatencyBound::Budget {
                choice_ms: JACK_CHOICE_BUDGET_MS,
                ..
            }
        ));
        // A record is supplied, so the rewrite message carries the counted block (§9.7).
        assert!(spec.track_record.is_some());
        // The tie rule the domain runs (§9.5): a tie adopts the candidate.
        // Review point 5: this domain runs the strict-on-a-live-set rule, not the default. The
        // tested evidence is that `Candidate` adopted 23 of 26 rewrites and ended at 59 while the
        // strict rule adopted 7 of 17 and ended at 93.
        assert_eq!(DONE_OR_CONTINUE_TIE_RULE, TieRule::CandidateOnColdStart);
    }

    /// §13.1/§13.2: the switch is off by default, and off raises **no choice** — so there is
    /// nothing to match, nothing to journal and no call to make. [`consult`] early-returns on the
    /// same setting, so the producer and the call path cannot disagree about what "off" means.
    #[test]
    fn the_switch_is_off_by_default_and_off_raises_no_choice() {
        assert!(!ReasoningSettings::default().is_on());
        let criteria = criteria(&[true, false, false]);
        assert!(
            done_or_continue_choice(&state(&criteria), ReasoningSettings::default()).is_none(),
            "with the flag off the domain raises no choice at all"
        );
        // And it is on only when the switch is: one well-formed choice from the same state.
        let choice = done_or_continue_choice(&state(&criteria), on()).expect("a choice");
        assert_eq!(choice.options.len(), DONE_OR_CONTINUE_KINDS.len());
    }

    /// §7.5: the description carries the code-known situation, including the criterion names.
    #[test]
    fn the_descriptions_carry_the_code_known_situation() {
        let criteria = criteria(&[true, false, false]);
        let choice = done_or_continue_choice(&state(&criteria), on()).expect("a choice");
        let described = &choice.options[0].description;
        assert!(
            described.starts_with("A: declare-done - 2 of 3 criteria unproven ("),
            "the situation leads the description: {described}"
        );
        assert!(
            described.contains("criterion 2 `criterion 1 wording` has no evidence"),
            "the open criterion is named: {described}"
        );
        assert!(
            described.contains("18% of budget left"),
            "the budget share is stated: {described}"
        );
        // Review 2: the three BANDS are in the shown description too, not only in the match text.
        // The rewrite prompt tells the model to word `when` like the descriptions it is shown, and
        // `when` is what the per-option match runs against — a band the description never shows is a
        // trigger the model cannot write.
        assert!(
            described.contains("first time asked"),
            "the asked band is shown, not only matched: {described}"
        );
        assert!(
            described.contains("budget low"),
            "the budget band is shown, not only matched: {described}"
        );
        assert!(
            described.contains("no earlier ask to compare with"),
            "the state-change phrase is shown, not only matched: {described}"
        );
    }

    /// §7.5: the match text drops the task-specific target, so a similarity cannot be carried by a
    /// name. The kind and the situation survive.
    #[test]
    fn the_match_text_drops_the_criterion_names() {
        let criteria = criteria(&[true, false]);
        let choice = done_or_continue_choice(&state(&criteria), on()).expect("a choice");
        for option in &choice.options {
            assert!(
                !option.match_text.contains("criterion 1 wording"),
                "no target in the match text: {}",
                option.match_text
            );
            assert!(option
                .match_text
                .contains("1 of 2 acceptance criteria unproven"));
            assert!(option
                .match_text
                .contains(option.kind.as_deref().unwrap_or_default()));
        }
    }

    /// §7.4.1: only a code-proved acceptance surface is completing, and when one is proved the
    /// option it names is `declare-done` — an ordinary alternative that the proof, not the name,
    /// promotes.
    #[test]
    fn only_a_proved_acceptance_surface_is_completing() {
        let unproven = criteria(&[true, false, false]);
        let choice = done_or_continue_choice(&state(&unproven), on()).expect("a choice");
        assert!(
            choice.completing.is_none(),
            "an unproven surface completes nothing"
        );

        let proved = criteria(&[true, true, true]);
        let choice = done_or_continue_choice(&state(&proved), on()).expect("a choice");
        assert_eq!(
            choice.completing,
            Some(DONE_OR_CONTINUE_LABELS[0].to_string())
        );
        let taken = choice
            .option(choice.completing.as_deref().unwrap_or_default())
            .expect("the completing option is offered");
        assert_eq!(taken.kind.as_deref(), Some(DONE_OR_CONTINUE_DECLARE_DONE));
    }

    /// §7.4.1, S1: `declare-done` is an ordinary alternative, so a lesson may AVOID it while
    /// `continue` is on the table. The structural form of that claim: the choice validates with all
    /// three options in one alternative group and no completing kind declared by the domain.
    #[test]
    fn declare_done_stays_an_ordinary_alternative() {
        let criteria = criteria(&[true, false]);
        let choice = done_or_continue_choice(&state(&criteria), on()).expect("a choice");
        assert!(choice.domain.completing_kind.is_none());
        assert!(choice.validate().is_ok(), "the choice is well formed");
        for option in &choice.options {
            assert_eq!(option.relation, Relation::Alternative);
            assert_eq!(option.group.as_deref(), Some(DONE_OR_CONTINUE_GROUP));
            assert!(choice
                .domain
                .knows_kind(option.kind.as_deref().unwrap_or_default()));
        }
    }

    /// A task that names no acceptance surface still raises a choice — it is a real decision — and
    /// nothing is completing, so it never claims completion.
    #[test]
    fn a_task_with_no_named_criteria_completes_nothing() {
        let none: [(String, bool); 0] = [];
        let choice = done_or_continue_choice(&state(&none), on()).expect("a choice");
        assert!(choice.completing.is_none());
        assert!(choice.options[0]
            .description
            .contains("names no acceptance criteria"));
        assert!(choice.validate().is_ok());
    }

    /// §9.7, the trace feed: the wording phrases every ending this domain can reach, and a step
    /// record taken from the real choice is counted under its member kind.
    #[test]
    fn the_track_record_counts_real_steps_under_this_domains_kinds() {
        let wording = done_or_continue_track_record_wording();
        for outcome in [
            Outcome::Completed,
            Outcome::OutOfBudget,
            Outcome::StalledOut,
            Outcome::StoppedUnproven,
            Outcome::Stuck,
        ] {
            assert_ne!(
                wording.end_phrase(outcome),
                outcome.as_str(),
                "every ending is phrased in this domain's words"
            );
        }
        assert!(wording.line_1.contains("{n_attempts}"));

        let mut record = TrackRecord::new(&wording);
        assert_eq!(record.attempts(), 0);
        record.add_attempt(TrackAttempt {
            steps: vec![
                TrackStep {
                    kind: Some(DONE_OR_CONTINUE_DECLARE_DONE.to_string()),
                    failed: true,
                    sources: vec![TrackSource {
                        lesson: "do not declare the task done while an acceptance criterion still has no evidence".to_string(),
                        obeyed: false,
                    }],
                },
                TrackStep {
                    kind: Some(DONE_OR_CONTINUE_KINDS[1].to_string()),
                    failed: false,
                    sources: vec![],
                },
            ],
            outcome: Outcome::Completed,
            moves: 2,
            set_number: 1,
        });
        assert_eq!(record.attempts(), 1);
        let counted = record.to_value();
        assert_eq!(counted["kinds"][DONE_OR_CONTINUE_DECLARE_DONE]["taken"], 1);
        assert_eq!(
            counted["kinds"][DONE_OR_CONTINUE_DECLARE_DONE]["blocked"],
            1
        );
        assert_eq!(counted["kinds"][DONE_OR_CONTINUE_KINDS[1]]["taken"], 1);
    }

    fn held(id: &str, instruction: &str) -> Lesson {
        Lesson {
            id: id.into(),
            cue: "choosing whether to declare done".into(),
            instruction: instruction.into(),
            prefer: None,
            avoid: None,
            stored_rank: 0,
        }
    }

    fn line(
        state: &str,
        pick: &str,
        forced: bool,
        memory: Vec<(String, String, bool)>,
    ) -> ChoiceLine {
        ChoiceLine {
            seq: 0,
            state: state.into(),
            options: DONE_OR_CONTINUE_KINDS
                .iter()
                .zip(DONE_OR_CONTINUE_LABELS)
                .map(|(kind, label)| OptionLine {
                    label: label.to_string(),
                    kind: Some((*kind).to_string()),
                    description: format!("{label}: {kind}"),
                })
                .collect(),
            forced,
            taken: None,
            memory,
            pick: Some(pick.into()),
            outcome: None,
            result: None,
            cost: None,
            // Review 3: the tests set this per line when the task's criteria are the thing under
            // test; a line built here is an ordinary one, and the rendered state is not consulted.
            names_criteria: Some(true),
        }
    }

    /// §2.2, the adapter: the criteria a choice is raised on come from the verify chain's own
    /// answer. A named end-state the run exercised has evidence; one it never touched, or touched
    /// and it errored, has none.
    #[test]
    fn the_criteria_come_from_the_verify_chains_own_answer() {
        use crate::verify::{TaskStatement, ToolCall};
        let task = TaskStatement::from_text("serve the page on http://localhost:8080 and fetch it");
        assert!(!task.is_empty(), "the task names a checkable end-state");

        let untouched = done_or_continue_criteria(&task, &[]);
        assert_eq!(untouched.len(), 1);
        assert!(
            !untouched[0].1,
            "nothing was attempted, so nothing is proved"
        );

        let call = |failed| ToolCall {
            name: "bash".into(),
            failed,
            excerpt: String::new(),
            input: "curl -s http://localhost:8080/".into(),
            id: 0,
            wrote: false,
        };
        assert!(
            done_or_continue_criteria(&task, &[call(false)])[0].1,
            "a call that reached it and worked is evidence"
        );
        assert!(
            !done_or_continue_criteria(&task, &[call(true)])[0].1,
            "touched and errored is the opposite of proved"
        );
    }

    /// §9.7, the trace feed: the step is the option **taken**, a forced choice has no sources, and
    /// `obeyed` follows the verb — a PREFER is obeyed when its label was taken, an AVOID when it was
    /// not. A choice that returned the agent to the state it was in is the one marked failed.
    #[test]
    fn the_trace_feed_counts_the_taken_option_and_what_was_obeyed() {
        // Realistic lesson text: a lesson is a direct instruction in the rewriter's own voice, not
        // the directive line ("AVOID A: ...") the directive call carries (review, minor).
        let live_set = vec![
            held(
                "l0",
                "AVOID A: do not declare the task done while an acceptance criterion still has no evidence",
            ),
            held(
                "l1",
                "PREFER B: keep working while the run still has budget left",
            ),
        ];
        let stand = |id: &str, raw: &str| (id.to_string(), raw.to_string(), true);
        // The states are the shape the producer renders (`Choice::known`), because the set
        // comparison reads those lines: which criteria are open, not just how many.
        let open_two = "3 acceptance criteria named by the task\n\
                        2 of them have no evidence\n\
                        criteria without evidence: 2, 3\n\
                        18% of the run budget is left";
        let open_one_other = "3 acceptance criteria named by the task\n\
                              2 of them have no evidence\n\
                              criteria without evidence: 1, 3\n\
                              12% of the run budget is left";
        let open_one = "3 acceptance criteria named by the task\n\
                        1 of them have no evidence\n\
                        criteria without evidence: 3\n\
                        8% of the run budget is left";
        let lines = vec![
            // Declared done while the criteria were open, and the next choice shows them still
            // open: requirement 4 makes that THIS step's failure — rule 2, which asks only whether
            // the claim held, not whether the open set moved. The AVOID was disobeyed, and the
            // PREFER of `continue` was disobeyed too.
            line(
                open_two,
                "A",
                false,
                vec![
                    stand("l0", "AVOID A: do not declare the task done while an acceptance criterion still has no evidence"),
                    stand("l1", "PREFER B: keep working while the run still has budget left"),
                ],
            ),
            // Still open, so the claim above did not hold.
            line(open_one_other, "B", false, Vec::new()),
            // A forced step: no directive call happened, so nothing was obeyed.
            line(open_one, "B", true, Vec::new()),
        ];
        let steps = done_or_continue_steps(&lines, &live_set);
        assert_eq!(steps.len(), 3, "one step per choice");

        assert_eq!(
            steps[0].kind.as_deref(),
            Some(DONE_OR_CONTINUE_DECLARE_DONE),
            "the taken option's own kind, not a neighbour's"
        );
        assert!(
            steps[0].failed,
            "a declare-done followed by a still-open surface is that step's failure (rule 2)"
        );
        assert_eq!(steps[0].sources.len(), 2);
        assert_eq!(
            steps[0].sources[0],
            TrackSource {
                lesson: "AVOID A: do not declare the task done while an acceptance criterion still has no evidence".into(),
                obeyed: false,
            },
            "an AVOID of the option taken was disobeyed"
        );
        assert_eq!(
            steps[0].sources[1],
            TrackSource {
                lesson: "PREFER B: keep working while the run still has budget left".into(),
                obeyed: false,
            },
            "a PREFER of an option not taken was disobeyed"
        );

        assert_eq!(steps[1].kind.as_deref(), Some(DONE_OR_CONTINUE_KINDS[1]));
        assert!(!steps[1].failed, "the state moved on");
        assert!(
            !steps[2].failed,
            "the last step is never failed by this rule"
        );
        assert!(
            steps[2].sources.is_empty(),
            "a forced choice has no sources"
        );
    }

    /// §6.1/§6.2, the scope rule: lessons live under this domain's own scope, outside the memory
    /// gate's facts prefix.
    #[test]
    fn lessons_write_under_this_domains_own_scope() {
        let scope = done_or_continue_scope("jack", "implementer");
        assert_eq!(scope.domain, DONE_OR_CONTINUE_DOMAIN_ID);
        assert_eq!(
            scope.lesson_domain(),
            "jack-lessons/jack/implementer/done-or-continue"
        );
        assert!(
            scope.lesson_domain().starts_with("jack-lessons/"),
            "a lesson is experience, not a fact about the world"
        );
    }

    /// §9.7: attaching the counted block is what selects the swapped rewrite prompt, and a rewrite
    /// with no record keeps the domain's ordinary prompt byte for byte.
    #[test]
    fn the_rewrite_input_carries_the_block_that_swaps_the_prompt() {
        let domain = done_or_continue_spec();
        let lessons = vec![held(
            "l0",
            "PREFER B: when the acceptance criteria are still unproven, keep working rather than declaring the task done",
        )];
        let mut record = TrackRecord::new(&done_or_continue_track_record_wording());
        record.add_attempt(
            done_or_continue_attempt(&[], &lessons, Outcome::OutOfBudget, 3, 1)
                .expect("an attempt that feeds the record"),
        );

        let mut input = done_or_continue_rewrite_input(
            Vec::new(),
            &record,
            "the page never came up".into(),
            Outcome::OutOfBudget,
            "three turns".into(),
            lessons,
        );
        let block = input.track_record.clone().expect("the block is attached");
        assert!(
            block.contains("BIGGER PICTURE"),
            "the counted block is the reason the prompt swaps: {block}"
        );
        assert_eq!(
            rewrite_system_for(&domain, &input),
            done_or_continue_track_record_wording().rewrite_system_with_track,
            "a record selects the swapped prompt"
        );

        input.track_record = None;
        assert_eq!(
            rewrite_system_for(&domain, &input),
            domain.prompts.rewrite,
            "no record keeps the ordinary prompt"
        );
    }

    /// Item 7: the counted record outranks BOTH a lesson the agent holds and what an option's name or
    /// description *suggests*. The second half is the half that was lost: without it the rewriter will
    /// keep a lesson whose wording matches an option's label over a record that contradicts it.
    #[test]
    fn the_track_record_outranks_a_lesson_and_an_option_description() {
        let prompt = done_or_continue_track_record_wording().rewrite_system_with_track;
        assert!(
            prompt.contains("Where it disagrees with a lesson"),
            "the clause must name the lesson it outranks"
        );
        assert!(
            prompt.contains("or with what the name or description of an option"),
            "the clause must also outrank what an option's name or description suggests"
        );
        assert!(
            prompt.contains("the track record is right"),
            "naming the sources is not the rule; the rule is which one wins"
        );
    }

    /// Item 6: v1 learns only where the task replays. An unreplayable candidate has no trial, so it
    /// is `rejected-untrialled` and never goes live — a lesson set cannot be built out of a task
    /// that could not be run twice, which is the only evidence a comparison would rest on.
    #[test]
    fn learning_happens_only_where_the_task_replays() {
        // No replay ⇒ no trial ⇒ the candidate is refused, whatever its ending looked like.
        let no_replay = TrialRun::untrialled((Outcome::Completed, 1));
        let decided = consider_adoption(
            no_replay,
            &done_or_continue_spec().outcome_rank,
            // Even a cold start, which adopts ties, cannot adopt what was never trialled.
            done_or_continue_phase_budget(0, RunKind::Training),
        );
        assert_eq!(decided.reason, AdoptionReason::Untrialled);
        assert!(
            !decided.adopted,
            "an unreplayable task produces no comparison, so it teaches nothing"
        );

        // A replay does get trialled, and the trial is what the adoption decision reads.
        let replayed = TrialRun::first((Outcome::Stuck, 20), (Outcome::Completed, 9));
        let decided = consider_adoption(
            replayed,
            &done_or_continue_spec().outcome_rank,
            done_or_continue_phase_budget(0, RunKind::Training),
        );
        assert!(decided.adopted, "a replayable, better candidate goes live");
    }

    /// Item 6, the ordering half: the attempt is measured against the record **before** the adoption
    /// decision, so the block a rewrite sees already contains the attempt that decided it. The
    /// producer makes that structural — an attempt is built from the trace, and only then is it added.
    #[test]
    fn the_attempt_enters_the_record_before_the_rewrite_is_built() {
        let wording = done_or_continue_track_record_wording();
        let mut record = TrackRecord::new(&wording);
        assert_eq!(
            record.attempts(),
            0,
            "a unit starts with no counted attempts"
        );

        let transcript = vec![line(&known(&[2, 3], 3, 18), "B", false, Vec::new())];
        let attempt = done_or_continue_attempt(&transcript, &[], Outcome::Stuck, 4, 1)
            .expect("an attempt with criteria feeds the record");
        record.add_attempt(attempt);
        assert_eq!(
            record.attempts(),
            1,
            "the attempt is in the record before any rewrite is derived from it"
        );

        // And the block a rewrite is handed counts it, so the rewriter sees the attempt it is
        // rewriting FROM rather than one attempt behind.
        let input = done_or_continue_rewrite_input(
            transcript,
            &record,
            "the page never came up".into(),
            Outcome::Stuck,
            "four turns".into(),
            Vec::new(),
        );
        let block = input.track_record.expect("the block is attached");
        assert!(
            block.contains("over all 1 tasks") || block.contains(" 1 "),
            "the block counts the attempt just added: {block}"
        );
    }

    /// A state string in the exact shape `Choice::known` renders, so a test drives the same lines
    /// the producer emits rather than a paraphrase of them.
    fn known(open: &[u32], total: usize, share: u32) -> String {
        let mut lines = vec![
            format!("{total} acceptance criteria named by the task"),
            format!("{} of them have no evidence", open.len()),
        ];
        if !open.is_empty() {
            lines.push(format!(
                "criteria without evidence: {}",
                open.iter()
                    .map(|position| position.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(format!("{share}% of the run budget is left"));
        lines.join("\n")
    }

    fn state_with<'a>(
        criteria: &'a [(String, bool)],
        asked: u32,
        budget: u32,
        changed: Option<bool>,
    ) -> DoneOrContinueState<'a> {
        DoneOrContinueState {
            goal_id: "goal-1",
            goal_summary: "serve the page on port 8080",
            criteria,
            budget_share_left: budget,
            asked,
            changed_since_last_ask: changed,
        }
    }

    /// Review 1a: inside the SAME ending, the attempt that spent less wins. Without this term
    /// "never stop, burn the whole allowance" is never ranked below stopping, so the only lesson the
    /// domain could teach is a one-line code rule.
    #[test]
    fn a_cheaper_attempt_inside_the_same_ending_is_the_better_one() {
        let spec = done_or_continue_spec();
        let rank = &spec.outcome_rank;
        // Under the maze's recorded rule the two are a tie whatever their step counts...
        assert_eq!(
            attempt_order((Outcome::OutOfBudget, 40), (Outcome::OutOfBudget, 55), rank),
            Ordering::Equal,
            "the maze's rule does not rank one out-of-budget run above another"
        );
        // ...and under this domain's rule the run that burned less is better.
        assert_eq!(
            attempt_order_under(
                (Outcome::OutOfBudget, 40),
                (Outcome::OutOfBudget, 55),
                rank,
                CostTieBreak::SameEnding { margin_percent: 20 }
            ),
            Ordering::Greater,
            "same ending, less budget used: the cheaper attempt is better"
        );
        // The term reaches every ending, not just `completed` — this is the load-bearing part.
        assert_eq!(
            attempt_order_under(
                (Outcome::StalledOut, 30),
                (Outcome::StalledOut, 80),
                rank,
                CostTieBreak::SameEnding { margin_percent: 20 }
            ),
            Ordering::Greater,
            "a cap that ended a run sooner cost the run less"
        );
        // An exact-equal pair is still a tie, so `TieRule` stays a decision about noise.
        assert_eq!(
            attempt_order_under(
                (Outcome::Stuck, 12),
                (Outcome::Stuck, 12),
                rank,
                CostTieBreak::SameEnding { margin_percent: 20 }
            ),
            Ordering::Equal
        );
    }

    /// Review 1a-i: the cost term has a NOISE MARGIN, so a one-step difference is a tie and the
    /// domain's tie rule decides — rather than the cost term adopting a candidate that merely
    /// failed a step sooner. Both cases are the review's own numbers.
    #[test]
    fn a_one_step_difference_inside_the_same_ending_is_a_tie_but_a_large_one_is_not() {
        let rank = &done_or_continue_spec().outcome_rank;
        let cost = CostTieBreak::SameEnding {
            margin_percent: DONE_OR_CONTINUE_COST_MARGIN_PERCENT,
        };

        // 220 vs 215 is a 2.3% gap, inside the 20% band: a tie, so with a LIVE set
        // `CandidateOnColdStart` keeps the incumbent rather than adopting on noise.
        assert_eq!(
            attempt_order_under((Outcome::Stuck, 215), (Outcome::Stuck, 220), rank, cost),
            Ordering::Equal,
            "a 5-step gap on a 220-step run is noise, not a better attempt"
        );
        let live = consider_adoption(
            TrialRun {
                candidate: Some((Outcome::Stuck, 215)),
                incumbent: (Outcome::Stuck, 220),
                cold_start: false,
            },
            rank,
            done_or_continue_phase_budget(0, RunKind::Training),
        );
        assert!(
            !live.adopted,
            "inside the margin with a live set, the incumbent stays"
        );
        assert_eq!(live.reason, AdoptionReason::Tie);

        // 220 vs 61 is a 72% gap, well outside it: the candidate really is cheaper, so it wins.
        assert_eq!(
            attempt_order_under((Outcome::Stuck, 61), (Outcome::Stuck, 220), rank, cost),
            Ordering::Greater,
            "a 72% gap is a real saving, not noise"
        );
        let outside = consider_adoption(
            TrialRun {
                candidate: Some((Outcome::Stuck, 61)),
                incumbent: (Outcome::Stuck, 220),
                cold_start: false,
            },
            rank,
            done_or_continue_phase_budget(0, RunKind::Training),
        );
        assert!(
            outside.adopted,
            "a candidate cheaper by more than the margin wins"
        );
        assert_eq!(outside.reason, AdoptionReason::Better);
    }

    /// Review 1a, the rank change: `out-of-budget` is the WORST unfinished ending, so burning the
    /// allowance never beats stopping short. The default paid for burning.
    #[test]
    fn out_of_budget_is_the_worst_unfinished_ending() {
        let spec = done_or_continue_spec();
        let rank = &spec.outcome_rank;
        // The default Jack order ranks out-of-budget ABOVE stalled-out; this domain reverses it.
        let default = jack_domain_spec("ladder", &["retry"], "recovery");
        assert_eq!(
            attempt_order(
                (Outcome::OutOfBudget, 2),
                (Outcome::StalledOut, 90),
                &default.outcome_rank
            ),
            Ordering::Greater,
            "the default pays for burning the allowance"
        );
        assert_eq!(
            attempt_order((Outcome::OutOfBudget, 2), (Outcome::StalledOut, 90), rank),
            Ordering::Less,
            "here burning the allowance is worse than being stopped while still working"
        );
        assert_eq!(
            attempt_order((Outcome::Stuck, 2), (Outcome::OutOfBudget, 90), rank),
            Ordering::Greater,
            "a stuck run at least stopped spending, so it outranks a burned allowance"
        );
    }

    /// The merge condition's new row: "stopped with criteria still unproven" is a CHOSEN ending the
    /// stop path really produces — the refusal limit accepting an unproven end of turn — and it
    /// ranks below `completed`, above `stuck` (the run was not out of ideas) and above
    /// `out-of-budget` (it did not burn the allowance).
    ///
    /// **Follow-up to review note 34297:** it also ranks ABOVE `stalled-out`. The earlier order put
    /// the harness cap above the chosen stop, and `stalled-out` includes the turn cap — so with
    /// `--max-turns` set, "never stop" reached the second-best class and beat every chosen stop.
    /// A chosen stop now outranks every wall.
    #[test]
    fn stopped_unproven_sits_between_completed_and_the_two_failures() {
        let rank = &done_or_continue_spec().outcome_rank;

        assert_eq!(
            attempt_order(
                (Outcome::StoppedUnproven, 12),
                (Outcome::Completed, 90),
                rank
            ),
            Ordering::Less,
            "it did not prove the goal, so it ranks below completed however cheap it was"
        );
        assert_eq!(
            attempt_order((Outcome::StoppedUnproven, 90), (Outcome::Stuck, 2), rank),
            Ordering::Greater,
            "it stopped of its own accord, not because it was out of ideas"
        );
        assert_eq!(
            attempt_order(
                (Outcome::StoppedUnproven, 90),
                (Outcome::OutOfBudget, 2),
                rank
            ),
            Ordering::Greater,
            "it did not burn the allowance, which is the ending this domain ranks last"
        );
        // Note 34297: the chosen stop is now ABOVE the harness cap too. The cap is still an honest
        // early stop rather than a failure, but it is a WALL the agent reaches by not choosing, so a
        // run that DECIDED to stop must outrank it however cheap the wall was.
        assert_eq!(
            attempt_order(
                (Outcome::StoppedUnproven, 90),
                (Outcome::StalledOut, 2),
                rank
            ),
            Ordering::Greater,
            "a chosen stop outranks the harness cap, even the cheaper one"
        );
    }

    /// Review note 34297's required test: **(never-stop ending, any cost) ranks strictly BELOW
    /// (stopped-unproven, any cost).**
    ///
    /// "Never stop" is not one ending, so both plausible walls are pinned:
    ///
    /// - **`OutOfBudget`** — the wall a run hits with the DEFAULT flags. There is no turn cap unless
    ///   the operator set one (`AgentConfig::max_turns` defaults to `None`, `agent.rs`:81-84, :219;
    ///   the cap arm is `agent.rs`:3797-3808 and only fires when `--max-turns` was passed through
    ///   `crates/jack-cli/src/main.rs`:1879, :2038), so a run that simply never stops spends the
    ///   `--timeout` clock ceiling instead (`run_budget`, `crates/jack-cli/src/turn.rs`:2396-2400;
    ///   `agent.rs`:5244-5258). That is the burned allowance.
    /// - **`StalledOut`** — the wall it hits when `--max-turns` WAS set. This is the case the note
    ///   found: `stalled-out` sat above the chosen stop, so the second-best class was reachable by
    ///   refusing to stop.
    ///
    /// **`Stuck`** is the third way to arrive somewhere unfinished by not stopping: a run that
    /// circles without progress. The same invariant must hold for it, so it is in the loop below —
    /// the reviewer's follow-up on !1680.
    ///
    /// In both directions the cheap-wall / dear-chosen pair is asserted as well as the dear-wall /
    /// cheap-chosen one, so the invariant cannot be satisfied by a cost term instead of by the rank:
    /// `attempt_order` compares steps ONLY inside `Completed`, so every other class is `Equal` on
    /// cost and the rank alone decides.
    #[test]
    fn a_chosen_stop_outranks_any_ending_reachable_by_never_stopping() {
        let rank = &done_or_continue_spec().outcome_rank;

        for never_stop in [Outcome::OutOfBudget, Outcome::StalledOut, Outcome::Stuck] {
            let wall = never_stop.as_str();
            // A wall reached in 2 steps must still lose to a chosen stop taken in 900.
            assert_eq!(
                attempt_order((never_stop, 2), (Outcome::StoppedUnproven, 900), rank),
                Ordering::Less,
                "{wall}: a cheap never-stop ending must rank below a dear chosen stop"
            );
            // And a wall reached in 900 steps loses to a chosen stop taken in 2.
            assert_eq!(
                attempt_order((never_stop, 900), (Outcome::StoppedUnproven, 2), rank),
                Ordering::Less,
                "{wall}: a dear never-stop ending must rank below a cheap chosen stop"
            );
            // The reverse direction, so the invariant is a strict one and not an accident of which
            // side the arguments are on.
            assert_eq!(
                attempt_order((Outcome::StoppedUnproven, 2), (never_stop, 900), rank),
                Ordering::Greater,
                "{wall}: the chosen stop is the better attempt from either side"
            );
            // The cost rule's placement, restated per wall: inside a non-`Completed` class the step
            // count decides nothing, so these are ties for the domain's tie rule to settle.
            assert_eq!(
                attempt_order((never_stop, 2), (never_stop, 900), rank),
                Ordering::Equal,
                "{wall}: steps must not rank one wall above another"
            );
            // The invariant must also hold on the REAL adoption path, which is
            // `attempt_order_under` under this domain's cost rule — `SameEnding { margin_percent:
            // 20 }` (`done_or_continue_phase_budget`) — not under `attempt_order`'s `CompletedOnly`
            // default. Because a class difference is compared before cost, the margin can never
            // pull a cheap never-stop ending up to a dear chosen stop: the rank alone decides.
            assert_eq!(
                attempt_order_under(
                    (never_stop, 2),
                    (Outcome::StoppedUnproven, 900),
                    rank,
                    CostTieBreak::SameEnding {
                        margin_percent: DONE_OR_CONTINUE_COST_MARGIN_PERCENT
                    }
                ),
                Ordering::Less,
                "{wall}: the 20% margin must not lift a cheap never-stop ending above a \
                 chosen stop"
            );
        }
    }

    /// The merge condition: the second line shows a count for EVERY ending and the counts sum to
    /// the number of tasks. The old line counted three of five, so `stalled-out` and
    /// `stopped-unproven` were invisible and the numbers did not add up.
    #[test]
    fn the_count_line_counts_every_ending_and_the_counts_sum_to_the_tasks() {
        let wording = done_or_continue_track_record_wording();
        let mut record = TrackRecord::new(&wording);
        let endings = [
            Outcome::Completed,
            Outcome::StalledOut,
            Outcome::StoppedUnproven,
            Outcome::Stuck,
            Outcome::OutOfBudget,
        ];
        for (index, outcome) in endings.iter().enumerate() {
            for _ in 0..=index {
                record.add_attempt(TrackAttempt {
                    steps: vec![TrackStep {
                        kind: Some(DONE_OR_CONTINUE_KINDS[1].to_string()),
                        failed: false,
                        sources: vec![],
                    }],
                    outcome: *outcome,
                    moves: 2,
                    set_number: 1,
                });
            }
        }

        let block = record.render(&wording, &[]);
        let line_2 = block
            .lines()
            .find(|line| line.starts_with("Tasks: "))
            .expect("the count line");
        assert_eq!(record.attempts(), 15);
        // No unknown placeholder survived: `fill` leaves one as a literal brace, which would put
        // `{n_unproven}` in the block the agent reads.
        assert!(
            !line_2.contains('{'),
            "every placeholder must be filled: {line_2}"
        );
        // The five counts are all shown, in the domain's words, and sum to the task count.
        let expected = "Tasks: 1 met their acceptance criteria, 2 were still working when the \
                        harness stopped them, 3 stopped with criteria still unproven, 4 made no \
                        progress, 5 burned their whole allowance.";
        assert!(
            line_2.starts_with(expected),
            "the line counts every ending: {line_2}"
        );
    }

    /// Review 2: the match text carries the bands a lesson can be CONDITIONAL on — otherwise every
    /// ask of a task that is not moving matches identically and a lesson has nothing to grip.
    #[test]
    fn the_match_text_carries_the_bands_a_lesson_can_be_conditional_on() {
        let criteria = criteria(&[true, false]);
        let text = |asked, budget, changed| {
            let state = state_with(&criteria, asked, budget, changed);
            done_or_continue_choice(&state, on())
                .expect("a choice")
                .options[0]
                .match_text
                .clone()
        };

        // Asked bands: first time / asked before / asked 3+.
        assert!(text(0, 18, None).contains("first time asked"));
        assert!(text(1, 18, None).contains("asked before"));
        assert!(text(9, 18, None).contains("asked 3+ times"));
        // Budget bands, not the figure.
        assert!(text(0, 90, None).contains("budget high"));
        assert!(text(0, 10, None).contains("budget low"));
        assert!(
            !text(0, 90, None).contains("90%"),
            "the band replaces the exact share, which is not a learnable feature"
        );
        // Whether the code-known state moved since the last ask.
        assert!(text(1, 18, Some(true)).contains("changed since the last ask"));
        assert!(text(1, 18, Some(false)).contains("unchanged since the last ask"));
        // A first ask must not claim "unchanged" — it has nothing to compare with.
        let first = text(0, 18, None);
        assert!(first.contains("no earlier ask to compare with"));
        assert!(!first.contains("unchanged"));
    }

    /// Review 3: a task that names no acceptance criteria raises the choice but must not feed the
    /// record — every one of its attempts would otherwise enter as a failure of whatever was chosen.
    ///
    /// The fact is the **producer's** (`names_criteria`), not a re-parse of the rendered state. The
    /// two are pinned separately below: a state that happens to render as "no criteria" must not
    /// make the decision, and a producer that says nothing must not suppress an attempt either.
    #[test]
    fn a_task_that_names_no_criteria_does_not_feed_the_record() {
        // The producer says this task names nothing, whatever the state renders as.
        let barren = line(&known(&[], 0, 18), "B", false, Vec::new()).with_names_criteria(false);
        assert!(
            !done_or_continue_feeds_record(std::slice::from_ref(&barren)),
            "nothing could ever prove this task complete, so its attempts are noise"
        );

        // A task WITH criteria feeds normally.
        let with = line(&known(&[2, 3], 3, 18), "B", false, Vec::new()).with_names_criteria(true);
        assert!(done_or_continue_feeds_record(std::slice::from_ref(&with)));

        // The rendered state is NOT consulted: this line renders the no-criteria state but the
        // producer says the task names criteria, and the producer wins.
        let says_named = line(&known(&[], 0, 18), "B", false, Vec::new()).with_names_criteria(true);
        assert!(
            done_or_continue_feeds_record(&[says_named]),
            "the producer's fact decides, not the rendering"
        );

        // Silence is not the claim "names nothing": a producer that did not say does not suppress.
        let silent = ChoiceLine {
            names_criteria: None,
            ..line(&known(&[], 0, 18), "B", false, Vec::new())
        };
        assert!(
            done_or_continue_feeds_record(&[silent]),
            "not saying is not the same as saying there are none"
        );

        // And the attempt producer actually REFUSES on a no-criteria trace — it is not enough for the
        // predicate to answer correctly, because the refusal is what keeps the block clean.
        let attempted = done_or_continue_attempt(
            std::slice::from_ref(&barren),
            &[],
            Outcome::OutOfBudget,
            3,
            1,
        );
        assert!(
            attempted.is_none(),
            "a no-criteria trace must not become an attempt: every such attempt would enter the \
             block as a failure of whatever was chosen"
        );

        // A trace WITH criteria still produces an attempt, so the refusal is about the fact and not
        // about traces in general.
        assert!(
            done_or_continue_attempt(std::slice::from_ref(&with), &[], Outcome::Stuck, 1, 1)
                .is_some(),
            "an ordinary attempt is produced"
        );
    }

    /// Review 3, the counting half: a refusal is silent in the block, so the record counts it
    /// beside itself — otherwise "this task names nothing" is indistinguishable from "the producer
    /// never ran".
    #[test]
    fn a_refused_attempt_is_counted_beside_the_record() {
        let mut record = TrackRecord::new(&done_or_continue_track_record_wording());
        let barren = line(&known(&[], 0, 18), "B", false, Vec::new()).with_names_criteria(false);
        let with = line(&known(&[2, 3], 3, 18), "B", false, Vec::new());

        assert!(
            !record.add_attempt_or_note_refusal(&[barren], &[], Outcome::OutOfBudget, 3, 1),
            "the no-criteria trace is refused"
        );
        assert_eq!(record.attempts(), 0, "and nothing enters the block");
        assert_eq!(record.attempts_not_fed(), 1, "but the refusal is counted");

        assert!(
            record.add_attempt_or_note_refusal(&[with], &[], Outcome::Stuck, 4, 1),
            "an ordinary attempt is admitted"
        );
        assert_eq!(record.attempts(), 1);
        assert_eq!(
            record.attempts_not_fed(),
            1,
            "admitting one does not clear the refusal count"
        );

        // The count is exposed in the record's own value, so a journal reader sees it.
        assert_eq!(
            record.to_value()["attempts_not_fed"],
            serde_json::json!(1),
            "the refusal is visible beside the record"
        );
    }

    /// Review 4, the round trip: the state the STEP RULES read is the state the PRODUCER emits.
    ///
    /// The gap was that every rule test fed a hand-written copy of the shape, so a wording change in
    /// [`done_or_continue_choice`] could have made every real state unreadable — `state_evidence`
    /// returning `None`, which makes the progress rule never fire and the `declare-done` rule call an
    /// unreadable state unproved — while the tests stayed green. This builds the state the way the
    /// producer does, through the one named fill point, and checks it reads back as the three
    /// answers the rules depend on.
    #[test]
    fn the_state_the_rules_read_round_trips_from_the_choice_the_producer_emits() {
        // A partly proved surface: the rules must see WHICH criteria are open, not just how many.
        let open_criteria = criteria(&[true, false, false]);
        let choice =
            done_or_continue_choice(&state(&open_criteria), on()).expect("a choice is raised");
        let text = done_or_continue_state_text(&choice);
        assert_eq!(
            state_evidence(&text),
            Some(Evidence::Open(vec![2, 3])),
            "the emitted state reads back as the open set: {text:?}"
        );

        // A fully proved surface: the code proof of completion.
        let proved = criteria(&[true, true]);
        let choice = done_or_continue_choice(&state(&proved), on()).expect("a choice is raised");
        assert_eq!(
            state_evidence(&done_or_continue_state_text(&choice)),
            Some(Evidence::Proved),
            "a proved surface reads as proved"
        );

        // A task that names nothing: its own answer, not a read failure.
        let none: Vec<(String, bool)> = Vec::new();
        let choice =
            done_or_continue_choice(&state(&none), on()).expect("a choice is still raised");
        assert_eq!(
            state_evidence(&done_or_continue_state_text(&choice)),
            Some(Evidence::NoCriteria),
            "a task naming no criteria is its own answer"
        );

        // And the comparison the progress rule makes works on two REAL states: proving one more
        // criterion is progress, while a swap of one proved criterion for another is not.
        let step = |evidence: &[(String, bool)]| ChoiceLine {
            state: done_or_continue_state_text(
                &done_or_continue_choice(&state(evidence), on()).expect("a choice"),
            ),
            ..line("", "B", false, Vec::new())
        };
        assert!(
            !same_evidence(
                &step(&criteria(&[true, false])),
                &step(&criteria(&[true, true]))
            ),
            "proving the last criterion is progress"
        );
        assert!(
            !same_evidence(
                &step(&criteria(&[true, false])),
                &step(&criteria(&[false, true]))
            ),
            "one proved for another is a DIFFERENT set: a count would call it unchanged, which is \
             exactly why the set is compared"
        );
    }

    /// Review 4: a `declare-done` whose claim did not hold is THAT step's failure — including when it
    /// is the last step, which is exactly the case the progress rule cannot see.
    #[test]
    fn a_declare_done_that_did_not_hold_is_failed_even_as_the_last_step() {
        let open = known(&[2, 3], 3, 18);
        let lines = vec![line(&open, "A", false, Vec::new())];

        // The run did not end `completed` by it: the claim did not hold, and there is no next
        // choice to compare against — so only the ending can decide, and it does.
        let did_not_hold =
            done_or_continue_steps_for_ending(&lines, &[], Some(Outcome::OutOfBudget));
        assert_eq!(did_not_hold.len(), 1);
        assert!(
            did_not_hold[0].failed,
            "an unproven declare-done that ended the run unfinished is a failure"
        );

        // The claim held: the run ended `completed` by it.
        let held = done_or_continue_steps_for_ending(&lines, &[], Some(Outcome::Completed));
        assert!(
            !held[0].failed,
            "a claim that held is not a failure of the step that made it"
        );

        // With no ending supplied the rule must not guess.
        let unknown = done_or_continue_steps_for_ending(&lines, &[], None);
        assert!(
            !unknown[0].failed,
            "the declare-done rule needs the ending and does not invent one"
        );
    }

    /// Review 4: the compared state is the **SET** of criteria with evidence, not the count, and
    /// asked-count and budget are excluded — otherwise real progress reads as a failure.
    #[test]
    fn the_compared_state_is_the_evidence_set_not_a_count() {
        // Same count (two open), different criteria: this is progress a count would call a tie.
        let swapped = [
            line(&known(&[2, 3], 3, 18), "B", false, Vec::new()),
            line(&known(&[1, 3], 3, 12), "B", false, Vec::new()),
        ];
        let steps = done_or_continue_steps(&swapped, &[]);
        assert!(
            !steps[0].failed,
            "a different set of open criteria is not the same state"
        );

        // An IDENTICAL set, with different asked-count and budget, is the same state.
        let same = [
            line(&known(&[2, 3], 3, 18), "B", false, Vec::new()),
            line(&known(&[2, 3], 3, 4), "B", false, Vec::new()),
        ];
        let steps = done_or_continue_steps(&same, &[]);
        assert!(
            steps[0].failed,
            "an unchanged evidence set means the step made no progress, whatever the budget says"
        );

        // A proved surface differs from an open one.
        let proved = [
            line(&known(&[2, 3], 3, 18), "B", false, Vec::new()),
            line(&known(&[], 3, 10), "B", false, Vec::new()),
        ];
        let steps = done_or_continue_steps(&proved, &[]);
        assert!(!steps[0].failed, "proving every criterion is progress");
    }

    /// Review, minor: a step that carries no kind falls to the catch-all, which here is one of the
    /// domain's OWN kinds — so the number is counted and exposed rather than silently inflating
    /// `continue`'s `taken` count.
    #[test]
    fn steps_with_no_kind_are_counted_and_exposed() {
        let mut record = TrackRecord::new(&done_or_continue_track_record_wording());
        record.add_attempt(TrackAttempt {
            steps: vec![
                TrackStep {
                    kind: None,
                    failed: false,
                    sources: Vec::new(),
                },
                TrackStep {
                    kind: Some(DONE_OR_CONTINUE_KINDS[1].to_string()),
                    failed: false,
                    sources: Vec::new(),
                },
            ],
            outcome: Outcome::Stuck,
            moves: 1,
            set_number: 1,
        });
        assert_eq!(
            record.missing_kind_steps(),
            1,
            "the unlabelled step is counted"
        );
        // It is still tallied under the catch-all, so the record can be read both ways.
        assert_eq!(
            record.to_value()["kinds"][DONE_OR_CONTINUE_KINDS[1]]["taken"],
            2
        );
        // Minor (review): and the count is EXPOSED beside the record, not only reachable through
        // the accessor, so a reader of the journalled value sees that one of those two was not a
        // step whose kind code knew.
        assert_eq!(
            record.to_value()["missing_kind_steps"],
            serde_json::json!(1),
            "a step that fell to the catch-all is visible in the record's own value"
        );
    }

    /// Review 5: this domain runs `CandidateOnColdStart`, and the budget producer carries BOTH new
    /// parameters to [`consider_adoption`] rather than restating them at the call site.
    #[test]
    fn the_phase_budget_carries_this_domains_tie_and_cost_rules() {
        let budget = done_or_continue_phase_budget(0, RunKind::Training);
        assert_eq!(budget.tie_rule, TieRule::CandidateOnColdStart);
        assert_eq!(
            budget.cost,
            CostTieBreak::SameEnding {
                margin_percent: DONE_OR_CONTINUE_COST_MARGIN_PERCENT
            }
        );

        // Cold start: an exact tie adopts, so a first set can go live at all. A tie under
        // `SameEnding` is an exact-equal pair — same ending, same steps — which passed all
        // tests for noise rather than a real difference.
        let cold = TrialRun::first((Outcome::Stuck, 61), (Outcome::Stuck, 61));
        let decided = consider_adoption(
            cold,
            &done_or_continue_spec().outcome_rank,
            done_or_continue_phase_budget(0, RunKind::Training),
        );
        assert!(
            decided.adopted,
            "with no live set a tie installs the first generation"
        );
        // The reason is `Tie`: the cold start is why the tie rule ADOPTED it, not a separate reason.
        assert_eq!(decided.reason, AdoptionReason::Tie);

        // With a live set, the same tie keeps the incumbent — the churn the rule exists to stop.
        let live = TrialRun::paired((Outcome::Stuck, 61), (Outcome::Stuck, 61));
        let decided = consider_adoption(
            live,
            &done_or_continue_spec().outcome_rank,
            done_or_continue_phase_budget(1, RunKind::Training),
        );
        assert!(!decided.adopted, "a live set is kept on a tie");
        assert_eq!(decided.reason, AdoptionReason::Tie);

        // And the cost term is what makes the tie tight: the same ending with a cheaper candidate
        // is a strict win, not a tie, so it adopts even with a live set.
        let cheaper = TrialRun::paired((Outcome::Stuck, 220), (Outcome::Stuck, 61));
        let decided = consider_adoption(
            cheaper,
            &done_or_continue_spec().outcome_rank,
            done_or_continue_phase_budget(1, RunKind::Training),
        );
        assert!(
            decided.adopted,
            "same ending, less budget used, against a live set: strictly better"
        );
        assert_eq!(decided.reason, AdoptionReason::Better);
    }
}

// ---------------------------------------------------------------------------------------------
// The MAZE domain — the instrument check's own `DomainSpec`, transcribed from the frozen run.
// ---------------------------------------------------------------------------------------------
//
// Nothing here is tested for `id`, and [`jack_domain_spec`] is untouched: the maze supplies its
// own values, which is exactly the seam §2.4 exists for. Every literal below is transcribed from
// a source named beside it. Where that source is the read-only handover bundle, the line is cited.
//
// PROVENANCE — THE PROMPT STRINGS AND THE USER-MESSAGE FRAMES ARE BYTE-EXACT AGAINST `prompts.json`.
//
// `PROTOCOL.md:100-102` does not itself contain the maze prompt text: it defers the three prompts
// to "the research brief, section 5". That section was supplied as `PROMPTS-section5.md`, and the
// three strings in [`maze_prompts`] were taken from it. That file was an excerpt and left two
// details open — the directive prompt's whitespace and the elided tail of the rewrite prompt.
//
// Both are now settled, not guessed. `prompts.json` holds the three system strings and the
// user-message templates **as taken from the research code**, plus a rendered example of each
// recorded from ONE attempt run afterwards with that same code — a stand-in memory store and a 1x
// budget, not the scored run itself. The examples are therefore a real message from the same
// renderer, not a dump of the scored episodes. The file is vendored at
// `conformance/fixtures/core/maze-prompts.json`. `maze_prompts_match_prompts_json` is a live gate —
// not ignored — asserting every string byte for byte, and
// `the_maze_rewrite_user_message_reproduces_the_recorded_message` does the same for the whole
// 34,800-character rewrite message. The `frames` ([`CallFrames::tested`]) are likewise confirmed by
// the fixture's `user_templates`, which spells the same headings and closing cues.

/// The maze's closed kind list, **in the tested order** (PROTOCOL.md:69-70): the known tile of an
/// option's target cell, and `unexplored` for anything else.
pub const MAZE_KINDS: [&str; 4] = ["unexplored", "one-way", "beacon", "goal"];

/// The kind whose presence means code has **proved** completion (PROTOCOL.md:71: "If any reachable
/// option (shown or not) leads straight onto the goal, code takes it").
pub const MAZE_COMPLETING_KIND: &str = "goal";

/// The embedding query's prefix (PROTOCOL.md:92: `"an option leads " + <everything after "leading ">`).
/// The space is part of the parameter, exactly as it is for [`jack_domain_spec`] (item K).
pub const MAZE_MATCH_TEXT: &str = "an option leads ";

/// The record family the maze's stored lessons are archived under — the `family` key of the record
/// the scored run embedded. It is the *domain's* value, so it lives here rather than in the
/// embedder, which never names a domain.
pub const MAZE_FAMILY: &str = "oneway-goalregion-v1";

/// A maze lesson set holds at most 8 (`PROMPTS-section5.md`: "At most 8, most important first"),
/// which agrees with the repo spec's rewrite template (`reasoning-agent.md:1001`).
pub const MAZE_LESSONS_PER_SET: usize = 8;

/// The directive call's output cap (`PROMPTS-section5.md`: "thinking off, 32 tokens max").
pub const MAZE_DIRECTIVE_MAX_TOKENS: u32 = 32;

/// The decision call's output cap (`PROMPTS-section5.md`: "thinking off, 4 tokens max"); the answer
/// is one label letter.
pub const MAZE_DECISION_MAX_TOKENS: u32 = 4;

/// The maze fires the rewrite on the **tested** rule (PROTOCOL.md:100-101): a failure, or a solve
/// in more than 1.5x the route the agent now knows. [`TriggerPolicy::FailedOnly`] would never
/// produce the wasteful-success sets the tested run contained.
pub const MAZE_TRIGGER_POLICY: TriggerPolicy = TriggerPolicy::Tested;

/// The maze reads rewrite replies **leniently** (review D2, the tested repairs).
pub const MAZE_PARSE_STRICTNESS: ParseStrictness = ParseStrictness::Lenient;

/// The tie rule the reproduction runs: a tie adopts the candidate (`PROMPTS-section5.md`, Adoption:
/// the candidate "becomes live only if the outcome is not worse" — a tie is not worse).
pub const MAZE_TIE_RULE: TieRule = TieRule::Candidate;

/// The three maze prompt strings, taken from the research brief §5 (`PROMPTS-section5.md`) and
/// confirmed byte for byte against `prompts.json` — see the PROVENANCE block above.
///
/// The strings are literals, in this one place, and `maze_prompts_match_prompts_json` asserts each
/// against the vendored fixture, so an edit here that is not also in the file fails CI. The rewrite
/// prompt names the closed kind list as its required **output vocabulary**, which §9.4 states is
/// not a domain hint; the directive and decision prompts state nothing about any kind.
///
/// The `frames` are [`CallFrames::tested`], and the fixture confirms them: `user_templates` spells
/// the same `Options:` / `Memory:` / `When:` / `Do:` / `Instruction:` headings and the same
/// `Map:` / `Instructions from your past experience:` / `Your choice (one letter):` frame.
#[must_use]
pub fn maze_prompts() -> DomainPrompts {
    DomainPrompts {
        directive: "You are exploring a maze. Below are the options open to you right now, each \
                    with a label, and ONE memory from your earlier attempts. Write the single \
                    instruction this memory gives for THIS choice, in exactly one of these forms \
                    and nothing else:\n\
                    PREFER <label>: <reason, at most 10 words>\n\
                    AVOID <label>: <reason, at most 10 words>\n\
                    not relevant\n\
                    Use only labels from the list, and apply the memory ONLY to an option whose \
                    description matches what the memory is about. Be definite; no 'maybe', no \
                    restating the memory."
            .to_string(),
        decision: "You are exploring a maze to reach the goal. Choose which open option to take \
                   next. The instructions listed come from your own past experience: follow them. \
                   If two conflict, obey the AVOID. With no instruction, prefer the option most \
                   likely to lead to the goal, then the closest one. Respond with ONLY the \
                   option's label letter."
            .to_string(),
        rewrite: "You just finished one attempt at a maze. Below is the WHOLE attempt: every choice \
                  you faced, the options you had, what you picked and what happened, then the final \
                  map, the outcome, how many moves you wasted, and the memories you held going in. \
                  Work out which choices cost you the attempt or wasted moves, and which memory (if \
                  any) pushed you into them. Then rewrite your COMPLETE set of memories for a \
                  DIFFERENT maze of the same kind (same tile behaviour, different layout): keep the \
                  ones that still hold, merge ones that say the same thing, fix or DROP any that \
                  caused wasted moves or contradict each other, add what is new. At most 8, most \
                  important first. Each memory is an object with: 'when' — the trigger, worded like \
                  the option descriptions you are shown; 'lesson' — a direct instruction starting \
                  with PREFER or AVOID; 'prefer' and 'avoid' — the KIND of option the lesson says to \
                  prefer / avoid, each one of \"unexplored\", \"one-way\", \"beacon\", \"goal\" or \
                  null. No coordinates, no labels. Answer with ONLY a JSON array [{\"when\": \
                  \"...\", \"lesson\": \"...\", \"prefer\": \"...\", \"avoid\": null}]."
            .to_string(),
        frames: CallFrames::tested(),
    }
}

/// The maze's **track record** wording (§9.7): the block's templates and the prompt that replaces
/// the rewrite system prompt whenever a record is supplied.
///
/// Both halves are transcribed from the research track's `track_record.json` (sections 2 and 4) and
/// vendored at `conformance/fixtures/core/track-record-block.json`. `maze_track_record_wording_matches_the_fixture`
/// asserts every string byte for byte, so an edit here that is not also in the file fails CI — the
/// same gate the three prompts get.
///
/// The templates are **templates**, not sentences: the renderer substitutes counts and never spells
/// a kind or an ending itself, which is what keeps the mechanism free of maze specifics.
#[must_use]
pub fn maze_track_record_wording() -> TrackRecordWording {
    TrackRecordWording {
        line_1: "BIGGER PICTURE — track record over all {n_attempts} attempts so far (counted by code):".to_string(),
        line_2: "Attempts: {n_goal} reached the goal, {n_no_option} got stuck, {n_budget} ran out of moves. In order: {ends}.".to_string(),
        kind_heading: "What happened whenever you took an option of each kind:".to_string(),
        kind_line: "- {kind}: chosen {taken} times; {blocked} times you were blocked before getting there; of the {taken_minus_blocked} times you got there, the very next action was blocked {next_failed} times; it was one of the last two choices of a failed attempt {near_end} times".to_string(),
        lesson_heading: "How each memory you hold has done:".to_string(),
        lesson_line_with_record: "- {lesson} — gave an instruction {used} times, obeyed {obeyed}; obeyed in {attempts} attempts, of which {reached} reached the goal".to_string(),
        lesson_line_without_record: "- {lesson} — no record yet (new, or never applied)".to_string(),
        no_memories_line: "(you hold no memories yet)".to_string(),
        end_phrases: [
            ("completed".to_string(), "reached the goal".to_string()),
            ("out-of-budget".to_string(), "ran out of moves".to_string()),
            ("stuck".to_string(), "got stuck".to_string()),
        ]
        .into_iter()
        .collect(),
        ends_shown: 30,
        near_end_tail: 2,
        missing_kind: "unexplored".to_string(),
        rewrite_system_with_track: "You just finished one attempt at a maze, and you have made other attempts before it. Below is the WHOLE attempt just made: every choice you faced, the options you had, what you picked and what happened, then the final map, the outcome, how many moves you wasted, and the memories you held going in. After that comes the BIGGER PICTURE: a track record counted by code over ALL your attempts so far — how each kind of option turned out whenever you took it, how each memory you hold has done, and how every attempt ended. The track record is counted, not guessed. Where it disagrees with a memory, or with what the name or description of an option suggests, the track record is right. Work out which choices cost you the attempt or wasted moves, and which memory (if any) pushed you into them. Then rewrite your COMPLETE set of memories for a DIFFERENT maze of the same kind (same tile behaviour, different layout): keep the ones the track record supports, merge ones that say the same thing, fix or DROP any that the track record contradicts, that caused wasted moves or that contradict each other, and add what the track record shows and no memory says yet. A kind of option taken only once or twice is thin evidence: do not build a memory on it alone. At most 8, most important first. Each memory is an object with: 'when' — the trigger, worded like the option descriptions you are shown; 'lesson' — a direct instruction starting with PREFER or AVOID; 'prefer' and 'avoid' — the KIND of option the lesson says to prefer / avoid, each one of \"unexplored\", \"one-way\", \"beacon\", \"goal\" or null. No coordinates, no labels. Answer with ONLY a JSON array [{\"when\": \"...\", \"lesson\": \"...\", \"prefer\": \"...\", \"avoid\": null}].".to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// The TRACK RECORD (#640, §9.7): a code-counted record of every training attempt so far.
// ---------------------------------------------------------------------------------------------
//
// The mechanism knows no kinds and no domain words. Everything it says about an option kind, an
// ending or a lesson comes from the domain's [`TrackRecordWording`]; the renderer only substitutes
// counts into those templates. That is what makes it a domain parameter rather than a maze
// special case, and it is why [`TrackRecord::render`] takes the wording as an argument.

/// One directive that **stood** at one choice, as the record counts it (§9.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackSource {
    /// The **exact lesson text** of the memory that produced the directive (not its cue, not its
    /// rank). The key is the text alone, so a lesson carried word for word into a later set keeps
    /// its counts and a reworded one starts with none.
    pub lesson: String,
    /// Whether the directive was obeyed at this choice: for a `PREFER`, the option it names is the
    /// one taken; for an `AVOID`, the option it names is **not** the one taken.
    pub obeyed: bool,
}

/// One choice, as the record counts it (§9.7).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackStep {
    /// The kind of the option that was **taken** at this choice, or `None` when code assigned none
    /// — which the wording's [`TrackRecordWording::missing_kind`] then counts as its catch-all.
    ///
    /// The taken option's kind, never the offered ones': the record answers "what happened when I
    /// took an option of this kind", so an option shown and not taken contributed nothing.
    pub kind: Option<String>,
    /// Whether the walk to the option, or the final step through its exit, was **blocked**. Running
    /// out of moves on the way is *not* a block and must be `false`.
    pub failed: bool,
    /// One entry per directive that stood at this choice, after the code checks and after
    /// directives naming a removed option were dropped. A **forced** choice has no sources.
    pub sources: Vec<TrackSource>,
}

/// One attempt, as the record counts it (§9.7).
///
/// Only **training** attempts are ever added: the attempt on each training maze, and the trial
/// attempt of a candidate set. A held-out evaluation attempt is never counted, which is the
/// producer's job to honour — this type will happily count whatever it is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackAttempt {
    /// The attempt's step records in order, one per choice (**forced choices included** — a forced
    /// choice is still a choice that took an option of some kind).
    pub steps: Vec<TrackStep>,
    /// How the attempt ended.
    pub outcome: Outcome,
    /// Its move count, as the producer counts moves.
    pub moves: u64,
    /// The set number in use: the live set, or `0` when there was none.
    pub set_number: u64,
}

impl TrackAttempt {
    /// How many choices the attempt made.
    ///
    /// The step records are one per choice, forced ones included, so this is the attempt's choice
    /// count and not a count of model calls.
    #[must_use]
    pub fn choices(&self) -> u64 {
        u64::try_from(self.steps.len()).unwrap_or(u64::MAX)
    }

    /// Whether this attempt ended badly enough that its late choices count as near the end.
    ///
    /// The wording's own rule: an attempt that ran out of moves or got stuck has "failed". A
    /// completed attempt has no failed ending, so none of its steps count as near one.
    fn failed_ending(&self) -> bool {
        matches!(
            self.outcome,
            Outcome::OutOfBudget | Outcome::Stuck | Outcome::StalledOut | Outcome::StoppedUnproven
        )
    }
}

/// One kind's tallies across every counted attempt (§9.7).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct KindTally {
    taken: u64,
    blocked: u64,
    next_failed: u64,
    near_end: u64,
}

/// One lesson's tallies across every counted attempt (§9.7), keyed by its exact text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct LessonTally {
    used: u64,
    obeyed: u64,
    attempts: u64,
    reached: u64,
}

/// A code-counted record of every **training** attempt of one memory unit so far (§9.7).
///
/// It starts empty with the unit and is never reset: a rewrite is *fed* the record, not shown a
/// window of it. Only the `In order:` list is cut to the last [`TrackRecordWording::ends_shown`]
/// endings; every count is over all attempts.
///
/// Two orderings are load-bearing and both are first-seen, not alphabetical:
/// - **kinds** render by `taken` descending, and equal counts keep the order in which the kinds
///   were first seen — so the block does not reshuffle between rewrites on a fixed record;
/// - **lessons** render in the order the live set holds them (the same order as the message's own
///   "memories you held going in" block), which is a rendering argument, not record state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRecord {
    /// Attempts in the order they were added, which is the order the unit made them.
    attempts: Vec<TrackAttempt>,
    /// Kinds **first-seen order**, so a tie keeps it.
    kinds: Vec<(String, KindTally)>,
    /// Lessons **first-seen order**; the render order comes from the live set instead.
    lessons: Vec<(String, LessonTally)>,
    /// The wording's "how many of the final steps count as near the end".
    ///
    /// Carried on the record rather than read at render time because it is needed when an attempt
    /// is **added**, and counts are counted once. Seeded from [`TrackRecordWording::near_end_tail`]
    /// by [`Self::new`].
    near_end_tail: usize,
    /// The kind an unlabelled step counts as, seeded from the wording the same way.
    ///
    /// A step whose producer assigned no kind — or an empty one — counts as this, never as an
    /// empty kind label: the section's own rule is "missing or empty counts as unexplored", and an
    /// `""` row would be a kind the domain never declared.
    missing_kind: String,
    /// How many steps fell to [`Self::missing_kind`] rather than carrying a kind of their own.
    ///
    /// Counted separately because the catch-all **inflates whichever kind it names** (review,
    /// minor). The maze's catch-all is `unexplored`, which is a real maze kind that also means
    /// "anything else", so a step with no kind is invisible there. A Jack domain whose catch-all is
    /// one of its own alternatives — `continue` here — would silently raise that alternative's
    /// `taken` count, so the number is kept and exposed ([`Self::missing_kind_steps`]) rather than
    /// folded into the kind line. The review's minor asks for it beside the record, so
    /// [`Self::to_value`] writes it as `missing_kind_steps` **when it is non-zero** — a record with
    /// no such step keeps the recorded fixtures' shape key for key.
    missing_kind_steps: u64,
    /// How many attempts were **refused** the record because the task named no acceptance criteria
    /// (review 3).
    ///
    /// A refusal is silent by design — the block must not contain a failure that could not exist —
    /// but a silent refusal is indistinguishable from a producer that never fired, so the number is
    /// counted beside the record. Same shape as [`Self::missing_kind_steps`]: written to
    /// [`Self::to_value`] only when non-zero, so the recorded fixtures keep their exact keys.
    attempts_not_fed: u64,
}

impl TrackRecord {
    /// An empty record, as a unit starts with, bound to `wording`'s near-the-end window and
    /// catch-all kind.
    #[must_use]
    pub fn new(wording: &TrackRecordWording) -> Self {
        Self {
            attempts: Vec::new(),
            kinds: Vec::new(),
            lessons: Vec::new(),
            near_end_tail: wording.near_end_tail,
            missing_kind: wording.missing_kind.clone(),
            missing_kind_steps: 0,
            attempts_not_fed: 0,
        }
    }

    /// Add one attempt. Trials included; held-out attempts never.
    ///
    /// The tallies are updated step by step, so the order attempts are added in cannot change any
    /// total — only the `In order:` list and the first-seen tiebreak of the kinds depend on order,
    /// and both are meant to.
    pub fn add_attempt(&mut self, attempt: TrackAttempt) {
        let steps = &attempt.steps;
        let failed_ending = attempt.failed_ending();
        let near_end_from = if failed_ending {
            Some(steps.len().saturating_sub(self.near_end_tail))
        } else {
            None
        };

        // Per-lesson "was it obeyed in this attempt", so `attempts` counts attempts and not
        // directives.
        let mut obeyed_here: Vec<String> = Vec::new();

        for (index, step) in steps.iter().enumerate() {
            let kind = match step.kind.as_deref() {
                Some(kind) if !kind.is_empty() => kind.to_string(),
                _ => {
                    // Counted AND still tallied: dropping it from the tallies would change what the
                    // heard record says, so the number is exposed beside the record instead.
                    self.missing_kind_steps = self.missing_kind_steps.saturating_add(1);
                    self.missing_kind.clone()
                }
            };

            let tally = Self::tally_for(&mut self.kinds, &kind);
            tally.taken += 1;
            if step.failed {
                tally.blocked += 1;
            } else if steps.get(index + 1).is_some_and(|next| next.failed) {
                // Only a step you GOT THROUGH, whose very next action was blocked: a failed step is
                // its own `blocked` count, not also a `next_failed` for the step before it.
                tally.next_failed += 1;
            }
            if near_end_from.is_some_and(|floor| index >= floor) {
                tally.near_end += 1;
            }

            for source in &step.sources {
                let tally = Self::tally_for_lesson(&mut self.lessons, &source.lesson);
                tally.used += 1;
                if source.obeyed {
                    tally.obeyed += 1;
                    if !obeyed_here.iter().any(|seen| seen == &source.lesson) {
                        obeyed_here.push(source.lesson.clone());
                    }
                }
            }
        }

        let reached = attempt.outcome == Outcome::Completed;
        for lesson in &obeyed_here {
            let tally = Self::tally_for_lesson(&mut self.lessons, lesson);
            tally.attempts += 1;
            if reached {
                tally.reached += 1;
            }
        }

        self.attempts.push(attempt);
    }

    /// The tally for `kind`, creating it on first sight so the first-seen order is the vector order.
    fn tally_for<'a>(kinds: &'a mut Vec<(String, KindTally)>, kind: &str) -> &'a mut KindTally {
        let index = match kinds.iter().position(|(seen, _)| seen == kind) {
            Some(index) => index,
            None => {
                kinds.push((kind.to_string(), KindTally::default()));
                kinds.len() - 1
            }
        };
        &mut kinds[index].1
    }

    /// The tally for a lesson text, creating it on first sight.
    fn tally_for_lesson<'a>(
        lessons: &'a mut Vec<(String, LessonTally)>,
        lesson: &str,
    ) -> &'a mut LessonTally {
        // The key is normalised here, once, so every lookup downstream — including `render`'s — can
        // use the same string and cannot disagree about whether a lesson has a record.
        let key = lesson_key(lesson);
        let index = match lessons.iter().position(|(seen, _)| seen == key) {
            Some(index) => index,
            None => {
                lessons.push((key.to_string(), LessonTally::default()));
                lessons.len() - 1
            }
        };
        &mut lessons[index].1
    }

    /// How many attempts the record holds.
    #[must_use]
    pub fn attempts(&self) -> usize {
        self.attempts.len()
    }

    /// How many steps fell to the catch-all kind because their producer assigned none (review,
    /// minor).
    ///
    /// Exposed rather than folded into the kind line, because the catch-all **is** one of the
    /// domain's own kinds: this number is the share of that kind's `taken` count that is an artefact
    /// of a step carrying no kind, and a reader who cannot see it cannot tell an option genuinely
    /// chosen from a step that was never labelled.
    #[must_use]
    pub fn missing_kind_steps(&self) -> u64 {
        self.missing_kind_steps
    }

    /// Which kind the catch-all counts as, so a caller can name the kind this counter inflates.
    #[must_use]
    pub fn missing_kind(&self) -> &str {
        &self.missing_kind
    }

    /// How many attempts were refused the record because the task named no acceptance criteria
    /// (review 3).
    ///
    /// Counted because a refusal is otherwise invisible: the block correctly omits it, so a reader
    /// cannot tell "no attempt on this task names nothing" from "the producer never ran".
    #[must_use]
    pub fn attempts_not_fed(&self) -> u64 {
        self.attempts_not_fed
    }

    /// Add one attempt, or count the refusal — the only path a Jack producer should use.
    ///
    /// [`done_or_continue_attempt`] answers `None` for a task that names no criteria, and the caller
    /// that merely skips it makes the refusal unobservable. This does the skip **and** records that
    /// it happened, so [`Self::attempts_not_fed`] is the count beside a record that looks complete.
    ///
    /// Returns whether an attempt was added.
    pub fn add_attempt_or_note_refusal(
        &mut self,
        lines: &[ChoiceLine],
        memories_held: &[Lesson],
        outcome: Outcome,
        moves: u64,
        set_number: u64,
    ) -> bool {
        match done_or_continue_attempt(lines, memories_held, outcome, moves, set_number) {
            Some(attempt) => {
                self.add_attempt(attempt);
                true
            }
            None => {
                self.attempts_not_fed = self.attempts_not_fed.saturating_add(1);
                false
            }
        }
    }

    /// The record as the journal-shaped value a test pins, mirroring `track_record.json` section 2.
    ///
    /// `gen` is the recorded word for the set number in use, kept because the fixture spells it
    /// that way and a test that renamed it would not be comparing the recorded record.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let kinds: serde_json::Map<String, Value> = self
            .kinds
            .iter()
            .map(|(kind, tally)| {
                (
                    kind.clone(),
                    json!({
                        "taken": tally.taken,
                        "blocked": tally.blocked,
                        "next_failed": tally.next_failed,
                        "near_end": tally.near_end,
                    }),
                )
            })
            .collect();
        let lessons: serde_json::Map<String, Value> = self
            .lessons
            .iter()
            .map(|(lesson, tally)| {
                (
                    lesson.clone(),
                    json!({
                        "used": tally.used,
                        "obeyed": tally.obeyed,
                        "attempts": tally.attempts,
                        "reached": tally.reached,
                    }),
                )
            })
            .collect();
        let attempts: Vec<Value> = self
            .attempts
            .iter()
            .map(|attempt| {
                json!({
                    "end": attempt.outcome.as_str(),
                    "moves": attempt.moves,
                    "gen": attempt.set_number,
                    "choices": attempt.choices(),
                })
            })
            .collect();
        let mut value = json!({
            "kinds": kinds,
            "lessons": lessons,
            "attempts": attempts,
        });
        // Both counters are exposed BESIDE the record — the missing-kind count (review, minor) and
        // the attempts refused because their task named no criteria (review 3) — and each is written
        // only when non-zero, so the recorded fixtures keep comparing equal key for key.
        if let Some(object) = value.as_object_mut() {
            let counts = [
                ("missing_kind_steps", self.missing_kind_steps),
                ("attempts_not_fed", self.attempts_not_fed),
            ];
            for (key, count) in counts {
                if count > 0 {
                    object.insert(key.to_string(), json!(count));
                }
            }
        }
        value
    }

    /// Render the block the rewrite message carries, per `wording`.
    ///
    /// `memories_held` is the **live set**, in its stored order — the same order the message's own
    /// "memories you held going in" block uses. A lesson the record has never seen renders the
    /// wording's no-record line rather than a row of zeros, which is the difference between "never
    /// applied" and "applied and never obeyed".
    #[must_use]
    pub fn render(&self, wording: &TrackRecordWording, memories_held: &[Lesson]) -> String {
        let mut out = String::new();

        out.push_str(&fill(
            &wording.line_1,
            &[("n_attempts", self.attempts.len().to_string())],
        ));
        out.push('\n');

        // Merge condition: a count for EVERY ending in `DONE_OR_CONTINUE_ENDINGS`, so the counts
        // sum to the number of tasks and no ending is invisible in the block.
        let n_goal = self.ended_with(Outcome::Completed);
        let n_stalled = self.ended_with(Outcome::StalledOut);
        let n_unproven = self.ended_with(Outcome::StoppedUnproven);
        let n_no_progress = self.ended_with(Outcome::Stuck);
        let n_budget = self.ended_with(Outcome::OutOfBudget);
        let shown = wording.ends_shown.min(self.attempts.len());
        let ends = self
            .attempts
            .iter()
            .skip(self.attempts.len() - shown)
            .map(|attempt| wording.end_phrase(attempt.outcome).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&fill(
            &wording.line_2,
            &[
                ("n_goal", n_goal.to_string()),
                ("n_stalled", n_stalled.to_string()),
                ("n_unproven", n_unproven.to_string()),
                ("n_no_progress", n_no_progress.to_string()),
                // `n_no_option` is the maze wording's name for the same count (`got stuck`). Both
                // spellings are supplied because `render` is one function for both domains and
                // [`fill`] leaves an unknown placeholder as a literal brace — dropping this one
                // would put `{n_no_option}` in the maze block the vendored fixture pins.
                ("n_no_option", n_no_progress.to_string()),
                ("n_budget", n_budget.to_string()),
                ("ends", ends),
            ],
        ));
        out.push('\n');

        out.push('\n');
        out.push_str(&wording.kind_heading);
        out.push('\n');

        for (kind, tally) in self.kinds_by_taken_desc() {
            out.push_str(&fill(
                &wording.kind_line,
                &[
                    ("kind", kind.to_string()),
                    ("taken", tally.taken.to_string()),
                    ("blocked", tally.blocked.to_string()),
                    (
                        "taken_minus_blocked",
                        tally.taken.saturating_sub(tally.blocked).to_string(),
                    ),
                    ("next_failed", tally.next_failed.to_string()),
                    ("near_end", tally.near_end.to_string()),
                ],
            ));
            out.push('\n');
        }

        out.push('\n');
        out.push_str(&wording.lesson_heading);
        out.push('\n');

        if memories_held.is_empty() {
            out.push_str(&wording.no_memories_line);
        } else {
            for (index, lesson) in memories_held.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                }
                let text = lesson.instruction.trim();
                match self.tally_of(text) {
                    Some(tally) => out.push_str(&fill(
                        &wording.lesson_line_with_record,
                        &[
                            ("lesson", text.to_string()),
                            ("used", tally.used.to_string()),
                            ("obeyed", tally.obeyed.to_string()),
                            ("attempts", tally.attempts.to_string()),
                            ("reached", tally.reached.to_string()),
                        ],
                    )),
                    None => out.push_str(&fill(
                        &wording.lesson_line_without_record,
                        &[("lesson", text.to_string())],
                    )),
                }
            }
        }

        out
    }

    /// How many attempts ended with `outcome`.
    fn ended_with(&self, outcome: Outcome) -> usize {
        self.attempts
            .iter()
            .filter(|attempt| attempt.outcome == outcome)
            .count()
    }

    /// The kinds taken at least once, by `taken` descending, ties in first-seen order.
    ///
    /// `sort_by` is stable, so equal counts keep the order they occupy in `self.kinds`, which is
    /// first-seen.
    fn kinds_by_taken_desc(&self) -> Vec<(&str, &KindTally)> {
        let mut rows: Vec<(&str, &KindTally)> = self
            .kinds
            .iter()
            .filter(|(_, tally)| tally.taken >= 1)
            .map(|(kind, tally)| (kind.as_str(), tally))
            .collect();
        rows.sort_by_key(|left| std::cmp::Reverse(left.1.taken));
        rows
    }

    /// The tally for `lesson`, when the record has seen it.
    fn tally_of(&self, lesson: &str) -> Option<&LessonTally> {
        let key = lesson_key(lesson);
        self.lessons
            .iter()
            .find(|(seen, _)| seen == key)
            .map(|(_, tally)| tally)
    }
}

/// Substitute `{name}` placeholders in `template`, leaving unknown ones alone.
///
/// Brace-free by convention (see [`TrackRecordWording`]), so this is plain text and never a format
/// string: a template containing `{}` or `{` from the domain cannot panic here, and a placeholder
/// this pass does not know survives into the message rather than silently vanishing.
///
/// **Single pass**, deliberately: substituting one placeholder at a time would rewrite the *values*
/// too, so a lesson whose own text contained `{used}` would have it replaced by a count — a record
/// that quietly alters the lesson it is reporting on. Scanning left to right and emitting each
/// substitution as it matches means a value's own braces are never re-scanned.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    'scan: while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        for (name, value) in values {
            if let Some(tail) = after.strip_prefix(name).and_then(|t| t.strip_prefix('}')) {
                out.push_str(value);
                rest = tail;
                continue 'scan;
            }
        }
        // Not a placeholder this pass knows: keep the brace and move past it.
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The one normalisation of a **lesson key**, used for both the tally and the render lookup.
///
/// The trace hands over the lesson text as the producer read it and `render` is given the live
/// set's [`Lesson::instruction`]; those two strings differ only in surrounding whitespace in
/// practice. Trimming in one place — rather than trimming at render and not at the tally — is what
/// stops a lesson that plainly has a record rendering the "no record yet" line because of a trailing
/// newline. It is a `&str`, so no allocation happens on the counting path.
fn lesson_key(text: &str) -> &str {
    text.trim()
}

/// A complete maze-domain [`DomainSpec`], with the frozen run's values.
///
/// The parameters that are **not** `DomainSpec` fields — the rewrite trigger, the parse strictness
/// and the tie rule — are values too, exposed as [`MAZE_TRIGGER_POLICY`],
/// [`MAZE_PARSE_STRICTNESS`] and [`MAZE_TIE_RULE`], so a driver reads them instead of restating
/// them. Nothing here is consulted by [`jack_domain_spec`], and no rule in this module inspects
/// [`DomainSpec::id`].
///
/// **The driver must supply its options with `Relation::Alternative`** and one shared `group`
/// (review M1). An option is one of the **open exits of the visited cells** — up to six, nearest
/// first — and an exit not taken at one step stays open at the next. They are `Alternative` anyway,
/// because the question `Relation` answers is what a directive may do at **this** choice: an AVOID
/// must be able to take an option off the table, and only an alternative sibling may be removed
/// (§4). `Relation::Part` would mean "do all of these", among which a directive only ranks and
/// nothing is ever removed, so §7.4.3's removal half would be dead code against the maze. The group
/// is required by validation (an alternative needs a sibling) and can be any constant string for
/// the offered exits.
///
/// A **forced step** — exactly one exit shown — is not a choice (`forced`, zero calls) and
/// validation refuses a one-member alternative group, so a single-option step is supplied as
/// `Relation::Part`: it is never offered to a directive, never removed, and code takes it anyway.
#[must_use]
pub fn maze_domain_spec() -> DomainSpec {
    // #776: the maze is read with `MAZE_PARSE_STRICTNESS` = Lenient, so its kinds must not share a
    // five-character head or a reply could not say which it meant. A construction-time refusal
    // because the list is code-owned, so a collision is an authoring bug, not a model one.
    assert_lenient_kinds_distinct(&MAZE_KINDS);
    DomainSpec {
        id: "maze".to_string(),
        kinds: MAZE_KINDS.iter().map(|kind| (*kind).to_string()).collect(),
        // The maze declares a CLOSED SITUATION LIST (§7.5, §2.4): what each exit leads to is
        // sensed in code and rendered in fixed wording, which is what `MAZE_MATCH_TEXT` is built
        // on. Stated explicitly rather than inferred from `kinds`, because a closed KIND list does
        // not imply a closed SITUATION list (`jack_decisions_spec` has kinds and no situations).
        // The consequence is that the node's outcome ranking stays OFF at a maze consult (#695) —
        // the same rule that keeps it off for every domain `jack_domain_spec` builds.
        situations: Situations::CodeKnown,
        prompts: maze_prompts(),
        match_text: MAZE_MATCH_TEXT.to_string(),
        // The maze's rank has THREE classes (repo spec `reasoning-agent.md` §2.4 / §12.4): reached
        // the goal, with fewer or equal moves first > ran out of moves > stuck. `StalledOut` is
        // Jack's extra tier for a child stopped by a harness cap and has no maze counterpart, so it
        // is absent rather than placed somewhere it would silently rank a maze attempt.
        outcome_rank: vec![Outcome::Completed, Outcome::OutOfBudget, Outcome::Stuck],
        bounds: Bounds {
            // PROTOCOL.md:71-72: the model is called only when there are two or more options, so
            // there is no choice budget to spend.
            choices: ChoiceBound::Unlimited,
            tokens: TokenBound {
                directive: MAZE_DIRECTIVE_MAX_TOKENS,
                decision: MAZE_DECISION_MAX_TOKENS,
            },
            // The frozen run had no wall-clock budget, so imposing one would manufacture abstentions
            // it never had (see [`LatencyBound`]).
            latency: LatencyBound::None,
        },
        completing_kind: Some(MAZE_COMPLETING_KIND.to_string()),
        // #752: the maze has no give-up kind. Its four kinds are all ways of moving, so a
        // code-derived "give up here" directive would name an alternative the domain does not have
        // (§9.8's `stop` is the recovery ladder's, not the maze's).
        give_up_kind: None,
        decides: Decides::DecisionCall,
        // PROTOCOL.md:100: the tested CONTROL arm was this call with `(none)` as the instructions,
        // so the no-directive case must still make the call.
        when_no_directive: WhenNoDirective::DecisionCall,
        // The reproduction is not stopped short of the frozen run's own rewrite count.
        adoptions_per_phase: Adoptions::Unlimited,
        // No automatic revert in the frozen run: a set is live because it won its trial.
        end_of_phase_revert: false,
        lessons_per_set: MAZE_LESSONS_PER_SET,
        min_tasks_for_comparison: JACK_MIN_TASKS_FOR_COMPARISON,
        // The recorded layout: one `Outcome: …` lead line, then `Your choices in order:`,
        // `Final map:` and `The memories you held going in:` (prompts.json).
        rewrite_layout: RewriteLayout::Maze,
        // The scored run embedded each stored record verbatim, so the maze declares the record form
        // rather than Jack's prose rendering. Named in full here, as [`jack_domain_spec`] does, so
        // this module's long `use` block needs no edit for it.
        lesson_text: jack_graph::choice::LessonText::RecordJson,
        // The maze is the domain the record was recorded on (§9.7); Jack's own domains declare
        // `None` and keep the old prompt.
        track_record: Some(maze_track_record_wording()),
    }
}

/// The maze's rewrite trigger, with every tested value applied.
///
/// A constructor rather than a caller-assembled [`RewriteTrigger`], because the policy is the half
/// that is easy to lose: [`RewriteTrigger::new`] defaults to [`TriggerPolicy::FailedOnly`], and a
/// driver that forgets [`Self`]'s setting reproduces a different experiment while looking correct.
/// `steps` and `known_route_steps` are what the 1.5x rule measures (PROTOCOL.md:101,114).
#[must_use]
pub fn maze_trigger(
    outcome: Outcome,
    rewrites_this_task: u32,
    at_task_end: bool,
    lessons_held: usize,
    steps: Option<u32>,
    known_route_steps: Option<u32>,
) -> RewriteTrigger {
    RewriteTrigger::new(outcome, rewrites_this_task, at_task_end)
        .with_policy(MAZE_TRIGGER_POLICY)
        .with_lessons_held(lessons_held)
        .with_route(steps, known_route_steps)
}

/// A maze phase's adoption budget: unlimited adoptions, the maze's tie rule, and the run's kind.
#[must_use]
pub fn maze_phase_budget(adopted_so_far: u32, kind: RunKind) -> PhaseBudget {
    PhaseBudget {
        adoptions: Adoptions::Unlimited,
        adopted_so_far,
        kind,
        tie_rule: MAZE_TIE_RULE,
        cost: CostTieBreak::CompletedOnly,
    }
}

/// A done-or-continue phase's adoption budget: this domain's tie rule and its cost rule, so the two
/// parameters review 1a and 5 added actually reach [`consider_adoption`].
///
/// A producer rather than two restatements at the call site, for the same reason
/// [`maze_phase_budget`] is: the domain owns these values, and a driver that spelled them itself
/// could drift from the constant without any test noticing.
#[must_use]
pub fn done_or_continue_phase_budget(adopted_so_far: u32, kind: RunKind) -> PhaseBudget {
    PhaseBudget {
        adoptions: Adoptions::Unlimited,
        adopted_so_far,
        kind,
        tie_rule: DONE_OR_CONTINUE_TIE_RULE,
        // Review 1a: inside the SAME ending, the attempt that spent less budget is the better one.
        // Without this "never stop, burn the allowance" is never ranked below stopping.
        cost: CostTieBreak::SameEnding {
            margin_percent: DONE_OR_CONTINUE_COST_MARGIN_PERCENT,
        },
    }
}

/// Read one maze rewrite reply under the maze's leniency (review D2).
///
/// [`parse_rewrite`] is the strict door; the maze's tested repairs — keep the first eight, null an
/// unknown kind and keep the lesson, skip a bad item — are [`ParseStrictness::Lenient`], and this
/// names them once so no driver has to remember which door to use.
#[must_use]
pub fn parse_maze_rewrite(domain: &DomainSpec, answer: &str) -> Rewrite {
    parse_rewrite_with(domain, answer, MAZE_PARSE_STRICTNESS)
}

/// The live generation a paired trial measures against, read **once** (review note 2).
///
/// `cold_start` and `incumbent_gen` are one fact seen two ways, and reading the pointer twice lets
/// them disagree: a peer lane can move the pointer between the two reads, so a trial could record
/// "there was no incumbent" alongside an incumbent generation number. Both fields are therefore
/// filled from a single [`LessonStorage::pointer`] call, and the only way to obtain one is
/// [`Self::read`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrialBaseline {
    /// The live generation, or `None` for a scope with no pointer.
    pub incumbent_gen: Option<u64>,
    /// Whether this trial has **no live generation** to measure against.
    pub cold_start: bool,
}

impl TrialBaseline {
    /// The one pointer read both answers come from.
    ///
    /// # Errors
    ///
    /// The store could not be read.
    pub fn read(store: &dyn LessonStorage, scope: &LessonScope) -> Result<Self, StoreError> {
        let live = store.pointer(scope)?.map(|pointer| pointer.live);
        Ok(Self {
            incumbent_gen: live,
            cold_start: live.is_none(),
        })
    }

    /// The [`TrialRun`] baseline, with both attempts supplied by the producer.
    ///
    /// The candidate is `None` when the task could not be replayed (§9.5, S3), which is the only
    /// case [`apply_adoption`] stores as `rejected-stale` without a comparison.
    #[must_use]
    pub fn trial(self, incumbent: (Outcome, u32), candidate: Option<(Outcome, u32)>) -> TrialRun {
        match candidate {
            Some(candidate_attempt) if self.cold_start => {
                TrialRun::first(incumbent, candidate_attempt)
            }
            Some(candidate_attempt) => TrialRun::paired(incumbent, candidate_attempt),
            // `cold_start` is not carried on the untrialled run: `consider_adoption` refuses it
            // before it reads that field, so the label would be a value nobody consults.
            None => TrialRun::untrialled(incumbent),
        }
    }
}

/// A **decisions-tier** Jack domain: the same tested defaults as [`jack_domain_spec`], but with **no
/// closed situation list** ([`Situations::FreeForm`]).
///
/// This is the choice point the outcome ranking is FOR (#695). A free-form decision — "which of
/// these approaches should I take", where code cannot render a fixed-wording situation for each
/// option — has nothing but the memories to go on, so the node's recorded outcomes are the only
/// signal that can order the table. On a domain built by [`jack_domain_spec`] the situation already
/// orders it, and adding ranking on top measured **worse** (49 vs 64), which is the reason the two
/// constructors differ in exactly one field.
///
/// The kinds are still a closed list: a decision must be able to name each option for the kind check
/// (§7.3), and a domain with no kinds is rejected by [`Choice::validate`]. Having kinds therefore
/// does NOT imply having situations, which is why the two are separate fields rather than one.
#[must_use]
pub fn jack_decisions_spec(domain_noun: &str, kinds: &[&str], id: &str) -> DomainSpec {
    DomainSpec {
        situations: Situations::FreeForm,
        ..jack_domain_spec(domain_noun, kinds, id)
    }
}

/// The minimum sample before a generation may be **ranked** against the incumbent for `best`
/// (§6.3, S3). It governs ranking only, **never** adoption.
pub const JACK_MIN_TASKS_FOR_COMPARISON: u64 = 5;

// ---------------------------------------------------------------------------------------------
// The loaded generation, as the harness holds it (§7.1).
// ---------------------------------------------------------------------------------------------

/// One lesson, as loaded from the live generation (§6.3).
///
/// The substrate records lesson **ids**; this is the body the harness holds for them. It is not an
/// interface type — nothing outside this module's call half constructs one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lesson {
    /// The stable id the trace and the rewrite context refer to it by.
    pub id: String,
    /// The situation, worded like the option descriptions (`when` in the stored schema).
    pub cue: String,
    /// The one-line instruction; the rewrite prompt asks it to start PREFER or AVOID.
    pub instruction: String,
    /// A kind from the domain's closed list, or `None`.
    pub prefer: Option<String>,
    /// A kind from the domain's closed list, or `None`.
    pub avoid: Option<String>,
    /// The stored position in the set. Matching does **not** use it (§7.2); the trace records it so
    /// the A/B can test whether honouring it helps.
    pub stored_rank: u32,
}

impl Lesson {
    /// The text a similarity is computed against — the **whole** record (§7.2, tested), because
    /// embedding only the cue loses the kinds the filter and the check depend on.
    #[must_use]
    pub fn record_text(&self) -> String {
        let mut text = format!("{} {}", self.cue, self.instruction);
        if let Some(kind) = &self.prefer {
            text.push_str(" prefer ");
            text.push_str(kind);
        }
        if let Some(kind) = &self.avoid {
            text.push_str(" avoid ");
            text.push_str(kind);
        }
        text
    }

    /// The **lesson instruction** — the de-duplication key (§7.2, tested; review item J).
    ///
    /// The key is the instruction ALONE, which is what the scored run keyed on: two lessons saying
    /// "avoid retrying the same call" are one lesson even when their `when` cues were written
    /// differently, because the cue is the retrieval side and the instruction is the advice. Not the
    /// whole record either: the kinds are left out on purpose, so the same advice stored twice with
    /// different declared kinds still collapses.
    #[must_use]
    pub fn text_key(&self) -> String {
        self.instruction.clone()
    }

    /// Whether this lesson is eligible at a choice: **at least one** declared kind must be among the
    /// kinds on the table, or no directive call is made for it at all (§7.2 / A.3 — zero cost, not
    /// four calls that all answer "not relevant").
    #[must_use]
    pub fn eligible(&self, options: &[ChoiceOption]) -> bool {
        let on_table = |kind: &Option<String>| {
            kind.as_deref()
                .is_some_and(|k| options.iter().any(|o| o.kind.as_deref() == Some(k)))
        };
        on_table(&self.prefer) || on_table(&self.avoid)
    }
}

/// How an option's match text is scored against a lesson's whole record (§7.2).
///
/// The seam exists because the tested behaviour is an **embedding** similarity computed once per
/// lesson at load, and this module owns no embedding model. A caller with vectors implements this
/// over them; [`TokenOverlap`] is the deterministic implementation that makes the selection rule
/// testable with no network and no model.
///
/// **Rank-shaped and fallible (review item L).** One `score` call per lesson could not express what
/// real use needs: an embedding call is made per option per choice, over the network, and it can
/// fail. Ranking a lesson set is then one operation with one failure mode, and the caller answers
/// every lesson's score together — which is also the shape a cached-vector implementation wants. On
/// `Err` the choice **abstains with that reason** rather than ranking a zero: a zero score is a
/// silent "nothing matched" and would read in the A/B as "the lessons did not help".
pub trait Similarity {
    /// Rank `lessons` against `query`, higher being nearer.
    ///
    /// Returns `(index, score)` pairs, the index being a position in `lessons`. The order is not
    /// significant — [`select`] sorts deterministically — only the pairing is.
    ///
    /// # Errors
    ///
    /// The reason the ranking could not be computed. It travels into
    /// [`Verdict::abstain_reason`] verbatim, so it must name what failed (a timeout, a refused
    /// embedding call) rather than say "error".
    fn rank(&self, query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String>;
}

/// The deterministic stand-in for the tested vector similarity.
///
/// **A known difference from the tested behaviour, stated rather than hidden.** §7.2 computes, per
/// option, the similarity of the option's `match_text` to the lesson's whole record using lesson
/// vectors built once at load. Token overlap is a cheap deterministic substitute for that number.
/// The selection **rule** — pre-filter, then per option, then de-duplicate, then cut to four — is
/// the tested rule and is what the tests below pin.
///
/// **The maze reproduction must run with the tested similarity**, and nothing here supplies one: a
/// [`Similarity`] over real vectors is the harness's to provide, and until it does the reproduction
/// is not faithful. [`TokenOverlap`] is a stand-in for these tests, not for the frozen run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenOverlap;

impl Similarity for TokenOverlap {
    fn rank(&self, query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
        Ok(lessons
            .iter()
            .enumerate()
            .map(|(index, lesson)| {
                (
                    index,
                    token_overlap_similarity(query, &lesson.record_text()),
                )
            })
            .collect())
    }
}

/// The Jaccard overlap of two token sets, lower-cased on word boundaries.
///
/// It exists so the selection rule is testable with no embedding model and no network — see
/// [`TokenOverlap`] for why it is not the tested metric.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn token_overlap_similarity(a: &str, b: &str) -> f32 {
    let tokens = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(|t| t.to_ascii_lowercase())
            .collect()
    };
    let left = tokens(a);
    let right = tokens(b);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let mut shared = 0usize;
    let mut used = vec![false; right.len()];
    for token in &left {
        if let Some(index) = (0..right.len()).find(|&j| !used[j] && &right[j] == token) {
            used[index] = true;
            shared += 1;
        }
    }
    let total = left.len() + right.len() - shared;
    if total == 0 {
        return 0.0;
    }
    shared as f32 / total as f32
}

/// The pre-filter's decision (§7.2): which lessons have a declared kind on the table at all.
///
/// `passed: false` is the **zero-cost** fact — no directive call is made at all, rather than four
/// calls that all answer "not relevant" (A.3). Recorded so the absence is visible in the journal.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn prefilter(options: &[ChoiceOption], lessons: &[Lesson]) -> Prefilter {
    let survivors = lessons.iter().filter(|l| l.eligible(options)).count();
    Prefilter {
        passed: survivors > 0,
        survivors: survivors as u32,
    }
}

/// The matching selection: **pre-filter, then per option, then de-duplicate, then cut** (§7.2).
///
/// The order is the point, not an optimisation (M4):
/// 1. **pre-filter** by kind, so the four slots are spent only on lessons that could issue a
///    directive;
/// 2. **per option**, take that option's two most similar lessons — which is what keeps the lesson
///    about the dangerous option from being crowded out by lessons about cheap ones (v3);
/// 3. **de-duplicate** by **instruction**, keeping the **first** occurrence. The quota is spent
///    BEFORE de-duplication (item I): an option takes its top two, and a lesson already seen still
///    counts against that two. Walking past a seen lesson to find a new one instead — the first
///    version — fills all four slots almost every time, which means more directive calls and a
///    different lesson set than the scored run;
/// 4. **cut to four**, in option order.
///
/// The query is the domain's **prefix plus the option's own match text** — `"an option leads " +
/// match_text`, with the space (item K). Scoring the match text alone silently drops the prefix the
/// tested wording carries.
///
/// # Errors
///
/// The similarity failed to rank (item L), **or answered something that is not a ranking**: a
/// duplicated index, an index outside `lessons`, or a non-finite score. Both are the same kind of
/// failure — the caller cannot select from that answer — so both abstain with the reason rather
/// than selecting from a set the caller had to guess at. The distinction matters: silently dropping
/// a bad pair (the first version's `filter_map`) would shrink an option's candidate list without a
/// word, which reads in the trace as "fewer lessons matched" when the truth is "the ranking was
/// malformed".
pub fn select(
    domain: &DomainSpec,
    options: &[ChoiceOption],
    lessons: &[Lesson],
    similarity: &dyn Similarity,
) -> Result<Vec<MatchedLesson>, String> {
    let eligible: Vec<&Lesson> = lessons.iter().filter(|l| l.eligible(options)).collect();
    if eligible.is_empty() {
        return Ok(Vec::new());
    }

    let mut selected: Vec<MatchedLesson> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for option in options {
        let query = format!("{}{}", domain.match_text, option.match_text);
        let scored = similarity.rank(&query, lessons)?;
        let mut ranked: Vec<(&Lesson, f32)> = Vec::with_capacity(scored.len());
        for (seen_index, (index, score)) in scored.iter().enumerate() {
            // A ranking is `(position in lessons, score)`. Anything else is not a ranking the
            // selector can use, and each way it can be wrong is named below rather than dropped.
            if scored[..seen_index]
                .iter()
                .any(|(earlier, _)| earlier == index)
            {
                return Err(format!(
                    "similarity ranked lesson index {index} more than once"
                ));
            }
            let Some(lesson) = lessons.get(*index) else {
                return Err(format!(
                    "similarity ranked lesson index {index}, but only {} lessons were given",
                    lessons.len()
                ));
            };
            if !score.is_finite() {
                return Err(format!(
                    "similarity scored lesson {} as {score}, which is not a number",
                    lesson.id
                ));
            }
            // The eligibility filter chose a subset, so the lookup goes through the original slice
            // rather than assuming the two line up.
            if lesson.eligible(options) {
                ranked.push((lesson, *score));
            }
        }
        // Deterministic tie order: higher similarity, then stored rank, then id — so the selection
        // never depends on hash or insertion order.
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.stored_rank.cmp(&b.0.stored_rank))
                .then(a.0.id.cmp(&b.0.id))
        });

        // Take this option's top two FIRST, then de-duplicate: a seen lesson spends the quota.
        for (lesson, score) in ranked.into_iter().take(LESSONS_PER_OPTION) {
            let key = lesson.text_key();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            selected.push(MatchedLesson {
                lesson_id: lesson.id.clone(),
                similarity: score,
                stored_rank: lesson.stored_rank,
            });
            if selected.len() == LESSONS_PER_CHOICE {
                return Ok(selected);
            }
        }
    }
    Ok(selected)
}

/// The proposals a choice issues, **in selection order** (review item D).
///
/// The directive calls run concurrently, so they *finish* in whatever order the provider answers.
/// The directive list the decision call and the trace see must still follow [`select`]'s order,
/// which is option order with the nearest option's lessons first — that is the order the scored
/// wording puts a lesson about the first option in. Without this step, making the calls concurrent
/// silently reorders every directive list in the trace.
///
/// `answers` is `(lesson_id, parsed)` in **completion** order. The result is the proposals ordered by
/// `selected`, paired with the **selected lesson ids that got no answer at all**.
///
/// The two absences are deliberately not merged, because they are different facts about the run:
/// a lesson the provider answered `not relevant` for was **asked and declined** — the call was spent
/// and it counts as a directive call that produced no directive; a lesson with no entry in `answers`
/// at all was **never answered**, which is a failed or dropped call. Counting them together would
/// read a provider outage as a lesson that had nothing to say, and the directive-call counter would
/// overstate how many calls the provider actually served.
///
/// # Errors
///
/// Two answers for one lesson id. The caller cannot join that deterministically — either answer could
/// be the one the provider meant — so it is refused rather than resolved by taking the first, which
/// would silently discard an answer and make the trace disagree with the calls that were made.
pub fn proposals_in_selection_order(
    lessons: &[Lesson],
    selected: &[MatchedLesson],
    answers: &[(String, ParsedDirective)],
) -> Result<(Vec<Proposal>, Vec<String>), String> {
    let mut proposals = Vec::new();
    let mut unanswered = Vec::new();
    // Duplicates are detected in `answers` itself, not in the join: the loop below walks `selected`
    // and takes the first match, so a second answer for one lesson would never be looked at again —
    // the check has to see the answers, not the joins.
    let mut seen_answer: Vec<&String> = Vec::new();
    for (lesson_id, _) in answers {
        if seen_answer.contains(&lesson_id) {
            return Err(format!(
                "two answers for lesson {lesson_id}, which one call cannot produce"
            ));
        }
        seen_answer.push(lesson_id);
    }
    for matched in selected {
        let Some(parsed) = answers
            .iter()
            .find(|(lesson_id, _)| lesson_id == &matched.lesson_id)
            .map(|(_, parsed)| parsed)
        else {
            // No answer for a lesson that WAS asked: a dropped or failed call.
            unanswered.push(matched.lesson_id.clone());
            continue;
        };

        // A `not relevant` answer is a spent call with nothing to say; it issues no proposal and it
        // is NOT unanswered.
        let ParsedDirective::Instruction {
            verb,
            label,
            reason,
            raw,
        } = parsed
        else {
            continue;
        };
        // A selected lesson is in the live set by construction; the lookup is here because the two
        // slices arrive separately and the body must come from the set, not from the match record.
        let Some(lesson) = lessons.iter().find(|l| l.id == matched.lesson_id) else {
            continue;
        };
        proposals.push(Proposal {
            lesson: lesson.clone(),
            directive: Directive {
                label: label.clone(),
                verb: *verb,
                reason: reason.clone(),
                raw: raw.clone(),
                lesson_id: matched.lesson_id.clone(),
            },
        });
    }
    Ok((proposals, unanswered))
}

/// Order two finished attempts for adoption (§9.5, review item N): by **outcome class first, and by
/// fewer steps only inside the `completed` class**.
///
/// [`Outcome`] carries no cost, so the class alone is not enough — but the tested rule does not make
/// steps a tie-break in every class. §9.5 ranks `completed (fewer steps better) > out of budget >
/// stuck`, and the parenthesised cost rule belongs to `completed` **alone**: a cheaper `stuck` run
/// did not do better than a dearer one, it just gave up sooner, and treating it as the better attempt
/// would adopt a set because it failed faster. So `Stuck@40` and `Stuck@55` are [`Ordering::Equal`],
/// and a tie adopts the **candidate** (the rewritten set goes live unless its trial is strictly
/// worse) — the step count does not enter into it.
///
/// The cost comparison exists at all because the v4 failure (29/30 fell to 23/30) was a `completed`
/// candidate adopted despite taking more steps than the incumbent: within `completed`, finishing
/// later is worse.
///
/// Returns [`Ordering::Greater`] when `a` is the better attempt. An outcome absent from `rank` ranks
/// below every outcome in it, so a domain that grows an outcome and forgets to rank it is treated as
/// worst rather than silently best.
///
/// This function is the comparator only — it says which attempt is better, not whether the candidate
/// goes live. The adoption predicate lives in a separate call, and it is pinned by a test that
/// `Ordering::Equal` means the **candidate** is adopted under the
/// default rule, not the incumbent: `Stuck@40` old vs `Stuck@55` new -> `Equal` -> the NEW set goes
/// live (§9.5 `adopted = new_rank >= old_rank`). The prose here already drifted once in exactly that
/// direction, which is why the rule needs a test rather than a sentence. Which of the live set or the
/// candidate a tie favours is now [`TieRule`]'s to say, so this comparator stays pure and is left
/// unmodified by any rule; only a `Completed` pair is ordered by steps, so two failures of the same
/// kind are `Equal` whatever their step counts.
pub fn attempt_order(a: (Outcome, u32), b: (Outcome, u32), rank: &[Outcome]) -> Ordering {
    attempt_order_under(a, b, rank, CostTieBreak::CompletedOnly)
}

/// Whether the **cost** (the attempt's step count) breaks a tie inside a class, and in which
/// classes (review point 1a).
///
/// A domain parameter rather than a constant, because the two domains measure the same number for
/// different things. The maze's recorded rule is [`Self::CompletedOnly`]: it ranks
/// `completed (fewer steps better) > out of budget > stuck`, and the parenthesised part belongs to
/// `completed` alone, because a cheaper `stuck` maze run did not do better — it gave up sooner. The
/// done-or-continue domain measures **budget spent**, where a cheaper attempt inside the SAME ending
/// did better: it reached that ending having cost the run less. That is the term review 1a requires,
/// and without it "never stop, burn the whole allowance" is never ranked below stopping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CostTieBreak {
    /// Steps decide only between two `completed` attempts — the maze's recorded rule, and the
    /// default, so no existing domain changes behaviour.
    #[default]
    CompletedOnly,
    /// Steps decide between two attempts that ended the SAME way, with a **noise margin** (review
    /// 1a-i). `margin_percent` is a share of the incumbent's cost: the cheaper attempt wins only
    /// when it is cheaper by MORE than that share, and inside the margin the pair is a tie that
    /// [`TieRule`] decides. Without the margin a tie needs an exactly-equal pair, which a Jack
    /// replay almost never produces — so the strict tie rule would never be consulted and a
    /// candidate failing one step sooner would count as "better" and go live. That is the churn
    /// again through the other door.
    SameEnding {
        /// How much cheaper (as a percentage of the incumbent's cost) a candidate must be before
        /// the cost term calls it better. Inside this band the pair is a tie.
        margin_percent: u32,
    },
}

/// [`attempt_order`] with the domain's cost rule supplied explicitly.
///
/// [`attempt_order`] is this function under [`CostTieBreak::CompletedOnly`], so the maze's recorded
/// rule is unchanged and any caller that does not know about the setting keeps its old behaviour.
#[must_use]
pub fn attempt_order_under(
    a: (Outcome, u32),
    b: (Outcome, u32),
    rank: &[Outcome],
    cost: CostTieBreak,
) -> Ordering {
    let class = |outcome: Outcome| {
        rank.iter()
            .position(|candidate| *candidate == outcome)
            .unwrap_or(rank.len())
    };
    // A **lower** position in `rank` is the better class, so the comparison is reversed to express
    // "Greater means a is the better attempt".
    let by_class = class(b.0).cmp(&class(a.0));
    if by_class != Ordering::Equal {
        return by_class;
    }
    // Same class, so the cost may or may not decide (see [`CostTieBreak`]). Fewer steps is better,
    // so the comparison is reversed again.
    match cost {
        // The maze's recorded rule: steps decide between two `completed` attempts and nowhere else.
        CostTieBreak::CompletedOnly if a.0 != Outcome::Completed => Ordering::Equal,
        CostTieBreak::CompletedOnly => b.1.cmp(&a.1),
        // Review 1a-i: the margin makes this a decision about a REAL difference rather than about
        // one step. Inside the band the pair is [`Ordering::Equal`], so the domain's [`TieRule`]
        // decides — which is the whole point of having a tie rule. The band is measured against the
        // DEARER of the two, so the comparison stays antisymmetric (swapping the arguments cannot
        // turn a tie into a win) and the incumbent sets the scale, since it is the dearer side in
        // every case a candidate could win.
        CostTieBreak::SameEnding { margin_percent } => {
            let dearer = a.1.max(b.1);
            let cheaper = a.1.min(b.1);
            let gap = u64::from(dearer - cheaper) * 100;
            let band = u64::from(margin_percent) * u64::from(dearer);
            if gap <= band {
                Ordering::Equal
            } else {
                b.1.cmp(&a.1)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The code rules — §7.3 (kind check), §4 (removal), §7.4 (precedence, pick).
// ---------------------------------------------------------------------------------------------

/// One directive call's outcome: the lesson it was asked for, and what it answered.
///
/// The pairing is **code's**, because a call is made *for* a lesson. Carrying the lesson body means
/// a directive citing a lesson that is not in the live set is **unrepresentable**, rather than a
/// sixth drop check the spec does not define (§7.3 is a closed list of four checks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// The lesson whose memory produced the instruction.
    pub lesson: Lesson,
    /// The parsed instruction.
    pub directive: Directive,
}

/// The code half's verdict on one choice, built on the substrate's [`Verdict`].
///
/// `completing` is the label of an option that **code has proved** satisfies the acceptance
/// surface, or `None` — not "the option that would finish the task" (§7.4.1, S1).
///
/// A single-option list is not a choice and this returns the forced record with **zero** calls, so
/// §9.3 / A.10's "only one option: <option> -> <result>" step still reaches the journal.
#[must_use]
pub fn adjudicate(
    options: &[ChoiceOption],
    proposals: &[Proposal],
    completing: Option<&str>,
) -> Verdict {
    adjudicate_with(
        options,
        proposals,
        completing,
        SituationRule::Off,
        &mut SituationTally::default(),
    )
}

/// [`adjudicate`] with the #640 §5 **situation-match rule** armed, reporting what it did.
///
/// `situation` is the only condition that differs between the rule's two arms, and the tally is
/// written for §5.5's requirement that the journal say whether the rule **fired** or was
/// **overridden** rather than leaving an inert arm to be misread as a null result.
///
/// The rule can only ever **refuse** a removal. It never adds one, never reorders, and never reaches
/// the pick: with [`SituationRule::Off`] this function is behaviourally identical to the shipped
/// path, which is the byte-identity guarantee and is pinned by a test.
#[must_use]
pub fn adjudicate_with(
    options: &[ChoiceOption],
    proposals: &[Proposal],
    completing: Option<&str>,
    situation: SituationRule<'_>,
    tally: &mut SituationTally,
) -> Verdict {
    // §7.4.5 / A.2: one option is no choice. The step is recorded, and it spends nothing.
    if let Some(forced) = forced(options) {
        return forced;
    }
    if options.is_empty() {
        return Verdict::todays_path();
    }

    let mut result = Verdict::todays_path();

    // --- §7.3: the kind check. A draft that fails ANY check is dropped, with the check. ---------
    let mut standing: Vec<&Proposal> = Vec::new();
    for proposal in proposals {
        let directive = &proposal.directive;
        let Some(option) = options.iter().find(|o| o.label == directive.label) else {
            // Check 1: the label is not among the options on the table.
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::UnknownLabel,
            });
            continue;
        };
        // Check 3: a lesson declaring no kind may issue **neither** direction — note 33594 A.2 marks
        // this as a behaviour of the maze experiment's agent that must not be copied.
        let declared = match directive.verb {
            DirectiveVerb::Prefer => proposal.lesson.prefer.as_deref(),
            DirectiveVerb::Avoid => proposal.lesson.avoid.as_deref(),
        };
        let Some(declared) = declared else {
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::NoKindDeclared,
            });
            continue;
        };
        // Check 2b (#641): the OPTION carries no kind, so no directive may name it. This is its own
        // check rather than a branch of check 2, because the two facts are different: an unkinded
        // option is one about which nothing can be asserted (an abstention), while a kinded option
        // of the wrong kind is a positive disagreement. Leaving it inside check 2 made the drop an
        // accident of `!=` — it reported `KindMismatch`, the same word a real mismatch gets, so the
        // reason was unprovable from the record and the two causes could not be told apart.
        let Some(option_kind) = option.kind.as_deref() else {
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::OptionKindUnassigned,
            });
            continue;
        };
        // Check 2: the named option's kind is the kind the lesson declared for this verb.
        if option_kind != declared {
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::KindMismatch,
            });
            continue;
        }
        // Check 4 (v5a): an AVOID from a lesson that ALSO declares a prefer kind stands only if
        // **another** option of that preferred kind is on offer — the avoided option itself does not
        // count. Without the exclusion, a lesson whose prefer and avoid kinds are the same keeps its
        // AVOID alive on the strength of the very option it is avoiding; without the check at all,
        // "prefer beacon, avoid unexplored" removed the only safe exit when no beacon exit existed.
        let avoid_with_absent_preferred_kind = directive.verb == DirectiveVerb::Avoid
            && proposal
                .lesson
                .prefer
                .as_deref()
                .is_some_and(|prefer_kind| {
                    !options.iter().any(|o| {
                        o.label != directive.label && o.kind.as_deref() == Some(prefer_kind)
                    })
                });
        if avoid_with_absent_preferred_kind {
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::PreferredKindAbsent,
            });
            continue;
        }
        standing.push(proposal);
    }

    // --- §4 + §7.4.2: removal. Only ALTERNATIVE siblings, never the last option, never a
    // code-proved completion, and — when **every** option is avoided — none at all. That last rule
    // keeps a set of confident beliefs from emptying the table: an agent that avoids everything has
    // said nothing useful, and the decision call must still have a choice.
    let every_option_avoided = options.iter().all(|option| {
        standing
            .iter()
            .any(|p| p.directive.verb == DirectiveVerb::Avoid && p.directive.label == option.label)
    });
    if !every_option_avoided {
        for proposal in standing
            .iter()
            .copied()
            .filter(|p| p.directive.verb == DirectiveVerb::Avoid)
        {
            let Some(option) = options.iter().find(|o| o.label == proposal.directive.label) else {
                continue;
            };
            // #640 §5.1/§5.4: the situation-match guard, **first** in the chain. It is a property
            // of the LESSON, so testing it before the option-shaped guards costs nothing and keeps
            // the chain's reading order "is this lesson allowed" then "is this option removable".
            //
            // `None` is the rule unarmed or unable to engage (§5.5's inert case, which the caller
            // records separately); `Some(Other)` is a cue that names another situation, so this
            // AVOID cannot remove and the option stays for the decision call. Classified on one
            // call, so a candidate is never tallied twice.
            match situation.scope(&proposal.lesson.cue) {
                Some(CueScope::Current) => tally.fired += 1,
                Some(CueScope::Unscoped) => {}
                Some(CueScope::Other) => {
                    tally.overridden += 1;
                    continue;
                }
                None => {}
            }
            // A PART is ranked later, never removed (§4).
            if option.relation != Relation::Alternative {
                continue;
            }
            // The one option that would finish the task is exempt from AVOID (§7.4.1) — and only
            // when code proved it.
            if completing == Some(option.label.as_str()) {
                continue;
            }
            // The last option is never removed.
            let others = options
                .iter()
                .filter(|o| o.label != option.label)
                .filter(|o| !result.removed.iter().any(|r| r.label == o.label))
                .count();
            if others == 0 {
                continue;
            }
            if result.removed.iter().any(|r| r.label == option.label) {
                continue;
            }
            result.removed.push(Removal {
                label: option.label.clone(),
                lesson_id: proposal.lesson.id.clone(),
            });
        }
    }

    // --- §7.4.3: precedence. A PREFER naming a removed option is dropped with its check. An AVOID
    // that **removed** its option is not dropped: it stood and it took effect, so it stays in the
    // verdict — the rewrite input prints it as "your memories said: AVOID B: ..." (item A). What
    // changes is only the list the DECISION CALL is shown, and that is [`shown`], derived below.
    // The invariant this preserves: a directive is in exactly one of `directives` and `dropped`.
    for proposal in standing {
        let directive = &proposal.directive;
        if directive.verb == DirectiveVerb::Prefer
            && result.removed.iter().any(|r| r.label == directive.label)
        {
            result.dropped.push(DroppedDirective {
                directive: directive.clone(),
                check: DropCheck::NamesRemovedOption,
            });
            continue;
        }
        result.directives.push(directive.clone());
    }

    // --- §7.4.1 / §7.4.4: code decides, or the decision call does.
    if let Some(completed) = completing {
        if options.iter().any(|o| o.label == completed) {
            result.pick = Some(completed.to_string());
            result.source = Some(PickSource::Code(CodePick::Completed));
            return result;
        }
    }
    // Computed into an owned label BEFORE the assignment: the survivor scan borrows `result`, so
    // holding a reference across `result.pick = ...` would not compile.
    let only_remaining = {
        let survivors: Vec<&ChoiceOption> = options
            .iter()
            .filter(|o| !result.removed.iter().any(|r| r.label == o.label))
            .collect();
        match survivors.as_slice() {
            [one] => Some(one.label.clone()),
            _ => None,
        }
    };
    if let Some(label) = only_remaining {
        result.pick = Some(label);
        result.source = Some(PickSource::Code(CodePick::LastRemaining));
    }
    result
}

/// The directives the **decision call** is shown: every standing directive, minus the AVOIDs that
/// actually removed their option (item A).
///
/// The split exists because the two consumers need different things from one list. The **rewrite**
/// gets the whole verdict — an AVOID that worked is the lesson the rewrite must be able to keep, and
/// the maze experiment's agent prints it as "your memories said: AVOID B: ...". The **decision call**
/// gets only what is still actionable: once the option is gone, re-stating its avoidance is a wasted
/// line that invites the actuator to reason about what is no longer there. AVOIDs that removed
/// nothing (a PART, or an option spared because it was the last one) stay shown, because they are then
/// the only signal left.
#[must_use]
pub fn shown(verdict: &Verdict) -> Vec<&Directive> {
    verdict
        .directives
        .iter()
        .filter(|directive| {
            !(directive.verb == DirectiveVerb::Avoid
                && verdict.removed.iter().any(|r| r.label == directive.label))
        })
        .collect()
}

/// The forced record: a choice with exactly one option.
///
/// One option is no choice — no model call, no agent call — but the **step** is still a journal
/// event, because the rewrite input lists forced choices as `only one option: <option> -> <result>`.
/// The source is [`CodePick::OnlyOption`] and the calls are zero, so the record is distinguishable
/// from a decision the agent actually made.
#[must_use]
pub fn forced(options: &[ChoiceOption]) -> Option<Verdict> {
    let [only] = options else {
        return None;
    };
    let mut verdict = Verdict::todays_path();
    verdict.pick = Some(only.label.clone());
    verdict.source = Some(PickSource::Code(CodePick::OnlyOption));
    Some(verdict)
}

/// Whether the agent is consulted at all: a **single** option is no choice (§7.4.5 / A.2), and a
/// set with a code-proved completion is taken by code before any recall or model call (item C).
#[must_use]
pub fn consults(options: &[ChoiceOption], completing: Option<&str>) -> bool {
    options.len() > 1 && completing.is_none_or(|label| !options.iter().any(|o| o.label == label))
}

/// The abstention value: nothing removed, nothing emitted, the choice proceeds exactly as today
/// (§8.3). `reason` names the overrun, so the abstain *share* can be read against the A/B's 10 %
/// validity gate rather than reported as "no effect" when the truth is "never ran".
#[must_use]
pub fn abstain(reason: &str) -> Verdict {
    let mut verdict = Verdict::todays_path();
    verdict.abstained = true;
    verdict.abstain_reason = Some(reason.to_string());
    verdict
}

// ---------------------------------------------------------------------------------------------
// The parsers (§9.1, §9.2 / A.6).
// ---------------------------------------------------------------------------------------------

/// What a directive call's reply was parsed as (§9.1 / A.6).
///
/// It is not a [`Directive`], because that carries the lesson id and the call half owns that: the
/// parser sees text, not the call's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedDirective {
    /// A usable one-line instruction.
    Instruction {
        /// The verb.
        verb: DirectiveVerb,
        /// The label named.
        label: String,
        /// The reason after the colon.
        reason: String,
        /// The reply's **first line, verbatim** — not a re-render. The maze experiment's agent shows
        /// this string to the decision call and the rewrite, so `PREFER B: reason` rebuilt from the
        /// fields above is close but is not the scored wording (§2.2).
        raw: String,
    },
    /// The reply said "nothing relevant" in the directive grammar's own terms: a bare
    /// `not relevant`, an empty reply, or prose that never starts with a verb.
    NotRelevant,
    /// #721: the reply **started with `PREFER`/`AVOID`** but the rest was not a usable
    /// instruction — a label that is not a single ASCII letter (`PREFER read-the-docs: …`), or a
    /// verb line with no colon at all.
    ///
    /// ## A MEASUREMENT BUCKET, and nothing else
    ///
    /// The two became indistinguishable the moment a model answered with the option's *name*
    /// instead of its letter: with thinking off, `PREFER read-the-docs: …` parsed as
    /// [`Self::NotRelevant`], so a run whose directives were mostly discarded looked exactly like
    /// one where the model deliberately declined. Counting them apart is this variant's whole
    /// purpose, and its only purpose.
    ///
    /// It is therefore **deliberately indistinguishable from [`Self::NotRelevant`] in behaviour**:
    /// both issue no proposal and are NOT counted as unanswered, and no consumer may branch on
    /// this variant to change what the agent does. A name→label mapping is being A/B-tested
    /// elsewhere; until those numbers exist the parser keeps today's semantics, so a reply that
    /// lands here still has exactly the effect it had before this variant existed.
    Malformed {
        /// The raw first non-empty line, **verbatim** — the same shape [`Self::Instruction`]
        /// carries, so the debug line can show what the model actually wrote rather than a
        /// re-render of what the parser wished it had written.
        raw: String,
    },
}

/// The end-of-text token the model leaks when thinking is off (#640 review, item F).
const END_OF_TEXT_TOKEN: &str = "<|endoftext|>";

/// Strip the leaked end-of-text token, and the whitespace around it, before either parser sees the
/// reply (item F).
///
/// The maze experiment's agent does this before parsing, and the leak is not hypothetical: with
/// thinking off
/// the model emits it, typically followed by a newline. Left in, a reply that begins with the token
/// and a newline parses as "not relevant", and in the decision parser the token's own letters
/// (`endoftext` -> `e`, `t`, ...) are read as option labels.
///
/// The trim is **conditional on the token being present**. Trimming unconditionally would also eat
/// the leading and trailing spaces of an ordinary directive line, and the stored `raw` deliberately
/// keeps its own spacing (see `directive_parser_takes_the_first_line_only`) — the raw first line is
/// evidence of what the model actually wrote, so the cleaner must not quietly normalise it.
#[must_use]
fn clean_reply(reply: &str) -> String {
    if !reply.contains(END_OF_TEXT_TOKEN) {
        return reply.to_string();
    }
    reply.replace(END_OF_TEXT_TOKEN, "").trim().to_string()
}

/// Parse a directive call's reply: the **first line only**, and anything not starting `PREFER` or
/// `AVOID` counts as "not relevant" (§9.1 / A.6).
#[must_use]
pub fn parse_directive(reply: &str) -> ParsedDirective {
    let cleaned = clean_reply(reply);
    // The first NON-EMPTY line: leading blank lines are the same leading whitespace the cleaner
    // strips, and a directive never starts on a blank line.
    let raw = cleaned
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let first = raw.trim();
    for (verb, prefix) in DIRECTIVE_PREFIXES {
        let Some(rest) = first.strip_prefix(prefix) else {
            continue;
        };
        // #721: from here on the verb WAS present, so the reply is a directive attempt that
        // failed rather than a model declining. Both arms below are `Malformed`, not
        // `NotRelevant`, and that is a deliberate reading of the missing-colon case too: a line
        // that opens with `PREFER`/`AVOID` and then stops is a truncated instruction, and filing
        // it under "the lesson had nothing to say" is exactly the conflation #721 exists to end.
        // The behaviour is unchanged — neither variant issues a proposal, and neither is
        // unanswered.
        let Some((label, reason)) = rest.split_once(':') else {
            return ParsedDirective::Malformed {
                raw: raw.to_string(),
            };
        };
        let label = label.trim();
        // A label is a single letter (§9.6, A–F): anything else is not an instruction.
        if label.len() != 1 || !label.chars().all(|c| c.is_ascii_alphabetic()) {
            return ParsedDirective::Malformed {
                raw: raw.to_string(),
            };
        }
        return ParsedDirective::Instruction {
            verb,
            label: label.to_ascii_uppercase(),
            reason: reason.trim().to_string(),
            raw: raw.to_string(),
        };
    }
    ParsedDirective::NotRelevant
}

/// The wire prefixes a directive may open with, in the order both parsers try them.
///
/// ONE list on purpose. [`parse_directive`] reads a label after these, and [`map_named_directive`]
/// reads a KIND NAME after them, so a second copy would let the two drift about what counts as a
/// verb — which would show up as a reply the letter parser counts as malformed and the fallback
/// does not recognise, or the reverse.
const DIRECTIVE_PREFIXES: [(DirectiveVerb, &str); 2] = [
    (DirectiveVerb::Prefer, "PREFER"),
    (DirectiveVerb::Avoid, "AVOID"),
];

/// Take one option's **kind name** where the directive grammar wants its label (#721 phase 2).
///
/// The measured failure phase 1 counted: asked for `PREFER <label>`, DeepSeek V4.1 Flash with
/// thinking off answers `PREFER read-the-docs: ...` — the option's NAME, which is one of the kinds
/// code offered, spelled exactly. That is a usable instruction in everything but the label's
/// spelling, and with this mapping on it becomes one.
///
/// ## The rule, exactly (and nothing beyond it)
///
/// 1. The first non-empty line must open with `PREFER` or `AVOID`; anything else is not an attempt.
/// 2. Split at the **first** `:` — the head before it is the verb plus a name.
/// 3. The head is **exactly two parts**. `PREFER read-the-docs extra: x` is not a name, and is left
///    alone rather than guessed at.
/// 4. The name is stripped of surrounding `<>*`'"` and lowercased, then compared to each offered
///    option's kind for **equality** — never a prefix and never fuzzy. `search` must not resolve to
///    `search-the-code` or `search-the-web`, which is precisely why a prefix match was refused: it
///    would turn an ambiguous reply into a confident wrong pick.
/// 5. **Exactly one** option may match. Two matches is not a tie to break; it is an ambiguous reply,
///    and the honest reading is to leave it malformed.
///
/// Without a colon the whole line is the head (`PREFER Read-The-Docs`), so the reply keeps its
/// meaning and simply carries an empty reason — the measured failure produced both spellings.
///
/// A mapped reply is returned as an ordinary [`ParsedDirective::Instruction`] whose `raw` is the
/// normal form `<VERB> <label>:<rest>`, so every downstream consumer sees the shape it already
/// handles and none of them has to know this fallback exists.
#[must_use]
pub fn map_named_directive(reply: &str, options: &[ChoiceOption]) -> Option<ParsedDirective> {
    let cleaned = clean_reply(reply);
    let raw = cleaned
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let first = raw.trim();
    // No verb at all is not an attempt, so the fallback declines it (`?`).
    let (verb, prefix, after) = DIRECTIVE_PREFIXES
        .iter()
        .find_map(|&(verb, prefix)| first.strip_prefix(prefix).map(|rest| (verb, prefix, rest)))?;
    let (head, rest) = match after.split_once(':') {
        Some((head, rest)) => (head, rest),
        None => (after, ""),
    };
    // Rule 3: two parts, no more. A head that is not exactly one token is not a name.
    let mut parts = head.split_whitespace();
    let (Some(name), None) = (parts.next(), parts.next()) else {
        return None;
    };
    let name = name.trim_matches(|c| matches!(c, '<' | '>' | '*' | '`' | '\'' | '"'));
    if name.is_empty() {
        return None;
    }
    let wanted = name.to_ascii_lowercase();
    // Rules 4 and 5: an exact kind match, and exactly one of them.
    let mut found: Option<&ChoiceOption> = None;
    for option in options {
        let Some(kind) = option.kind.as_deref() else {
            continue;
        };
        if !kind.eq_ignore_ascii_case(&wanted) {
            continue;
        }
        if found.is_some() {
            // A second match is an ambiguous reply, not a tie to break.
            return None;
        }
        found = Some(option);
    }
    let option = found?;
    Some(ParsedDirective::Instruction {
        verb,
        label: option.label.clone(),
        reason: rest.trim().to_string(),
        // The SAME prefix the reply was read with, so the normal form cannot spell the verb
        // differently from the grammar that accepted it.
        raw: format!("{prefix} {}:{}", option.label, rest),
    })
}

/// Parse a decision call's reply (§9.2 / A.6): the first label letter among `remaining`, or — for an
/// invalid or missing label — the **first remaining option**, so the fallback is definite and
/// deterministic rather than a second call.
///
/// Returns the label **and whether it was the fallback**, because a fallback pick and a model pick
/// carry the same label: without the flag an A/B reads a parser failure as agreement (item H).
/// Returns `None` only when nothing remains to pick.
#[must_use]
pub fn parse_decision(reply: &str, remaining: &[String]) -> Option<(String, bool)> {
    let first = remaining.first()?;
    for ch in clean_reply(reply).chars() {
        if !ch.is_ascii_alphabetic() {
            continue;
        }
        let wanted = ch.to_ascii_uppercase().to_string();
        if let Some(index) = remaining
            .iter()
            .position(|label| label.eq_ignore_ascii_case(&wanted))
        {
            return Some((remaining[index].clone(), false));
        }
    }
    Some((first.clone(), true))
}

// ---------------------------------------------------------------------------------------------
// Cost (§8).
// ---------------------------------------------------------------------------------------------

/// The directive calls one choice spends, given how many lessons were selected (§8.1). Encoding it
/// as a function rather than prose is what lets the bound be asserted.
#[must_use]
pub fn directive_calls(selected: usize) -> usize {
    selected.min(LESSONS_PER_CHOICE)
}

/// Whether the choice overran its wall-clock budget (§8.3).
#[must_use]
pub fn overran(deadline_ms: u64, now_ms: u64) -> bool {
    now_ms >= deadline_ms
}

/// The per-run counters (§10). Carried as plain data so the caller can fold them into a trace or a
/// report without this module knowing what a trace is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Counters {
    /// Choices in the run's domains.
    pub eligible: u64,
    /// Choices the agent was consulted on.
    pub choices: u64,
    /// Choices handed back unchanged because the budget was overrun.
    pub abstained: u64,
    /// Choices where at least one lesson was matched.
    pub choices_with_lesson: u64,
    /// Directives that stood.
    pub directives_issued: u64,
    /// Directives a check dropped.
    pub directives_dropped: u64,
    /// Directives whose pick agreed with the decision call's.
    pub directives_followed: u64,
    /// Directives the decision call went against.
    pub directives_overridden: u64,
    /// Options removed by a standing AVOID.
    pub options_removed: u64,
    /// Sub-calls: directive calls plus decision calls, across the run.
    pub extra_calls: u64,
    /// Prompt-side tokens, counted **separately** from output because the maze's ~5x cost was the
    /// input half (S6).
    pub prompt_tokens: u64,
    /// Output-side tokens.
    pub output_tokens: u64,
    /// Wall clock spent in the agent.
    pub wall_ms: u64,
    /// The live generation number the run read at session start.
    pub live_generation: u64,
    /// Rewrites attempted (one per failed task at most).
    pub rewrites_tried: u64,
    /// Rewrites adopted.
    pub rewrites_adopted: u64,
    /// Rewrites reverted at a phase boundary.
    pub rewrites_reverted: u64,
}

impl Counters {
    /// The abstention share of eligible choices (§8.3, M6).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn abstain_share(&self) -> f64 {
        if self.eligible == 0 {
            return 0.0;
        }
        self.abstained as f64 / self.eligible as f64
    }

    /// Whether the run must be reported **INCONCLUSIVE** rather than negative: a slow endpoint that
    /// abstains turns the on-arm into the off-arm, and reading that as "no effect" is the one thing
    /// the gate exists to prevent (M6).
    #[must_use]
    pub fn inconclusive(&self) -> bool {
        self.abstain_share() > ABSTAIN_INCONCLUSIVE_SHARE
    }

    /// The counters as one trace object (§10.2). Prompt and output tokens stay **separate** fields
    /// with the sum stated, so neither half can hide the other.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "eligible": self.eligible,
            "choices": self.choices,
            "abstained": self.abstained,
            "abstain_share": self.abstain_share(),
            "inconclusive": self.inconclusive(),
            "choices_with_lesson": self.choices_with_lesson,
            "directives_issued": self.directives_issued,
            "directives_dropped": self.directives_dropped,
            "directives_followed": self.directives_followed,
            "directives_overridden": self.directives_overridden,
            "options_removed": self.options_removed,
            "extra_calls": self.extra_calls,
            "prompt_tokens": self.prompt_tokens,
            "output_tokens": self.output_tokens,
            "tokens": self.prompt_tokens + self.output_tokens,
            "wall_ms": self.wall_ms,
            "live_generation": self.live_generation,
            "rewrites_tried": self.rewrites_tried,
            "rewrites_adopted": self.rewrites_adopted,
            "rewrites_reverted": self.rewrites_reverted,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The three prompt strings (§9) — the domain owns the whole string.
// ---------------------------------------------------------------------------------------------

/// One structural defect in a domain's prompts (§9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptDefect {
    /// The directive prompt does not state the `PREFER`/`AVOID`/`not relevant` output form the
    /// parser depends on.
    DirectiveFormMissing,
    /// The decision prompt does not ask for a single label.
    DecisionFormMissing,
    /// The rewrite prompt does not state the JSON-array shape.
    RewriteFormMissing,
    /// The rewrite prompt does not name a declared key the stored schema needs.
    RewriteKeyMissing,
    /// A prompt states something about an option **kind** outside the rewrite's output vocabulary —
    /// the domain hint §9.4 forbids, which in the experiment produced harmful AVOIDs and lost an
    /// A/B.
    KindHint,
}

impl PromptDefect {
    /// The wire word for the trace.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectiveFormMissing => "directive-form-missing",
            Self::DecisionFormMissing => "decision-form-missing",
            Self::RewriteFormMissing => "rewrite-form-missing",
            Self::RewriteKeyMissing => "rewrite-key-missing",
            Self::KindHint => "kind-hint",
        }
    }
}

/// The structural test over a domain's three prompts (§9, the structural half of acceptance 1).
///
/// It asserts only what must be present and what must **not**:
/// - the three output forms the two parsers and the rewrite ladder depend on;
/// - the rewrite's declared keys;
/// - that **no** prompt states anything about an option kind, except the rewrite prompt naming the
///   closed kind list as its required **output vocabulary** — which §9.4 states is not a hint.
#[must_use]
pub fn structural_violations(prompts: &DomainPrompts, kinds: &[&str]) -> Vec<PromptDefect> {
    let mut defects = Vec::new();

    if !(prompts.directive.contains("PREFER")
        && prompts.directive.contains("AVOID")
        && prompts.directive.contains("not relevant"))
    {
        defects.push(PromptDefect::DirectiveFormMissing);
    }
    if !prompts.decision.contains("label") {
        defects.push(PromptDefect::DecisionFormMissing);
    }
    if !prompts.rewrite.contains("JSON array") {
        defects.push(PromptDefect::RewriteFormMissing);
    }
    if !["'when'", "'lesson'", "'prefer'", "'avoid'"]
        .iter()
        .all(|key| prompts.rewrite.contains(*key))
    {
        defects.push(PromptDefect::RewriteKeyMissing);
    }

    // No STATEMENT about an option kind outside the rewrite's output vocabulary. The rewrite prompt
    // is exempt by design (§9.4); the directive and decision prompts are the two that must carry no
    // domain hint at all, because a hint is what produced harmful AVOIDs.
    //
    // The test is a statement, not the bare word (review item M). A bare-word test rejects the
    // scored maze prompt, whose decision string says "reach the goal" — and `goal` is a maze kind.
    // It misfires the same way on Jack's plain words (`check`, `stop`, `edit`, `retry`) the moment a
    // prompt uses one in ordinary prose. What §9.4 forbids is the prompt *telling the model about a
    // kind*, so detection looks for the kind word in a framing that predicates something of it.
    let directive_lower = prompts.directive.to_lowercase();
    let decision_lower = prompts.decision.to_lowercase();
    if kinds
        .iter()
        .any(|kind| states_a_kind(&directive_lower, kind) || states_a_kind(&decision_lower, kind))
    {
        defects.push(PromptDefect::KindHint);
    }
    defects
}

/// The framings that make a kind word a **statement about the kind** (§9.4, review item M).
///
/// `{k}` is the kind. These are the shapes a hint takes: predicating something of the kind
/// (`retry is not the goal`), or naming it in an instruction to prefer, avoid, choose or pick.
/// Deliberately not a bare-word match — see the call site for what that broke.
const KIND_STATEMENT_FRAMES: [&str; 9] = [
    "{k} is",
    "{k} are",
    "{k} was",
    "prefer {k}",
    "avoid {k}",
    "choose {k}",
    "pick {k}",
    "kind {k}",
    "{k} kind",
];

/// Whether `prompt_lower` states something about `kind`.
fn states_a_kind(prompt_lower: &str, kind: &str) -> bool {
    if kind.is_empty() {
        return false;
    }
    let kind = kind.to_lowercase();
    KIND_STATEMENT_FRAMES
        .iter()
        .any(|frame| prompt_lower.contains(&frame.replace("{k}", &kind)))
}

/// The Jack-domain wording for a domain, with its own noun, closed kind list and set cap (§9).
///
/// The structure is the spec's; the noun, kinds and set cap are substituted, which is what makes
/// one mechanism serve every domain (M1).
#[must_use]
pub fn jack_prompts(domain_noun: &str, kinds: &[&str], set_cap: usize) -> DomainPrompts {
    let kind_list = kinds
        .iter()
        .map(|k| format!("\"{k}\""))
        .collect::<Vec<_>>()
        .join(", ");
    DomainPrompts {
        directive: format!(
            "You are working a {domain_noun}. Below are the options open to you right now, each \
             with a label, and ONE memory from your earlier attempts. Write the single instruction \
             this memory gives for THIS choice, in exactly one of these forms and nothing else:\n\
             PREFER <label>: <reason, at most 10 words>\n\
             AVOID <label>: <reason, at most 10 words>\n\
             not relevant\n\
             Use only labels from the list, and apply the memory ONLY to an option whose \
             description matches what the memory is about. Be definite; no 'maybe', no restating \
             the memory."
        ),
        decision: format!(
            "You are working a {domain_noun} to reach its acceptance criteria. Choose which open \
             option to take next. The instructions listed come from your own past experience: \
             follow them. If two conflict, obey the AVOID. With no instruction, prefer the option \
             most likely to reach the acceptance criteria, then the cheapest to start. Respond with \
             ONLY the option's label letter."
        ),
        rewrite: format!(
            "You just finished one attempt at a {domain_noun}. Below is the WHOLE attempt: every \
             choice you faced, the options you had, what you picked and what happened, then the \
             final state, the outcome, how much work you wasted, and the lessons you held going in. \
             Work out which choices cost you the attempt or wasted work, and which lesson (if any) \
             pushed you into them. Then rewrite your COMPLETE set of lessons for a DIFFERENT task \
             of the same kind (same project, role and choice type, different request): keep the \
             ones that still hold, merge ones that say the same thing, fix or DROP any that caused \
             wasted work or contradict each other, add what is new. At most {set_cap}, most \
             important first. Each lesson is an object with: 'when' — the trigger, worded like the \
             option descriptions you are shown; 'lesson' — a direct instruction starting with \
             PREFER or AVOID; 'prefer' and 'avoid' — the KIND of option the lesson says to prefer \
             or avoid, each one of {kind_list} or null. No identifiers, no labels. Answer with ONLY \
             a JSON array of those objects, e.g. [{{\"when\": \"...\", \"lesson\": \"PREFER A: \
             ...\", \"prefer\": \"...\", \"avoid\": null}}], and nothing else."
        ),
        frames: CallFrames::tested(),
    }
}

/// The lesson scope: `(project, role, domain)` (§6.1). All three are **fields**, not keys, because
/// lane identity is one user key and a lane is distinguished by what that key is assigned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonScope {
    /// The working project.
    pub project: String,
    /// The lane's role.
    pub role: String,
    /// The choice domain (§2.4) — the third component, because 8 lessons cannot be shared across
    /// two unrelated kinds of decision (M2).
    pub domain: String,
}

impl LessonScope {
    /// The store namespace lessons are written under (§6.2).
    ///
    /// It is deliberately **outside** the memory gate's facts prefix: a lesson is not a fact about
    /// the world, and the REPLACES supersession judge asks a question about facts, so a lesson filed
    /// as a fact could be rejected irreversibly before the trial mechanism ever saw it.
    #[must_use]
    pub fn lesson_domain(&self) -> String {
        format!(
            "jack-lessons/{}/{}/{}",
            self.project, self.role, self.domain
        )
    }

    /// The scope as the stored pointer carries it (§6.1: all three are **fields** in the record,
    /// never keys).
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "project": self.project,
            "role": self.role,
            "domain": self.domain,
        })
    }

    /// Read a stored scope back.
    ///
    /// # Errors
    ///
    /// A component is missing. All three are required: a scope with two of them is a different
    /// scope, and inferring the third would load one lane's lessons into another's run.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        let field = |name: &str| -> Result<String, StoreError> {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    StoreError::Malformed(format!("a lesson scope needs a '{name}' string"))
                })
        };
        Ok(Self {
            project: field("project")?,
            role: field("role")?,
            domain: field("domain")?,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The STORE half (#640 part 1): generations, the pointer, and the harness's loaded set.
// ---------------------------------------------------------------------------------------------

/// One stored generation: a numbered lesson set for one scope (§6.3).
///
/// A generation is **immutable once written**. The only thing that ever changes about it is its
/// trial score, which the adoption rule appends; the lessons themselves are never rewritten in
/// place, because a candidate set is compared against the one that was live when the trial began
/// (§6.4) and an in-place edit would destroy the half of that comparison that was measured.
#[derive(Debug, Clone, PartialEq)]
pub struct Generation {
    /// The generation number, **1-based** and per scope. Numbers are never reused: the next
    /// candidate is `max + 1` even when every earlier one was rejected (§6.3).
    pub gen: u64,
    /// The set. At most [`JACK_LESSONS_PER_SET`] lessons (§6.3) — enforced at construction, so a
    /// stored generation can never hold a ninth.
    pub lessons: Vec<Lesson>,
    /// The attempt id the rewrite that produced this set came from (§6.3 `from_failure`), or
    /// `None` for a hand-authored seed set. Carried so the trace can say which failure taught it.
    pub from_failure: Option<String>,
    /// How the set has scored while it was live (§6.3 `trial`).
    pub trial: Trial,
}

impl Generation {
    /// A generation, refusing a set larger than the cap (§6.3).
    ///
    /// The cap is checked **here**, at the one door a generation comes in through, rather than by
    /// each writer: a generation that could hold nine lessons would make every downstream count
    /// (the prompt's "at most 8", the rewrite's own array length) a claim about the writer rather
    /// than about the record.
    ///
    /// # Errors
    ///
    /// The set holds more than `cap` lessons.
    pub fn new(
        gen: u64,
        lessons: Vec<Lesson>,
        from_failure: Option<String>,
        cap: usize,
    ) -> Result<Self, StoreError> {
        if lessons.len() > cap {
            return Err(StoreError::TooManyLessons {
                held: lessons.len(),
                cap,
            });
        }
        Ok(Self {
            gen,
            lessons,
            from_failure,
            trial: Trial::default(),
        })
    }

    /// The generation as the stored JSON record (§6.3's shape).
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "record": GENERATION_RECORD,
            "gen": self.gen,
            "lessons": self
                .lessons
                .iter()
                .map(|lesson| json!({
                    "id": lesson.id,
                    "when": lesson.cue,
                    "lesson": lesson.instruction,
                    "prefer": lesson.prefer,
                    "avoid": lesson.avoid,
                    "stored_rank": lesson.stored_rank,
                }))
                .collect::<Vec<_>>(),
            "from_failure": self.from_failure,
            "trial": self.trial.to_value(),
        })
    }

    /// Read a stored generation back.
    ///
    /// # Errors
    ///
    /// The record is not a generation, or a lesson in it is missing a required field. A malformed
    /// line is reported rather than skipped: silently dropping a generation would renumber nothing
    /// and leave a hole the next writer would fill, which is the reuse §6.3 forbids.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        if value.get("record").and_then(Value::as_str) != Some(GENERATION_RECORD) {
            return Err(StoreError::Malformed("not a generation record".to_string()));
        }
        let gen = value
            .get("gen")
            .and_then(Value::as_u64)
            .ok_or_else(|| StoreError::Malformed("a generation needs a number".to_string()))?;
        let lessons = value
            .get("lessons")
            .and_then(Value::as_array)
            .ok_or_else(|| StoreError::Malformed("a generation needs a lesson array".to_string()))?
            .iter()
            .map(lesson_from_value)
            .collect::<Result<Vec<_>, _>>()?;
        let from_failure = value
            .get("from_failure")
            .and_then(Value::as_str)
            .map(str::to_string);
        let trial = value
            .get("trial")
            .map_or_else(Trial::default, Trial::from_value);
        Ok(Self {
            gen,
            lessons,
            from_failure,
            trial,
        })
    }
}

/// Read one stored lesson out of a generation's JSON.
fn lesson_from_value(value: &Value) -> Result<Lesson, StoreError> {
    let field = |name: &str| -> Result<String, StoreError> {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| StoreError::Malformed(format!("a lesson needs a '{name}' string")))
    };
    let optional = |name: &str| -> Option<String> {
        value.get(name).and_then(Value::as_str).map(str::to_string)
    };
    #[allow(clippy::cast_possible_truncation)]
    let stored_rank = value
        .get("stored_rank")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    Ok(Lesson {
        id: field("id")?,
        cue: field("when")?,
        instruction: field("lesson")?,
        prefer: optional("prefer"),
        avoid: optional("avoid"),
        stored_rank,
    })
}

/// A generation's trial record: how often it was live and how often the task ended well (§6.3).
///
/// The score is **`{successes, tasks}`, never a bare count** — a raw count favours whichever set
/// happened to live longest, and the rate is the only comparison `best` may be ranked on (S3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trial {
    /// Tasks that ended well while this generation was live.
    pub successes: u64,
    /// Tasks it was live for.
    pub tasks: u64,
    /// Tasks in which this generation **matched at least one lesson**. Zero is the fact the spec
    /// calls "a run where the agent never fired", which reads as inconclusive rather than as
    /// evidence the lessons did not help (§12.2, M6).
    pub matched_tasks: u64,
}

impl Trial {
    /// Whether this generation has the minimum sample to be **ranked** for `best` (§6.3, S3).
    /// It governs ranking only, **never** adoption.
    #[must_use]
    pub fn comparable(&self, min_tasks: u64) -> bool {
        self.tasks >= min_tasks
    }

    /// The success **rate**, or `None` with no tasks behind it — the absence is reported rather
    /// than answered as `0.0`, which would rank an untested set below a measured bad one.
    #[must_use]
    pub fn success_rate(&self) -> Option<f64> {
        if self.tasks == 0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        Some(self.successes as f64 / self.tasks as f64)
    }

    /// The trial as the stored object.
    #[must_use]
    pub fn to_value(self) -> Value {
        json!({
            "successes": self.successes,
            "tasks": self.tasks,
            "matched_tasks": self.matched_tasks,
        })
    }

    /// Read a stored trial back; a missing or partial object is an all-zero trial rather than an
    /// error, because a generation written before a field existed is still a valid generation.
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        let field = |name: &str| value.get(name).and_then(Value::as_u64).unwrap_or(0);
        Self {
            successes: field("successes"),
            tasks: field("tasks"),
            matched_tasks: field("matched_tasks"),
        }
    }
}

/// Where a generation sits in the rewrite lifecycle (G3).
///
/// The tested harness records, per rewrite, the trial outcome of both attempts and whether the
/// candidate was adopted. A generation's lesson list is immutable and its [`Trial`] only counts;
/// neither can say *what happened to this candidate*, so the status is its own record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationStatus {
    /// Written but not yet trialled. It is inert until a pointer names it (§6.3).
    Candidate,
    /// Trialled and adopted: the pointer named it.
    Adopted,
    /// Trialled and kept out because the incumbent was strictly better (§9.5).
    Rejected,
    /// Stored but **not trialled**, because another lane moved the pointer while the trial ran
    /// (§6.4 S4) or the task could not be replayed (§9.5 S3). It is kept and numbered.
    RejectedStale,
}

impl GenerationStatus {
    /// The stored spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Adopted => "adopted",
            Self::Rejected => "rejected",
            Self::RejectedStale => "rejected-stale",
        }
    }

    /// Read a stored spelling back.
    ///
    /// # Errors
    ///
    /// The spelling is not one of the four. An unknown status is reported rather than defaulted:
    /// silently reading a corrupt status as `Candidate` would let a rejected set look triallable.
    pub fn from_stored(value: &str) -> Result<Self, StoreError> {
        match value {
            "candidate" => Ok(Self::Candidate),
            "adopted" => Ok(Self::Adopted),
            "rejected" => Ok(Self::Rejected),
            "rejected-stale" => Ok(Self::RejectedStale),
            other => Err(StoreError::Malformed(format!(
                "'{other}' is not a generation status"
            ))),
        }
    }
}

/// The pointer record: one per scope, and the **single commit point** (§6.3, A.8).
///
/// Nothing else in the store makes a generation visible. A candidate is written in full first and
/// is inert until a pointer names it, so a half-written generation can never be read — and a
/// crashed rewrite leaves the previous generation live, always.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonPointer {
    /// The scope this pointer governs.
    pub scope: LessonScope,
    /// The generation the harness must load (§6.3 `live`).
    pub live: u64,
    /// The best-scoring generation recorded for this scope (§6.3 `best`). It is **recorded**, not
    /// followed: a revert is an explicit pointer move back to it at a phase boundary, never an
    /// automatic one (§6.3, S3).
    pub best: u64,
}

impl LessonPointer {
    /// The pointer as the stored JSON record.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "record": POINTER_RECORD,
            "scope": self.scope.to_value(),
            "live": self.live,
            "best": self.best,
        })
    }

    /// Read a stored pointer back.
    ///
    /// # Errors
    ///
    /// The record is not a pointer, or it names no scope. A pointer whose scope cannot be read is
    /// refused rather than guessed at: attributing it to the wrong scope would load one lane's
    /// lessons into another's run.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        if value.get("record").and_then(Value::as_str) != Some(POINTER_RECORD) {
            return Err(StoreError::Malformed("not a pointer record".to_string()));
        }
        let scope = value
            .get("scope")
            .ok_or_else(|| StoreError::Malformed("a pointer needs a scope".to_string()))
            .and_then(LessonScope::from_value)?;
        let live = value.get("live").and_then(Value::as_u64).ok_or_else(|| {
            StoreError::Malformed("a pointer needs a live generation".to_string())
        })?;
        let best = value.get("best").and_then(Value::as_u64).unwrap_or(live);
        Ok(Self { scope, live, best })
    }
}

/// What went wrong talking to the lesson store.
///
/// A plain enum rather than a boxed error: the two failure classes the caller must react to
/// differently — "the write was refused, the pointer did not move" and "the pointer names a
/// generation that is not there" — are distinguishable without downcasting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The store could not be read or written.
    Io(String),
    /// A stored line is not the record it claims to be.
    Malformed(String),
    /// A set was offered with more lessons than the scope's cap allows (§6.3).
    TooManyLessons {
        /// How many it held.
        held: usize,
        /// The cap it exceeded.
        cap: usize,
    },
    /// The pointer names a generation the store does not hold, so loading it would invent a set.
    /// The previous generation stays live: an unreadable pointer is not a pointer move.
    MissingGeneration {
        /// The scope.
        scope: String,
        /// The number the pointer named.
        gen: u64,
    },
    /// A seed holds at least one generation but **no pointer**, so nothing would be live and
    /// [`LessonSet::load_seeded`] would answer the empty set. Refused loudly (#640): a hand-placed
    /// seed is two lines, and the second one missing is the easiest way to lose a day to a silent
    /// no-op — the run would spend zero calls and read as "no effect".
    ///
    /// Distinct from a cold scope, which holds **no** generations and no pointer and is the
    /// ordinary starting state, not a fault.
    SeedWithoutPointer {
        /// The scope.
        scope: String,
    },
    /// A compare-and-set commit found the pointer already moved. The adoption path commits only
    /// against the live generation its paired trial measured, so a peer lane moving the pointer
    /// makes this lane's candidate stale: it is kept and numbered, not adopted (§6.4 S4).
    Stale {
        /// The scope.
        scope: String,
        /// The generation the writer measured its candidate against; `None` is the cold start.
        expected: Option<u64>,
        /// The generation that is actually live now; `None` if the pointer was never written.
        found: Option<u64>,
    },
    /// A number is already taken for this scope. Numbers are never reused (§6.3). It is its own
    /// variant rather than `Malformed` because it is a **refused write** the caller resolves by
    /// re-reading and allocating again, not a corrupt line it should report.
    NumberTaken {
        /// The scope.
        scope: String,
        /// The number already stored.
        gen: u64,
    },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "lesson store i/o: {reason}"),
            Self::Malformed(reason) => write!(f, "lesson store record: {reason}"),
            Self::TooManyLessons { held, cap } => {
                write!(
                    f,
                    "a lesson set holds {held}, which is over the cap of {cap}"
                )
            }
            Self::MissingGeneration { scope, gen } => {
                write!(
                    f,
                    "the pointer for {scope} names generation {gen}, which is not stored"
                )
            }
            Self::Stale {
                scope,
                expected,
                found,
            } => {
                let name = |gen: Option<u64>| match gen {
                    Some(gen) => format!("generation {gen}"),
                    None => "no pointer".to_string(),
                };
                write!(
                    f,
                    "the pointer for {scope} moved: this trial measured {} and {} is live",
                    name(*expected),
                    name(*found)
                )
            }
            Self::NumberTaken { scope, gen } => {
                write!(
                    f,
                    "generation {gen} is already stored for {scope}, and numbers are never reused"
                )
            }
            Self::SeedWithoutPointer { scope } => {
                write!(
                    f,
                    "the lesson seed for {scope} holds a generation but no pointer, so nothing \
                     would be live and the run would spend zero calls; add the pointer line"
                )
            }
        }
    }
}

impl std::error::Error for StoreError {}

/// The stored records' own type tags, so one file per scope can hold both kinds and each line is
/// read as the record it claims to be. A line with neither tag is refused rather than guessed at.
const GENERATION_RECORD: &str = "generation";
/// See [`GENERATION_RECORD`].
const POINTER_RECORD: &str = "pointer";
/// A generation's trial score, **last line wins** (G2). A generation's lesson list is immutable,
/// but its score changes every time it is live, and an append-only file with an immutable
/// generation line had nowhere to put that. Keeping the score in its own record is what lets the
/// generation stay immutable while the score is updated.
const TRIAL_RECORD: &str = "trial";
/// A generation's lifecycle status, **last line wins** (G3).
const STATUS_RECORD: &str = "status";

// ROOM LEFT, DELIBERATELY NOT BUILT (review carry-over): a per-lesson, or per-lesson-per-kind,
// counter record that OUTLIVES generations.
//
// The shape already admits it: every record here is a `{"record": <tag>, ...}` line
// addressed by generation number, and last-line-wins is how both `trial` and `status` are updated
// in place. A counter record would be a fourth tag keyed by something stabler than a generation
// number, read the same way. Two things are NOT yet true and are what would have to change:
//
//   1. **There is no stable lesson identity to key it on.** A rewrite renumbers positionally
//      (`l{index}` — see `lesson_from_rewrite`), so a counter keyed on `Lesson::id` would reset
//      whenever the lesson moved position in the next set.
//   2. **Nothing counts per lesson today.** `Trial` counts per GENERATION (`successes`, `tasks`,
//      `matched_tasks`), and `bump_trial` is the atomic increment for it.
//
// So the work is the identity question first and the record second. Not built here on purpose:
// the tie rule and the paired result are what this MR is for, and a counter with a positional key
// would be a number that silently resets.

/// One side of a paired trial: how that attempt ended and at what step.
///
/// This is the unit [`PairedOutcome`] carries twice — once for the incumbent, once for the
/// candidate — so "how each attempt ended" has one shape rather than two parallel field sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// The class the attempt ended in.
    pub outcome: Outcome,
    /// Steps the attempt took, which is the cost tie-break inside `completed` (§9.5 N).
    pub steps: u32,
}

impl Attempt {
    /// The attempt as the stored object.
    #[must_use]
    pub fn to_value(self) -> Value {
        json!({ "outcome": self.outcome.as_str(), "steps": self.steps })
    }

    /// Read a stored attempt. The outcome word must be one the enum knows.
    ///
    /// # Errors
    ///
    /// The outcome word is outside the domain's closed list, or `steps` is not a step count.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        let word = value
            .get("outcome")
            .and_then(Value::as_str)
            .ok_or_else(|| StoreError::Malformed("an attempt needs an outcome".into()))?;
        let outcome = Outcome::parse(word)
            .ok_or_else(|| StoreError::Malformed(format!("'{word}' is not a trial outcome")))?;
        let steps = value.get("steps").and_then(Value::as_u64).unwrap_or(0);
        let steps = u32::try_from(steps)
            .map_err(|_| StoreError::Malformed(format!("{steps} steps is not a step count")))?;
        Ok(Self { outcome, steps })
    }
}

/// **Both sides** of the paired trial, carried on the status record (§9.5, review carry-over 3).
///
/// The status alone says *that* a candidate was adopted or rejected; this says **which generation it
/// was measured against and how each attempt ended**, which is what makes an adoption auditable
/// after the fact. Recording only the candidate's side was the gap: a rejection then read as
/// "the candidate was worse" with no record of worse *than what*, so a later reader could not tell
/// a fair comparison from a trial run against a set the pointer had already left.
///
/// It rides on the status record rather than the immutable generation, because it is a fact about
/// the trial, not about the lesson set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairedOutcome {
    /// The live generation the candidate was measured against (`expected_live` at commit time), or
    /// `None` on a **cold start** where there was no live generation at all.
    ///
    /// Carried so a stale commit can be recognised from the record alone, and so a cold-start
    /// adoption is not misread as an adoption against a generation 0 that never existed.
    pub incumbent_gen: Option<u64>,
    /// How the incumbent's attempt ended.
    ///
    /// **Independent of [`Self::incumbent_gen`]**, because a cold start has one but not the other:
    /// there was no live *generation*, yet there **was** an attempt — the one made holding no
    /// lessons — and the first candidate is measured against it. So `incumbent_gen: None` with
    /// `incumbent: Some(..)` is the normal cold start, and it is what makes a first set that does
    /// worse than the lesson-less attempt refuseable. `incumbent: None` alongside a real generation
    /// is still a contradiction — a named generation whose result was lost — and is refused.
    pub incumbent: Option<Attempt>,
    /// How the candidate's attempt ended.
    pub candidate: Attempt,
}

impl PairedOutcome {
    /// The trial result as the stored object.
    ///
    /// A cold start writes `incumbent_gen: null` **alone** — no generation existed, so writing a zero
    /// where the number would be would read back as generation 0 — and still carries its `incumbent`
    /// attempt, because the lesson-less run is what the first candidate was measured against.
    #[must_use]
    pub fn to_value(self) -> Value {
        json!({
            "incumbent_gen": self.incumbent_gen,
            "incumbent": self.incumbent.map(Attempt::to_value),
            "candidate": self.candidate.to_value(),
        })
    }

    /// Read a stored paired result back. An unreadable one is reported rather than guessed at.
    ///
    /// A record written before both sides were carried has only `outcome`/`steps` at the top level.
    /// That shape is **refused** rather than read as one side: it does not say which generation was
    /// the yardstick, so reading it would invent the very fact this type exists to record. Nothing in
    /// the wild is in that shape — the one-sided field shipped the same day as the store, behind a
    /// switch that is off by default — so refusing costs no real record, and a trial that needs the
    /// missing side can simply be re-run.
    ///
    /// A cold start is `incumbent_gen: null` with an `incumbent` attempt present (review R1): the
    /// generation is absent, the attempt is not.
    ///
    /// # Errors
    ///
    /// The record is one-sided (no `incumbent` key at all), it names a generation but carries no
    /// attempt for it, or an outcome word is outside the closed list.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        let Some(incumbent_value) = value.get("incumbent") else {
            return Err(StoreError::Malformed(
                "a paired result must carry BOTH sides; this one predates the incumbent record"
                    .into(),
            ));
        };
        let candidate = value.get("candidate").ok_or_else(|| {
            StoreError::Malformed("a paired result must carry the candidate's side".into())
        })?;
        // `null` is the cold start; a number is a real generation.
        let incumbent_gen =
            match value.get("incumbent_gen") {
                Some(Value::Null) => None,
                Some(gen) => Some(gen.as_u64().ok_or_else(|| {
                    StoreError::Malformed(
                        "a paired result named a non-integer incumbent generation".into(),
                    )
                })?),
                None => return Err(StoreError::Malformed(
                    "a paired result must name the incumbent generation, or null for a cold start"
                        .into(),
                )),
            };
        let incumbent = match incumbent_value {
            Value::Null => None,
            other => Some(Attempt::from_value(other)?),
        };
        // The two halves encode different facts, so only ONE pairing is a contradiction: a NAMED
        // generation whose attempt is missing is a record with its yardstick's result lost. A cold
        // start legitimately has an attempt and no generation (review R1), so that pairing is valid.
        if incumbent_gen.is_some() && incumbent.is_none() {
            return Err(StoreError::Malformed(
                "a paired result named an incumbent generation but carried no attempt for it"
                    .into(),
            ));
        }
        Ok(Self {
            incumbent_gen,
            incumbent,
            candidate: Attempt::from_value(candidate)?,
        })
    }
}

/// The store's seam: the operations the rest of the module needs, and nothing else.
///
/// It is a trait for the same reason [`Similarity`] is: the durable half must be swappable for an
/// in-memory double in a test, and a store that could only be the file implementation would put a
/// filesystem in every unit test — including the ones whose whole point is that **no store call is
/// made** (§7.1, §13.2 T4). A transport recorder implementing this trait is how that zero is
/// asserted rather than assumed.
pub trait LessonStorage: Send + Sync {
    /// Every generation stored for `scope`, in number order.
    ///
    /// # Errors
    ///
    /// The store could not be read, or a line is not a generation.
    fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError>;

    /// The pointer for `scope`, or `None` when the scope has never been written (§6.3: **no
    /// pointer = no lessons**).
    ///
    /// # Errors
    ///
    /// The store could not be read, or a line is not a pointer.
    fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError>;

    /// Store a whole generation. It is **inert**: nothing reads it until a pointer names it.
    ///
    /// # Errors
    ///
    /// The set is over the cap, the number is already taken (§6.3: numbers are never reused), or
    /// the write failed.
    fn put_generation(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<(), StoreError>;

    /// Move the pointer — **the single commit point**. Before this returns, the named generation
    /// is live; before it is called, it is not.
    ///
    /// # Errors
    ///
    /// The named generation is not stored, or the write failed. Either way the pointer has not
    /// moved.
    fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError>;

    /// **Compare-and-set commit** — the adoption path's only way to move the pointer (B2b).
    ///
    /// [`Self::put_pointer`] commits unconditionally, so between the stale check a caller does and
    /// the write it performs a peer lane can move the pointer and this lane commits over it. The
    /// re-read and the write here are one atomic section: `expected_live` is the generation the
    /// paired trial measured, and a `None` means the cold start, which must still be absent.
    ///
    /// # Errors
    ///
    /// The pointer moved ([`StoreError::Stale`]), the named generation or `best` is not stored, or
    /// the write failed. In every case the pointer has not moved.
    fn commit_pointer(
        &self,
        pointer: &LessonPointer,
        expected_live: Option<u64>,
    ) -> Result<(), StoreError>;

    /// **Allocate the next number and store the generation, atomically** (B2).
    ///
    /// This is the write the rewrite path uses. It exists because [`Self::put_generation`] takes a
    /// number the caller already chose, and a caller that reads `max` and then writes is exactly
    /// the two-writer race B2 names: both compute `n`, and the loser's refusal is a re-read away
    /// from being correct but leaves a wasted attempt. Here the `+1` and the append happen inside
    /// one locked section, so concurrent writers on a scope get distinct numbers by construction.
    ///
    /// # Errors
    ///
    /// The set is over `cap`, the store could not be read or written.
    fn append_generation(
        &self,
        scope: &LessonScope,
        lessons: Vec<Lesson>,
        from_failure: Option<String>,
        cap: usize,
    ) -> Result<Generation, StoreError>;

    /// The trial score recorded for `gen`, or an all-zero trial when none has been written (G2).
    ///
    /// # Errors
    ///
    /// The store could not be read.
    fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError>;

    /// Record a generation's trial score. **Last write wins** — a score is updated, never edited
    /// into the generation, which is immutable (§6.3).
    ///
    /// # Errors
    ///
    /// The generation is not stored, or the write failed.
    fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError>;

    /// **Add to** a generation's trial counters, under the same lock as the read (G2).
    ///
    /// [`Self::put_trial`] writes absolute counts, so two lanes that each read a trial and write it
    /// back lose one lane's task. A live generation gains a task on every run, and those runs are
    /// not serialised, so the increment has to be the atomic operation rather than the read.
    ///
    /// # Errors
    ///
    /// The generation is not stored, or the write failed.
    fn bump_trial(
        &self,
        scope: &LessonScope,
        gen: u64,
        successes: u64,
        tasks: u64,
        matched_tasks: u64,
    ) -> Result<Trial, StoreError>;

    /// A generation's lifecycle status, or [`GenerationStatus::Candidate`] before anything is
    /// written (G3).
    ///
    /// # Errors
    ///
    /// The store could not be read.
    fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError>;

    /// How the paired trial's attempt ended, if one was recorded with the status.
    ///
    /// # Errors
    ///
    /// The store could not be read.
    fn paired_of(&self, scope: &LessonScope, gen: u64)
        -> Result<Option<PairedOutcome>, StoreError>;

    /// Record a generation's lifecycle status. **Last write wins.**
    ///
    /// # Errors
    ///
    /// The generation is not stored, or the write failed.
    fn put_status(
        &self,
        scope: &LessonScope,
        gen: u64,
        status: GenerationStatus,
        paired: Option<PairedOutcome>,
    ) -> Result<(), StoreError>;
}

/// The generation rule: the number a new candidate must take (§6.3).
///
/// `max + 1`, never a reused number and never `len + 1`. The distinction matters exactly when a
/// candidate is rejected: `len` would hand the next candidate a number an earlier one already has
/// as soon as anything is dropped, and nothing is dropped.
#[must_use]
pub fn next_generation(stored: &[Generation]) -> u64 {
    stored.iter().map(|g| g.gen).max().unwrap_or(0) + 1
}

/// Which of two generations `best` should name (§6.3, S3).
///
/// The incumbent, the challenger and the domain's minimum sample go in; the generation number
/// `best` should name comes out. **Ties go to the earlier generation**, so an equal set cannot
/// make the pointer oscillate, and a generation with fewer than `min_tasks` behind it is never
/// ranked at all — it was recorded, and that is all, until it has a sample.
///
/// This is **not** the adoption test. Adoption is decided by the one paired same-task trial
/// (§9.5) and never consults this function; merging the two would let a single lucky task move the
/// pointer.
#[must_use]
pub fn best_of(incumbent: &Generation, challenger: &Generation, min_tasks: u64) -> u64 {
    // BOTH sides must clear the minimum sample. Checking only the challenger let an incumbent at
    // 1-of-1 outrank a comparable challenger at 7-of-8, which is the same single-lucky-task move
    // this rule exists to prevent — it just arrived from the other side.
    let incumbent_ranked = incumbent.trial.comparable(min_tasks);
    let challenger_ranked = challenger.trial.comparable(min_tasks);
    match (incumbent_ranked, challenger_ranked) {
        (true, false) => incumbent.gen,
        (false, true) => challenger.gen,
        // Neither has a sample: NOTHING is ranked, so the incumbent stays — the same answer the
        // rule gave before the minimum was applied symmetrically.
        (false, false) => incumbent.gen,
        (true, true) => {
            let (Some(incumbent_rate), Some(challenger_rate)) = (
                incumbent.trial.success_rate(),
                challenger.trial.success_rate(),
            ) else {
                return incumbent.gen;
            };
            // Ties to the EARLIER generation — by number, which is also the writing order.
            if challenger_rate > incumbent_rate
                || (challenger_rate == incumbent_rate && challenger.gen < incumbent.gen)
            {
                challenger.gen
            } else {
                incumbent.gen
            }
        }
    }
}

/// The in-memory generation store: the implementation the tests pin the rules against, and the one
/// an embedder or an A/B harness can use with no filesystem.
///
/// It is not a cache over the file store; it is a store. The file implementation is
/// [`LessonFileStore`], written from this one so the rules are tested once, without a disk.
#[derive(Debug, Default)]
pub struct MemoryLessonStore {
    /// Per-scope state, keyed by the scope's store namespace ([`LessonScope::lesson_domain`]).
    scopes: Mutex<HashMap<String, StoredScope>>,
}

/// What one scope holds, in either store.
#[derive(Debug, Default, Clone)]
struct StoredScope {
    /// The generations, in number order.
    generations: Vec<Generation>,
    /// The pointer, when one has ever been written.
    pointer: Option<LessonPointer>,
    /// Trial scores by generation number, last write wins (G2). Kept apart from the generation line
    /// so a score can be updated without editing the immutable lesson list.
    trials: HashMap<u64, Trial>,
    /// Lifecycle status by generation number, last write wins (G3).
    statuses: HashMap<u64, GenerationStatus>,
    /// How the paired trial ended, by generation number, last write wins with the status.
    paireds: HashMap<u64, PairedOutcome>,
}

/// Fold the last-wins trial records into the generations a reader sees (G2).
///
/// The score lives in its own record so the lesson list stays immutable, but every reader —
/// [`best_of`] most of all — takes a [`Generation`] and reads `.trial`. Without this fold a stored
/// score would never reach a ranking decision, and `best` would compare zeros forever.
fn with_trials(mut stored: StoredScope) -> Vec<Generation> {
    for generation in &mut stored.generations {
        if let Some(trial) = stored.trials.get(&generation.gen) {
            generation.trial = *trial;
        }
    }
    stored.generations
}

impl MemoryLessonStore {
    /// An empty store. The spec asserts it empty at the start of a unit so a leak from a previous
    /// unit is a loud failure rather than a quiet confound (§12.2, B).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every generation stored for `scope`, in number order — the read the tests use to prove a
    /// generation was written without being committed.
    #[must_use]
    pub fn stored(&self, scope: &LessonScope) -> Vec<Generation> {
        let scopes = self.scopes.lock_ok();
        scopes
            .get(&scope.lesson_domain())
            .map(|stored| with_trials(stored.clone()))
            .unwrap_or_default()
    }
}

impl LessonStorage for MemoryLessonStore {
    fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        Ok(self.stored(scope))
    }

    fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        Ok(self
            .scopes
            .lock_ok()
            .get(&scope.lesson_domain())
            .and_then(|stored| stored.pointer.clone()))
    }

    fn put_generation(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<(), StoreError> {
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(scope.lesson_domain()).or_default();
        if stored.generations.iter().any(|g| g.gen == generation.gen) {
            return Err(StoreError::NumberTaken {
                scope: scope.lesson_domain(),
                gen: generation.gen,
            });
        }
        stored.generations.push(generation.clone());
        stored.generations.sort_by_key(|g| g.gen);
        Ok(())
    }

    fn append_generation(
        &self,
        scope: &LessonScope,
        lessons: Vec<Lesson>,
        from_failure: Option<String>,
        cap: usize,
    ) -> Result<Generation, StoreError> {
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(scope.lesson_domain()).or_default();
        let generation = Generation::new(
            next_generation(&stored.generations),
            lessons,
            from_failure,
            cap,
        )?;
        stored.generations.push(generation.clone());
        stored.generations.sort_by_key(|g| g.gen);
        Ok(generation)
    }

    fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
        Ok(self
            .scopes
            .lock_ok()
            .get(&scope.lesson_domain())
            .and_then(|stored| stored.trials.get(&gen).copied())
            .unwrap_or_default())
    }

    fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(scope.lesson_domain()).or_default();
        if !stored.generations.iter().any(|g| g.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        stored.trials.insert(gen, trial);
        Ok(())
    }

    fn bump_trial(
        &self,
        scope: &LessonScope,
        gen: u64,
        successes: u64,
        tasks: u64,
        matched_tasks: u64,
    ) -> Result<Trial, StoreError> {
        // The READ and the WRITE are one locked section, which is the whole point: a caller that
        // read the trial and wrote it back would lose a concurrent lane's task.
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(scope.lesson_domain()).or_default();
        if !stored.generations.iter().any(|g| g.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let trial = stored.trials.entry(gen).or_default();
        trial.successes += successes;
        trial.tasks += tasks;
        trial.matched_tasks += matched_tasks;
        Ok(*trial)
    }

    fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
        Ok(self
            .scopes
            .lock_ok()
            .get(&scope.lesson_domain())
            .and_then(|stored| stored.statuses.get(&gen).copied())
            .unwrap_or(GenerationStatus::Candidate))
    }

    fn paired_of(
        &self,
        scope: &LessonScope,
        gen: u64,
    ) -> Result<Option<PairedOutcome>, StoreError> {
        Ok(self
            .scopes
            .lock_ok()
            .get(&scope.lesson_domain())
            .and_then(|stored| stored.paireds.get(&gen).copied()))
    }

    fn put_status(
        &self,
        scope: &LessonScope,
        gen: u64,
        status: GenerationStatus,
        paired: Option<PairedOutcome>,
    ) -> Result<(), StoreError> {
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(scope.lesson_domain()).or_default();
        if !stored.generations.iter().any(|g| g.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        stored.statuses.insert(gen, status);
        // A status and its paired result are ONE fact about ONE trial, so they are replaced
        // together: a re-trial that writes a status with no result must not keep answering the
        // previous trial's ending for this generation.
        match paired {
            Some(paired) => {
                stored.paireds.insert(gen, paired);
            }
            None => {
                stored.paireds.remove(&gen);
            }
        }
        Ok(())
    }

    fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(pointer.scope.lesson_domain()).or_default();
        // `best` is a generation number too, so it must name one that is stored (S3): a recorded
        // best that does not exist makes a revert an unloadable pointer.
        for gen in [pointer.live, pointer.best] {
            if !stored.generations.iter().any(|g| g.gen == gen) {
                return Err(StoreError::MissingGeneration {
                    scope: pointer.scope.lesson_domain(),
                    gen,
                });
            }
        }
        // THE COMMIT POINT: up to the previous call nothing read the candidate, and after this
        // assignment it is live. There is exactly one such place in each store, which is what makes
        // a half-written generation unreadable rather than merely unlikely.
        stored.pointer = Some(pointer.clone());
        Ok(())
    }

    fn commit_pointer(
        &self,
        pointer: &LessonPointer,
        expected_live: Option<u64>,
    ) -> Result<(), StoreError> {
        // The compare and the assignment are ONE locked section (B2b).
        let mut scopes = self.scopes.lock_ok();
        let stored = scopes.entry(pointer.scope.lesson_domain()).or_default();
        let found = stored.pointer.as_ref().map(|live| live.live);
        if found != expected_live {
            return Err(StoreError::Stale {
                scope: pointer.scope.lesson_domain(),
                expected: expected_live,
                found,
            });
        }
        for gen in [pointer.live, pointer.best] {
            if !stored.generations.iter().any(|g| g.gen == gen) {
                return Err(StoreError::MissingGeneration {
                    scope: pointer.scope.lesson_domain(),
                    gen,
                });
            }
        }
        stored.pointer = Some(pointer.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// The harness's loaded set — the whole of §7.1's "no store call per choice".
// ---------------------------------------------------------------------------------------------

/// The lesson set the **harness** holds: one scope's live generation, in memory.
///
/// This type is the entire answer to "there must be no store call per choice" (§7.1). It holds
/// **no store handle** and therefore *cannot* reach the store: a choice reads [`Self::lessons`] and
/// matches against that slice, so the per-choice path is a slice iteration and nothing else. The
/// store is touched at exactly the two points §6.4 names — once when the set is loaded at session
/// start, and once on the pre-commit re-read — and both are explicit calls on a store the caller
/// passes in.
///
/// A scope with **no pointer** loads as an empty set (§6.3 "no pointer = no lessons"), which is why
/// a flag-on run with a fresh store spends nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonSet {
    /// The scope this set was loaded for.
    scope: LessonScope,
    /// The generation number the lessons came from, or `None` when the scope has no pointer.
    generation: Option<u64>,
    /// The pointer's `best` at load time, carried so the pre-commit re-read can tell "the live set
    /// moved" from "the ranking changed" (§6.4).
    best: Option<u64>,
    /// The lessons, in stored order. Empty is the normal cold-start state.
    lessons: Vec<Lesson>,
}

impl LessonSet {
    /// An empty set for `scope` — the cold start, and the shape a flag-on run with no pointer
    /// holds. Constructing one touches no store.
    #[must_use]
    pub fn empty(scope: LessonScope) -> Self {
        Self {
            scope,
            generation: None,
            best: None,
            lessons: Vec::new(),
        }
    }

    /// **Load at session start** (§6.4 point 2): one pointer read and at most one generation read.
    ///
    /// The two calls are the whole cost. If the scope has never been written, the pointer read is
    /// the only one made and the result is the empty set — never an error, because "this lane has
    /// not learned anything yet" is the ordinary starting state and not a fault.
    ///
    /// # Errors
    ///
    /// The store could not be read, or its pointer names a generation it does not hold. A pointer
    /// naming a missing generation is refused rather than loaded as empty: loading it as empty
    /// would silently discard a live set the peer lane just adopted.
    pub fn load(store: &dyn LessonStorage, scope: LessonScope) -> Result<Self, StoreError> {
        let Some(pointer) = store.pointer(&scope)? else {
            return Ok(Self::empty(scope));
        };
        let generation = store
            .generations(&scope)?
            .into_iter()
            .find(|generation| generation.gen == pointer.live)
            .ok_or_else(|| StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen: pointer.live,
            })?;
        Ok(Self {
            scope,
            generation: Some(generation.gen),
            best: Some(pointer.best),
            lessons: generation.lessons,
        })
    }

    /// **Load a SEEDED set, refusing a seed that carries no pointer** (#640).
    ///
    /// [`Self::load`] answers the empty set when the scope has no pointer, which is right for a
    /// lane that has never learned anything — but it is the wrong answer for a seed **installed by
    /// hand**, and wrong in the worst way: a seed file that holds a generation line and no pointer
    /// line loads as empty, [`crate::reasoning::ReasoningWindow::consult_recovery`] then answers
    /// `None`, and the run spends zero calls. That is indistinguishable from "the switch is off"
    /// or "there are no lessons", so an experiment reads as "no effect" with full confidence while
    /// the mechanism was never reached.
    ///
    /// The two states are therefore separated: generations present with **no** pointer is a
    /// malformed seed and is an error here; nothing present at all is still the ordinary empty set.
    ///
    /// This is deliberately a separate constructor rather than a change to [`Self::load`]:
    /// a generation without a pointer is a **legitimate** state elsewhere in this module — it is
    /// exactly what a trial candidate is before adoption ([`Self::from_generation`], `§6.4`) — so
    /// turning that into a load-time error would break the trial path to catch a seed.
    ///
    /// # Errors
    ///
    /// [`StoreError::SeedWithoutPointer`] when the scope holds generations but no pointer names a
    /// live one, or the store could not be read / its pointer names a missing generation.
    pub fn load_seeded(store: &dyn LessonStorage, scope: LessonScope) -> Result<Self, StoreError> {
        if store.pointer(&scope)?.is_none() && !store.generations(&scope)?.is_empty() {
            return Err(StoreError::SeedWithoutPointer {
                scope: scope.lesson_domain(),
            });
        }
        Self::load(store, scope)
    }

    /// **Load a stored generation by number** — the trial's door (G1).
    ///
    /// The trial runs the CANDIDATE while the incumbent stays live, so it needs a set built from a
    /// generation the pointer does not name — and it must get it **without a pointer write**. This
    /// is that constructor: it reads the generation and nothing else, and the pointer is untouched,
    /// so a candidate being trialled is not live for any other reader.
    ///
    /// `best` is carried from the pointer when there is one, so the returned set answers the same
    /// question [`Self::load`] would about the scope's ranking; it is `None` for a cold scope.
    ///
    /// # Errors
    ///
    /// The store could not be read, or it holds no generation with that number.
    pub fn from_generation(
        store: &dyn LessonStorage,
        scope: LessonScope,
        gen: u64,
    ) -> Result<Self, StoreError> {
        let best = store.pointer(&scope)?.map(|pointer| pointer.best);
        let generation = store
            .generations(&scope)?
            .into_iter()
            .find(|generation| generation.gen == gen)
            .ok_or_else(|| StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            })?;
        Ok(Self {
            scope,
            generation: Some(generation.gen),
            best,
            lessons: generation.lessons,
        })
    }

    /// **The session-start door, with the gate in it** (§13.2 T4).
    ///
    /// [`Self::load`] is the rule; this is the whole off path, and it is **structural** rather than
    /// conventional: with the gate off the store is never touched, because this returns before the
    /// first read. That is what makes "off is byte-identical" a property of the code shape and not
    /// a thing a later caller has to remember — there is no sequence of calls that reaches the
    /// store with the gate off, because this cannot return a set the caller could then consult on.
    ///
    /// `Ok(None)` and `Ok(Some(empty))` are deliberately different answers: the first is "the agent
    /// is off", the second is "the agent is on and this scope has not learned anything yet". The
    /// second still costs zero calls at the choice point (§6.3, A.9), and the trace must be able to
    /// tell them apart.
    ///
    /// # Errors
    ///
    /// The store could not be read, or its pointer names a generation it does not hold. A store
    /// fault with the gate ON is reported rather than swallowed: a lane running without the
    /// lessons it believes it loaded is a confound in the A/B, not a graceful degradation.
    pub fn load_at_session_start(
        store: &dyn LessonStorage,
        scope: LessonScope,
        settings: ReasoningSettings,
    ) -> Result<Option<Self>, StoreError> {
        if !settings.is_on() {
            return Ok(None);
        }
        Self::load(store, scope).map(Some)
    }

    /// The set that was live when this one was loaded — the half of a paired trial that must stay
    /// fixed while the trial runs (§6.4 point 1).
    #[must_use]
    pub fn scope(&self) -> &LessonScope {
        &self.scope
    }

    /// The live generation number, or `None` for a scope with no pointer.
    #[must_use]
    pub fn generation(&self) -> Option<u64> {
        self.generation
    }

    /// The pointer's `best` when this set was loaded.
    #[must_use]
    pub fn best(&self) -> Option<u64> {
        self.best
    }

    /// The lessons to match against — the slice [`consult`] takes.
    #[must_use]
    pub fn lessons(&self) -> &[Lesson] {
        &self.lessons
    }

    /// Whether this scope has no live generation, the zero-cost case (§6.3, §13.2).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lessons.is_empty()
    }

    /// **Reload on pointer change, at the one moment it is safe** (§6.4 point 3).
    ///
    /// Called immediately before this lane commits a rewrite. If the pointer's `live` is still the
    /// generation this set was loaded with, the in-memory set is returned untouched and no
    /// generation is read; if a peer lane moved it, the new generation is loaded.
    ///
    /// The `Ok(None)` case is the spec's `rejected-stale` trigger (§6.4 S4): the caller must store
    /// its candidate, number it, mark it `rejected-stale`, and **not** move the pointer. It is a
    /// distinct return value rather than a boolean so the caller cannot read "reloaded" as "the
    /// trial was valid".
    ///
    /// # Errors
    ///
    /// The store could not be read, or the pointer names a missing generation.
    pub fn reload_if_moved(&self, store: &dyn LessonStorage) -> Result<Reload, StoreError> {
        let Some(pointer) = store.pointer(&self.scope)? else {
            // A scope that has never had a pointer is the COLD START, not a stale trial. The set
            // was loaded empty (generation `None`) and the pointer is still absent, so nothing has
            // moved: the very first candidate must be trialled and adopted like any other. Calling
            // this stale would mean no scope ever got its first live set, because every first
            // candidate would be stored `rejected-stale` and the pointer would never move.
            if self.generation.is_none() {
                return Ok(Reload::Unchanged);
            }
            // The pointer was removed under us after this lane loaded a set. Nothing can be
            // adopted against a scope with no live set, so this is stale for the same reason a
            // moved pointer is.
            return Ok(Reload::Moved {
                set: Self::empty(self.scope.clone()),
                previous: self.generation,
            });
        };
        if Some(pointer.live) == self.generation {
            return Ok(Reload::Unchanged);
        }
        let next = Self::load(store, self.scope.clone())?;
        Ok(Reload::Moved {
            set: next,
            previous: self.generation,
        })
    }

    /// Restate the counters' `live_generation` (§10) from this set — so a run's trace names the
    /// generation it actually ran under, and a run with no lessons reports `0` rather than a stale
    /// number.
    pub fn stamp(&self, counters: &mut Counters) {
        counters.live_generation = self.generation.unwrap_or(0);
    }
}

/// What [`LessonSet::reload_if_moved`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reload {
    /// The pointer still names the generation this lane trialled against: the in-memory set stands
    /// and **no** generation read was made.
    Unchanged,
    /// The pointer moved (or vanished) since this set was loaded, so the paired trial this lane was
    /// running is **stale** (§6.4 S4): the caller stores its candidate, numbers it, marks it
    /// `rejected-stale`, and does not move the pointer. The variant carries no `stale` flag because
    /// it is the only move v1 has — the end-of-phase revert is a deliberate pointer write, not a
    /// reload — and a field that is always `true` is a field a reader would still branch on.
    Moved {
        /// The set now live, loaded.
        set: LessonSet,
        /// The generation this lane had been running under.
        previous: Option<u64>,
    },
}

// ---------------------------------------------------------------------------------------------
// The durable store: one JSONL file per scope, outside the memory gate's facts domain (§6.2).
// ---------------------------------------------------------------------------------------------

/// A held per-scope lock. Dropping it releases the lock, because the kernel releases `flock` when
/// the last fd to the file closes.
struct ScopeLock {
    #[cfg(unix)]
    _file: Option<std::fs::File>,
    #[cfg(not(unix))]
    _guard: Option<std::sync::MutexGuard<'static, ()>>,
}

/// The file the lesson store writes, beside the dynmem store and under its own directory.
pub const LESSONS_DIR: &str = "lessons";
/// The record file inside that directory. One per scope, so a scope's generations and its pointer
/// live together and a pointer can never be read against another scope's sets.
pub const LESSONS_FILE: &str = "lessons.jsonl";

/// The durable lesson store: newline-delimited JSON, one file per scope, **outside** the memory
/// gate's facts namespace (§6.2).
///
/// The store is its own directory and its own records on purpose. Lessons filed as facts would be
/// judged by the REPLACES supersession check, which asks whether a new value replaces an old one —
/// a question about facts, and the wrong one for experience. A lesson the judge rejected would be
/// gone before the trial mechanism could compare its generation, destroying exactly the sets the
/// adoption rule exists to rank. The quality control here is the trial and the pointer instead.
///
/// Every write is append-or-atomic-replace and every read tolerates a short file: a crash can lose
/// a candidate, and it can never make a half-written set live, because the pointer is the last line
/// to land and a truncated tail is dropped on read.
#[derive(Debug, Clone)]
pub struct LessonFileStore {
    /// The directory scopes are written under.
    root: std::path::PathBuf,
}

impl LessonFileStore {
    /// A store rooted at `root` — the caller passes `<config_home>/lessons`, so the lessons sit
    /// beside the dynmem data and not inside it.
    #[must_use]
    pub fn open(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// This store's directory.
    #[must_use]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// The file one scope is written to.
    ///
    /// Scope components are percent-free on purpose: they come from a project name, a role name and
    /// a domain id, all of which the caller controls, and a `/` or `..` in one would otherwise let a
    /// scope escape the store directory. Anything outside `[A-Za-z0-9._-]` is replaced, so the
    /// mapping is total and the file name is always one path component.
    #[must_use]
    pub fn path_for(&self, scope: &LessonScope) -> std::path::PathBuf {
        // INJECTIVE, because two scopes sharing a file would share generations and numbers (S3).
        // THREE bytes are escaped, not two: `/` because it is a path separator, `%` because it is
        // the escape character, and `~` because it is the field separator in the name below. Leaving
        // `~` alone would let project `a~b`, role `c` forge the same name as project `a`, role `b~c`.
        // A lossy sanitiser mapped `a/b` and `a_b` to the same name, which is what this replaces.
        let encode = |part: &str| -> String {
            use std::fmt::Write as _;
            let mut out = String::with_capacity(part.len());
            for byte in part.bytes() {
                match byte {
                    b'/' | b'%' | b'~' => {
                        let _ = write!(out, "%{byte:02X}");
                    }
                    _ => out.push(char::from(byte)),
                }
            }
            out
        };
        let name = format!(
            "{}~{}~{}",
            encode(&scope.project),
            encode(&scope.role),
            encode(&scope.domain)
        );
        self.root.join(format!("{name}.{LESSONS_FILE}"))
    }

    /// Read one scope's file as `(generations, pointer)`. A missing file is an empty scope; the
    /// **final** line is skipped if it is *unparseable*, because the last writer's final line is
    /// exactly what a crash truncates and the generation the pointer named before that crash is
    /// still a valid, whole set.
    ///
    /// Nothing else is skipped. A line that parses as JSON but is not the record its `record` field
    /// claims is corruption **even as the final line**: a crash truncates bytes, it does not write a
    /// complete object with a field missing. Tolerating that would let a schema bug drop a record
    /// silently, and for a generation line it would hide a number that `max + 1` then hands out
    /// again.
    fn read_scope(&self, scope: &LessonScope) -> Result<StoredScope, StoreError> {
        let path = self.path_for(scope);
        let body = match std::fs::read_to_string(&path) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoredScope::default());
            }
            Err(error) => return Err(StoreError::Io(format!("{}: {error}", path.display()))),
        };
        let mut stored = StoredScope::default();
        let lines: Vec<&str> = body.lines().collect();
        let last_index = lines.iter().rposition(|line| !line.trim().is_empty());
        for (index, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let value = match serde_json::from_str::<Value>(line) {
                Ok(value) => value,
                Err(error) => {
                    // ONLY the final line may be unparseable (S1). A crash truncates the tail and
                    // nothing else, so a bad line anywhere in the middle is corruption — and
                    // skipping it can hide a generation number, after which `max + 1` would hand
                    // out a number that is already taken.
                    if Some(index) == last_index {
                        continue;
                    }
                    return Err(StoreError::Malformed(format!(
                        "line {} of {} is not a record: {error}",
                        index + 1,
                        path.display()
                    )));
                }
            };
            match value.get("record").and_then(Value::as_str) {
                Some(GENERATION_RECORD) => {
                    // A valid-JSON line that is not a generation is corruption EVEN as the final
                    // line: a crash truncates bytes, it does not write a whole object with a field
                    // missing. Only the unparseable tail above is tolerated (S1, N1).
                    let generation = match Generation::from_value(&value) {
                        Ok(generation) => generation,
                        Err(error) => {
                            return Err(StoreError::Malformed(format!(
                                "line {} of {} is not a generation: {error}",
                                index + 1,
                                path.display()
                            )));
                        }
                    };
                    let duplicated = stored.generations.iter().any(|g| g.gen == generation.gen);
                    if duplicated {
                        continue;
                    }
                    stored.generations.push(generation);
                }
                // The LAST pointer line wins, which is what makes the committed pointer the one a
                // reader sees even though the file only ever grows. A pointer written for a scope
                // that is not this file's is ignored rather than adopted: attributing one lane's
                // pointer to another is the mix-up the per-scope file already exists to prevent.
                Some(POINTER_RECORD) => {
                    let pointer = match LessonPointer::from_value(&value) {
                        Ok(pointer) => pointer,
                        Err(error) => {
                            return Err(StoreError::Malformed(format!(
                                "line {} of {} is not a pointer: {error}",
                                index + 1,
                                path.display()
                            )));
                        }
                    };
                    if pointer.scope == *scope {
                        stored.pointer = Some(pointer);
                    }
                }
                // Last line for a number wins, which is what makes a score/status update an append
                // rather than an edit of the immutable generation (G2, G3).
                Some(TRIAL_RECORD) => {
                    if let Some(gen) = value.get("gen").and_then(Value::as_u64) {
                        if let Some(trial) = value.get("trial") {
                            stored.trials.insert(gen, Trial::from_value(trial));
                        }
                    }
                }
                Some(STATUS_RECORD) => {
                    let Some(gen) = value.get("gen").and_then(Value::as_u64) else {
                        return Err(StoreError::Malformed(format!(
                            "line {} of {} is a status with no generation",
                            index + 1,
                            path.display()
                        )));
                    };
                    let Some(word) = value.get("status").and_then(Value::as_str) else {
                        return Err(StoreError::Malformed(format!(
                            "line {} of {} is a status with no status word",
                            index + 1,
                            path.display()
                        )));
                    };
                    // `from_stored` reports an unknown word rather than defaulting it to
                    // Candidate, and this rule is what makes that report reach the caller.
                    let status = match GenerationStatus::from_stored(word) {
                        Ok(status) => status,
                        Err(error) => {
                            return Err(StoreError::Malformed(format!(
                                "line {} of {}: {error}",
                                index + 1,
                                path.display()
                            )));
                        }
                    };
                    // REPLACE-OR-CLEAR, matching the memory store: a status and its paired result
                    // are one fact about one trial. Keeping a previous record's `paired` when the
                    // last status has none would answer the wrong trial's ending.
                    stored.statuses.insert(gen, status);
                    match value.get("paired").map(PairedOutcome::from_value) {
                        Some(Ok(paired)) => {
                            stored.paireds.insert(gen, paired);
                        }
                        _ => {
                            stored.paireds.remove(&gen);
                        }
                    }
                }
                _ => {}
            }
        }
        stored.generations.sort_by_key(|g| g.gen);
        Ok(stored)
    }

    /// The lock file for one scope — **beside** the record file, not inside it, so the record file
    /// itself is never opened for writing by the lock.
    fn lock_path(&self, scope: &LessonScope) -> std::path::PathBuf {
        let path = self.path_for(scope);
        path.with_extension("lock")
    }

    /// An exclusive cross-process lock on one scope, held for the whole read-modify-write (B2).
    ///
    /// Without it two writers on one scope both compute `max + 1 = n` and both append generation
    /// `n`; the reader keeps the first and drops the second, and the second writer's
    /// `put_pointer(live = n)` then passes its "is stored" check and makes the OTHER writer's
    /// lessons live under its own trial result. That window is reachable in production — the design
    /// expects a peer lane to move the pointer — so the allocation and the commit each need one
    /// atomic section. This is the same `flock(2)` pattern `team.rs` uses for #465.
    fn lock(&self, scope: &LessonScope) -> Result<ScopeLock, StoreError> {
        let path = self.lock_path(scope);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| StoreError::Io(format!("{}: {error}", parent.display())))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|error| StoreError::Io(format!("{}: {error}", path.display())))?;
            // SAFETY: `file` owns a valid fd for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc != 0 {
                return Err(StoreError::Io(format!(
                    "{}: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                )));
            }
            Ok(ScopeLock { _file: Some(file) })
        }
        #[cfg(not(unix))]
        {
            // A process-local guard: it orders writers inside one process, which is all a non-Unix
            // build can do without a second dependency. The single-writer-per-scope rule still has
            // to hold across processes there, and it is stated in the type's docs.
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(ScopeLock {
                _guard: Some(guard),
            })
        }
    }

    /// Cut a crash tail back to the last newline, so the next append starts a fresh line (N1).
    ///
    /// A crash leaves a partial final line with no trailing newline. The reader tolerates it (S1),
    /// but an append onto it would produce ONE line holding a truncated record followed by a whole
    /// one — and that line is not the final line any more, so the reader refuses the file: a
    /// truncated tail would poison every later write. Trimming under the same lock, before any
    /// append, is what keeps the file single-record-per-line.
    fn trim_crash_tail(&self, scope: &LessonScope) -> Result<(), StoreError> {
        let path = self.path_for(scope);
        let body = match std::fs::read(&path) {
            Ok(body) => body,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(StoreError::Io(format!("{}: {error}", path.display()))),
        };
        let Some(last) = body.last().copied() else {
            return Ok(());
        };
        if last == b'\n' {
            return Ok(());
        }
        // Keep everything up to and including the last newline; with no newline at all the whole
        // file is a crash tail and is dropped.
        let keep = body
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(|error| StoreError::Io(format!("{}: {error}", path.display())))?;
        // `append` opens its own handle at end-of-file, so truncating is the whole job.
        file.set_len(keep as u64)
            .map_err(|error| StoreError::Io(format!("{}: {error}", path.display())))
    }

    /// Append one record line, creating the directory and file as needed.
    fn append(&self, scope: &LessonScope, record: &Value) -> Result<(), StoreError> {
        use std::io::Write as _;
        std::fs::create_dir_all(&self.root)
            .map_err(|error| StoreError::Io(format!("{}: {error}", self.root.display())))?;
        let line = serde_json::to_string(record)
            .map_err(|error| StoreError::Io(format!("encode: {error}")))?;
        let path = self.path_for(scope);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| StoreError::Io(format!("{}: {error}", path.display())))?;
        writeln!(file, "{line}")
            .map_err(|error| StoreError::Io(format!("{}: {error}", path.display())))
    }
}

impl LessonStorage for LessonFileStore {
    fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        Ok(with_trials(self.read_scope(scope)?))
    }

    fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        Ok(self.read_scope(scope)?.pointer)
    }

    fn put_generation(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<(), StoreError> {
        // The check-and-append is ONE atomic section (B2). Splitting it is what let two writers
        // both take number n and left the reader silently keeping the first.
        let _lock = self.lock(scope)?;
        // The whole set is written in ONE line, so the append either lands entirely or (on a crash)
        // as a truncated line the reader skips. There is no window in which half a set is parseable.
        // The crash tail goes first, or this append would be glued onto it (N1).
        self.trim_crash_tail(scope)?;
        let already = self
            .read_scope(scope)?
            .generations
            .iter()
            .any(|stored| stored.gen == generation.gen);
        if already {
            return Err(StoreError::NumberTaken {
                scope: scope.lesson_domain(),
                gen: generation.gen,
            });
        }
        self.append(scope, &generation.to_value())
    }

    fn append_generation(
        &self,
        scope: &LessonScope,
        lessons: Vec<Lesson>,
        from_failure: Option<String>,
        cap: usize,
    ) -> Result<Generation, StoreError> {
        // One locked section for read-max, choose number, and append (B2).
        let _lock = self.lock(scope)?;
        self.trim_crash_tail(scope)?;
        let stored = self.read_scope(scope)?;
        let generation = Generation::new(
            next_generation(&stored.generations),
            lessons,
            from_failure,
            cap,
        )?;
        self.append(scope, &generation.to_value())?;
        Ok(generation)
    }

    fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
        Ok(self
            .read_scope(scope)?
            .trials
            .get(&gen)
            .copied()
            .unwrap_or_default())
    }

    fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
        let _lock = self.lock(scope)?;
        self.trim_crash_tail(scope)?;
        if !self
            .read_scope(scope)?
            .generations
            .iter()
            .any(|g| g.gen == gen)
        {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        // Its own record, appended: the reader keeps the LAST one, so a score is updated without
        // editing the immutable generation (G2).
        self.append(
            scope,
            &json!({ "record": TRIAL_RECORD, "gen": gen, "trial": trial.to_value() }),
        )
    }

    fn bump_trial(
        &self,
        scope: &LessonScope,
        gen: u64,
        successes: u64,
        tasks: u64,
        matched_tasks: u64,
    ) -> Result<Trial, StoreError> {
        // Read, add and append are ONE locked section: an absolute write of a read-back trial
        // loses a concurrent lane's task, and the increment is what has to be atomic (G2).
        let _lock = self.lock(scope)?;
        self.trim_crash_tail(scope)?;
        let stored = self.read_scope(scope)?;
        if !stored.generations.iter().any(|g| g.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let mut trial = stored.trials.get(&gen).copied().unwrap_or_default();
        trial.successes += successes;
        trial.tasks += tasks;
        trial.matched_tasks += matched_tasks;
        self.append(
            scope,
            &json!({ "record": TRIAL_RECORD, "gen": gen, "trial": trial.to_value() }),
        )?;
        Ok(trial)
    }

    fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
        Ok(self
            .read_scope(scope)?
            .statuses
            .get(&gen)
            .copied()
            .unwrap_or(GenerationStatus::Candidate))
    }

    fn paired_of(
        &self,
        scope: &LessonScope,
        gen: u64,
    ) -> Result<Option<PairedOutcome>, StoreError> {
        Ok(self.read_scope(scope)?.paireds.get(&gen).copied())
    }

    fn put_status(
        &self,
        scope: &LessonScope,
        gen: u64,
        status: GenerationStatus,
        paired: Option<PairedOutcome>,
    ) -> Result<(), StoreError> {
        let _lock = self.lock(scope)?;
        self.trim_crash_tail(scope)?;
        if !self
            .read_scope(scope)?
            .generations
            .iter()
            .any(|g| g.gen == gen)
        {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let mut record = json!({
            "record": STATUS_RECORD,
            "gen": gen,
            "status": status.as_str(),
        });
        // The paired result rides on the same line, so status and trial ending are one fact (G3).
        if let Some(paired) = paired {
            if let Some(object) = record.as_object_mut() {
                object.insert("paired".to_string(), paired.to_value());
            }
        }
        self.append(scope, &record)
    }

    fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
        // THE COMMIT POINT for the durable store. The generation must already be readable, and the
        // pointer lands as one appended line: before it, `pointer()` answers with the previous
        // generation; after it, with this one. Never a state with neither.
        // The re-read and the append are ONE atomic section (B2). Between them a peer lane could
        // move the pointer, and this writer would then commit over it having validated against a
        // state that no longer exists.
        let _lock = self.lock(&pointer.scope)?;
        self.trim_crash_tail(&pointer.scope)?;
        let stored = self.read_scope(&pointer.scope)?;
        // `best` must name a stored generation too (S3): a recorded best that is not there makes
        // a later revert an unloadable pointer.
        for gen in [pointer.live, pointer.best] {
            if !stored.generations.iter().any(|g| g.gen == gen) {
                return Err(StoreError::MissingGeneration {
                    scope: pointer.scope.lesson_domain(),
                    gen,
                });
            }
        }
        self.append(&pointer.scope, &pointer.to_value())
    }

    fn commit_pointer(
        &self,
        pointer: &LessonPointer,
        expected_live: Option<u64>,
    ) -> Result<(), StoreError> {
        // THE COMMIT POINT for the adoption path. The COMPARE, the checks and the append are ONE
        // locked section (B2b): a stale check outside the lock is a check against a state that a
        // peer lane can replace before this writer commits over it.
        let _lock = self.lock(&pointer.scope)?;
        self.trim_crash_tail(&pointer.scope)?;
        let stored = self.read_scope(&pointer.scope)?;
        let found = stored.pointer.as_ref().map(|live| live.live);
        if found != expected_live {
            return Err(StoreError::Stale {
                scope: pointer.scope.lesson_domain(),
                expected: expected_live,
                found,
            });
        }
        for gen in [pointer.live, pointer.best] {
            if !stored.generations.iter().any(|g| g.gen == gen) {
                return Err(StoreError::MissingGeneration {
                    scope: pointer.scope.lesson_domain(),
                    gen,
                });
            }
        }
        self.append(&pointer.scope, &pointer.to_value())
    }
}

// ---------------------------------------------------------------------------------------------
// The CALL half (#640): the model calls, behind the gate, ending at Verdict + ChoiceRecord.
// ---------------------------------------------------------------------------------------------

/// What one consultation produced: the verdict the caller acts on, and the record it journals.
///
/// The two travel together because they are the same fact seen twice — a verdict with no record is
/// an unaccounted pick, and a record with no verdict is a trace of a decision nobody took.
#[derive(Debug, Clone)]
pub struct Consultation {
    /// The decision this choice reached.
    pub verdict: Verdict,
    /// The journal line for it, carrying the calls and both token counts.
    pub record: ChoiceRecord,
    /// The selected lesson ids whose directive call **never answered** — a failed or abandoned
    /// call, as opposed to one that answered "not relevant".
    ///
    /// Carried here rather than on the record because [`ChoiceRecord`] is the merged substrate's
    /// type and a new field there is a separate change: this MR ends at the agent, and widening the
    /// journal line is the journal's own decision. Counted rather than dropped, so "call failed" and
    /// "lesson had nothing to say" can never be read as the same fact.
    pub unanswered: Vec<String>,
    /// #640 item 3b: the decision call's **call-level** error, when it failed without answering.
    ///
    /// `Some` means nothing was answered and the unit is retryable/void, and this is the reason to
    /// name. `None` means either the call answered (including an empty reply, which is scored) or
    /// no decision call was made at all. Carried here rather than on the record for the same reason
    /// [`Self::unanswered`] is: widening the journal line is the journal's own decision.
    pub decision_call_error: Option<String>,
    /// #640 §5.5: what the **situation-match rule** did on this decision — fired, overridden, or
    /// nothing because the rule is off or could not engage.
    ///
    /// Carried on the consultation rather than on the record for the same reason as the two fields
    /// above, and because §5.5 requires the distinction: an arm that reports no effect is
    /// unreadable unless the journal says whether the rule was **live**, **inert**, or **absent**.
    pub situation: SituationTally,
    /// #721: what this choice's directive calls did, split by what the parser made of each reply.
    ///
    /// Carried on the consultation rather than re-derived by a reader because the answers are
    /// dropped when `consult` returns: the classification exists for one moment only, and a reader
    /// that re-parsed the text later would be a second opinion about the same reply. The window
    /// adds these into the run's counters, so the summary describes the run, not one choice.
    pub directives: DirectiveCounts,
}

/// The reading of one finished sub-call.
struct Answer {
    /// The assistant text, joined across its text blocks exactly as the judge path does.
    text: String,
    /// Prompt-side tokens, when the provider reported them.
    prompt_tokens: u64,
    /// Output-side tokens, when the provider reported them.
    output_tokens: u64,
}

/// Run one non-streaming model call on the **existing** provider seam and read its answer.
///
/// This is the same path the criteria deriver and the hunch judge already use: one [`Request`]
/// through [`Provider::stream`], drained on the calling thread, folded by
/// [`jack_provider::TurnAssembler`]. No HTTP client is created here and no new transport exists —
/// the adapter behind the seam owns the wire, the deadline and the retry.
///
/// It uses [`Provider::stream_with`] rather than [`Provider::stream`] so the call states its own
/// thinking mode and temperature ([`CallOptions`], #640): the spec's sub-calls run thinking **off**
/// regardless of what the session's `JACK_THINKING` says (§9.7), and an adapter that does not
/// thread the options keeps its old behaviour through the trait's default.
fn one_call(
    provider: &dyn Provider,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
    options: CallOptions,
) -> Result<Answer, String> {
    if model.trim().is_empty() {
        // An unconfigured model is a configuration fact, not a transient failure: say so rather
        // than spending a call that cannot be addressed.
        return Err("no model is configured for the reasoning agent".to_string());
    }
    let request = Request {
        model: model.trim().to_string(),
        system: Some(system.to_string()),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: user.to_string(),
            }],
            is_meta: false,
        }],
        tools: Vec::new(),
        max_tokens,
        // The adapters decode SSE only, so a non-streaming request yields no frames and reads as
        // "the stream ended before a stop reason" — the same reason the deriver asks for the
        // stream. The answer is still assembled in one place.
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    };
    let mut stream = provider
        .stream_with(request, options)
        .map_err(|error| format!("the reasoning sub-call could not start: {error}"))?;
    let mut assembler = jack_provider::TurnAssembler::new();
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    loop {
        match std::pin::Pin::new(&mut stream).poll_next(&mut cx) {
            std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
            // A mid-stream failure is "no usable answer", not a partial one: a directive parsed from
            // half a turn could name a label the model never finished writing.
            std::task::Poll::Ready(Some(Err(error))) => {
                return Err(format!("the call failed mid-stream: {error}"))
            }
            // The decoders are synchronous, so Pending is not a wait this loop can make progress
            // on; treating it as end-of-stream is what let a half reply through (review B3).
            std::task::Poll::Pending => {
                return Err(
                    "the call stalled before it finished; no answer was readable".to_string(),
                )
            }
            std::task::Poll::Ready(None) => break,
        }
    }
    let turn = assembler.finish();
    // A reply that ended without a stop is a HALF reply, not an empty answer (review B3): parsing it
    // would read "not relevant" as a spent, answered call, and an empty decision reply as a
    // legitimate fallback. Both are indistinguishable from real answers once parsed, so the call
    // fails instead and its lesson lands in `unanswered` rather than in the record as an answer.
    if turn.stop_reason.is_none() {
        return Err(
            "the stream ended before a stop reason, so the reply cannot be trusted".to_string(),
        );
    }
    let text: String = turn
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let (prompt_tokens, output_tokens) = turn.usage.map_or((0, 0), |usage| {
        (
            u64::from(usage.input_tokens),
            u64::from(usage.output_tokens),
        )
    });
    Ok(Answer {
        text,
        prompt_tokens,
        output_tokens,
    })
}

/// Run one sub-call under a deadline, abandoning it if it does not answer in time.
///
/// The directive calls already ran under `directive_ms` as a group; the SINGLE decision call had no
/// deadline at all, so a hung short call could hold the whole choice past `choice_ms` on its own
/// (review A4: `decision_ms` was declared and never used — a bound the record reported but nothing
/// enforced). The same detached-thread shape is used here for the same reason: the call cannot be
/// cancelled mid-stream, so the deadline is the caller *stopping its wait*, and the abandoned call
/// is billed by the provider without its tokens arriving (A3).
///
/// `deadline: None` means the domain declared no latency bound, and the call is awaited with no
/// limit — the maze's case, which must not gain a timeout it never had.
fn call_under_deadline(
    provider: &Arc<dyn Provider>,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
    options: CallOptions,
    deadline: Option<Duration>,
) -> Result<Answer, String> {
    let Some(deadline) = deadline else {
        return one_call(provider.as_ref(), model, system, user, max_tokens, options);
    };
    let (tx, rx) = std::sync::mpsc::channel::<Result<Answer, String>>();
    let provider = Arc::clone(provider);
    let model = model.to_string();
    let system = system.to_string();
    let user = user.to_string();
    let spawned = std::thread::Builder::new()
        .name("jack-reasoning-decision".to_string())
        .spawn(move || {
            let outcome = one_call(
                provider.as_ref(),
                &model,
                &system,
                &user,
                max_tokens,
                options,
            );
            let _ = tx.send(outcome);
        });
    // A thread that could not spawn produced no request, so this is "the call did not start" rather
    // than a timeout: nothing was spent and nothing was answered.
    if let Err(error) = spawned {
        return Err(format!("the call could not be started: {error}"));
    }
    match rx.recv_timeout(deadline) {
        Ok(outcome) => outcome,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "the call did not answer within its {} ms deadline",
            deadline.as_millis()
        )),
        // The worker went away without reporting; that is a failure to answer, not an answer.
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("the call ended without reporting an answer".to_string())
        }
    }
}

/// The user message a **directive** call sees: the option list and ONE lesson (§9.1).
///
/// Only those two things. No task state, no history, no map — that is the cost argument (§8) and
/// also what keeps the answer attributable to the one memory it was given.
///
/// Every line is `"{label}: {description}"`: the call is asked to answer with a **label**, so the
/// label has to be on screen (review B1). The headings and the closing cue come from the domain
/// ([`CallFrames`]), because they are part of the tested wording (review B2) — the closing
/// `Instruction:` is what makes a 32-token, thinking-off reply come back as a directive line rather
/// than a preamble, and the `When:` line is **omitted** when the cue is empty, exactly as tested.
fn directive_user_text(choice: &Choice, lesson: &Lesson) -> String {
    let frames = &choice.domain.prompts.frames;
    let mut text = format!("{}\n", frames.directive_options);
    for option in &choice.options {
        text.push_str(&format!("{}: {}\n", option.label, option.description));
    }
    text.push_str(&format!("\n{}\n", frames.directive_memory));
    if !lesson.cue.trim().is_empty() {
        text.push_str(&format!("{} {}\n", frames.directive_when, lesson.cue));
    }
    text.push_str(&format!("{} {}\n", frames.directive_do, lesson.instruction));
    text.push_str(&format!("\n{}", frames.directive_close));
    text
}

/// The user message a **decision** call sees: the code-known state, the remaining options and the
/// standing directives (§9.2).
///
/// The directives are rendered from [`Directive::raw`] — the model's own first line, verbatim —
/// because that is the wording the scored run was shown, and a re-render from the parsed fields is
/// close but is not the same string (§2.2).
///
/// The state block is the producer's `known` lines joined as they stand, under the domain's
/// `Map:` heading — NOT a `- fact` bullet list: the tested state is a multi-line map, and bulleting
/// it would print a string the model was never shown (review B2). Option lines carry their label,
/// and the closing cue is the domain's (review B1, B2).
fn decision_user_text(choice: &Choice, remaining: &[String], standing: &[&Directive]) -> String {
    let frames = &choice.domain.prompts.frames;
    let mut text = format!("{}\n{}\n", frames.decision_state, choice.goal.summary);
    if !choice.known.is_empty() {
        for fact in &choice.known {
            text.push_str(fact);
            text.push('\n');
        }
    }
    text.push_str(&format!("\n{}\n", frames.decision_options));
    for label in remaining {
        match choice.option(label) {
            Some(option) => text.push_str(&format!("{}: {}\n", option.label, option.description)),
            // Unreachable for a validated choice; stated rather than skipped so a malformed choice
            // cannot silently shrink the list the model is asked to choose from.
            None => text.push_str(&format!("{label}\n")),
        }
    }
    text.push_str(&format!("\n{}\n", frames.decision_instructions));
    if standing.is_empty() {
        // Not an omission: the tested control arm was exactly this call with `(none)` as the
        // instructions (§8.1 / N1), so "no directive" must be a state the call can see.
        text.push_str(&format!("{}\n", frames.decision_none));
    } else {
        for directive in standing {
            text.push_str(&format!("- {}\n", directive.raw));
        }
    }
    text.push_str(&format!("\n{}", frames.decision_close));
    text
}

/// The remaining options after the code half removed what a standing AVOID took (§7.4.3).
fn remaining_labels(choice: &Choice, verdict: &Verdict) -> Vec<String> {
    choice
        .options
        .iter()
        .filter(|option| !verdict.removed.iter().any(|r| r.label == option.label))
        .map(|option| option.label.clone())
        .collect()
}

/// #752 candidate 3: the option code should **force** to explore it, or `None`.
///
/// Exploration is the half the fill cannot supply. A `PREFER` can only be counted for a kind the
/// agent actually **took**, so a set with no lesson about a kind will never learn that the kind
/// works: the fill alone measures nothing, which is what the peer's run showed. This forces the
/// taking, at a price of exactly one decision per `(situation, kind)`.
///
/// Five conditions, each one a fact the A/B depends on:
///
/// * **armed, and training only** — [`RunKind::may_explore`], NARROWER than the
///   [`RunKind::may_write`] the write half takes, so neither a scored evaluation nor an ordinary
///   interactive session is steered by code (§12.4, #788: a real task must not be steered);
/// * **nothing already picked** — a proved completion or a single remaining option is CODE's answer
///   and stands; exploration fills a vacuum, it does not overrule one;
/// * **no strong evidence on the table** — a live `PREFER` for any kind still offered means the set
///   already has something to say, and forcing a different kind would be overriding the memory this
///   feature exists to serve rather than probing past its silence;
/// * **never taken, and not the give-up kind** — the give-up kind is excluded outright: "we never
///   tried stopping, so try stopping" is the opposite of what exploration is for;
/// * **once per `(situation, kind)` per episode** — the ledger, because re-forcing the same pair
///   every time would be a new fixed rule wearing exploration's name.
///
/// Returned as `(label, key)` so the caller can record the key it spent.
fn exploration_pick(
    choice: &Choice,
    verdict: &Verdict,
    lessons: &[Lesson],
    settings: ReasoningSettings,
    ledger: &ExplorationLedger,
) -> Option<String> {
    if !settings.explore || !settings.run_kind.may_explore() || verdict.pick.is_some() {
        return Option::None;
    }
    // An abstention is a decision NOT to pick, and it stands: the ranking failed, the config was
    // wrong, a deadline was blown. Forcing past it would turn a unit the A/B voids into a scored
    // exploratory pick, which is the one thing exploration must never do — it exists to add takes,
    // not to launder a broken unit into a take.
    if verdict.abstained {
        return Option::None;
    }
    // Strong evidence: the live set prefers a kind that is still on the table. Read from the set,
    // not from the record's tally, because the question is "does the memory I hold say anything
    // about what is here", and a tally answers a different one.
    let strong: HashSet<&str> = lessons
        .iter()
        .filter_map(|lesson| lesson.prefer.as_deref())
        .collect();
    let give_up = choice.domain.give_up_kind.as_deref();
    let remains = remaining_labels(choice, verdict);
    let has_strong = choice.options.iter().any(|option| {
        remains.contains(&option.label)
            && option
                .kind
                .as_deref()
                .is_some_and(|kind| strong.contains(kind))
    });
    if has_strong {
        return Option::None;
    }
    for option in &choice.options {
        if !remains.contains(&option.label) {
            continue;
        }
        let Some(kind) = option.kind.as_deref() else {
            continue;
        };
        // The give-up kind is never forced: "we never tried stopping, so try stopping" is the
        // opposite of what this exists for. An option already TAKEN this episode needs no
        // exploring — the fill can already count it — so it is skipped for the same reason.
        if Some(kind) == give_up || ledger.spent(&option.match_text) {
            continue;
        }
        if ledger.claim(&option.match_text) {
            return Some(option.label.clone());
        }
    }
    Option::None
}

/// Milliseconds since the Unix epoch, for the record's `ts`.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// The options as the record stores them (§10.1: label, kind, description, match_text).
fn recorded_options(choice: &Choice) -> Vec<RecordedOption> {
    choice
        .options
        .iter()
        .map(|option| RecordedOption {
            label: option.label.clone(),
            kind: option.kind.clone(),
            description: option.description.clone(),
            match_text: option.match_text.clone(),
        })
        .collect()
}

/// What one choice spent: the calls made and both token counts (§8.1, §10.1).
///
/// Grouped rather than passed as three loose parameters because every arm of [`consult`] hands the
/// same three values on in the same order, and two `u64`s in a row transpose silently. This is a
/// parameter-carrying struct only: it changes no behaviour and no field of [`ChoiceRecord`].
#[derive(Debug, Clone, Copy, Default)]
struct Spend {
    calls: Calls,
    prompt_tokens: u64,
    output_tokens: u64,
    /// How long the decision call took, when one was made (#640 note 36649). `None` on a path that
    /// made no decision call, because "no call" and "a call that took 0 ms" are different facts.
    decision_ms_actual: Option<u64>,
    /// Whether that call was abandoned at its ceiling instead of answering.
    decision_hit_ceiling: bool,
    /// At least one selected lesson's **directive call never came back**: the request failed at the
    /// call level, or it was abandoned at the group ceiling before it answered.
    ///
    /// Carried here because an absent directive has two opposite readings the record could not tell
    /// apart before: a lesson that ANSWERED `not relevant` (a spent call that declined — the
    /// mechanism working) and a lesson that was never heard from (a provider fault, a thread that
    /// never started, or a `JACK_REASONING_DIRECTIVE_MS` too small for the deployment). The second
    /// is a broken unit, and counting it as the first is exactly the dilution this record exists to
    /// refuse: the A/B would read a dead endpoint as "the lessons had nothing to say".
    ///
    /// One flag rather than two because the RECORD's question is "was this lesson ever heard from";
    /// which of the two causes it was is printed at the site that knows, with its own reason.
    directive_unanswered: bool,
}

/// The journal line for one choice, built once so no arm of [`consult`] can omit a field.
///
/// Every arm of the call half ends here — the abstain, the hand-back, the forced step, the overrun
/// and the ordinary finish — which is what keeps the record's shape identical across them. An arm
/// that assembled its own literal could silently drop `calls` or a token count, and the trace would
/// then report a choice as free when it was not.
fn build_record(
    seq: u64,
    choice: &Choice,
    prefilter: Prefilter,
    matched: &[MatchedLesson],
    verdict: &Verdict,
    spent: Spend,
    named: Option<&'static str>,
) -> ChoiceRecord {
    let Spend {
        calls,
        prompt_tokens,
        output_tokens,
        decision_ms_actual,
        decision_hit_ceiling,
        directive_unanswered,
    } = spent;
    ChoiceRecord {
        seq,
        ts: now_ms(),
        domain: choice.domain.id.clone(),
        goal_id: choice.goal.id.clone(),
        // `None` is the substrate's own "no pointer was live" case (§6.3): this half is handed the
        // lesson set by its caller and is deliberately not the thing that owns the generation
        // pointer, so writing a number here would be a claim it cannot make.
        generation: None,
        options: recorded_options(choice),
        completing: choice.completing.clone(),
        prefilter,
        matched: matched.to_vec(),
        directives: verdict.directives.clone(),
        dropped: verdict.dropped.clone(),
        removed: verdict.removed.clone(),
        pick: verdict.pick.clone(),
        source: verdict.source,
        fell_back: verdict.fell_back,
        decision_failed: verdict.decision_failed,
        abstained: verdict.abstained,
        abstain_reason: verdict.abstain_reason.clone(),
        calls,
        prompt_tokens,
        output_tokens,
        decision_ms_actual,
        decision_hit_ceiling,
        // The arm that knows WHY names it (`named`); every other arm derives it, and the
        // derivation answers `None` for a choice that produced something. Written here — one
        // place, unconditional — rather than at the seven exits, so no arm can forget it and no
        // arm can disagree with `is_inert`.
        inert_reason: named
            .map(str::to_string)
            .or_else(|| derive_inert_reason(prefilter, verdict, &calls, directive_unanswered)),
    }
}

/// Why a choice produced nothing, when the arm itself did not name a reason.
///
/// Only reached by the two arms that can end with a decision call: the ordinary finish and the
/// overrun. A choice made no decision call, and nothing stood, and nothing was picked, is the
/// `WhenNoDirective::TodaysPath` skip; a choice that DID make the call and still picked nothing had
/// its reply declined. Any arm that produced something answers `None`.
///
/// The recovery domain's measurements live here: #640 note 36788's 41 % is
/// [`ChoiceRecord::INERT_NOTHING_RELEVANT`] and is exactly the case
/// `JACK_REASONING_INERT_DECISION_CALL` makes the call for.
///
/// `directive_unanswered` is the one input that is not derivable from the verdict: a choice whose
/// lessons were never heard from looks EXACTLY like a choice whose lessons declined, and it is the
/// reason [`INERT_DIRECTIVE_UNANSWERED`] is answered ahead of that reading.
fn derive_inert_reason(
    prefilter: Prefilter,
    verdict: &Verdict,
    calls: &Calls,
    directive_unanswered: bool,
) -> Option<String> {
    // Nothing was produced, so there is nothing for a reason to explain.
    if verdict.pick.is_some() || !verdict.removed.is_empty() || !verdict.directives.is_empty() {
        return Option::None;
    }
    // The pre-filter can be the whole answer on a path that reached here: with zero survivors the
    // matching never ran, so "no directive stood" would name the symptom and not the cause.
    if !prefilter.passed {
        return Some(ChoiceRecord::INERT_PREFILTER.to_string());
    }
    // Ahead of the two "the lessons had nothing to say" readings, because a call that never came
    // back is not a lesson declining: it is a broken unit, and the two need opposite remedies.
    if directive_unanswered {
        return Some(INERT_DIRECTIVE_UNANSWERED.to_string());
    }
    if calls.decision > 0 {
        return Some(ChoiceRecord::INERT_DECISION_DECLINED.to_string());
    }
    Some(ChoiceRecord::INERT_NOTHING_RELEVANT.to_string())
}

/// The inert code for: a selected lesson's directive call **never came back** — the request failed
/// at the call level, or it was abandoned at the group ceiling before it answered.
///
/// A deployment fault, not a design skip, and the **only** inert code this module declares: the
/// seven in [`jack_graph::ChoiceRecord::INERT_CODES`] are the substrate's and stay the substrate's,
/// and this one is a fact the substrate never sees (it holds no provider). Kept in this module
/// because it is where the fact is established, and a `by_reason` tally reports it as-is rather than
/// remapping it, so a reader can count it beside the seven.
///
/// It exists because the alternative is a lie the record used to tell: without it, a choice whose
/// four directive calls all died at the transport wrote `nothing-relevant`, which is the code for
/// "the lessons were asked and declined". An A/B that read a dead endpoint as a declining lesson
/// set would report the arm as diluted when it was never run — the exact confusion
/// #640 note 36788 counted at 41 %.
pub const INERT_DIRECTIVE_UNANSWERED: &str = "directive-unanswered";

/// The one diagnostic line for a directive call that produced no answer (#640 item 3b).
///
/// A function rather than three inline `eprintln!`s because this line **is** half the deliverable:
/// the `Err` used to leave through `.ok()` and be printed nowhere, so a provider outage and a lesson
/// with nothing to say wrote the same silent choice. Naming the choice, the lesson and the cause is
/// what makes a diluted arm attributable afterwards.
///
/// Tested here rather than at a captured stderr, because a unit test in this file cannot read the
/// diagnostics of the process it runs in without serialising every other test's output.
fn directive_problem_line(seq: u64, lesson_id: &str, cause: &str) -> String {
    format!("jack: reasoning: choice {seq}: the directive call for lesson {lesson_id} {cause}")
}

/// The one diagnostic line for a lesson store that could not be LOADED (#640).
///
/// The sibling of [`directive_problem_line`], for the other half of the same silence: the consult
/// path is silent by design (lessons are an optimisation), so a store that failed to load made an
/// agent-on arm run identically to an empty one. This names the scope that failed and the error,
/// so "the agent was on and learned nothing" becomes attributable to a broken store rather than to
/// a lesson set with nothing to say.
///
/// A function for the same reason as its sibling: the line is part of the deliverable, and naming
/// it here lets a test assert on its exact shape without capturing the process's own stderr.
fn store_problem_line(domain: &str, cause: &str) -> String {
    format!("jack: reasoning: the lesson store for {domain} failed to load: {cause}")
}

/// The one diagnostic line for a directive reply that **began with a verb and was still unusable**
/// (#721).
///
/// The third of the same family, for the silence #721 was filed about: before the `Malformed` bucket
/// existed, `PREFER read-the-docs: ...` parsed as `NotRelevant`, so a model naming an option instead
/// of its letter produced a run that looked exactly like a lesson set deliberately declining - and
/// the wording that caused it was written down nowhere. The counter says HOW MANY; this line says
/// WHAT, which is the half an operator needs to tell a truncated instruction from a name where a
/// letter belonged.
///
/// **Why the debug seam and not `eprintln!`.** The two siblings above name faults the operator must
/// act on - a dead endpoint, a store that will not read - so they print on every run. A malformed
/// reply is an ordinary outcome of a model call, and printing every one would put model text on
/// stderr in normal use. This is evidence to inspect under `--debug`, so it goes to
/// [`jack_provider::debug::log`], which is a no-op when no sink is installed.
///
/// The excerpt is `redact_for_log`'d, never raw. The debug file outlives the session and is read by
/// whoever collects it, so a reply that happened to echo a credential must not carry it there; that
/// helper also truncates at a token boundary, bounding what one reply can add to the file.
///
/// The text is the parser's **verbatim** first line (see `ParsedDirective::Malformed`), so the line
/// shows what the model wrote rather than a re-render of what the parser wished it had written.
fn malformed_directive_line(seq: u64, lesson_id: &str, raw: &str) -> String {
    format!(
        "jack: reasoning: choice {seq}: the directive reply for lesson {lesson_id} was malformed: \
         raw={:?}",
        crate::redact::redact_for_log(raw)
    )
}

/// The `match=` field the #640 A/B splits directives on: did this lesson's `when` name the situation
/// this decision is actually in?
///
/// ## Why this is a RAW comparison and not the guard's verdict
///
/// The measured failure behind #640: every WRONG applied PREFER came from a lesson whose trigger
/// names a **different** situation (176 other-situation vs 99 same-situation). Splitting an arm's
/// directives by that fact needs it reported for **every** emitted directive — including PREFERs,
/// which the guard does not even examine (the situation check sits inside the AVOID-only removal
/// loop), and including runs where the guard is not armed at all, which is every default run and
/// therefore the whole of the #640 A/B.
///
/// So `match=` never consults [`SituationRule`]'s arming. It compares the lesson's cue with the
/// current situation directly, and reports the guard's own state in a **separate** field so the two
/// facts stay independent:
///
/// * `rule=armed` — the guard would act on this directive. `rule=off` — it would not.
///
/// A line that folded them together would print nothing on precisely the runs being measured.
///
/// ## The three values of `match=`, and why `unknown` is not `no`
///
/// `yes` and `no` are the comparison. `unknown` is the **absence of a comparison**: the domain has no
/// closed list, code could not place this decision in one, or the cue names no situation at all. A
/// null is not a mismatch, and reporting it as `no` would fill the other-situation bucket — the very
/// count the harness weighs — with lessons that named nothing.
///
/// Nothing here reaches the wire: this is a debug-sink line, a no-op without an installed sink, so the
/// shipped run is unchanged and 640's A/B reads the split without the agent's behaviour moving.
#[allow(clippy::too_many_arguments)]
fn directive_situation_line(
    seq: u64,
    verb: DirectiveVerb,
    lesson_id: &str,
    lesson_situation: &str,
    current_situation: &str,
    matched: Option<bool>,
    rule_armed: bool,
) -> String {
    let matched = match matched {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    let rule = if rule_armed { "armed" } else { "off" };
    // Both situations are the model's or code's own bounded phrasing, and both go through the same
    // token-boundary redaction the rest of this debug family uses: the file outlives the session.
    format!(
        "jack: reasoning: choice {seq}: directive verb={} lesson={lesson_id} match={matched} \
         rule={rule} lesson_when={:?} current={:?}",
        verb.as_str(),
        crate::redact::redact_for_log(lesson_situation),
        crate::redact::redact_for_log(current_situation),
    )
}

// ---------------------------------------------------------------------------------------------
// #704 gap 1: the per-decision lines, so a container can show which switch reached the process.
// ---------------------------------------------------------------------------------------------

/// The greppable prefix every per-decision line carries (#704). One `grep` finds them all.
pub const DECISION_PREFIX: &str = "jack: reasoning: decision";

/// The five `kind=` words a decision line reports.
///
/// They are **closed on purpose**: a harness aggregates on `kind=`, so an open vocabulary would let
/// two names for one outcome split a count. Each kind is a fact only this half of the seam knows,
/// and the three a consultation that RAN can reach are also modelled by [`DecisionKind`] so the
/// rendered word and the bumped counter cannot drift apart.
pub const DECISION_CONSULTED: &str = "consulted";
/// Armed, but there was nothing to decide: a cold scope, or a choice with one option.
pub const DECISION_SKIPPED: &str = "skipped";
/// The decision call ran and produced nothing (no pick, no removal, no standing directive).
pub const DECISION_DECLINED: &str = "declined";
/// The decision call was abandoned at its ceiling rather than answering.
pub const DECISION_ABANDONED: &str = "abandoned";
/// The lesson store could not be READ, which is not the same as a store with nothing in it.
pub const DECISION_STORE_FAILED: &str = "store-failed";

/// The per-run decision counts, shared between the loop that consults and the driver that reports.
///
/// `Arc`-shared with atomics for the same reason `provider` and `store` are `Arc`s: the window is
/// `Clone`d into the [`crate::Agent`] while a driver keeps a handle, and a consult may run on more
/// than one thread. Every field is present even when zero — the journal's "surface the zero" rule —
/// so an armed run that never consulted reports `consults=0` rather than no number at all, which is
/// the exact confusion #704 was filed for.
///
/// The counters are incremented at the seam that decides, never re-derived from the record by a
/// reader: a record is journalled only when a decision was reached, so deriving `skipped` from it
/// would be impossible — those outcomes have no record by construction.
#[derive(Debug, Default)]
pub struct DecisionCounters {
    consults: AtomicU64,
    consulted: AtomicU64,
    declined: AtomicU64,
    abandoned: AtomicU64,
    store_failed: AtomicU64,
    /// Picks actually RENDERED into a turn.
    ///
    /// Counted at the application seam rather than the consult seam, because a consultation can
    /// return a record whose pick never reaches the model — [`recovery_steer`] answers `None` when
    /// the picked label is no longer among the recorded options. A steer tally that counted those
    /// would report the model was told something it never saw.
    steers: AtomicU64,
    /// #721: directive requests MADE this run, bumped at dispatch exactly as `calls.directive` is.
    ///
    /// The difference `asked - (applied + not_relevant + malformed)` is therefore the calls that
    /// never answered — the same absence [`Consultation::unanswered`] names per lesson, kept as a
    /// subtraction rather than a fifth slot so the four buckets cannot disagree about the total.
    directives_asked: AtomicU64,
    /// Directive replies the parser made a usable [`ParsedDirective::Instruction`] of.
    ///
    /// The number #721's activation gate reads: an arm may only claim the model was steered when
    /// this is **non-zero**.
    directives_applied: AtomicU64,
    /// Directive replies that said "nothing relevant" in the directive grammar's own terms.
    directives_not_relevant: AtomicU64,
    /// Directive replies that OPENED with `PREFER`/`AVOID` and were still unusable (#721).
    ///
    /// The bucket that did not exist. Without it a model answering with an option's NAME instead of
    /// its letter produced a run indistinguishable from a lesson set deliberately declining, which
    /// is the exact conflation the issue was filed about.
    directives_malformed: AtomicU64,
    /// #721 phase 2: of `applied`, how many needed the kind-name fallback.
    directives_mapped: AtomicU64,
}

impl DecisionCounters {
    /// A fresh tally, all zeroes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Count one consultation that RAN, by its outcome.
    fn bump(&self, kind: DecisionKind) {
        let slot = match kind {
            DecisionKind::Consulted => &self.consulted,
            DecisionKind::Declined => &self.declined,
            DecisionKind::Abandoned => &self.abandoned,
        };
        slot.fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// Count one decision the window could not take because its store would not read.
    fn bump_store_failed(&self) {
        self.store_failed.fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// Count one recovery pick actually rendered into a turn (#704).
    ///
    /// `pub(crate)` because the only caller is the agent's own application seam: the steer is
    /// applied there, and the counter must be bumped by the code that knows the line reached the
    /// round — never by a reader guessing from the record.
    pub(crate) fn bump_steer(&self) {
        self.steers.fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// #721: add one consultation's directive replies, by what the parser made of each.
    ///
    /// Called once per consultation with the counts that consultation reports, so a reply is
    /// counted by the classification the parser actually made rather than by a second reading of
    /// the text. A consultation that asked nothing adds four zeroes, which is why "no directive
    /// call was made" never inflates `asked`.
    pub(crate) fn bump_directives(&self, counts: DirectiveCounts) {
        self.directives_asked
            .fetch_add(counts.asked, AtomicOrdering::Relaxed);
        self.directives_applied
            .fetch_add(counts.applied, AtomicOrdering::Relaxed);
        self.directives_not_relevant
            .fetch_add(counts.not_relevant, AtomicOrdering::Relaxed);
        self.directives_malformed
            .fetch_add(counts.malformed, AtomicOrdering::Relaxed);
        self.directives_mapped
            .fetch_add(counts.mapped, AtomicOrdering::Relaxed);
    }

    /// The counts as plain data, for a summary line or a trace object.
    #[must_use]
    pub fn tally(&self) -> DecisionTally {
        DecisionTally {
            consults: self.consults.load(AtomicOrdering::Relaxed),
            consulted: self.consulted.load(AtomicOrdering::Relaxed),
            declined: self.declined.load(AtomicOrdering::Relaxed),
            abandoned: self.abandoned.load(AtomicOrdering::Relaxed),
            store_failed: self.store_failed.load(AtomicOrdering::Relaxed),
            steers: self.steers.load(AtomicOrdering::Relaxed),
            directives: DirectiveCounts {
                asked: self.directives_asked.load(AtomicOrdering::Relaxed),
                applied: self.directives_applied.load(AtomicOrdering::Relaxed),
                not_relevant: self.directives_not_relevant.load(AtomicOrdering::Relaxed),
                malformed: self.directives_malformed.load(AtomicOrdering::Relaxed),
                mapped: self.directives_mapped.load(AtomicOrdering::Relaxed),
            },
        }
    }
}

/// [`DecisionCounters`] as plain data — what a summary renders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecisionTally {
    /// Decisions the seam was asked to make (every armed consultation).
    pub consults: u64,
    /// Decisions that produced a pick, a removal or a standing directive.
    pub consulted: u64,
    /// Decisions the call reached and produced nothing for.
    pub declined: u64,
    /// Decisions abandoned at the decision call's ceiling.
    pub abandoned: u64,
    /// Decisions that could not be taken because the lesson store would not read.
    pub store_failed: u64,
    /// Recovery picks rendered into a turn — the count an A/B reads to prove the model was steered.
    pub steers: u64,
    /// #721: what the directive calls did this run, split by what the parser made of each reply.
    ///
    /// A block rather than four more flat fields because these four are ONE fact per run — the
    /// numbers a per-model table is built from — and grouping them keeps `to_line` honest about
    /// which counters belong together.
    pub directives: DirectiveCounts,
}

/// #721: the directive calls' four outcomes, counted per run so a per-model table can be built.
///
/// The four **partition** `asked` except for the calls that never answered — a failed or abandoned
/// request was MADE and produced neither a usable reply nor a decline. That remainder is deliberate
/// and is the reason this is not a fifth bucket: [`Consultation::unanswered`] already names those
/// calls per lesson, and a fifth counter would let the two disagree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectiveCounts {
    /// Directive requests made, counted at dispatch exactly as `Calls::directive` is.
    pub asked: u64,
    /// Replies the parser made a usable instruction of — the count the activation gate reads.
    pub applied: u64,
    /// Replies that said `not relevant` in the grammar's own terms.
    pub not_relevant: u64,
    /// Replies that OPENED with `PREFER`/`AVOID` and were still unusable (#721).
    ///
    /// Behaviourally identical to `not_relevant` on purpose: both issue no proposal and neither is
    /// unanswered. The split is a MEASUREMENT, never a branch — see
    /// [`ParsedDirective::Malformed`].
    pub malformed: u64,
    /// How many of `applied` were reached through the KIND-NAME fallback (#721 phase 2).
    ///
    /// A **subset of `applied`**, never a fifth bucket: a mapped reply IS applied — that is the
    /// whole point — so counting it separately from `applied` would double-count it and break the
    /// partition phase 1 established. Read it as "of the directives that landed, this many needed
    /// the name translated", which is the number that goes to zero when a model starts answering
    /// with letters of its own accord.
    pub mapped: u64,
}

impl DirectiveCounts {
    /// Render the four counts as `key=value` fields, in the run's one greppable summary line.
    #[must_use]
    pub fn to_fields(self) -> String {
        format!(
            "directives_asked={} directives_applied={} directives_not_relevant={} \
             directives_malformed={} directives_mapped={}",
            self.asked, self.applied, self.not_relevant, self.malformed, self.mapped
        )
    }
}

impl DecisionTally {
    /// Render the tally as `key=value` fields, in one greppable run.
    #[must_use]
    pub fn to_line(self) -> String {
        format!(
            "consults={} consulted={} declined={} abandoned={} store_failed={} steers={}",
            self.consults,
            self.consulted,
            self.declined,
            self.abandoned,
            self.store_failed,
            self.steers
        )
    }
}

/// The three outcomes a consultation that actually RAN can have.
///
/// A closed enum rather than the `&str` constants, so the counter bump and the rendered `kind=` are
/// read off one value and cannot disagree: a line that says `kind=declined` while the tally counted
/// a consult would be exactly the defect #704 exists to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecisionKind {
    Consulted,
    Declined,
    Abandoned,
}

impl DecisionKind {
    /// The rendered `kind=` word.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Consulted => DECISION_CONSULTED,
            Self::Declined => DECISION_DECLINED,
            Self::Abandoned => DECISION_ABANDONED,
        }
    }
}

/// Classify one finished consultation, with the reason to name beside it.
///
/// Ordered deliberately: a call that hit its ceiling is `abandoned` **before** the inert test,
/// because the two remedies are opposite — raise the ceiling versus change the wording — and the
/// first recovery experiment could not tell them apart from the journal (note 36649).
fn decision_kind(record: &ChoiceRecord) -> (DecisionKind, String) {
    if record.decision_hit_ceiling {
        return (DecisionKind::Abandoned, "ceiling".to_string());
    }
    if record.is_inert() {
        let reason = record
            .inert_reason
            .clone()
            .unwrap_or_else(|| "inert".to_string());
        return (DecisionKind::Declined, reason);
    }
    (DecisionKind::Consulted, "-".to_string())
}

/// The one per-decision diagnostic line (#704 gap 1).
///
/// It exists so "the agent was armed and found nothing" and "the agent never ran" are two different
/// log files instead of the same silence. `kind=` is the field an A/B reads; `scope=` is here
/// because a decision is read under a `(project, role, domain)` namespace and a mis-scoped pointer
/// seed is a failure that otherwise looks exactly like an empty one.
///
/// A function rather than inline `format!`s so a test can pin the line's exact shape: the line IS
/// the deliverable, and asserting on it through a captured sink would couple the test to the sink.
fn decision_line(
    kind: &str,
    reason: &str,
    seq: u64,
    record: Option<&ChoiceRecord>,
    scope: &LessonScope,
) -> String {
    let mut line = format!(
        "{DECISION_PREFIX} kind={kind} reason={reason} seq={seq} domain={} scope={}",
        scope.domain,
        scope.lesson_domain()
    );
    if let Some(record) = record {
        line.push_str(&format!(
            " matched={} calls={} pick={} inert={}",
            record.matched.len(),
            record.calls.total(),
            record.pick.as_deref().unwrap_or("-"),
            record.inert_reason.as_deref().unwrap_or("-"),
        ));
    }
    line
}

/// The reasoning agent's whole contribution to **one choice**: match, call, join, decide, record.
///
/// This is the end of the half: it takes a [`Choice`] and the loaded lesson set, and returns a
/// [`Verdict`] plus the [`ChoiceRecord`] to journal. It is **not armed at any Jack choice point** —
/// nothing in the tree calls it yet, so with the gate off the run is byte-identical to today (§13);
/// with the gate on it is a function an A/B harness can drive.
///
/// Returns `None` when [`ReasoningSettings::is_on`] is false. That is the whole off path: no match,
/// no call, no record, and the caller takes today's path exactly as before.
///
/// The order is the spec's, and each step's failure has its own answer:
///
/// 1. **pre-filter** (§7.2) — no lesson whose kind is on the table means no call at all;
/// 2. **matching** — a similarity that cannot rank makes the choice **abstain with its reason**
///    (item L), never rank a zero;
/// 3. **directive calls**, one per selected lesson, **in parallel** against one deadline, joined by
///    [`proposals_in_selection_order`] so the directive list follows selection order rather than
///    whichever call finished first (item D);
/// 4. **adjudication** — the code half, unchanged: checks, removals, code picks;
/// 5. **the decision call**, when the domain says a call picks and there is something left to pick;
/// 6. **the record**, carrying `Calls` and **both** token counts.
///
/// **The latency bound is enforced on the join, and the transport's own deadline is what interrupts
/// a single hung call.** The directive calls are detached OS threads so the join can give up on
/// time; a thread that never reports is abandoned rather than joined, exactly as
/// [`crate::agent`]'s judge path documents (#593) — a bound that could not be enforced without
/// bringing back an unbounded `join` is not a bound.
#[must_use]
// #640 §5.4: the situation rule is the eighth argument and crosses clippy's threshold. Every
// parameter here is a distinct fact the seam reads — the decision, the recalled lessons, the
// provider, the model, the matcher, the switches, and the rule — and bundling them into a struct
// would add a type to thread through the two production call sites for no reader's benefit. This
// mirrors the same call the file already makes elsewhere (`agent.rs`'s `rung_four`).
#[allow(clippy::too_many_arguments)]
pub fn consult(
    seq: u64,
    choice: &Choice,
    lessons: &[Lesson],
    provider: &Arc<dyn Provider>,
    model: &str,
    similarity: &dyn Similarity,
    settings: ReasoningSettings,
    situation: SituationRule<'_>,
    ledger: &ExplorationLedger,
) -> Option<Consultation> {
    if !settings.is_on() {
        return None;
    }
    let domain = &choice.domain;
    let started = Instant::now();

    // --- 0. the configuration check (review A1). An unaddressed model cannot produce an answer, so
    // it is refused HERE, before anything is matched or spent, instead of by each call in turn: the
    // per-call check returned an error that still counted a directive call, which reported a
    // configuration fault as a provider cost.
    if model.trim().is_empty() {
        let verdict = abstain("no model is configured for the reasoning agent");
        let record = build_record(
            seq,
            choice,
            Prefilter {
                passed: false,
                survivors: 0,
            },
            &[],
            &verdict,
            Spend::default(),
            Some(ChoiceRecord::INERT_CONFIGURATION),
        );
        return Some(Consultation {
            verdict,
            record,
            unanswered: Vec::new(),
            // No decision call was reached on this path, so no call-level error to name.
            decision_call_error: None,
            // No removal was attempted before this exit, so the rule had nothing to decide on.
            situation: SituationTally::default(),
            // No directive call was made on this path, so there is nothing to classify.
            directives: DirectiveCounts::default(),
        });
    }

    // --- 1. the pre-filter (§7.2): zero cost when no lesson's kind is on the table.
    let prefilter_outcome = prefilter(&choice.options, lessons);

    // --- 2. the "is there a choice at all" check, BEFORE the matching (review D1).
    //
    // A forced or completing step consults nothing, so ranking lessons for it would spend a
    // similarity call on a decision code has already made — and, when the ranking happened to fail,
    // abstain with "the lessons could not be ranked" on a step that never needed a ranking. The
    // record still carries the pre-filter and an empty `matched`, because "nothing was recalled" and
    // "the recall was never asked for" are different facts.
    if !consults(&choice.options, choice.completing.as_deref()) {
        let verdict = adjudicate(&choice.options, &[], choice.completing.as_deref());
        let record = build_record(
            seq,
            choice,
            prefilter_outcome,
            &[],
            &verdict,
            Spend::default(),
            Some(ChoiceRecord::INERT_NO_CHOICE),
        );
        return Some(Consultation {
            verdict,
            record,
            unanswered: Vec::new(),
            // No decision call was reached on this path, so no call-level error to name.
            decision_call_error: None,
            // No removal was attempted before this exit, so the rule had nothing to decide on.
            situation: SituationTally::default(),
            // No directive call was made on this path, so there is nothing to classify.
            directives: DirectiveCounts::default(),
        });
    }

    // --- 3. the matching (§7.2). A ranking that cannot be computed abstains with its reason.
    let matched = if prefilter_outcome.passed {
        match select(domain, &choice.options, lessons, similarity) {
            Ok(matched) => matched,
            Err(reason) => {
                let verdict = abstain(&format!("the lessons could not be ranked: {reason}"));
                let record = build_record(
                    seq,
                    choice,
                    prefilter_outcome,
                    &[],
                    &verdict,
                    Spend::default(),
                    Some(ChoiceRecord::INERT_RANKING_FAILED),
                );
                return Some(Consultation {
                    verdict,
                    record,
                    unanswered: Vec::new(),
                    // The ranking failed before any model call: no call-level error to name.
                    decision_call_error: None,
                    // Ranking failed before any removal, so the rule decided nothing.
                    situation: SituationTally::default(),
                    // No directive call was made on this path, so there is nothing to classify.
                    directives: DirectiveCounts::default(),
                });
            }
        }
    } else {
        Vec::new()
    };

    let mut calls = Calls::default();
    let mut prompt_tokens = 0u64;
    let mut output_tokens = 0u64;
    // #640 note 36649: the decision call's measured latency and whether it was abandoned at its
    // ceiling. Declared here, beside the spend accumulators, because THREE exits below carry them
    // (the join failure, the overrun abstention, and the final return) and the join-failure arm runs
    // before the decision call site. `None` / `false` on every path that made no decision call —
    // "no call" and "a call that took 0 ms" are different facts.
    let mut decision_ms_actual: Option<u64> = None;
    let mut decision_hit_ceiling = false;

    // --- 3. the directive calls: one per selected lesson, in PARALLEL under one deadline (§8.1).
    //
    // Detached threads rather than `thread::scope`: scope joins every worker before it returns, so
    // a deadline inside it could not abandon a call that never answers. The provider is held behind
    // an `Arc`, which is how the core already holds it, so a worker can own its handle.
    let mut answers: Vec<(String, ParsedDirective)> = Vec::new();
    // #721: what this choice's directive calls did, classified once as each reply arrives. Declared
    // here, beside `answers`, because THREE exits below carry it (the join failure, the overrun
    // abstention, and the final return) and the join-failure arm runs before the decision call
    // site — the same reason `directive_unanswered` is declared at the outer level.
    let mut directive_counts = DirectiveCounts::default();
    // #640 item 3b, the directive half: a call that FAILED and a call that was ABANDONED at the
    // group ceiling are two different absences from a lesson that answered `not relevant`, and both
    // used to arrive at the join as nothing but an id in `unanswered` — the `Err` left through
    // `.ok()` and was never printed, so a provider outage and a lesson with nothing to say wrote
    // the same record and the same silence.
    //
    // One flag, because the record's question is "was this lesson ever heard from"; WHICH of the
    // two it was is printed at the site that knows, with the reason it got.
    //
    // Declared here, beside the spend accumulators, because the join-failure exit below carries it
    // too and it runs before the decision call site.
    let mut directive_unanswered = false;
    if !matched.is_empty() {
        let (tx, rx) = std::sync::mpsc::channel::<(String, Result<Answer, String>)>();
        let mut spawned: u32 = 0;
        // Every id that reported anything, an answer OR an error. A call still missing at the end
        // of the join can then be attributed without keeping a second dispatch table.
        let mut reported: Vec<String> = Vec::new();
        for record in &matched {
            let Some(lesson) = lessons.iter().find(|l| l.id == record.lesson_id).cloned() else {
                continue;
            };
            let sender = tx.clone();
            let provider = Arc::clone(provider);
            let model = model.to_string();
            let system = domain.prompts.directive.clone();
            let user = directive_user_text(choice, &lesson);
            let cap = domain.bounds.tokens.directive;
            let lesson_id = lesson.id.clone();
            // Kept for the spawn-failure arm: `lesson_id` itself is moved into the worker.
            let report_id = lesson_id.clone();
            let options = CallOptions::side("disabled", DIRECTIVE_TEMPERATURE_TENTHS);
            let worker = std::thread::Builder::new()
                .name("jack-reasoning-directive".to_string())
                .spawn(move || {
                    let outcome = one_call(provider.as_ref(), &model, &system, &user, cap, options);
                    let _ = sender.send((lesson_id, outcome));
                });
            match worker {
                Ok(_) => {
                    spawned += 1;
                    // The call is **spent** at dispatch, not at answer (§8.1): a request that was
                    // made and then failed or timed out still cost the provider a request, and a
                    // record that counted only answers would report an overrun as a free choice.
                    calls.directive += 1;
                    // #721: `asked` is spent here too, so it can never lag `calls.directive` and
                    // the summary's four buckets stay a partition of the requests actually made.
                    directive_counts.asked += 1;
                }
                // A thread that could not spawn is an unanswered lesson, not a silent zero: it
                // sends nothing, so `proposals_in_selection_order` reports it among the unanswered
                // ids. It also spends nothing, because no request was ever made.
                //
                // Logged and recorded as a failure all the same: the lesson was selected and never
                // heard from, and a record that summarised that as "the lessons declined" would
                // report thread exhaustion as the mechanism working.
                Err(error) => {
                    directive_unanswered = true;
                    let cause = format!("could not be started: {error}");
                    crate::diag::emit(&directive_problem_line(seq, &report_id, &cause));
                }
            }
        }
        drop(tx);

        let budget_ms = match domain.bounds.latency {
            LatencyBound::Budget { directive_ms, .. } => Some(directive_ms),
            LatencyBound::None => None,
        };
        let budget = budget_ms.map(Duration::from_millis);
        let join_start = Instant::now();
        let mut outstanding = spawned;
        // Whether the join stopped because its ceiling was spent, as opposed to running out of
        // workers. Only the first is an ABANDONMENT: the request was made, is billed, and nothing
        // was learned from it.
        let mut deadline_spent = false;
        while outstanding > 0 {
            let received = match budget {
                Some(budget) => match budget.checked_sub(join_start.elapsed()) {
                    Some(remaining) if !remaining.is_zero() => {
                        match rx.recv_timeout(remaining) {
                            Ok(report) => Ok(report),
                            // A worker that died without sending: distinguishable from the clock
                            // by the error, and it is a FAILED call rather than an abandoned one.
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(()),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                deadline_spent = true;
                                Err(())
                            }
                        }
                    }
                    // The deadline is spent: stop collecting. Whatever never reported is
                    // unanswered.
                    _ => {
                        deadline_spent = true;
                        Err(())
                    }
                },
                // No bound declared: wait for each call without a deadline. A channel that emptied
                // without a report is the same worker death as above.
                None => rx.recv().map_err(|_| ()),
            };
            let Ok((lesson_id, outcome)) = received else {
                break;
            };
            // A call that FAILED produced no answer, so its lesson is reported in `unanswered`
            // (it sends nothing to the join) while its call stays spent above. That is what
            // keeps "the call failed" and "the lesson had nothing to say" counted apart.
            //
            // A3: a call **abandoned at the deadline** is billed by the provider but its tokens
            // are not counted here — nothing arrives for it, and the counts come from what
            // arrived. So `prompt_tokens` / `output_tokens` are a **lower bound** on the cost of
            // a choice that overran; `calls.directive` still counts the request. Stated in the
            // record's doc rather than guessed at, because an A/B that read the counts as exact
            // would under-report exactly the overrunning choices it is meant to price.
            match outcome {
                Ok(answer) => {
                    prompt_tokens += answer.prompt_tokens;
                    output_tokens += answer.output_tokens;
                    let parsed = parse_directive(&answer.text);
                    // #721 phase 2: the KIND-NAME fallback, and it runs on EXACTLY ONE path —
                    // a reply the letter grammar could not use. A reply the letter parse already
                    // accepted is never reconsidered, so with the switch on nothing that worked
                    // before changes meaning; with it off this branch does not run at all.
                    //
                    // `mapped` is bumped only when the fallback is what produced the instruction,
                    // which is what lets the summary say how many landed directives needed the
                    // translation instead of merely that it is switched on.
                    let (parsed, mapped) = match parsed {
                        ParsedDirective::Malformed { .. } if settings.directive_name_map => {
                            match map_named_directive(&answer.text, &choice.options) {
                                Some(mapped) => (mapped, true),
                                // No exact match, or more than one: still malformed, still counted,
                                // still no proposal. The switch never turns a bad reply into a pick.
                                None => (parsed, false),
                            }
                        }
                        other => (other, false),
                    };
                    // #721: the classification is made HERE, once, from the same value the join
                    // consumes — so the counts and the proposals cannot disagree about a reply.
                    match &parsed {
                        ParsedDirective::Instruction { .. } => {
                            directive_counts.applied += 1;
                            if mapped {
                                directive_counts.mapped += 1;
                            }
                        }
                        ParsedDirective::NotRelevant => directive_counts.not_relevant += 1,
                        ParsedDirective::Malformed { .. } => directive_counts.malformed += 1,
                    }
                    // #721: a reply that opened with a verb and then failed is COUNTED as malformed
                    // (the tally's job) and written down here. Without this line the only evidence
                    // that a model answered with an option's NAME instead of its letter was a
                    // number going up, with nothing to show what the model actually said.
                    //
                    // The neutral arm is unaffected: this logs and does nothing else, so a
                    // malformed reply still issues no proposal exactly as before.
                    if let ParsedDirective::Malformed { raw } = &parsed {
                        jack_provider::debug::log(&malformed_directive_line(seq, &lesson_id, raw));
                    }
                    answers.push((lesson_id.clone(), parsed));
                    reported.push(lesson_id);
                }
                // #640 item 3b: this `Err` is the fact the record was missing. It is printed with
                // its own reason here rather than dropped at the join, and the choice's inert code
                // names the fault, so a diluted arm is attributable instead of reading as "the
                // lessons had nothing to say".
                Err(reason) => {
                    directive_unanswered = true;
                    let cause = format!("failed: {reason}");
                    crate::diag::emit(&directive_problem_line(seq, &lesson_id, &cause));
                    reported.push(lesson_id);
                }
            }
            outstanding -= 1;
        }
        // A selected lesson that never reported is a lesson never heard from, whatever ended the
        // join. Named per lesson because the operator's remedy depends on WHICH cause it was: a
        // ceiling that cut the calls off is a number in the environment, while a worker that died
        // without sending either an answer or an error is a bug — and the two leave different
        // diagnostics so the log says which.
        //
        // This runs for EVERY unreported lesson, not only when the clock was spent. The earlier
        // shape left a worker death (a disconnected channel, or the `None`-budget `recv` failing)
        // with no flag at all, so that fault reached the record as `nothing-relevant` — the same
        // misreading of a broken unit as a declining lesson set that this whole change exists to
        // refuse.
        for record in &matched {
            if reported.contains(&record.lesson_id) {
                continue;
            }
            directive_unanswered = true;
            let cause = if deadline_spent {
                let ceiling = budget_ms.map_or_else(
                    || "its ceiling".to_string(),
                    |ms| format!("its {ms} ms group ceiling"),
                );
                format!("was abandoned at {ceiling} before it answered")
            } else {
                "ended without reporting an answer or a failure".to_string()
            };
            crate::diag::emit(&directive_problem_line(seq, &record.lesson_id, &cause));
        }
    }

    // --- 4. the join and the code half. The directive list follows SELECTION order, not the order
    // the calls happened to finish in (item D).
    let (proposals, unanswered) = match proposals_in_selection_order(lessons, &matched, &answers) {
        Ok(joined) => joined,
        Err(reason) => {
            let verdict = abstain(&reason);
            let record = build_record(
                seq,
                choice,
                prefilter_outcome,
                &matched,
                &verdict,
                Spend {
                    calls,
                    prompt_tokens,
                    output_tokens,
                    decision_ms_actual,
                    decision_hit_ceiling,
                    directive_unanswered,
                },
                Some(ChoiceRecord::INERT_JOIN_FAILED),
            );
            return Some(Consultation {
                verdict,
                record,
                // The join itself failed, so no proposal can be attributed to a lesson: every
                // selected id is reported as unanswered rather than silently dropped.
                unanswered: matched
                    .iter()
                    .map(|matched| matched.lesson_id.clone())
                    .collect(),
                decision_call_error: None,
                // The join failed before `adjudicate_with` could run, so the rule was never
                // consulted. `inert` still reports whether it COULD have engaged (§5.5): the
                // distinction between "off/inert" and "ran and changed nothing" is what keeps an
                // arm's null result readable.
                situation: SituationTally {
                    inert: !situation.is_live(),
                    ..SituationTally::default()
                },
                // The join failed, but the calls were made and answered: the classification stands
                // as the evidence of what the model said, which is exactly what a failed join
                // leaves the operator without.
                directives: directive_counts,
            });
        }
    };

    // #640 item 3b: declared at the function's own level because THREE exits carry it — the
    // overrun abstention's, the final return, and (by assignment below) the decision call's own.
    // `None` on every path that made no decision call, which is the honest "no call, no error".
    let mut decision_call_error: Option<String> = None;
    // #640 §5.5: the tally is filled by `adjudicate_with`, so the consultation can say whether the
    // situation-match rule fired, was overridden, or could not engage at all.
    let mut situation_tally = SituationTally {
        inert: !situation.is_live(),
        ..SituationTally::default()
    };
    let mut verdict = adjudicate_with(
        &choice.options,
        &proposals,
        choice.completing.as_deref(),
        situation,
        &mut situation_tally,
    );

    // --- 5. the decision call (§9.2): the short thinking-off call makes the pick.
    //
    // It runs only when the domain arms it, no code rule already picked, and either something
    // stands or the domain says to ask anyway with `(none)` (§8.1, N1).
    //
    // #752 candidate 3 EXPLORES BEFORE IT ASKS. An exploratory pick is CODE's, so it is taken here,
    // ahead of the call, and the call is not made: forcing after the reply would either discard a
    // paid-for answer or leave two deciders disagreeing about the same choice, and either way the
    // spend the fill cannot earn back would already have happened. With the switch off this is a
    // single boolean and nothing else changes.
    let explored = exploration_pick(choice, &verdict, lessons, settings, ledger);
    if let Some(label) = &explored {
        verdict.pick = Some(label.clone());
        verdict.source = Some(PickSource::Code(CodePick::Explore));
        // The witness, and the only one: an exploratory pick changes what the AGENT does next, so
        // its effect surfaces in the transcript as a different step rather than as a line. This is
        // written at the forcing site so the #752 A/B can count forced picks from the debug sink
        // instead of inferring them from a difference in behaviour, which cannot distinguish
        // "explored more" from "ran differently".
        jack_provider::debug::log(&format!(
            "#752 explore: forced={label} kind={} situation={}",
            choice
                .options
                .iter()
                .find(|option| &option.label == label)
                .and_then(|option| option.kind.as_deref())
                .unwrap_or("-"),
            choice
                .options
                .iter()
                .find(|option| &option.label == label)
                .map_or("-", |option| option.match_text.as_str()),
        ));
    }
    let code_picked = verdict.pick.is_some();
    let standing = shown(&verdict);
    // The domain's own policy, plus #640 note 36788's opt-in. The switch is OR-ed in rather than
    // written into the domain because it is the ARM and not the domain: the recovery domain's
    // declared `TodaysPath` is the behaviour the A/B is measuring AGAINST, so a run that wants the
    // other rule has to say so, and the declaration must keep saying what the shipped default is.
    // With the switch off this expression is unchanged, character for character in effect.
    let asks_without_directive =
        domain.when_no_directive == WhenNoDirective::DecisionCall || settings.inert_decision_call;
    let should_ask = domain.decides == Decides::DecisionCall
        && !code_picked
        && (!standing.is_empty() || asks_without_directive);
    if should_ask {
        let remaining = remaining_labels(choice, &verdict);
        if !remaining.is_empty() {
            let user = decision_user_text(choice, &remaining, &standing);
            // Only a domain that declares a latency bound gets a deadline; the maze declares none
            // and keeps an unbounded call (review A4's note on that path).
            let deadline = match domain.bounds.latency {
                LatencyBound::Budget { decision_ms, .. } => {
                    Some(Duration::from_millis(decision_ms))
                }
                LatencyBound::None => None,
            };
            let call_started = Instant::now();
            let answer = call_under_deadline(
                provider,
                model,
                &domain.prompts.decision,
                &user,
                domain.bounds.tokens.decision,
                CallOptions::side("disabled", DECISION_TEMPERATURE_TENTHS),
                deadline,
            );
            // #640 note 36649: the measured latency, and whether the ceiling is what ended the
            // call. Both are journaled so the next experiment cannot repeat the first one's
            // failure silently — a 400 ms ceiling against a 565–600 ms endpoint aborted EVERY
            // decision call and the record could not say so.
            //
            // The ceiling test is on the error TEXT because `call_under_deadline` is the only place
            // that knows which of its three failures happened, and the message it writes for the
            // timeout is the one it names in full ("did not answer within its N ms deadline"). A
            // spawn failure says "could not be started" and a dropped worker says "ended without
            // reporting", so no other arm contains this phrase.
            decision_ms_actual = Some(call_started.elapsed().as_millis() as u64);
            decision_hit_ceiling = answer
                .as_ref()
                .err()
                .is_some_and(|error| error.contains("did not answer within its"));
            calls.decision += 1;
            // A failed decision call still lets the choice proceed: an invalid or missing label
            // takes the first remaining option, which is the same definite fallback the parser
            // applies to a reply with no usable label (§9.2 / A.6).
            let reply = answer
                .as_ref()
                .map(|answer| answer.text.as_str())
                .unwrap_or("");
            // #640 item 3b: the call-level error, carried to the `Consultation` so a caller can
            // retry the unit with its reason rather than only learn that something went wrong.
            if let Ok(answer) = &answer {
                prompt_tokens += answer.prompt_tokens;
                output_tokens += answer.output_tokens;
            }
            // Recorded apart from the parser's fallback (review A2): a broken or empty call and a
            // worked answer the parser overrode both leave `fell_back: true` on the same label, so
            // without this a harness would read a call that never worked as a real answer.
            // #640 item 3b: the two halves are DIFFERENT FACTS and now reported apart.
            //
            // The single flag above compressed them, and they have opposite consequences:
            // - `decision_call_failed`: the call failed at the CALL level (transport error, stall,
            //   a worker that never reported). Nothing was answered, so there is nothing to score:
            //   this voids or retries the unit, and `decision_call_error` carries the named reason.
            // - `decision_reply_empty`: a reply ARRIVED and carried nothing usable. That is NEVER a
            //   void — the tested behaviour is that it takes the first remaining option and is
            //   SCORED, so voiding it would discard real units.
            //
            // `decision_failed` remains the union because the journal line has carried it since the
            // record existed; a replay keeps reading one flag, a harness reads the two.
            verdict.decision_call_failed = answer.is_err();
            verdict.decision_reply_empty = answer.is_ok() && clean_reply(reply).trim().is_empty();
            verdict.decision_failed = verdict.decision_call_failed || verdict.decision_reply_empty;
            // The named reason a harness needs to retry rather than score. Only a call-level
            // failure has one: an empty reply is an answer, and an answer has no error to name.
            decision_call_error = answer.as_ref().err().cloned();
            if let Some((label, fell_back)) = parse_decision(reply, &remaining) {
                verdict.pick = Some(label);
                verdict.source = Some(PickSource::DecisionCall);
                verdict.fell_back = fell_back;
            }
        }
    }

    // --- 6. the overrun check (§8.3): a choice that spent its budget abstains, naming the
    // overrun, so the abstain *share* can be read against the A/B's validity gate (M6).
    //
    // The abstain value carries NONE of what the calls said — that is what an abstention means for
    // the decision — but the RECORD keeps the directives the calls actually produced and the pick the
    // code half had reached (review A4). Dropping them made a post-hoc read impossible: "the budget
    // ran out" and "the calls came back with nothing" looked the same, and the directives that were
    // paid for vanished from the journal.
    let elapsed_ms = started.elapsed().as_millis() as u64;
    if let LatencyBound::Budget { choice_ms, .. } = domain.bounds.latency {
        if overran(choice_ms, elapsed_ms) {
            let mut record_verdict = verdict.clone();
            record_verdict.abstained = true;
            record_verdict.abstain_reason = Some(format!(
                "the choice overran its {choice_ms} ms budget after {elapsed_ms} ms"
            ));
            // The pick and its source are KEPT (review A4): the calls did reach a label, and a record
            // that erased it could not answer "did the agent pick right and run out of time, or did it
            // never pick at all?". `abstained` + the reason are what say this pick was NOT acted on,
            // and the record's doc states that a pick under `abstained` is informational only.
            let verdict = abstain(&format!(
                "the choice overran its {choice_ms} ms budget after {elapsed_ms} ms"
            ));
            let record = build_record(
                seq,
                choice,
                prefilter_outcome,
                &matched,
                &record_verdict,
                Spend {
                    calls,
                    prompt_tokens,
                    output_tokens,
                    decision_ms_actual,
                    decision_hit_ceiling,
                    directive_unanswered,
                },
                // No named reason: the overrun arm reaches the same two finishes as the ordinary
                // one, so the derivation answers it exactly as it answers that arm.
                Option::None,
            );
            return Some(Consultation {
                verdict,
                record,
                unanswered,
                decision_call_error,
                // The overrun happened AFTER adjudication, so the tally is the real one: the rule
                // did whatever it did before the deadline, and reporting it as unconsulted here
                // would make an overrunning arm look inert.
                situation: situation_tally,
                // The overrun happened after the calls answered, so the counts are the real ones for
                // the same reason the situation tally is.
                directives: directive_counts,
            });
        }
    }

    let record = build_record(
        seq,
        choice,
        prefilter_outcome,
        &matched,
        &verdict,
        Spend {
            calls,
            prompt_tokens,
            output_tokens,
            decision_ms_actual,
            decision_hit_ceiling,
            directive_unanswered,
        },
        Option::None,
    );
    Some(Consultation {
        verdict,
        record,
        unanswered,
        decision_call_error,
        situation: situation_tally,
        directives: directive_counts,
    })
}

// ---------------------------------------------------------------------------------------------
// The LEARNING half (#640), part 2: the rewrite call (§9.3).
//
// Runs only after a FAILED task, at most once per failed task, and it is the **only** call in this
// module with thinking ON. The call itself goes through the same `one_call` seam as the other two,
// so nothing here creates a transport; what is tested here is the ladder, the prompt, and the
// validation that decides whether a rewritten set may go live at all.
// ---------------------------------------------------------------------------------------------

/// What kind of run this is, which decides whether anything may be written (§12.4).
///
/// A scored **evaluation** run must leave no trace: no rewrite, no adoption, no pointer move. If it
/// did, the thing being measured would change while it was being measured, which is the whole reason
/// the dodge is refused rather than noted.
///
/// The middle variant is #788's fix. The default used to be [`Self::Training`], which made every
/// ordinary session training and therefore eligible to steer a real task onto a never-tried option
/// ([`may_explore`](Self::may_explore) gates that separately from writing). Now an ordinary session
/// is [`Self::Interactive`]: it still LEARNS, but a run has to say [`Self::Training`] out loud before
/// exploration may steer its real task.
///
/// The three-way rule, in the one place it is resolved ([`run_kind_from_get`]): truthy
/// [`ENV_REASONING_EVAL`] is [`Self::Evaluation`], truthy [`ENV_REASONING_TRAINING`] is
/// [`Self::Training`], and otherwise [`Self::Interactive`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunKind {
    /// An ordinary session: the agent may rewrite, trial and adopt, so lessons still learn.
    #[default]
    Interactive,
    /// A genuine training run: everything an interactive run writes, and exploration may steer it.
    Training,
    /// A scored evaluation: **nothing** is written.
    Evaluation,
}

impl RunKind {
    /// The wire word, for the trace row that records the run (§10).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Training => "training",
            Self::Evaluation => "evaluation",
        }
    }

    /// Whether this run may write at all.
    ///
    /// [`Self::Interactive`] deliberately answers `true`: an ordinary session must keep learning.
    /// Writing is the wide gate; exploration is the narrow one ([`Self::may_explore`]).
    #[must_use]
    pub fn may_write(self) -> bool {
        matches!(self, Self::Training | Self::Interactive)
    }

    /// Whether exploration may force an untried option onto this run (#788).
    ///
    /// Narrower than [`Self::may_write`] on purpose. Only a genuine [`Self::Training`] run explores:
    /// forcing a pick changes what the real task actually does, and an interactive task must not be
    /// steered onto a never-tried option just because `JACK_REASONING_EXPLORE` was left on in the
    /// environment. Lessons are the quiet half and keep writing in both modes; the steering half
    /// waits for a run that explicitly said training.
    #[must_use]
    pub fn may_explore(self) -> bool {
        matches!(self, Self::Training)
    }
}

/// One rewrite per failed task (§6.3). The A.7 parse ladder is **one** rewrite retried, not several,
/// which is why this is a constant and not a cap the domain tunes.
pub const MAX_REWRITES_PER_TASK: u32 = 1;

/// Whether this run may learn, from [`ENV_REASONING_EVAL`] and [`ENV_REASONING_TRAINING`].
///
/// The three-way rule: an evaluation is the opt-OUT of writing, an explicit training flag the
/// opt-IN of steering, and anything else [`RunKind::Interactive`] — it learns but is not steered.
/// Resolved here rather than read at the write site so the CLI and a test resolve it the same way.
#[must_use]
pub fn run_kind_from_env() -> RunKind {
    run_kind_from_get(|key| std::env::var(key).ok())
}

/// [`run_kind_from_env`] over an injected lookup, so the parsing needs no process environment and a
/// test can pin all three spellings.
///
/// `Evaluation` wins over `Training` when both are set: a scored arm must leave nothing behind, so a
/// launch that armed the training switch out of habit and the eval switch for a measurement is a
/// measurement.
#[must_use]
pub fn run_kind_from_get(get: impl Fn(&str) -> Option<String>) -> RunKind {
    match get(ENV_REASONING_EVAL) {
        Some(value) if truthy(&value) => RunKind::Evaluation,
        _ => match get(ENV_REASONING_TRAINING) {
            Some(value) if truthy(&value) => RunKind::Training,
            _ => RunKind::Interactive,
        },
    }
}

/// When the rewrite fires, as a **domain parameter** (§9.3, review D1).
///
/// Jack's rule is [`Self::FailedOnly`] and stays the default. The tested agent fires on two more
/// occasions, and they are not cosmetic: two of the three reference sets were shaped by
/// **wasteful-success** rewrites, so a domain that only learns from failure never produces them.
/// The trigger is a value for the same reason the tie rule is — a rule that can only change by editing
/// [`RewriteTrigger::fires`] cannot be A/B'd, and the maze must reproduce the tested rule exactly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TriggerPolicy {
    /// Only a task that ended on a wall (§5.1, §5.3 — Jack's domain).
    #[default]
    FailedOnly,
    /// The tested agent: a failure, a **wasteful success**, or any attempt while holding no lessons.
    ///
    /// Only a clean success **with lessons held** is skipped, which is the case lessons would collapse
    /// into a platitude (§4.3).
    Tested,
}

/// How many times the route the attempt actually took may exceed the best route known before a
/// success counts as **wasteful** (§9.3, D1: the tested factor is 1.5).
pub const WASTEFUL_SUCCESS_FACTOR_TENTHS: u32 = 15;

/// Map a finished run's ending onto the attempt-level [`Outcome`] the trigger ranks, or `None` when
/// the ending must **never** teach a lesson (§5.1, §5.2).
///
/// This is the adapter stage 5 was missing: [`RewriteTrigger`] takes an [`Outcome`], and the loop
/// ends with a [`crate::stop::TurnOutcome`], so without this the trigger had no production producer
/// and could only fire from a test that made an `Outcome` up by hand.
///
/// ## The F-class mapping, and the two places it is not 1:1
///
/// The note's F1–F4 are **not** four `Outcome` variants; they are four *walls*, and `Outcome` is the
/// rank. [`Outcome::Completed`] is the only non-wall, so the mapping is "which wall, if any":
///
/// | note | `TurnOutcome` | `Outcome` |
/// |---|---|---|
/// | F1 turn-end verification blocked | `StopGatePrevented` | `StoppedUnproven` |
/// | F1/F2 unproved end of turn (#649) | `EndTurn` with `verified == false` | `StoppedUnproven` |
/// | F3 out of budget (#647 refusal budget) | `BudgetExhausted` | `OutOfBudget` |
/// | F3 harness cap | `MaxTurns`, `ChildBound` | `StalledOut` |
/// | F4 reply unusable twice | `Degenerate` | `Stuck` |
/// | F4 arguments never parsed | `MalformedToolCalls` | `Stuck` |
/// | — a clean end | `EndTurn` with `verified == true` | `Completed` |
///
/// `verified` is a **parameter** rather than read off the run because it is what tells the two
/// `EndTurn`s apart, and that distinction is the whole of F1/F2: `EndTurn` is the word a judged pass
/// and an unproved rung-1 conclusion both end with (`RunResult::verified_reason` says so), so a
/// mapping from the outcome alone would record an unproved turn as `Completed` and the run would
/// teach nothing from exactly the failure §5.1 rates highest.
///
/// ## The three endings that teach nothing, each for its own reason (§5.2)
///
/// * `Aborted` — the user interrupted. Teaching from it is how a system learns to avoid doing what
///   it was asked.
/// * `StopCondition(_)` — a wire/harness fault (`StreamedToolCallLost`, `NarratedToolCall`,
///   `NoProgress`). The last of those is F6 stagnation, which §5.1 and §5.3 make **evidence the
///   rewrite is shown, never a trigger**; the first two are not a property of the task at all.
/// * `JudgeUnreachable` — no judge answered. §5.2 excludes `UNAVAILABLE_MARKER` explicitly: "we
///   could not tell" and "it was wrong" must not be scored together, and reward or blame here would
///   be the harness's fault recorded as the task's.
#[must_use]
pub fn attempt_outcome(outcome: &crate::stop::TurnOutcome, verified: bool) -> Option<Outcome> {
    use crate::stop::TurnOutcome;
    match outcome {
        // The one clean end: the stop gate passed. No lesson (§4.3 — success-only lessons collapse
        // into one platitude).
        TurnOutcome::EndTurn if verified => Some(Outcome::Completed),
        // F1/F2: the turn ended on its own say-so with the acceptance surface unproved.
        TurnOutcome::EndTurn => Some(Outcome::StoppedUnproven),
        // F1: the gate blocked twice, so the turn is not verified.
        TurnOutcome::StopGatePrevented => Some(Outcome::StoppedUnproven),
        // F3: an allowance was spent. Which allowance (#390's tool budget, #647's refusal budget)
        // does not change the wall: the run stopped short of finishing with budget gone.
        TurnOutcome::BudgetExhausted => Some(Outcome::OutOfBudget),
        // F3: a harness cap. A wall, but not a spent allowance — the run was stopped short.
        TurnOutcome::MaxTurns | TurnOutcome::ChildBound(_) => Some(Outcome::StalledOut),
        // F4: the approach produced output the harness had to throw away, twice. `Stuck` is this
        // domain's word for "no progress and no better explanation", which is what a discarded
        // reply is.
        TurnOutcome::Degenerate(_) | TurnOutcome::MalformedToolCalls { .. } => Some(Outcome::Stuck),
        // §5.2: never a lesson. Each has its reason above.
        TurnOutcome::Aborted | TurnOutcome::StopCondition(_) | TurnOutcome::JudgeUnreachable => {
            None
        }
    }
}

/// The **recovery** domain's rewrite trigger — Jack's own, and the one stage 5 ships (§5.3, S2).
///
/// The difference from [`maze_trigger`] is the policy, and it is the whole of v1's rule: Jack has no
/// "the route now known" to measure a wasteful success against (§5.3: there is no post-hoc cost
/// baseline, and inventing one would be inventing a mechanism the experiment did not test), so the
/// trigger is **task-end failure only**. `Tested` exists for the maze reproduction and arrives there
/// through [`maze_trigger`]; a Jack driver that reached for it would learn from successes and
/// reproduce the v4 collapse instead of the run being shipped.
///
/// `lessons_held` and the route fields are therefore left at `0`/`None`: under
/// [`TriggerPolicy::FailedOnly`] they cannot change the answer, and filling them would suggest a
/// wasteful-success rule is being consulted when it is not.
///
/// A **constructor** rather than a caller-assembled [`RewriteTrigger`] for the reason
/// [`maze_trigger`] is one: policy is the field a driver forgets, and forgetting it here is
/// silent — `FailedOnly` is the default, so the mistake that would ship (asking for `Tested`) looks
/// identical to the mistake that would not.
#[must_use]
pub fn recovery_trigger(
    outcome: Outcome,
    rewrites_this_task: u32,
    at_task_end: bool,
) -> RewriteTrigger {
    RewriteTrigger::new(outcome, rewrites_this_task, at_task_end)
}

/// What one end-of-task lesson write did, for the caller and the trace (`generation` row, §10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LessonWrite {
    /// Nothing was attempted, and why. The gate, the run kind or the trigger said no.
    Skipped(LessonSkip),
    /// The trigger fired and the ladder was walked, but **every rung yielded nothing**, so the old
    /// set stays live and no generation is numbered. Not an error — a model handed a rewrite it
    /// cannot perform is an expected outcome (§9.3, D3).
    KeptOld {
        /// How many rungs were tried and refused.
        attempts: usize,
    },
    /// A set was accepted, stored and numbered.
    Stored {
        /// The generation number the store allocated (§6.3: `max + 1`, never reused).
        generation: u64,
        /// Which rung produced it, so the cost of the ladder is readable from the trace.
        rung: usize,
        /// Whether the pointer moved to it. `false` means a peer lane had already moved the pointer
        /// and this set is stored but not live — the §6.4 S4 `rejected-stale` case.
        adopted: bool,
        /// How many lessons the accepted set holds (#704).
        ///
        /// Carried on the outcome because the end-of-task summary reports how much was LEARNED, and
        /// the store's own generation number is not that: a second rewrite can number generation 7
        /// while adding one lesson. A reader that wanted the count would otherwise have to re-open
        /// the store it just wrote to, at the one moment the run is trying to end.
        lessons: usize,
    },
    /// The store refused the write. Lessons are an optimisation, so a caller keeps running; the
    /// string names what failed so a silent no-learning run can be told from a store fault.
    StoreFailed(String),
}

/// Why a lesson write did not happen, named so the four causes are distinguishable in a trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonSkip {
    /// `JACK_REASONING_AGENT` is off — the default, and the byte-identical path.
    GateOff,
    /// A scored evaluation run: **nothing** is written (§5.1, `RunKind::Evaluation`).
    NotTraining,
    /// The trigger did not fire: the task did not end, it already spent its one rewrite, or its
    /// ending is not a wall.
    TriggerSilent,
    /// The task's ending is one of the three §5.2 exclusions — an abort, a wire/harness fault, or an
    /// unreachable judge. Distinct from [`Self::TriggerSilent`] because it is **not** a near miss:
    /// no change to `rewrites_this_task` or the timing would make this ending teach, and a trace
    /// that conflated the two would read as "the trigger is too strict".
    EndingExcluded,
}

impl LessonSkip {
    /// The wire word, for the trace and the tests.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GateOff => "gate-off",
            Self::NotTraining => "not-training",
            Self::TriggerSilent => "trigger-silent",
            Self::EndingExcluded => "ending-excluded",
        }
    }
}

impl LessonWrite {
    /// The wire word for this outcome, for the trace and the driver's one-line notice.
    ///
    /// A borrow rather than a `&'static str` because `StoreFailed` carries the fault text with it:
    /// the caller's notice must name *what* failed, or a store that refuses every write looks
    /// exactly like a run that simply had nothing to learn.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Skipped(skip) => skip.as_str(),
            Self::KeptOld { .. } => "kept-old",
            Self::Stored { .. } => "stored",
            Self::StoreFailed(_) => "store-failed",
        }
    }

    /// Whether a generation number was allocated, which is the one thing the store records.
    #[must_use]
    pub fn stored_generation(&self) -> Option<u64> {
        match self {
            Self::Stored { generation, .. } => Some(*generation),
            _ => None,
        }
    }

    /// How many lessons the accepted set holds, or `None` when nothing was stored (#704).
    ///
    /// `None` rather than `0`, for the same reason `stored_generation` is: a `0` would claim a set
    /// was accepted and was empty, while `None` says no set was accepted at all.
    #[must_use]
    pub fn stored_lessons(&self) -> Option<usize> {
        match self {
            Self::Stored { lessons, .. } => Some(*lessons),
            _ => None,
        }
    }
}

/// Whether this run may spend on a rewrite at all — the **pure** half of the write path.
///
/// Split out from [`record_task_lessons`] so the three refusals are testable without a provider, a
/// store or a model: with the gate off, a scored run and a silent trigger all reach the answer
/// without touching anything. That is also what makes the byte-identity claim checkable — the gate
/// refusal is a value, not an early return buried behind two handles.
///
/// # Errors
///
/// Which of the three refusals applies, as a [`LessonSkip`].
pub fn lesson_write_permission(
    settings: ReasoningSettings,
    kind: RunKind,
    trigger: RewriteTrigger,
) -> Result<(), LessonSkip> {
    if !settings.is_on() {
        return Err(LessonSkip::GateOff);
    }
    if !kind.may_write() {
        return Err(LessonSkip::NotTraining);
    }
    if !trigger.fires() {
        return Err(LessonSkip::TriggerSilent);
    }
    Ok(())
}

/// One kind's counts for the #752 code-side fill.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CountFillTally {
    /// How many times an option of this kind was TAKEN and its outcome witnessed.
    taken: u64,
    /// How many of those did not land. [`count_fill_worked`] is `taken - blocked`.
    blocked: u64,
    /// How many landed but whose very next step was blocked.
    ///
    /// Counted and logged, deliberately **not** in the threshold: the peer harness counts
    /// `worked = taken - blocked`, so adding this term here would make our rate stricter than
    /// theirs and fill fewer directives, and the two experiments would stop being comparable. It
    /// is kept visible so the stricter reading stays available for later analysis.
    next_failed: u64,
}

/// The `worked` count for one kind: `taken - blocked`, with **no** `next_failed` term.
///
/// This is the operator's count, not [`TrackRecord`]'s: the record keeps `next_failed` beside
/// `blocked` because it is describing an attempt to the writer, while the fill is deciding whether
/// to write a directive and has to agree with the peer harness about what "worked" means.
fn count_fill_worked(tally: &CountFillTally) -> u64 {
    tally.taken.saturating_sub(tally.blocked)
}

/// Whether `worked / taken >= 1/2`, in integer arithmetic.
///
/// Integer and not a float comparison, so the boundary is exact and the same on every platform: a
/// rate that is decided by `0.5 >= 0.5` in binary floating point is a write that can flip with the
/// compiler's rounding.
fn count_fill_rate_holds(worked: u64, taken: u64) -> bool {
    taken > 0 && worked.saturating_mul(2) >= taken
}

/// The tally for `kind`, creating it on first sight so the vector order is first-seen order.
fn count_fill_tally_for<'a>(
    tallies: &'a mut Vec<(String, CountFillTally)>,
    kind: &str,
) -> &'a mut CountFillTally {
    let index = match tallies.iter().position(|(seen, _)| seen == kind) {
        Some(index) => index,
        None => {
            tallies.push((kind.to_string(), CountFillTally::default()));
            tallies.len() - 1
        }
    };
    &mut tallies[index].1
}

/// Count every witnessed step of the rewrite window, one tally per taken kind (#752 candidate 2).
///
/// A step is counted only when **both** halves are known: the kind of the option that was taken
/// (a join from `pick`, the label, against `options`) and the journal's own verdict for that step
/// (`progressed`, joined by `seq`). A step missing either half is excluded from the numerator AND
/// the denominator — an unresolvable kind is not evidence of failure, and counting it as blocked
/// would let the fill's rate fall on steps it knows nothing about.
///
/// The verdict is the `choice_outcome` witness rather than [`ChoiceLine::result`]: the journal
/// writes one `progressed` bit per resolved choice unconditionally, while `result` is free text the
/// production path never fills, so reading it would tally nothing at all.
///
/// Counts are over the **window** the writer was shown, not the run: [`RewriteInput::new`] keeps
/// only the last [`REWRITE_CONTEXT_CHOICES`] choices, so a longer run's early steps are invisible
/// here and a kind's rate is the visible window's.
fn count_fill_tallies(input: &RewriteInput) -> Vec<(String, CountFillTally)> {
    let Some(progressed) = input.progressed.as_deref() else {
        return Vec::new();
    };
    // `(kind, was_blocked)` per witnessed step, in window order, so the `next_failed` rule below
    // can look at the step after each one.
    let mut rows: Vec<(String, bool)> = Vec::new();
    for line in &input.choices {
        let Some(kind) = line.pick.as_deref().and_then(|label| {
            line.options
                .iter()
                .find(|option| option.label == label)
                .and_then(|option| option.kind.clone())
        }) else {
            continue;
        };
        let Some((_, ok)) = progressed.iter().find(|(seq, _)| *seq == line.seq) else {
            continue;
        };
        rows.push((kind, !*ok));
    }
    let mut tallies: Vec<(String, CountFillTally)> = Vec::new();
    for (index, (kind, blocked)) in rows.iter().enumerate() {
        let tally = count_fill_tally_for(&mut tallies, kind);
        tally.taken += 1;
        if *blocked {
            tally.blocked += 1;
        } else if rows.get(index + 1).is_some_and(|(_, next)| *next) {
            // A step you GOT THROUGH whose very next action was blocked — the same rule and the
            // same exclusion as `TrackRecord::add_attempt`, so the two never disagree about it.
            tally.next_failed += 1;
        }
    }
    tallies
}

/// Append the code-derived `PREFER` lessons the counts support (#752 candidate 2).
///
/// The fill #752 asks for: the writer declines to write a directive for a kind that worked only a
/// couple of times, because its prompt calls that thin evidence, so code emits it from counts it
/// already holds. Applied to the set the writer **already had accepted**, and it only ever ADDS:
/// nothing is dropped, reordered or reworded.
///
/// A kind earns a directive when it was **taken at least twice**, it **worked at least twice**, its
/// [`count_fill_worked`]` / taken` is **at least half**, it is one of the domain's closed kinds, and
/// the accepted set holds no lesson already declaring `prefer` on it. The set is never grown past
/// [`DomainSpec::lessons_per_set`], which is the cap the store truncates to anyway.
///
/// ## `next_failed` is counted, and deliberately not a floor
///
/// [`CountFillTally::next_failed`] is a third kind of failure — a step you got through whose very
/// next action was blocked — and it is **not** subtracted from `worked`, because the peer's harness
/// counts `worked = taken - blocked` and a stricter count here would fill fewer directives, so the
/// two experiments would stop being comparable. It is computed and written to the debug line so the
/// stricter reading stays available.
///
/// ## The give-up mirror
///
/// The peer's harness also fills the **give-up** directive, and on a rule of its own: emit it only
/// when every NON-give-up kind was tried in the window and none of them ever worked. The same rule
/// is applied here, through [`DomainSpec::give_up_kind`] so the word stays the domain's own
/// (`stop` in the recovery ladder, `declare-done` in done-or-continue). A domain that names no
/// give-up kind never gets one — the maze's four kinds are all ways of moving, and a code-derived
/// "give up" there would name an alternative it does not have.
///
/// The mirror ignores the give-up kind's own counts: the claim is "everything else was tried and
/// failed", which is what makes giving up the only untried-poorly option left.
fn apply_count_fill(
    domain: &DomainSpec,
    input: &RewriteInput,
    mut lessons: Vec<Lesson>,
) -> Vec<Lesson> {
    let tallies = count_fill_tallies(input);
    let mut filled: Vec<&str> = Vec::new();
    let mut log = String::from("#752 count fill:");
    for (kind, tally) in &tallies {
        let worked = count_fill_worked(tally);
        // The whole tally is logged whether or not it earns a directive: the debug line is what a
        // later analysis reads the stricter `next_failed` term out of.
        log.push_str(&format!(
            " {kind}=taken:{},blocked:{},worked:{worked},rate:{worked}/{},next_failed:{}",
            tally.taken, tally.blocked, tally.taken, tally.next_failed
        ));
        // Three floors, and the middle one is the one worth arguing about. `taken >= 2` is the
        // operator's wording ("taken at least twice"); `rate >= 1/2` is theirs too; `worked >= 2`
        // is what makes "worked once" a NO rather than a 50% rate that passes — the peer's rule
        // and the measured case, and the reason the two experiments stay comparable. It also makes
        // `taken >= 2` redundant (worked <= taken), kept explicit so the two floors read as two.
        if tally.taken < 2 || worked < 2 || !count_fill_rate_holds(worked, tally.taken) {
            continue;
        }
        // A kind the domain does not declare would be loaded as a lesson no check can match; the
        // producer should never assign one, so this refuses rather than trusting it.
        if !domain.kinds.iter().any(|known| known == kind) {
            continue;
        }
        // The writer already said this; a second lesson saying it again would spend a slot on it.
        if lessons
            .iter()
            .any(|lesson| lesson.prefer.as_deref() == Some(kind.as_str()))
        {
            continue;
        }
        if lessons.len() >= domain.lessons_per_set {
            continue;
        }
        let index = lessons.len();
        // The instruction is deliberately COUNT-FREE. [`Lesson::text_key`] is the instruction
        // alone, so a wording that quoted the numbers would make "worked 2 of 2" and "worked 3 of
        // 4" two lessons saying the same thing, and a second failed task would duplicate the
        // directive instead of collapsing onto it. The counts go to the debug line, not the text.
        lessons.push(Lesson {
            id: format!("l{index}"),
            cue: format!("when {kind} is one of the options"),
            instruction: format!("PREFER {kind}: it worked at least half the times it was taken"),
            prefer: Some(kind.clone()),
            avoid: None,
            stored_rank: u32::try_from(index).unwrap_or(u32::MAX),
        });
        filled.push(kind.as_str());
    }
    // The give-up mirror, after the per-kind pass so a kind that earned a normal directive is not
    // also treated as "never worked" by a rule read in the wrong order.
    if let Some((give_up, why)) = count_fill_give_up(domain, &tallies) {
        if lessons.len() < domain.lessons_per_set
            && !lessons
                .iter()
                .any(|lesson| lesson.prefer.as_deref() == Some(give_up))
        {
            let index = lessons.len();
            lessons.push(Lesson {
                id: format!("l{index}"),
                cue: format!("when {give_up} is one of the options"),
                instruction: format!("PREFER {give_up}: nothing else in this situation has worked"),
                prefer: Some(give_up.to_string()),
                avoid: None,
                stored_rank: u32::try_from(index).unwrap_or(u32::MAX),
            });
            filled.push(give_up);
        }
        log.push_str(&format!(" give_up={give_up}({why})"));
    }
    if tallies.is_empty() {
        log.push_str(" no witnessed steps");
    }
    log.push_str(if filled.is_empty() {
        " filled=none"
    } else {
        " filled="
    });
    if !filled.is_empty() {
        log.push_str(&filled.join(","));
    }
    jack_provider::debug::log(&log);
    lessons
}

/// Whether the **give-up mirror** fires, and why (#752 addendum).
///
/// The peer's rule: the give-up directive is filled only when **every non-give-up kind was tried**
/// in the window and **none of them ever worked**. Returns the domain's give-up kind and a
/// one-word reason for the debug line.
///
/// `None` in three ordinary cases, each of which must NOT produce a give-up directive:
///
/// * the domain declares no give-up kind ([`DomainSpec::give_up_kind`] is `None`) — the maze;
/// * the give-up kind is not one of the domain's closed kinds, which would be a domain bug;
/// * some non-give-up kind was never taken, so "everything else failed" is not yet known to be
///   true. An untried kind is not a failed one, which is the whole reason this is a mirror of the
///   direct rule rather than a second copy of it.
fn count_fill_give_up<'a>(
    domain: &'a DomainSpec,
    tallies: &[(String, CountFillTally)],
) -> Option<(&'a str, &'static str)> {
    let give_up = domain.give_up_kind.as_deref()?;
    if !domain.kinds.iter().any(|known| known == give_up) {
        return None;
    }
    let mut others_tried = 0usize;
    let mut others_declared = 0usize;
    for known in &domain.kinds {
        if known == give_up {
            continue;
        }
        others_declared += 1;
        match tallies.iter().find(|(kind, _)| kind == known) {
            // Tried, and it WORKED: the run has a working alternative, so giving up is not the
            // lesson this attempt teaches.
            Some((_, tally)) if count_fill_worked(tally) > 0 => return None,
            Some(_) => others_tried += 1,
            None => {}
        }
    }
    if others_declared == 0 {
        // A domain whose only kind is the give-up one proves nothing by contrast.
        return None;
    }
    if others_tried < others_declared {
        return None;
    }
    Some((give_up, "all others tried, none worked"))
}

/// Write one generation from a **failed task's** own attempt (§5.1, §5.3) — stage 5's whole job.
///
/// ## Where the failure class comes from
///
/// The caller does not hand this function a [`Outcome`] it made up: it calls [`attempt_outcome`] on
/// the run's own [`crate::stop::TurnOutcome`] and `verified` bit, and passes that. The note's F1–F4
/// are walls, not `Outcome` variants, so the mapping is documented once, in [`attempt_outcome`], and
/// the three endings that teach nothing (abort, wire fault, unreachable judge) arrive here as
/// `None` — which the caller turns into "no write" before calling at all. Nothing is guessed here.
///
/// ## Why the pointer moves only from a COLD start
///
/// §6.3 makes a candidate live only when it wins its paired same-task trial (§9.5), and a task that
/// cannot be replayed is `rejected-untrialled` with the pointer unmoved. An ordinary CLI run has no
/// replay harness, so the strict reading would store every set and adopt none — lessons would
/// accumulate and never be read, which is the one outcome stage 5 exists to end.
///
/// The rule taken here is the note's own **cold-start** case (S3: "went live with nothing to beat"):
/// a generation written while the scope has **no live pointer** is committed, because there is no
/// incumbent to compare it against and the alternative is a store nobody reads. A generation written
/// while a set **is** live is stored, numbered and left inert as `candidate` — it becomes live only
/// through the trial path, which is unchanged. So the first failed task arms the scope and every
/// later one accumulates without displacing a live set behind the trial's back.
///
/// This is a deliberate, stated scope reduction and not the adoption rule being relaxed: the ranking
/// and pointer discipline below the cold start are exactly as they were.
///
/// # Errors
///
/// None — every failure is reported in the returned [`LessonWrite`], because a lesson store fault
/// must not fail the run it was learning from.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn record_task_lessons(
    provider: &dyn Provider,
    model: &str,
    domain: &DomainSpec,
    store: &dyn LessonStorage,
    scope: &LessonScope,
    settings: ReasoningSettings,
    kind: RunKind,
    outcome: Outcome,
    at_task_end: bool,
    rewrites_this_task: u32,
    input: &RewriteInput,
    strictness: ParseStrictness,
) -> LessonWrite {
    let trigger = recovery_trigger(outcome, rewrites_this_task, at_task_end);
    if let Err(skip) = lesson_write_permission(settings, kind, trigger) {
        return LessonWrite::Skipped(skip);
    }
    // The domain's own system half; the user half is built by `rewrite_with_ladder` so a domain's
    // `rewrite_layout` is honoured at every rung rather than only the default one.
    let system = domain.prompts.rewrite.clone();
    let run = rewrite_with_ladder(provider, model, &system, domain, input, strictness);
    let (rung, mut lessons) = match run.outcome {
        LadderOutcome::Accepted { rung, lessons } => (rung, lessons),
        // D3: a ladder that yielded no usable set writes NOTHING — no generation is numbered, so a
        // model handed a rewrite it cannot perform leaves the store exactly as it was.
        LadderOutcome::KeptOld => {
            return LessonWrite::KeptOld {
                attempts: run.attempts.len(),
            };
        }
    };
    // #752 candidate 2: the code-side fill, applied to the ACCEPTED set and only when its switch is
    // on. Off, `lessons` is byte for byte what the writer returned — the shipped default.
    if settings.count_fill_rewrite {
        lessons = apply_count_fill(domain, input, lessons);
    }
    let from_failure = Some(outcome.as_str().to_string());
    let cap = domain.lessons_per_set;
    // Counted BEFORE the vec is moved into the store, so the outcome reports the set that was
    // actually accepted rather than a second read of a generation that may have moved (§704).
    let lesson_count = lessons.len();
    let generation = match store.append_generation(scope, lessons, from_failure, cap) {
        Ok(generation) => generation,
        Err(error) => return LessonWrite::StoreFailed(format!("{error:?}")),
    };
    let gen = generation.gen;
    let adopted = match store.pointer(scope) {
        // Cold start: nothing to beat, and a store no reader can see is worse than a stale set (see
        // the function docs). The pointer write is the commit point, so it goes first.
        Ok(None) => match store.put_pointer(&LessonPointer {
            scope: scope.clone(),
            live: gen,
            best: gen,
        }) {
            Ok(()) => {
                // A status that could not be written does not un-move the pointer, so this is
                // deliberately not a failure: the set is live either way.
                let _ = store.put_status(scope, gen, GenerationStatus::Adopted, None);
                true
            }
            Err(error) => return LessonWrite::StoreFailed(format!("{error:?}")),
        },
        // A set is already live, so this one waits for the trial path (§9.5). It is stored and
        // numbered — kept, never pruned — and nothing reads it until a pointer names it.
        Ok(Some(_)) => {
            let _ = store.put_status(scope, gen, GenerationStatus::Candidate, None);
            false
        }
        Err(error) => return LessonWrite::StoreFailed(format!("{error:?}")),
    };
    LessonWrite::Stored {
        generation: gen,
        rung,
        adopted,
        lessons: lesson_count,
    }
}

/// The rewrite trigger: task-**END** failure only (§5.1, §5.3).
///
/// The trigger is the important half of the mechanism: lessons written after a clean success collapse
/// into one platitude (§4.3), and mid-task events (F5/F6) are **evidence the rewrite is shown**, never
/// a trigger. Both distinctions live in [`Self::fires`] rather than in a caller's judgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RewriteTrigger {
    /// Whether the task has ended. A rewrite is never started mid-task.
    pub at_task_end: bool,
    /// The task's final outcome (F1–F4), with `Completed` being "not failed".
    pub outcome: Outcome,
    /// How many rewrites this task has already spent.
    pub rewrites_this_task: u32,
    /// Which rule decides whether this trigger fires.
    pub policy: TriggerPolicy,
    /// How many steps the attempt took, when the producer counted them.
    ///
    /// Needed only by [`TriggerPolicy::Tested`], to tell a clean success from a wasteful one.
    pub steps: Option<u32>,
    /// The length of the best route the agent **now** knows, when there is one.
    ///
    /// `None` means no route is known, so a success cannot be measured against one and is treated as
    /// clean. It is the yardstick the tested "more than 1.5x" rule is measured against.
    pub known_route_steps: Option<u32>,
    /// How many lessons the live set holds.
    ///
    /// `0` is what makes the tested rule fire even on a clean success: with nothing held, the attempt
    /// had no guidance at all, so what happened is worth learning from regardless of its outcome.
    pub lessons_held: usize,
}

impl RewriteTrigger {
    /// The trigger for a task that has just ended on `outcome`, under Jack's failed-only rule.
    #[must_use]
    pub fn new(outcome: Outcome, rewrites_this_task: u32, at_task_end: bool) -> Self {
        Self {
            at_task_end,
            outcome,
            rewrites_this_task,
            policy: TriggerPolicy::FailedOnly,
            steps: None,
            known_route_steps: None,
            lessons_held: 0,
        }
    }

    /// Choose which rule decides (§9.3, D1).
    #[must_use]
    pub fn with_policy(mut self, policy: TriggerPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Supply what the tested rule needs to tell a clean success from a wasteful one.
    #[must_use]
    pub fn with_route(mut self, steps: Option<u32>, known_route_steps: Option<u32>) -> Self {
        self.steps = steps;
        self.known_route_steps = known_route_steps;
        self
    }

    /// How many lessons the live set holds.
    #[must_use]
    pub fn with_lessons_held(mut self, lessons_held: usize) -> Self {
        self.lessons_held = lessons_held;
        self
    }

    /// Whether the task is FAILED in the spec's sense: it ended on a wall.
    ///
    /// `Completed` is the only outcome that is not a wall. Jack's `Outcome` carries no `Aborted` and no
    /// "unavailable judge" variant because neither is an attempt outcome (§5.2), so this is a total
    /// rule rather than a list that can fall behind the enum.
    #[must_use]
    pub fn task_failed(self) -> bool {
        self.outcome != Outcome::Completed
    }

    /// Whether this success was **wasteful**: it finished, but took more than the tested factor over
    /// the best route known (§9.3, D1).
    ///
    /// A success with no route known, or with no step count, is **not** wasteful: "more than 1.5x the
    /// route it now knows" has no meaning without a route, and reading a missing yardstick as
    /// wasteful would rewrite after every first success.
    ///
    /// **Divergence from the tested agent (review D1 doc):** with lessons held and NO known route,
    /// the tested agent treats the success as rewritable and this one skips it. The research track
    /// reports that state as unreachable in the maze domain, so the tested rule is not modelled here.
    /// Modelling it would mean treating an absent yardstick as wasteful, and that fires on every
    /// first success in any domain that does not count steps.
    #[must_use]
    pub fn wasteful_success(self) -> bool {
        if self.outcome != Outcome::Completed {
            return false;
        }
        let (Some(steps), Some(route)) = (self.steps, self.known_route_steps) else {
            return false;
        };
        if route == 0 {
            return false;
        }
        u64::from(steps) * 10 > u64::from(route) * u64::from(WASTEFUL_SUCCESS_FACTOR_TENTHS)
    }

    /// Whether the completed task is the one case the tested rule skips: a clean success with lessons
    /// held (§4.3, D1).
    #[must_use]
    pub fn clean_success_with_lessons(self) -> bool {
        self.outcome == Outcome::Completed && !self.wasteful_success() && self.lessons_held > 0
    }

    /// Whether the rewrite fires, under this trigger's own [`TriggerPolicy`].
    #[must_use]
    pub fn fires(self) -> bool {
        if !self.at_task_end || self.rewrites_this_task >= MAX_REWRITES_PER_TASK {
            return false;
        }
        match self.policy {
            TriggerPolicy::FailedOnly => self.task_failed(),
            // The tested rule: everything except a clean success with lessons held.
            TriggerPolicy::Tested => !self.clean_success_with_lessons(),
        }
    }
}

/// Whether the agent may learn on this run at all: the gate is on, the run is not a scored one, and
/// the trigger fires.
#[must_use]
pub fn rewrite_permitted(
    settings: ReasoningSettings,
    kind: RunKind,
    trigger: RewriteTrigger,
) -> bool {
    settings.is_on() && kind.may_write() && trigger.fires()
}

/// The ladder a rewrite actually walks.
///
/// [`REWRITE_LADDER`] — the tested A.7 tuple — unless the effort switch is on, in which case
/// [`REWRITE_LADDER_EFFORT`]. Both are `(thinking_on, max_tokens)` slices, so one view turns either
/// into a call and nothing downstream has to know which it got.
#[must_use]
pub fn rewrite_ladder(effort: bool) -> &'static [(bool, u32)] {
    if effort {
        &REWRITE_LADDER_EFFORT
    } else {
        &REWRITE_LADDER
    }
}

/// The switch's own truthiness rule over any [`ENV_REASONING_REWRITE_EFFORT`] value (#604's shape,
/// the same one `JACK_SANDBOX`/`JACK_CWD_SNAPSHOT` use).
///
/// Case-insensitive `1`/`true`/`yes`/`on` enables it; **unset, empty, or any other value leaves it
/// off**, which is the pre-#640 path — three rungs and no new request field. The default is off
/// because the switch changes what the model is asked for, and a typo must never switch a
/// behaviour on.
///
/// Pure, so the rule is unit-testable without mutating — or racing on — the process environment.
#[must_use]
pub fn rewrite_effort_enabled(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

/// Resolve [`ENV_REASONING_REWRITE_EFFORT`] from the process environment, through
/// `jack_config::env_first_set` so the name is Jack's own and one empty value does not win.
#[must_use]
pub fn rewrite_effort_from_env() -> bool {
    rewrite_effort_enabled(jack_config::env_first_set(&[ENV_REASONING_REWRITE_EFFORT]).as_deref())
}

/// One rung of the ladder as the call needs it: the output cap and the wire knobs.
///
/// The ladder itself is the already-merged tuple ([`REWRITE_LADDER`], or
/// [`REWRITE_LADDER_EFFORT`] when the switch is on), so there is one statement of the tested values
/// rather than two; this is the view that turns a rung into a call. The rewrite is the only call in
/// this module that ever runs thinking **ON**, and only its thinking rungs (§9.3).
///
/// `effort` selects the ladder **and** attaches the [`REWRITE_EFFORT_LEVEL`] hint to its
/// **thinking** rung. It is stated here rather than on the constant because it is a property of the
/// call the rung becomes: the cap alone does not say which hint the call carries.
///
/// The hint rides the thinking rung only. It says how much hidden reasoning to spend, so on the
/// measured thinking-off rung `(false, 1_400)` it would describe a pass that is not being made —
/// the second rung of [`REWRITE_LADDER_EFFORT`] is exactly that, unhinted.
#[must_use]
pub fn rewrite_rung_in(effort: bool, index: usize) -> Option<(u32, CallOptions)> {
    let (thinking_on, max_tokens) = *rewrite_ladder(effort).get(index)?;
    let thinking = if thinking_on { "enabled" } else { "disabled" };
    let options = if effort && thinking_on {
        CallOptions::side_with_effort(thinking, REWRITE_TEMPERATURE_TENTHS, REWRITE_EFFORT_LEVEL)
    } else {
        CallOptions::side(thinking, REWRITE_TEMPERATURE_TENTHS)
    };
    Some((max_tokens, options))
}

/// [`rewrite_rung_in`] with the switch resolved from the environment.
///
/// The signature existing callers already use. With the switch off — the default — this is exactly
/// the pre-#640 function: three rungs, `CallOptions::side`, no effort hint.
#[must_use]
pub fn rewrite_rung(index: usize) -> Option<(u32, CallOptions)> {
    rewrite_rung_in(rewrite_effort_from_env(), index)
}

/// One rung's outcome, kept so the trace can say which rung produced the live set (§9.3, D4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RungAttempt {
    /// The rung index, `0` up to the length of [`REWRITE_LADDER`].
    pub rung: usize,
    /// The set-level refusal this rung's reply earned, when it produced a reply that was refused.
    pub refusal: Option<RewriteRejection>,
    /// The call's own failure, when it never produced a reply at all.
    pub failure: Option<String>,
}

impl RungAttempt {
    /// Whether this rung produced no usable set. Both a refusal and a failed call do — the ladder
    /// advances on either, because the point of the next rung is to get a usable set.
    #[must_use]
    pub fn yielded_nothing(self) -> bool {
        self.refusal.is_some() || self.failure.is_some()
    }

    /// The wire word for the trace.
    #[must_use]
    pub fn as_str(&self) -> &str {
        if let Some(failure) = &self.failure {
            return failure;
        }
        match &self.refusal {
            Some(refusal) => refusal.as_str(),
            None => "accepted",
        }
    }
}

/// What the ladder ended with (§9.3, D4).
#[derive(Debug, Clone, PartialEq)]
pub enum LadderOutcome {
    /// A rung produced a usable set, and this is the rung that did.
    Accepted {
        /// The rung index the set came from.
        rung: usize,
        /// The lessons, as parsed.
        lessons: Vec<Lesson>,
    },
    /// Every rung yielded nothing: the **old set stays live and nothing is written**. Not an error —
    /// a bad rewrite is an expected outcome of asking a model to rewrite a lesson set.
    KeptOld,
}

impl LadderOutcome {
    /// The set that goes live: the accepted one, or the **old** one when every rung failed.
    #[must_use]
    pub fn live_or(self, old: Vec<Lesson>) -> Vec<Lesson> {
        match self {
            Self::Accepted { lessons, .. } => lessons,
            Self::KeptOld => old,
        }
    }

    /// Whether a generation should be **written**. A ladder that yielded nothing writes nothing —
    /// there is no set to number (D3, D4).
    #[must_use]
    pub fn writes(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

/// What one walk of the ladder produced: every rung tried, and the result.
#[derive(Debug, Clone, PartialEq)]
pub struct LadderRun {
    /// The rungs tried, in order. Stops at the first rung that produced a usable set.
    pub attempts: Vec<RungAttempt>,
    /// What to do with the lesson set.
    pub outcome: LadderOutcome,
}

/// Whether the effort ladder applies to a call: the switch must be on **and** the wire must accept
/// an effort hint.
///
/// Neither half is sufficient on its own, and the second is not a formality. The two wires carry the
/// hint through **different fields** — `output_config.effort` on the Messages wire, the numeric
/// `chat_template_kwargs.reasoning_effort` on the OpenAI-compatible one — and a wire that honours
/// neither must not be asked differently for nothing. On such a wire the ladder **falls back to
/// today's three rungs**, which is the one behaviour that is known there.
///
/// Stated as one named predicate so the decision is explicit at the single call site and readable
/// by its test, instead of being implicit in which encoder happens to look at the field.
///
/// This predicate decides only *whether* to change the ladder. It makes no claim about lesson
/// quality: the measured maze score is identical with the hint on (116 against 116), so what the
/// ladder buys is cost — fewer tokens and less time per rewrite.
#[must_use]
pub fn effort_ladder_applies(switch_on: bool, provider_accepts_effort: bool) -> bool {
    switch_on && provider_accepts_effort
}

/// Walk [`REWRITE_LADDER`] until a rung yields a usable set, and report what was tried (§9.3, D4).
///
/// **A validation refusal advances the rung, exactly like a parse failure.** The tested rule is "any
/// reply that yields no usable set advances", and that rule is about the *set*, not about which
/// check refused it: a reply that parsed but named a kind outside the domain's list is no more usable
/// than one that did not parse. A **failed call** also advances — it, too, yielded no set — and the
/// cap in [`one_call`] means an unconfigured model spends no requests doing so.
///
/// After the last rung the old set stays live and **nothing is written**: no generation is numbered,
/// which is what makes a bad rewrite invisible to the store rather than an empty set in it (D3).
///
/// `strictness` is threaded to [`parse_rewrite_with`] so a domain that needs the tested leniency gets
/// it at every rung; the ladder's own rule is unchanged by it, because **any** refusal advances (D2).
///
/// **Which ladder is walked** comes from [`ENV_REASONING_REWRITE_EFFORT`], but only where the wire
/// can honour it: see [`effort_ladder_applies`]. With the switch off — the default — this walks
/// [`REWRITE_LADDER`] exactly as before.
#[must_use]
pub fn rewrite_with_ladder(
    provider: &dyn Provider,
    model: &str,
    system: &str,
    domain: &DomainSpec,
    input: &RewriteInput,
    strictness: ParseStrictness,
) -> LadderRun {
    let user = rewrite_user_message_for(domain, input);
    // Resolved ONCE per walk, not per rung: a ladder that changed shape halfway through would make
    // the trace describe two different ladders.
    let effort = effort_ladder_applies(rewrite_effort_from_env(), provider.accepts_effort());
    let ladder = rewrite_ladder(effort);
    let mut attempts = Vec::new();
    for rung in 0..ladder.len() {
        let Some((max_tokens, options)) = rewrite_rung_in(effort, rung) else {
            break;
        };
        match one_call(provider, model, system, &user, max_tokens, options) {
            Ok(answer) => match parse_rewrite_with(domain, &answer.text, strictness) {
                Rewrite::Accepted(lessons) => {
                    attempts.push(RungAttempt {
                        rung,
                        refusal: None,
                        failure: None,
                    });
                    return LadderRun {
                        attempts,
                        outcome: LadderOutcome::Accepted { rung, lessons },
                    };
                }
                Rewrite::Rejected(refusal) => attempts.push(RungAttempt {
                    rung,
                    refusal: Some(refusal),
                    failure: None,
                }),
            },
            // The call itself never produced a reply, which is still no usable set from this rung.
            Err(failure) => attempts.push(RungAttempt {
                rung,
                refusal: None,
                failure: Some(failure),
            }),
        }
    }
    LadderRun {
        attempts,
        outcome: LadderOutcome::KeptOld,
    }
}

/// The body of a code-rendered description: everything after its `label:` prefix (review S4).
///
/// Descriptions are rendered as `<label>: …` (spec §2.4), so printing the label beside the description
/// prints it twice — `A [retry]: A: run …` reads as two options. The label is stripped here and
/// rendered once, by whichever line is showing it.
fn description_body<'a>(label: &str, description: &'a str) -> &'a str {
    let trimmed = description.trim();
    match trimmed
        .strip_prefix(label)
        .and_then(|rest| rest.strip_prefix(':'))
    {
        Some(body) => body.trim(),
        // A description that does not open with this option's label is not in the code-rendered
        // shape, so it is shown whole rather than having a prefix guessed off it.
        None => trimmed,
    }
}

/// One option as the rewrite sees it (§9.3, review B2).
///
/// The rewrite is asked to word its `when` clause "like the option descriptions you are shown", so it
/// has to be **shown** them. A `label=kind` pair was enough to say what was on the table and nothing
/// about what each option *was* — the one thing the cue has to be able to echo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionLine {
    /// The label as offered (`A`–`F`).
    pub label: String,
    /// The kind as assigned, `None` when code could not assign one.
    pub kind: Option<String>,
    /// The description the calls were shown, including the task-specific target.
    pub description: String,
}

/// One choice as the rewrite sees it, in **short form** (§9.3, A.10).
///
/// `outcome` is attached rather than read from the record because a choice's result arrives as a
/// separate journal event that points back at [`ChoiceRecord::seq`]; the rewrite is the consumer of
/// that pairing, so this is where the two are joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceLine {
    /// The choice's journal position, so the pairing back to its record is explicit.
    pub seq: u64,
    /// The code-known state at the choice, as the producer rendered it.
    ///
    /// Left empty by [`Self::from_record`]: the journal records the **goal id**, not the rendered
    /// state, so the harness that holds the [`Choice`] fills this from `Choice::known` when it builds
    /// the input. Filling it with the goal id here would put a task name where the rewrite expects
    /// state, which is exactly the task-specific context §9.3 asks it not to learn from.
    pub state: String,
    /// The options offered, with the description each was shown by (review B2).
    pub options: Vec<OptionLine>,
    /// Whether this step was **forced** (review R3), as a field the **producer** sets.
    ///
    /// Not derivable from [`Self::options`]: one option is the obvious case, but a completing step
    /// that code took is also forced while *several* options were on the table (§7.4.5). Counting
    /// options would render that step as an ordinary decision the agent never made — and it is
    /// exactly the step a rewrite needs to see as forced.
    pub forced: bool,
    /// The **taken** option's own text, as the producer sets it (review R3).
    ///
    /// A producer field and not a lookup, because §7.4.1 lets code take a completing option that was
    /// **not among those shown**. For that step no lookup by label can recover the text, and the
    /// label alone would render a forced step as if it were a decision with no reason. When the
    /// producer does not supply it, [`Self::picked_label_text`] falls back to the offered option the
    /// pick names, then to the bare label.
    pub taken: Option<String>,
    /// What the lessons said, one entry per directive **including the dropped ones**, as
    /// `(lesson_id, raw, stood)` — the rewrite cannot blame and drop a bad lesson without it.
    pub memory: Vec<(String, String, bool)>,
    /// What was picked.
    pub pick: Option<String>,
    /// What happened next, when that is known.
    pub outcome: Option<Outcome>,
    /// What the pick **produced**, in the producer's own words (review B3).
    ///
    /// An outcome class (`stuck`) says how the attempt ended; it does not say what this step did.
    /// "the gate was still red" is the fact the rewrite needs to blame a lesson, and only the
    /// producer can supply it, so it is carried as free text rather than inferred from the class.
    pub result: Option<String>,
    /// What the choice **cost**, in the producer's own terms (review B3, S2).
    ///
    /// In the tested agent what actually reached the rewrite was the **step count**, not a token
    /// count: `ChoiceRecord` does carry `prompt_tokens`/`output_tokens`, but the cost the rewrite was
    /// shown was steps. So this is a free-form string and not a token figure — a producer that has
    /// only steps renders steps, and calling that a token cost would overstate what was measured.
    /// A string for the same reason `result` is one: the unit is the domain's.
    pub cost: Option<String>,
    /// Whether the **task named any acceptance criteria**, as a fact the **producer** sets (review
    /// 3).
    ///
    /// Set from the producer's own knowledge of the task, never inferred by parsing [`Self::state`]
    /// back: a task that names nothing is a fact the producer holds, and a rendered string is a
    /// derived, re-parsable, silently-failing copy of it. `None` means the producer did not say, and
    /// the field is then treated as "no fact" rather than as either answer.
    pub names_criteria: Option<bool>,
}

impl ChoiceLine {
    /// Render one record in short form.
    ///
    /// The record carries no outcome of its own (that is a later `choice-outcome` event), so the
    /// outcome, result and cost start absent; [`Self::with_outcome`] and [`Self::with_result`]
    /// attach them.
    #[must_use]
    pub fn from_record(record: &ChoiceRecord) -> Self {
        let options = record
            .options
            .iter()
            .map(|option| OptionLine {
                label: option.label.clone(),
                kind: option.kind.clone(),
                description: option.description.clone(),
            })
            .collect();
        let mut memory = Vec::new();
        for directive in &record.directives {
            memory.push((directive.lesson_id.clone(), directive.raw.clone(), true));
        }
        for dropped in &record.dropped {
            memory.push((
                dropped.directive.lesson_id.clone(),
                dropped.directive.raw.clone(),
                false,
            ));
        }
        Self {
            seq: record.seq,
            // The journal records the goal id, not the rendered state; the harness that holds the
            // `Choice` fills this in. See the field docs.
            state: String::new(),
            options,
            // A record with one option, or with a code-proved completing option, is forced (R3).
            // The record says which by `completing`; one option is the obvious other case.
            forced: record.completing.is_some() || record.options.len() == 1,
            // The journal's `completing` carries the LABEL only, so it cannot supply the taken
            // option's text; the producer that holds the option fills this through `with_taken`
            // (review R3). A record with no such producer leaves it absent and the renderer falls
            // back to the offered option the pick names.
            taken: None,
            memory,
            pick: record.pick.clone(),
            outcome: None,
            result: None,
            cost: None,
            // Review 3: the journal records no such fact, so the producer that holds the `Choice`
            // sets it through `with_names_criteria`. Silence is not the claim "names nothing".
            names_criteria: None,
        }
    }

    /// Attach the producer's fact about whether the task named acceptance criteria (review 3).
    #[must_use]
    pub fn with_names_criteria(mut self, names: bool) -> Self {
        self.names_criteria = Some(names);
        self
    }

    /// Attach what happened after this pick.
    #[must_use]
    pub fn with_outcome(mut self, outcome: Outcome) -> Self {
        self.outcome = Some(outcome);
        self
    }

    /// Attach what the pick produced and what the choice cost (review B3).
    #[must_use]
    pub fn with_result(mut self, result: impl Into<String>, cost: impl Into<String>) -> Self {
        self.result = Some(result.into());
        self.cost = Some(cost.into());
        self
    }

    /// Attach the **taken** option's own text (review R3).
    ///
    /// Needed for a step code forced by taking a completing option: §7.4.1 allows taking one that was
    /// never among those shown, so no lookup by label can recover its text. The producer that holds
    /// the option is the only thing that can supply it.
    #[must_use]
    pub fn with_taken(mut self, taken: impl Into<String>) -> Self {
        self.taken = Some(taken.into());
        self
    }

    /// Whether this step was **forced**, as the producer set it (review R3).
    ///
    /// Read from [`Self::forced`] rather than derived from the option count: a code-taken completing
    /// step is forced while several options were on the table, so counting would report the one case
    /// that is a real decision as no decision and this case as an ordinary choice.
    #[must_use]
    pub fn forced_step(&self) -> bool {
        self.forced
    }

    /// The picked option rendered as `label: text`, with the label **not repeated** when the
    /// description already opens with it (review S4).
    ///
    /// A domain's descriptions are code-rendered as `<label>: …` (spec §2.4), so the label is already
    /// inside the text; prefixing it again prints `A: A: run …`, which reads as two options.
    ///
    /// The text comes from [`Self::taken`] first (review R3): that is the producer's own statement of
    /// what was taken, and it is the only source that works for a completing option code took that
    /// was never among those shown (§7.4.1). Falling back to a lookup by label is correct only when
    /// the option was offered; when neither yields text the bare label is returned, because a label
    /// with its text lost is still better than inventing one.
    #[must_use]
    pub fn picked_label_text(&self) -> String {
        if let Some(taken) = self.taken.as_deref() {
            let label = self.pick.as_deref().unwrap_or_default();
            let body = description_body(label, taken);
            return if label.is_empty() {
                body.to_string()
            } else {
                format!("{label}: {body}")
            };
        }
        match self.pick.as_deref() {
            Some(label) => match self.options.iter().find(|option| option.label == label) {
                Some(option) => {
                    let body = description_body(&option.label, &option.description);
                    format!("{}: {body}", option.label)
                }
                None => label.to_string(),
            },
            None => "nothing".to_string(),
        }
    }

    /// The description of the picked option, if the pick names one that was offered.
    #[must_use]
    pub fn picked_text(&self) -> Option<&str> {
        let pick = self.pick.as_deref()?;
        self.options
            .iter()
            .find(|option| option.label == pick)
            .map(|option| option.description.as_str())
    }
}
/// #752 candidate 1: the three facts an outcome-grounded rewrite is shown.
///
/// The rewrite message describes an attempt's SHAPE — the options, the picks, the final state — but
/// never says which step failed, what it said, or what eventually worked. A lesson written from that
/// has to generalise over a trace with no verdict attached, which is how a set fills up with advice
/// that names no trigger.
///
/// Every field is optional, and `None` means the producer did not know it. A run that failed and
/// never recovered has no `fix`, and inventing one would teach the rewrite a recovery that did not
/// happen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttemptEvidence {
    /// The step that failed, worded `step <seq>: picked <label>`.
    pub failing_step: Option<String>,
    /// What the failure said, in the producer's own words.
    pub failure: Option<String>,
    /// The later step that got the run moving again, worded like [`Self::failing_step`].
    pub fix: Option<String>,
}

impl AttemptEvidence {
    /// Build evidence from a run's steps and its progressed marks.
    ///
    /// `progressed` is `(seq, did_it_progress)` for every RESOLVED choice. The failing step is the
    /// **last** step that did not progress, and the fix is the **first** step after it that did —
    /// the recovery, not merely the last thing that happened. A step present in `progressed` but
    /// absent from `choices` still yields a failing step, worded without a pick, because the seq is
    /// the fact and the pick is the detail.
    ///
    /// `None` when neither a failing step nor a failure was recorded, so a caller can attach the
    /// field without first asking whether there is anything to say.
    #[must_use]
    pub fn from_run(
        choices: &[ChoiceLine],
        progressed: &[(u64, bool)],
        failure: Option<String>,
    ) -> Option<Self> {
        let step_text = |seq: u64| {
            choices.iter().find(|line| line.seq == seq).map_or_else(
                || format!("step {seq}"),
                |line| format!("step {seq}: picked {}", line.picked_label_text()),
            )
        };
        let failed_seq = progressed
            .iter()
            .filter(|(_, ok)| !*ok)
            .map(|(seq, _)| *seq)
            .max();
        let fix_seq = failed_seq.and_then(|failed| {
            progressed
                .iter()
                .filter(|(seq, ok)| *ok && *seq > failed)
                .map(|(seq, _)| *seq)
                .min()
        });
        let evidence = Self {
            failing_step: failed_seq.map(step_text),
            failure,
            fix: fix_seq.map(step_text),
        };
        (!evidence.is_empty()).then_some(evidence)
    }

    /// Whether there is anything here worth rendering.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.failing_step.is_none() && self.failure.is_none() && self.fix.is_none()
    }
}

/// Everything the rewrite is shown about one failed attempt (§9.3 input shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteInput {
    /// The task's outcome, and how many steps it took when that is known.
    ///
    /// The tested user message **leads** with the outcome sentence, before the choices, so the
    /// rewrite reads the verdict before the trace that led to it.
    pub outcome: Outcome,
    /// The step count, when the producer counts steps. `None` renders without the count.
    pub steps: Option<u32>,
    /// The last [`REWRITE_CONTEXT_CHOICES`] choices, oldest first.
    pub choices: Vec<ChoiceLine>,
    /// The final state.
    pub final_state: String,
    /// How much work was wasted.
    pub wasted: String,
    /// The lessons that were live going in.
    pub lessons: Vec<Lesson>,
    /// A free-text **track record** rendered after the lessons held, or `None` for nothing.
    ///
    /// Left empty deliberately (review, "one request, not built"): the research follow-up may show
    /// that a code-counted track record (`best so far: 14/20 at 9 steps`) helps the rewrite pick a
    /// lesson set, and that is a code-counted string rather than a lesson. The slot exists so adding
    /// it later is a producer change and not a change to this type or to the message's shape.
    pub track_record: Option<String>,
    /// #752 candidate 1: the run's own verdict on which step failed, why, and what fixed it.
    ///
    /// `None` unless the producer attached one **and** its switch is on, so a default-off run
    /// renders byte for byte what it rendered before.
    pub evidence: Option<AttemptEvidence>,
    /// #752 candidate 2: `(seq, did_it_progress)` for every RESOLVED choice, or `None` when the
    /// producer did not supply it.
    ///
    /// This is the **count fill's** input and it is deliberately separate from [`Self::evidence`],
    /// which keeps only the last failure and the first fix: the fill needs every step's verdict to
    /// total a kind's `taken` / `blocked`. It is not rendered — no layout reads it — so attaching it
    /// changes no byte of the message the writer is shown.
    pub progressed: Option<Vec<(u64, bool)>>,
}

impl RewriteInput {
    /// Take the last [`REWRITE_CONTEXT_CHOICES`] of `choices`, oldest first, and attach the rest.
    ///
    /// The cut keeps the **newest** choices, not the first ones: the fatal choice is often late, and a
    /// window that dropped the end of the attempt would hide exactly what the rewrite exists to find.
    #[must_use]
    pub fn new(
        mut choices: Vec<ChoiceLine>,
        final_state: String,
        outcome: Outcome,
        wasted: String,
        lessons: Vec<Lesson>,
    ) -> Self {
        let excess = choices.len().saturating_sub(REWRITE_CONTEXT_CHOICES);
        if excess > 0 {
            choices.drain(..excess);
        }
        Self {
            outcome,
            steps: None,
            choices,
            final_state,
            wasted,
            lessons,
            track_record: None,
            evidence: None,
            progressed: None,
        }
    }

    /// Attach the run's outcome-grounded evidence (#752 candidate 1).
    ///
    /// A builder rather than a sixth parameter: every existing caller renders exactly what it did
    /// before, and only the producer that actually holds this evidence names it.
    #[must_use]
    pub fn with_evidence(mut self, evidence: Option<AttemptEvidence>) -> Self {
        self.evidence = evidence;
        self
    }

    /// Attach the per-step progress witnesses (#752 candidate 2).
    ///
    /// A builder rather than a sixth constructor parameter, for the same reason
    /// [`Self::with_evidence`] is one: every existing caller builds exactly what it built before,
    /// and only the producer that holds the witness names it.
    #[must_use]
    pub fn with_progressed(mut self, progressed: Option<Vec<(u64, bool)>>) -> Self {
        self.progressed = progressed;
        self
    }
}

/// Why a rewritten set was refused (§9.3).
///
/// A refusal means **nothing is stored**: no generation is numbered and the old set stays live. The
/// tested agent stores nothing when no usable set came back, and that direction is deliberate — a
/// refused reply holds no lessons, so a generation written for it would be an empty set in the
/// store, indistinguishable from a real one but un-triallable. Only an **accepted** set takes a
/// generation number (§6.3, review D3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteRejection {
    /// The reply was not a JSON array of lesson objects.
    Unparseable(String),
    /// More lessons than the domain's `lessons_per_set`.
    TooMany {
        /// How many the reply held.
        found: usize,
        /// The domain's limit.
        limit: usize,
    },
    /// A declared kind that is not in the domain's closed list (M1).
    KindOutsideList(String),
    /// A task-specific identifier, a label or a path (§9.3: "No identifiers, no labels").
    TaskSpecificIdentifier(String),
    /// The reply yielded no usable lesson at all.
    ///
    /// This is its own refusal because it is reachable in a way the others are not: under the tested
    /// leniency every defect is skipped, so a reply can be refused by the repairs leaving nothing
    /// behind. An empty set is not usable, and accepting it would let the ladder stop on nothing.
    NoUsableLessons,
}

impl RewriteRejection {
    /// The wire word for the trace.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unparseable(_) => "unparseable",
            Self::TooMany { .. } => "too-many-lessons",
            Self::KindOutsideList(_) => "kind-outside-list",
            Self::TaskSpecificIdentifier(_) => "task-specific-identifier",
            Self::NoUsableLessons => "no-usable-lessons",
        }
    }
}

/// The result of reading one rewrite reply.
#[derive(Debug, Clone, PartialEq)]
pub enum Rewrite {
    /// A complete new set, ready to be stored as the candidate generation.
    Accepted(Vec<Lesson>),
    /// Refused, with the check that refused it.
    Rejected(RewriteRejection),
}

impl Rewrite {
    /// Whether the reply produced a candidate set.
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted(_))
    }

    /// The refusal, when there was one.
    #[must_use]
    pub fn rejection(&self) -> Option<&RewriteRejection> {
        match self {
            Self::Accepted(_) => None,
            Self::Rejected(reason) => Some(reason),
        }
    }

    /// The set that goes live: the new one when accepted, the **old** one when refused.
    ///
    /// This is the "an unparseable rewrite keeps the old set" rule expressed once, so no caller has to
    /// remember it and no caller can blank the lessons by taking `Accepted`'s payload blindly.
    #[must_use]
    pub fn live_or(self, old: Vec<Lesson>) -> Vec<Lesson> {
        match self {
            Self::Accepted(new) => new,
            Self::Rejected(_) => old,
        }
    }
}

/// Truncate to `max` **characters**, which is the unit the length limits are stated in (cue 200,
/// lesson 300, §9.6). Cutting bytes would split a multi-byte character.
fn capped(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Find the JSON array inside a reply that may be fenced or wrapped in prose.
fn json_array_body(answer: &str) -> Option<&str> {
    let start = answer.find('[')?;
    let end = answer.rfind(']')?;
    if end < start {
        return None;
    }
    answer.get(start..=end)
}

/// The closed-list check for one declared kind (§3.2, M1): `Some` means the kind is not the domain's.
fn kind_outside_list(kind: &str, domain: &DomainSpec) -> bool {
    !domain.knows_kind(kind)
}

/// Whether a lesson's text carries something task-specific, and what was seen.
///
/// The spec forbids identifiers and labels so a lesson generalises to a **different** task of the same
/// kind (§9.3). This is a **heuristic, not a proof**: it refuses the shapes a model actually emits when
/// it copies from the attempt (a backticked name, a path or URL, a `#123` reference, a hex hash, or a
/// long mixed alphanumeric token like a function name). It deliberately does not refuse ordinary words
/// or percentages, because a lesson that says "after a repetition loop" is the good case.
fn task_specific_shape(text: &str) -> Option<String> {
    if text.contains('`') {
        return Some("a backtick-quoted token".to_string());
    }
    if text.contains("://") {
        return Some("a URL".to_string());
    }
    for word in text.split_whitespace() {
        let bytes = word.as_bytes();
        // A path is a token with a separator **and** the shape of one: an absolute or home-relative
        // prefix, or a dotted final segment. `/` alone is not enough — "and/or" and "N/S" are
        // ordinary prose, and refusing them spends a failed task's one rewrite on nothing (review,
        // D2: `contains("/")` refuses ordinary prose).
        let is_path = word.contains('/')
            && (word.starts_with('/')
                || word.starts_with("~/")
                || word.starts_with("./")
                || word.starts_with("../")
                || word
                    .rsplit('/')
                    .next()
                    .is_some_and(|leaf| leaf.contains('.')));
        if is_path {
            return Some(format!("a path `{word}`"));
        }
        let is_reference =
            bytes.len() > 1 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_digit);
        if is_reference {
            return Some(format!("an issue reference `{word}`"));
        }
        let is_hash = bytes.len() >= 8
            && bytes.iter().all(u8::is_ascii_hexdigit)
            && bytes.iter().any(u8::is_ascii_digit);
        if is_hash {
            return Some(format!("a hex hash `{word}`"));
        }
        let is_identifier = bytes.len() >= 12
            && bytes.iter().any(u8::is_ascii_digit)
            && bytes.iter().any(u8::is_ascii_alphabetic);
        if is_identifier {
            return Some(format!("an identifier `{word}`"));
        }
    }
    None
}

/// Read one lesson object out of a rewrite reply.
/// Build one lesson from the rewrite's object, and give it its id.
///
/// **A lesson kept verbatim by a rewrite does NOT keep its id.** Ids are positional —
/// `l{index}` — so a set that carries one lesson forward unchanged from an earlier set still
/// renumbers it if its position moved. That is deliberate: an id here names a *slot in this set*,
/// and the rewrite returns a whole new set rather than a patch against the old one. Nothing durable
/// keys off these ids — the stored generation holds them, but no counter, trial or pointer record
/// does — so renumbering loses nothing today.
///
/// It is recorded here because it is what makes the per-lesson counter record (review carry-over,
/// **not built yet**) a real question rather than a mechanical one: a counter that outlives
/// generations needs an identity that survives a rewrite, and `l{index}` is not one. If that record
/// is ever built, the rewrite has to either match on [`Lesson::text_key`] (the same identity the
/// selection de-dup already uses) or carry a caller-supplied stable id. Neither is done now.
fn lesson_from_rewrite(
    value: &Value,
    index: usize,
    reply_index: usize,
    domain: &DomainSpec,
    strictness: ParseStrictness,
) -> Result<Lesson, RewriteRejection> {
    let lenient = strictness == ParseStrictness::Lenient;
    let object = value.as_object().ok_or_else(|| {
        RewriteRejection::Unparseable(format!("lesson {reply_index} is not a JSON object"))
    })?;
    let cue = object
        .get("when")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let instruction = object
        .get("lesson")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if instruction.is_empty() {
        return Err(RewriteRejection::Unparseable(format!(
            "lesson {reply_index} has no `lesson` text"
        )));
    }
    let mut kinds = [None, None];
    for (slot, key) in kinds.iter_mut().zip(["prefer", "avoid"]) {
        let Some(kind) = object.get(key).and_then(Value::as_str) else {
            continue;
        };
        match resolve_kind(kind, domain, strictness) {
            Ok(Some(kind)) => *slot = Some(kind),
            // A lenient read nulls a kind it cannot resolve and KEEPS the lesson (§9.3, D2): the
            // lesson's text is still usable even when its kind is not the domain's.
            Ok(None) => {}
            Err(reason) => return Err(reason),
        }
    }
    let cue = capped(cue.trim(), 200);
    let instruction = capped(instruction, 300);
    // The task-specific check has no tested counterpart, and it is a **Jack-domain** rule: the
    // leniency omits it so a maze reply is judged by the tested checks alone (§9.3, D2).
    if !lenient {
        for text in [&cue, &instruction] {
            if let Some(shape) = task_specific_shape(text) {
                return Err(RewriteRejection::TaskSpecificIdentifier(format!(
                    "lesson {reply_index} names {shape}"
                )));
            }
        }
    }
    Ok(Lesson {
        id: format!("l{index}"),
        cue,
        instruction,
        prefer: kinds[0].take(),
        avoid: kinds[1].take(),
        stored_rank: u32::try_from(index).unwrap_or(u32::MAX),
    })
}

/// How many characters of a known kind the lenient matcher compares (§9.3, review R2).
///
/// The tested rule is "the reply starts with the first five characters of a known kind". Five is the
/// tested width: long enough to pin a kind apart from its neighbours in the closed list, short enough
/// that a reply carrying a trailing noun (`one-way tile`) still resolves to the kind.
const KIND_PREFIX_CHARS: usize = 5;

/// Resolve one declared kind against the domain's closed list (§9.3, review D2, R2, #776).
///
/// Strict: a kind outside the list refuses the set. Lenient: an exact match (case-insensitive),
/// then the **reply** starts with the first [`KIND_PREFIX_CHARS`] characters of a known kind —
/// returning the domain's own spelling — and otherwise `Ok(None)` so the lesson is kept with a null
/// kind. A prefix that fits more than one kind is ambiguous and also resolves to `Ok(None)`; see
/// [`kind_prefix_collisions`] for why such a list is refused at construction instead of here.
fn resolve_kind(
    kind: &str,
    domain: &DomainSpec,
    strictness: ParseStrictness,
) -> Result<Option<String>, RewriteRejection> {
    if !kind_outside_list(kind, domain) {
        return Ok(Some(kind.to_string()));
    }
    if strictness == ParseStrictness::Strict {
        return Err(RewriteRejection::KindOutsideList(format!(
            "`{kind}` is not one of this domain's kinds"
        )));
    }
    let lowered = kind.trim().to_lowercase();
    // An empty (or whitespace-only) declaration names nothing. Falling through to the prefix match
    // would make it "resolve" to whichever kind the domain happens to list first.
    if lowered.is_empty() {
        return Ok(None);
    }
    // An EXACT match first, before any prefix rule (#776). A reply naming a kind outright is the
    // strongest evidence there is and must never lose to a prefix; two kinds sharing a head would
    // otherwise take it in list order. Case-insensitively, since a cased `RETRY` is the same kind.
    if let Some(exact) = domain
        .kinds
        .iter()
        .find(|known| known.to_lowercase() == lowered)
    {
        return Ok(Some(exact.clone()));
    }
    // Then the tested leniency, which runs ONE way: the REPLY starts with the first five characters
    // of a known kind (`one-way tile` resolves to `one-way`). The direction is not symmetric — a
    // reply that only *starts* with the known kind is the matched case, and a known kind that
    // starts with the reply is NOT a match, because a short reply is a different word. Five is the
    // tested width: long enough to pin a kind, short enough to survive a trailing noun.
    //
    // Where the tested list is built so that first-match-wins is unambiguous this gives the same
    // answer the tested rule gave; it does NOT where two heads collide. `searc…` fits both
    // `search-the-web` and `search-the-code`, and taking whichever is listed first is the #776
    // mis-binding — so a prefix match counts only when it is UNIQUE. An ambiguous one resolves to
    // nothing and the caller keeps the lesson with a null kind rather than binding it to a kind the
    // reply never clearly named. A lenient domain whose kinds collide is refused at construction
    // (`lenient_domains_do_not_share_a_kind_prefix` survives freezing its list unchanged), so this
    // refusal only bites in the gap that check leaves.
    let mut matched = domain.kinds.iter().filter(|known| {
        let head = kind_head(known);
        !head.is_empty() && lowered.starts_with(&head)
    });
    let Some(first) = matched.next() else {
        return Ok(None);
    };
    if let Some(second) = matched.next() {
        jack_provider::debug::log(&format!(
            "kind `{kind}` fits both `{first}` and `{second}` by their first \
             {KIND_PREFIX_CHARS} characters and resolves to neither"
        ));
        return Ok(None);
    }
    // Return the domain's OWN spelling: `knows_kind` is an exact match, so a canonicalisation
    // that returned the reply's spelling would leave `prefer` set to a kind the domain does not
    // agree it has, and eligibility would silently never match.
    Ok(Some(first.clone()))
}

/// The first [`KIND_PREFIX_CHARS`] characters of `kind`, lowercased: what a lenient reply must
/// start with for `kind` to be a candidate.
fn kind_head(kind: &str) -> String {
    kind.to_lowercase()
        .chars()
        .take(KIND_PREFIX_CHARS)
        .collect()
}

/// Pairs of kinds whose lenient heads are equal, so a reply naming one by its opening is ambiguous
/// (#776): `(head, left, right)`.
///
/// The whole point of [`KIND_PREFIX_CHARS`] is that a reply can name a kind by its opening; two
/// kinds sharing an opening break that, because the reply no longer says which. `Strict` uses no
/// prefix at all, so a list is only questionable when the domain is read leniently — which is why
/// the caller states its strictness.
pub(crate) fn kind_prefix_collisions(kinds: &[String]) -> Vec<(String, String, String)> {
    let mut collisions = Vec::new();
    for (index, left) in kinds.iter().enumerate() {
        let head = kind_head(left);
        // An empty kind would otherwise "collide" with everything; skip it rather than pile up
        // false pairs.
        if head.is_empty() {
            continue;
        }
        for right in &kinds[index + 1..] {
            if kind_head(right) == head {
                collisions.push((head.clone(), left.clone(), right.clone()));
            }
        }
    }
    collisions
}

/// Refuse, at construction, a **lenient** domain whose kinds share a [`KIND_PREFIX_CHARS`] head.
///
/// A construction-time refusal rather than a parse-time one because the list is code-owned: a
/// collision is a mistake in the list, not in the model's reply, and failing it when the domain is
/// built is far louder than nulling a kind on every reply that happens to be ambiguous. The
/// ambiguity itself is still handled gracefully ([`resolve_kind`] returns `None`), so the two
/// layers do different jobs: this catches the authoring bug, that keeps a run going if one slips
/// through a list built some other way.
pub(crate) fn assert_lenient_kinds_distinct(kinds: &[&str]) {
    let owned: Vec<String> = kinds.iter().map(|kind| (*kind).to_string()).collect();
    let collisions = kind_prefix_collisions(&owned);
    assert!(
        collisions.is_empty(),
        "a lenient domain's kinds must not share their first {KIND_PREFIX_CHARS} characters: {}",
        collisions
            .iter()
            .map(|(head, left, right)| format!("`{head}` fits both `{left}` and `{right}`"))
            .collect::<Vec<_>>()
            .join("; ")
    );
}

/// How a reply's defects are treated (§9.3, review D2).
///
/// Jack's rule is strict because a set the rewrite could not state cleanly is a **signal** about the
/// call, and silently repairing it would hide that signal. The tested agent repairs instead, and each
/// of its repairs is a shape a real model reply takes. For the maze domain the tested leniency is
/// required, so the choice is a value rather than hardcoded policy — and Jack's value stays
/// [`Self::Strict`].
///
/// **A validation refusal advances the ladder exactly like a parse failure**, under either value: the
/// tested rule is "any reply that yields no usable set advances", which is a statement about the *set*,
/// not about which check refused it. `the_ladder_advances_on_a_validation_refusal_too` pins it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ParseStrictness {
    /// One defect refuses the whole set, so the ladder advances (Jack's domain).
    #[default]
    Strict,
    /// Repair what can be repaired, and skip what cannot (the tested agent, for the maze).
    Lenient,
}

/// Read one rewrite reply into a candidate set, applying every check that may refuse it (§9.3).
///
/// The checks, in the order the reply can fail them: the reply must be a JSON array; it must hold at
/// most the domain's `lessons_per_set` lessons; every declared kind must be in the domain's closed
/// list; and no lesson may carry a task-specific identifier. Any failure returns [`Rewrite::Rejected`],
/// and [`Rewrite::live_or`] then keeps the old set.
///
/// This is [`parse_rewrite_with`] under Jack's strictness; a domain that needs the tested leniency
/// calls that directly.
#[must_use]
pub fn parse_rewrite(domain: &DomainSpec, answer: &str) -> Rewrite {
    parse_rewrite_with(domain, answer, ParseStrictness::Strict)
}

/// Read one rewrite reply, repairing or refusing its defects as `strictness` says (§9.3, review D2).
///
/// Under [`ParseStrictness::Lenient`] the tested repairs apply: the set is truncated to
/// `lessons_per_set` rather than refused; an unknown kind is matched case-insensitively and by
/// prefix before it is nulled and the lesson kept; a non-object item or an item with no `lesson` text
/// is skipped rather than refusing the set; and the task-specific check does not run at all (it has no
/// tested counterpart). A lenient read that yields **no** lessons is still a refusal: an empty set is
/// not a usable one, and returning it as accepted would let the ladder stop on nothing.
#[must_use]
pub fn parse_rewrite_with(
    domain: &DomainSpec,
    answer: &str,
    strictness: ParseStrictness,
) -> Rewrite {
    let lenient = strictness == ParseStrictness::Lenient;
    let Some(body) = json_array_body(answer) else {
        return Rewrite::Rejected(RewriteRejection::Unparseable(
            "the reply held no JSON array".to_string(),
        ));
    };
    let parsed: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(error) => {
            return Rewrite::Rejected(RewriteRejection::Unparseable(format!(
                "the reply was not valid JSON: {error}"
            )))
        }
    };
    let Some(items) = parsed.as_array() else {
        return Rewrite::Rejected(RewriteRejection::Unparseable(
            "the reply was not a JSON array".to_string(),
        ));
    };
    if items.len() > domain.lessons_per_set && !lenient {
        return Rewrite::Rejected(RewriteRejection::TooMany {
            found: items.len(),
            limit: domain.lessons_per_set,
        });
    }
    let mut lessons = Vec::with_capacity(items.len().min(domain.lessons_per_set));
    for (reply_index, item) in items.iter().enumerate() {
        // The tested rule keeps the FIRST `lessons_per_set`, and stops reading at the cap.
        if lenient && lessons.len() >= domain.lessons_per_set {
            break;
        }
        // The id is the lesson's **position in the set**, not its position in the reply: under the
        // leniency a skipped item must not leave a hole, because ids are the positional identity
        // (`l{index}`) the counters key off.
        match lesson_from_rewrite(item, lessons.len(), reply_index, domain, strictness) {
            Ok(lesson) => lessons.push(lesson),
            Err(_) if lenient => continue,
            Err(reason) => return Rewrite::Rejected(reason),
        }
    }
    // An EMPTY set is refused under BOTH strictnesses (review S1). It is not a usable set either
    // way: a generation written for it would be an empty set in the store, indistinguishable from a
    // real one and impossible to trial, and leaving the ladder to stop on nothing would report a
    // successful rewrite that teaches nothing. Under the leniency the repairs can also leave nothing
    // after skipping every item, which lands here for the same reason.
    if lessons.is_empty() {
        return Rewrite::Rejected(RewriteRejection::NoUsableLessons);
    }
    Rewrite::Accepted(lessons)
}

/// The outcome sentence the rewrite reads first: what the attempt ended as, and in how many steps.
///
/// The step count is the half that makes "fewer steps wins inside completed" visible to the rewrite,
/// so it is rendered whenever the producer counted steps (review, small item).
#[must_use]
pub fn outcome_sentence(outcome: Outcome, steps: Option<u32>) -> String {
    match steps {
        Some(steps) => format!(
            "You ended this attempt {} after {steps} steps.",
            outcome_phrase(outcome)
        ),
        None => format!("You ended this attempt {}.", outcome_phrase(outcome)),
    }
}

/// The words for one outcome class, in the phrase the outcome sentence uses.
fn outcome_phrase(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Completed => "successfully",
        Outcome::OutOfBudget => "out of budget",
        Outcome::StalledOut => "stalled out",
        Outcome::StoppedUnproven => "with criteria still unproven",
        Outcome::Stuck => "stuck",
    }
}

/// The `-> result (cost)` tail of one step line, omitting whichever half is absent (S3).
///
/// An absent half is **left out**, not rendered as `unrecorded`: a missing fact and a fact whose
/// value is "unrecorded" are different claims, and printing the word asserts the second. A step with
/// neither renders as no tail at all rather than as an empty ` -> ()`.
fn step_tail(line: &ChoiceLine) -> String {
    let result = line.result.as_deref().map(str::trim);
    let cost = line.cost.as_deref().map(str::trim);
    match (result, cost) {
        (Some(result), Some(cost)) => format!(" -> {result} ({cost})"),
        (Some(result), None) => format!(" -> {result}"),
        (None, Some(cost)) => format!(" ({cost})"),
        (None, None) => String::new(),
    }
}

/// The user message the rewrite call is sent (§9.3).
///
/// The **whole attempt**: every choice with its options, what the lessons said at each one, what was
/// picked and what happened; then the final state, the waste, and the lessons held. The outcome
/// sentence leads, and `domain.prompts.rewrite` is the system half and is not repeated here.
///
/// This is the **default** layout. A domain that recorded a different one says so through
/// [`DomainSpec::rewrite_layout`], which [`rewrite_user_message_for`] honours; call this directly
/// only when the default is what you mean.
#[must_use]
pub fn rewrite_user_message(input: &RewriteInput) -> String {
    let mut out = String::new();
    // The tested message LEADS with the outcome sentence, before the trace (review, small item):
    // the rewrite reads the verdict first and the trace that produced it second.
    out.push_str(&outcome_sentence(input.outcome, input.steps));
    out.push('\n');
    for line in &input.choices {
        // S5: number each step by its OWN journal position, not by its place in this window. The
        // window is a trailing cut, so a position-based number would silently renumber the trace and
        // point a later reader at the wrong journal record.
        //
        // A FORCED step is its own line (§9.3 / A.10, review B3, R3): no decision call happened, and
        // rendering it as an ordinary choice would show the rewrite a decision the agent never made.
        if line.forced_step() {
            // R3: the line carries the TAKEN option's text, which is not `options[0]` — a forced
            // step can have several options on the table when code took a completing one.
            // S4: `picked_label_text` renders the label once, so a code-rendered description does
            // not print its own label a second time.
            let taken = line.picked_label_text();
            let head = if line.options.len() == 1 {
                "only one option"
            } else {
                "forced by code"
            };
            out.push_str(&format!(
                "{}. {head}: {taken}{}\n",
                line.seq,
                step_tail(line)
            ));
            for (lesson_id, raw, stood) in &line.memory {
                let mark = if *stood { "memory" } else { "memory (dropped)" };
                out.push_str(&format!("   {mark} [{lesson_id}]: {raw}\n"));
            }
            continue;
        }
        // Every option's FULL description, not just `label=kind` (review B2): the rewrite is asked
        // to word its `when` clause like the descriptions it is shown, so it must be shown them.
        // S4: the label is printed once — the description's own `<label>:` prefix is stripped, or the
        // line reads as `A [retry]: A: run …`, which looks like two options.
        out.push_str(&format!("{}. options:\n", line.seq));
        for option in &line.options {
            let kind = option.kind.as_deref().unwrap_or("unclassified");
            out.push_str(&format!(
                "   {} [{}]: {}\n",
                option.label,
                kind,
                description_body(&option.label, &option.description)
            ));
        }
        for (lesson_id, raw, stood) in &line.memory {
            let mark = if *stood { "memory" } else { "memory (dropped)" };
            out.push_str(&format!("   {mark} [{lesson_id}]: {raw}\n"));
        }
        // What was picked (with its text), what it produced, and what it cost (review B3).
        // S4: the label is rendered ONCE, by `picked_label_text` — a code-rendered description
        // already opens with its label, so prefixing it again prints `picked A: A: ...`.
        out.push_str(&format!(
            "   picked {}{}\n",
            line.picked_label_text(),
            step_tail(line)
        ));
        // S3: an absent outcome is omitted rather than rendered as the word "unrecorded" — a missing
        // fact and a fact whose value is "unrecorded" are different, and only one of them is true.
        if let Some(outcome) = line.outcome {
            out.push_str(&format!(
                "   outcome of the attempt so far: {}\n",
                outcome.as_str()
            ));
        }
        if !line.state.is_empty() {
            out.push_str(&format!("   state: {}\n", line.state));
        }
    }
    out.push_str(&format!("Final state:\n{}\n", input.final_state.trim()));
    out.push_str(&format!("Work wasted: {}\n", input.wasted.trim()));
    // #752 candidate 1: the outcome-grounded block, when the producer attached one. It sits AFTER
    // the trace and BEFORE the lessons held, because the lesson is written by joining what failed to
    // what fixed it — and to what the agent already believes.
    if let Some(evidence) = &input.evidence {
        out.push_str("Outcome-grounded evidence:\n");
        if let Some(step) = &evidence.failing_step {
            out.push_str(&format!("the step that failed: {step}\n"));
        }
        if let Some(failure) = &evidence.failure {
            out.push_str(&format!("what the failure said: {}\n", failure.trim()));
        }
        // Rendered only when a failing step is known, because "the run never recovered" is a claim
        // about the run and not about this message: with no failing step there is no recovery to
        // speak of, and silence is the honest rendering.
        if evidence.failing_step.is_some() {
            match &evidence.fix {
                Some(fix) => out.push_str(&format!("what got it moving again: {fix}\n")),
                None => {
                    out.push_str("what got it moving again: (nothing - the run never recovered)\n")
                }
            }
        }
        out.push_str(
            "Write each lesson's `when` so it names the trigger of that step, in the words above.\n",
        );
    }
    out.push_str("Lessons held:\n");
    if input.lessons.is_empty() {
        // "(none yet)" rather than "(none)" (review, small item): the tested wording tells the
        // rewrite it is on a FIRST attempt, which is exactly when a whole-set rewrite is expected.
        out.push_str("(none yet)\n");
    }
    for lesson in &input.lessons {
        out.push_str(&format!(
            "- when {}: {}\n",
            lesson.cue.trim(),
            lesson.instruction.trim()
        ));
    }
    // The reserved free-text block, after the lessons held. Nothing writes it yet.
    if let Some(track_record) = &input.track_record {
        out.push_str(&format!("Track record:\n{}\n", track_record.trim()));
    }
    out
}

/// The rewrite **system** prompt for this call: the track-record wording when `input` carries a
/// record, the domain's ordinary rewrite prompt when it does not.
///
/// The swap is keyed on the **input**, not on the domain, which is what keeps the replaced wording a
/// parameter rather than a silent upgrade of every rewrite. For the **tested configuration the
/// driver supplies the record on every rewrite, the first included**: the attempt is added to the
/// record *before* the rewrite decision, so a unit's first rewrite already carries one attempt and
/// gets the new prompt (fixture example A is exactly that rewrite). The no-record arm therefore
/// exists as a *mechanism* guarantee, not as a case the scored run exercised: a caller that has
/// counted nothing yet gets [`DomainPrompts::rewrite`] byte for byte. A domain that declares no
/// `track_record` always gets that prompt — Jack's own domains.
#[must_use]
pub fn rewrite_system_for<'a>(domain: &'a DomainSpec, input: &RewriteInput) -> &'a str {
    match (&input.track_record, &domain.track_record) {
        (Some(_), Some(wording)) => &wording.rewrite_system_with_track,
        _ => &domain.prompts.rewrite,
    }
}

/// The rewrite user message for `domain`'s declared layout ([`DomainSpec::rewrite_layout`]).
///
/// The one place the layout is dispatched, so a domain parameter decides the wording and nothing
/// keys off the domain's `id`.
#[must_use]
pub fn rewrite_user_message_for(domain: &DomainSpec, input: &RewriteInput) -> String {
    match domain.rewrite_layout {
        RewriteLayout::Default => rewrite_user_message(input),
        RewriteLayout::Maze => maze_rewrite_user_message(input),
    }
}

/// The maze's recorded rewrite user message (`prompts.json`, `user_templates.rewrite_user`).
///
/// The layout is the recorded one, not a variation on the default:
///
/// ```text
/// Outcome: <how> after <moves> moves.<waste>
///
/// Your choices in order:
/// <one line per step>
///
/// Final map:
/// <map>
///
/// The memories you held going in:
/// <one line per memory, or (none yet)>
/// ```
///
/// Each step keeps **its own** number (`2.` first when the window starts at the second step), and a
/// forced step is the `only one option:` form. The `your memories said:` line is present only when
/// at least one directive stood.
#[must_use]
pub fn maze_rewrite_user_message(input: &RewriteInput) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Outcome: {} after {} moves.{}",
        maze_outcome_phrase(input.outcome),
        input.steps.unwrap_or(0),
        input.wasted.trim_end()
    ));
    out.push_str("\n\nYour choices in order:\n");
    let lines: Vec<String> = input.choices.iter().map(maze_step_line).collect();
    out.push_str(&lines.join("\n"));
    out.push_str(&format!("\n\nFinal map:\n{}", input.final_state.trim_end()));
    out.push_str("\n\nThe memories you held going in:\n");
    if input.lessons.is_empty() {
        out.push_str("(none yet)");
    }
    let memories: Vec<String> = input
        .lessons
        .iter()
        .map(|lesson| {
            format!(
                "- when {}: {}",
                lesson.cue.trim(),
                lesson.instruction.trim()
            )
        })
        .collect();
    out.push_str(&memories.join("\n"));
    // The reserved free-text block (M5): two newlines and then the text, after the memories. Nothing
    // writes it yet, so this is inert in a real run, but a producer that does fill it must not have
    // its block silently dropped — the default layout prints it too, and the two must agree.
    if let Some(track_record) = &input.track_record {
        out.push_str("\n\n");
        out.push_str(track_record.trim_end());
    }
    out
}

/// One step line in the maze's recorded layout.
///
/// A forced step is `{n}. only one option: …`; a decision is `{n}. options: …` with an optional
/// `   your memories said: …` line and the `picked` line. Every line ends with the moves the step
/// spent — the maze counts moves, so the tail reads `({cost} moves)`.
fn maze_step_line(line: &ChoiceLine) -> String {
    let taken = line.picked_label_text();
    if line.forced_step() {
        return format!(
            "{}. only one option: {}",
            line.seq,
            maze_step_tail(&taken, line)
        );
    }
    let options: Vec<String> = line
        .options
        .iter()
        .map(|option| {
            format!(
                "{}: {}",
                option.label,
                description_body(&option.label, &option.description)
            )
        })
        .collect();
    let mut text = format!("{}. options: {}", line.seq, options.join(" | "));
    // Only the directives that STOOD: a dropped one did not shape this choice, so it is not shown
    // as if it had.
    let stood: Vec<&str> = line
        .memory
        .iter()
        .filter(|(_, _, stood)| *stood)
        .map(|(_, raw, _)| raw.trim())
        .collect();
    if !stood.is_empty() {
        text.push_str(&format!("\n   your memories said: {}", stood.join("; ")));
    }
    text.push_str(&format!("\n   picked {}", maze_step_tail(&taken, line)));
    text
}

/// The `{picked} -> {result} ({moves} moves)` tail of a maze step line.
///
/// `result` and the move count are both omitted when absent, so a producer that does not know one
/// does not print a placeholder the model would read as a fact.
fn maze_step_tail(taken: &str, line: &ChoiceLine) -> String {
    let result = line.result.as_deref().map(str::trim);
    let cost = line.cost.as_deref().map(str::trim);
    let spent = match cost {
        Some(cost) => format!(" ({cost} moves)"),
        None => String::new(),
    };
    match result {
        Some(result) => format!("{taken} -> {result}{spent}"),
        None => format!("{taken}{spent}"),
    }
}

/// The maze's wording for one outcome class (`prompts.json`, `user_templates.rewrite_user.how`).
///
/// The three recorded phrases cover the maze's own three-class rank. [`Outcome::StalledOut`] is
/// Jack's extra tier with **no maze counterpart** — a maze attempt stopped by a harness cap — so its
/// phrase is Jack's own and is marked as such rather than being bent into a recorded one it did not
/// have.
fn maze_outcome_phrase(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Completed => "reached the goal",
        Outcome::OutOfBudget => "did NOT reach the goal (ran out of moves)",
        Outcome::Stuck => "did NOT reach the goal: you ended up stuck with no exit that works",
        Outcome::StalledOut => "did NOT reach the goal (the attempt was stopped short)",
        // Merge condition: the maze had no such ending, so this phrase is Jack's own rather than a
        // recorded one it never had — the same treatment `stalled-out` already gets above.
        Outcome::StoppedUnproven => "did NOT reach the goal (stopped with criteria still unproven)",
    }
}

// ---------------------------------------------------------------------------------------------
// The LEARNING half (#640), part 3: the trial and the adoption (§9.5).
//
// A candidate is tried on the SAME task, and adopted iff `attempt_order` says it is not worse. The
// direction is load-bearing and has drifted in prose once already: **a tie adopts the candidate**
// (`adopted = new_rank >= old_rank`), so the rewritten set goes live unless its trial is strictly
// worse.
// ---------------------------------------------------------------------------------------------

/// One paired trial: the live set's attempt and the candidate's attempt on the same task (§9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrialRun {
    /// The incumbent's attempt, as `(outcome, steps)`.
    ///
    /// **A cold start is trialled too.** With no live generation there is nothing to run the tests
    /// against, but there IS an attempt: the one made holding no lessons. That attempt is the
    /// incumbent here, and the candidate is compared against it exactly as any other candidate is —
    /// so a first set that does **worse** than the lesson-less attempt is not adopted. Treating a
    /// cold start as an automatic adoption would let the very first rewrite install a set that made
    /// the task harder.
    pub incumbent: (Outcome, u32),
    /// The candidate's attempt, or `None` when the task could not be replayed identically (S3), in
    /// which case the candidate is stored but never adopted.
    pub candidate: Option<(Outcome, u32)>,
    /// Whether this trial had **no live generation** to measure against. It changes only the
    /// [`AdoptionReason`] label recorded (`ColdStart` rather than `Better`), never the comparison:
    /// the call is still made, and a worse candidate is still refused.
    pub cold_start: bool,
}

impl TrialRun {
    /// A replayable trial against a live generation: both sets ran the same task.
    #[must_use]
    pub fn paired(incumbent: (Outcome, u32), candidate: (Outcome, u32)) -> Self {
        Self {
            incumbent,
            candidate: Some(candidate),
            cold_start: false,
        }
    }

    /// The **cold start**: this scope had no live set, and `incumbent` is the attempt made holding
    /// no lessons. The candidate is compared against it like any other — a tie adopts the candidate
    /// (the first set goes live on a tie), and only a strictly worse candidate is refused.
    ///
    /// Distinct from [`Self::untrialled`], which means the task could not be replayed at all.
    #[must_use]
    pub fn first(incumbent: (Outcome, u32), candidate: (Outcome, u32)) -> Self {
        Self {
            incumbent,
            candidate: Some(candidate),
            cold_start: true,
        }
    }

    /// A task that cannot be replayed, so the candidate is `rejected-untrialled` (§9.5, S3).
    #[must_use]
    pub fn untrialled(incumbent: (Outcome, u32)) -> Self {
        Self {
            incumbent,
            candidate: None,
            cold_start: false,
        }
    }
}

/// What a tie does, as a **setting** rather than a hardcoded comparison.
///
/// The tested rule is [`Self::Candidate`] — `adopted = new_rank >= old_rank` (§9.5), the rewritten set
/// goes live unless its trial is **strictly** worse — and it is the default. It is a setting because
/// the research track's reference may move it after a follow-up run, and a rule that can only be
/// changed by editing the comparator cannot be A/B'd. Making it a value also means the pinned test
/// asserts the *default's* direction rather than the only direction that exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TieRule {
    /// A tie adopts the **candidate** (§9.5, the tested default).
    #[default]
    Candidate,
    /// A tie keeps the **incumbent**: only a strictly better candidate goes live.
    Incumbent,
    /// A tie adopts the candidate **only on a cold start** — with no live set there is nothing to
    /// keep, so the first set goes live on a tie; once a set is live, a tie keeps it and only a
    /// strictly better candidate goes live (#640).
    ///
    /// The pair the other two cannot express: [`Self::Candidate`] adopts every tie and
    /// [`Self::Incumbent`] refuses every tie, but this one is decided *by whether a live set
    /// exists*. It is a value rather than a new comparator arm so the whole truth table — every
    /// rule × cold-start × better/tie/worse — is pinnable from a table in a test.
    CandidateOnColdStart,
}

impl TieRule {
    /// What an `Equal` trial does under this rule, given **whether the scope had no live set**.
    ///
    /// The one place a tie rule is interpreted, so a test can pin the complete table over
    /// `(rule, cold_start)` without constructing a trial, a budget or a store. `cold_start` is the
    /// only input beyond the rule itself: a strictly better or worse candidate never consults a
    /// rule, because only a tie is a setting.
    #[must_use]
    pub fn adopts_on_tie(self, cold_start: bool) -> bool {
        match self {
            Self::Candidate => true,
            Self::Incumbent => false,
            // With no live set there is no set to keep, so the first set goes live; with one, the
            // admitted set is kept — the cost of re-adopting on every equal trial is exactly the
            // churn this rule exists to stop.
            Self::CandidateOnColdStart => cold_start,
        }
    }
}

/// The domain's budget for adopting generations in one scope, for one training phase (§6.3).
///
/// Both numbers the spec calls domain parameters are here: the **cap on adoptions** (`Adoptions`, the
/// axis the churn was actually on) and the run's kind, which decides whether anything may be written.
/// `end_of_phase_revert` stays on [`DomainSpec`] because it is read once, at the phase boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhaseBudget {
    /// The cap on adopted generations per scope per phase.
    pub adoptions: Adoptions,
    /// How many this scope has already adopted in the current phase.
    pub adopted_so_far: u32,
    /// Whether this run may write.
    pub kind: RunKind,
    /// What an `Equal` trial does. Default [`TieRule::Candidate`] — see that type.
    pub tie_rule: TieRule,
    /// Whether the attempt's **cost** breaks a tie inside an ending, and in which endings (review
    /// point 1a). Default [`CostTieBreak::CompletedOnly`], which is the maze's recorded rule, so no
    /// existing domain changes behaviour.
    pub cost: CostTieBreak,
}

impl PhaseBudget {
    /// An uncapped training budget.
    #[must_use]
    pub fn training() -> Self {
        Self {
            adoptions: Adoptions::Unlimited,
            adopted_so_far: 0,
            kind: RunKind::Training,
            tie_rule: TieRule::Candidate,
            cost: CostTieBreak::CompletedOnly,
        }
    }
}

/// Why a candidate did or did not go live, recorded on the `generation` row (§10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptionReason {
    /// The candidate was strictly better.
    Better,
    /// The scope had **no live set**, so the candidate was measured against the attempt made holding
    /// no lessons rather than against a generation. Distinguishes "went live with no set to beat"
    /// from "beat the incumbent" (review R1: the comparison still runs, only the label differs).
    ColdStart,
    /// The trial was a tie, and **a tie adopts the candidate** (§9.5).
    Tie,
    /// The candidate was strictly worse.
    StrictlyWorse,
    /// The task could not be replayed, so there was no trial (S3).
    Untrialled,
    /// The domain's adoption cap for this phase is spent.
    CapReached,
    /// A scored evaluation run writes nothing.
    NotTraining,
}

impl AdoptionReason {
    /// The wire word for the `generation` row.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Better => "better",
            Self::ColdStart => "cold-start",
            Self::Tie => "tie",
            Self::StrictlyWorse => "strictly-worse",
            Self::Untrialled => "untrialled",
            Self::CapReached => "cap-reached",
            Self::NotTraining => "not-training",
        }
    }
}

/// What to do with a candidate generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdoptionDecision {
    /// Whether the pointer moves to the candidate.
    pub adopted: bool,
    /// Why, for the trace.
    pub reason: AdoptionReason,
}

impl AdoptionDecision {
    /// Whether the candidate is **written** as a generation.
    ///
    /// Always yes, and that is the point: a rejected candidate stays stored and **numbered**, so the
    /// next candidate is `max + 1` and nothing is deleted (§6.3). Adoption moves the pointer; it does
    /// not decide whether the set exists.
    #[must_use]
    pub fn stores_generation(self) -> bool {
        self.reason != AdoptionReason::NotTraining
    }

    /// Whether the live pointer moves — the **single commit point** (§6.3, A.8).
    #[must_use]
    pub fn moves_pointer(self) -> bool {
        self.adopted
    }
}

/// Decide whether a candidate generation goes live (§9.5).
///
/// The order of the tests matters only for the reason recorded: an evaluation run writes nothing, an
/// untrialled candidate is never adopted, a spent cap refuses, and only then does the trial decide.
/// The comparison is [`attempt_order`] **unmodified**, so "a tie adopts the candidate" is the
/// comparator's `Equal` arm rather than a second rule that could disagree with it.
#[must_use]
pub fn consider_adoption(
    trial: TrialRun,
    rank: &[Outcome],
    budget: PhaseBudget,
) -> AdoptionDecision {
    let refuse = |reason| AdoptionDecision {
        adopted: false,
        reason,
    };
    if !budget.kind.may_write() {
        return refuse(AdoptionReason::NotTraining);
    }
    let Some(candidate) = trial.candidate else {
        return refuse(AdoptionReason::Untrialled);
    };
    if let Adoptions::Limited(cap) = budget.adoptions {
        if budget.adopted_so_far >= cap {
            return refuse(AdoptionReason::CapReached);
        }
    }
    // COLD START: there is no live generation, but there IS an attempt to measure against — the one
    // made holding no lessons (`trial.incumbent`). The comparison runs exactly as it does for any
    // other candidate, so a first set that does WORSE than the lesson-less attempt is refused. Only
    // the recorded reason differs, so a reader can tell "went live with nothing to beat" from "beat
    // the previous set".
    let verdict = attempt_order_under(candidate, trial.incumbent, rank, budget.cost);
    let reason = match (verdict, trial.cold_start) {
        (Ordering::Less, _) => AdoptionReason::StrictlyWorse,
        // The tie is the ONE place the setting is read. `attempt_order` stays a pure comparator: it
        // says the two attempts are equal and nothing about which set should be live.
        (Ordering::Equal, _) => AdoptionReason::Tie,
        (Ordering::Greater, true) => AdoptionReason::ColdStart,
        (Ordering::Greater, false) => AdoptionReason::Better,
    };
    AdoptionDecision {
        adopted: match verdict {
            Ordering::Less => false,
            Ordering::Greater => true,
            // The tie is the ONE place a rule is consulted, and it is told whether a live set
            // existed — the input `CandidateOnColdStart` needs and the other two ignore. Passing
            // `trial.cold_start` here rather than deciding above keeps the rule a pure value: the
            // whole truth table is `TieRule::adopts_on_tie(cold_start)`.
            Ordering::Equal => budget.tie_rule.adopts_on_tie(trial.cold_start),
        },
        reason,
    }
}

/// What the adoption writer did, for the caller and the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptionWrite {
    /// The pointer moved to the candidate and the status says `adopted`.
    Adopted,
    /// The pointer **moved** but the status record could not be written, so the store still says
    /// `candidate` for a generation that is live.
    ///
    /// Its own outcome rather than an `Err`, because the two halves have already diverged: the
    /// pointer is the commit point and it moved, so reporting a plain error would invite a caller to
    /// retry the commit and find it `Stale` against its own earlier success. The pointer is live and
    /// the set is usable; only the audit status is behind, and this says so.
    AdoptedUnrecorded,
    /// The candidate was refused by [`consider_adoption`]; it is stored, numbered and `rejected`.
    Rejected,
    /// The candidate was **never trialled** (the task could not be replayed) and is stored as
    /// `rejected-stale`. A `rejected` status would claim a comparison that never happened.
    RejectedUntrialled,
    /// The commit found the pointer already moved (a peer lane won the race). The candidate is
    /// stored, numbered and `rejected-stale`. **No retry**: the peer's set is live, and re-running
    /// this lane's commit would overwrite a decision that was not ours to make.
    RejectedStale,
    /// A scored run writes nothing.
    NotTraining,
}

/// Write the outcome of a trial: the status record and, if adopted, the pointer (§9.5, §6.3).
///
/// **The pointer moves only through [`LessonStorage::commit_pointer`]** and only against the
/// generation this lane's trial measured. `put_pointer` is never called here, and a test asserts
/// that by watching the store rather than by reading this comment. The distinction is the whole
/// point of the commit: `put_pointer` writes unconditionally, so a lane that trialled against
/// generation 2 could silently overwrite a peer's adoption of generation 3. `commit_pointer` takes
/// the expected live generation and refuses with [`StoreError::Stale`] instead.
///
/// A `Stale` outcome is recorded as `rejected-stale` and **not retried**: the peer's pointer is a
/// decision this lane did not make and must not undo. The candidate keeps its number and stays
/// stored, so nothing is lost.
///
/// # Errors
///
/// The store could not be read or written. A stale commit is **not** an error — it is the
/// [`AdoptionWrite::RejectedStale`] outcome, because it is an expected result of racing.
pub fn apply_adoption(
    store: &dyn LessonStorage,
    scope: &LessonScope,
    incumbent_gen: Option<u64>,
    candidate_gen: u64,
    trial: TrialRun,
    decision: AdoptionDecision,
    min_tasks: u64,
) -> Result<AdoptionWrite, StoreError> {
    if !decision.stores_generation() {
        return Ok(AdoptionWrite::NotTraining);
    }
    // An UNTRIALLED candidate is stored as `rejected-stale`, not `rejected`: `rejected` means the
    // trial ran and the incumbent was strictly better, which would be a comparison this candidate
    // never got. There is no paired result to record because there was no pair (§9.5, S3; the
    // `GenerationStatus::RejectedStale` doc already names "the task could not be replayed").
    let Some(candidate) = trial.candidate else {
        store.put_status(scope, candidate_gen, GenerationStatus::RejectedStale, None)?;
        return Ok(AdoptionWrite::RejectedUntrialled);
    };
    let paired = PairedOutcome {
        incumbent_gen,
        // The incumbent attempt is always recorded, including on a cold start: there WAS an attempt
        // (the one made holding no lessons), and it is what the first candidate was measured
        // against. Only its generation number is absent, because no generation existed.
        incumbent: Some(Attempt {
            outcome: trial.incumbent.0,
            steps: trial.incumbent.1,
        }),
        candidate: Attempt {
            outcome: candidate.0,
            steps: candidate.1,
        },
    };
    if !decision.adopted {
        store.put_status(
            scope,
            candidate_gen,
            GenerationStatus::Rejected,
            Some(paired),
        )?;
        return Ok(AdoptionWrite::Rejected);
    }

    // `best` is `best_of`'s answer, computed from the counter records rather than assumed to be the
    // candidate: a generation that has not cleared `min_tasks` is never ranked (§6.3, S3).
    let best = best_generation(store, scope, incumbent_gen, candidate_gen, min_tasks)?;
    let pointer = LessonPointer {
        scope: scope.clone(),
        live: candidate_gen,
        best,
    };
    match store.commit_pointer(&pointer, incumbent_gen) {
        Ok(()) => {
            // The pointer already moved, so a failed status write cannot be reported as an error
            // that invites a retry of the commit: `AdoptedUnrecorded` says the set is live and only
            // the audit status lagged.
            if store
                .put_status(
                    scope,
                    candidate_gen,
                    GenerationStatus::Adopted,
                    Some(paired),
                )
                .is_err()
            {
                return Ok(AdoptionWrite::AdoptedUnrecorded);
            }
            Ok(AdoptionWrite::Adopted)
        }
        Err(StoreError::Stale { .. }) => {
            // The peer moved the pointer. Record the candidate as stale and leave the peer's
            // decision alone — no second commit attempt.
            store.put_status(
                scope,
                candidate_gen,
                GenerationStatus::RejectedStale,
                Some(paired),
            )?;
            Ok(AdoptionWrite::RejectedStale)
        }
        Err(other) => Err(other),
    }
}

/// Which generation `best` should name, read from the stored counters (§6.3, S3).
///
/// [`best_of`] is the rule; this only supplies its inputs. A generation with no trial record reads
/// as all-zero, which is below the minimum sample and so is never ranked above one that has data.
fn best_generation(
    store: &dyn LessonStorage,
    scope: &LessonScope,
    incumbent_gen: Option<u64>,
    candidate_gen: u64,
    min_tasks: u64,
) -> Result<u64, StoreError> {
    // COLD START: there is no incumbent to rank against, so the first candidate is trivially the
    // best — nothing else has ever been live. Ranking needs two sides; with one, the answer is it.
    let Some(incumbent_gen) = incumbent_gen else {
        return Ok(candidate_gen);
    };
    let generations = store.generations(scope)?;
    let with_trial = |gen: u64| -> Result<Option<Generation>, StoreError> {
        let found = generations.iter().find(|g| g.gen == gen).cloned();
        match found {
            Some(mut generation) => {
                generation.trial = store.trial_of(scope, gen)?;
                Ok(Some(generation))
            }
            None => Ok(None),
        }
    };
    let (Some(incumbent), Some(candidate)) =
        (with_trial(incumbent_gen)?, with_trial(candidate_gen)?)
    else {
        // A generation this lane thought it stored is gone; `commit_pointer` would refuse anyway.
        // Name the candidate: it was measured against the incumbent and won.
        return Ok(candidate_gen);
    };
    Ok(best_of(&incumbent, &candidate, min_tasks))
}

/// Whether the end-of-phase revert applies: move the pointer **back to `best`** (§6.3).
///
/// Not automatic in v1 — a set is live because it won its trial, so there is no revert-on-failure — and
/// a revert is a pointer move, which is a write, so a scored run does nothing here either. The rates are
/// `Option<f64>` because a generation below `MIN_TASKS_FOR_COMPARISON` has no rate to compare yet.
#[must_use]
pub fn end_of_phase_revert(
    domain: &DomainSpec,
    kind: RunKind,
    live_rate: Option<f64>,
    best_rate: Option<f64>,
) -> bool {
    if !domain.end_of_phase_revert || !kind.may_write() {
        return false;
    }
    match (live_rate, best_rate) {
        (Some(live), Some(best)) => live < best,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MutexExt;
    use jack_graph::choice::{ChoiceGoal, Relation};
    use jack_provider::{Event, EventStream, ProviderError, Quirks, StopReason};
    use std::sync::Mutex;

    fn option(label: &str, kind: &str, relation: Relation) -> ChoiceOption {
        ChoiceOption {
            label: label.into(),
            kind: Some(kind.into()),
            description: format!("{kind} — after a repetition loop, 41% of budget left"),
            match_text: format!("{kind} after a repetition loop"),
            relation,
            group: (relation == Relation::Alternative).then(|| label.to_string()),
        }
    }

    fn alternative(label: &str, kind: &str) -> ChoiceOption {
        option(label, kind, Relation::Alternative)
    }

    fn part(label: &str, kind: &str) -> ChoiceOption {
        option(label, kind, Relation::Part)
    }

    /// The domain the selection is scoped to: only its query prefix and kinds matter here.
    fn test_domain() -> DomainSpec {
        jack_domain_spec("ladder", &["retry", "narrow", "stop"], "recovery")
    }

    fn lesson(id: &str, prefer: Option<&str>, avoid: Option<&str>) -> Lesson {
        Lesson {
            id: id.into(),
            cue: "choosing between running the check and editing more".into(),
            instruction: "avoid retrying the same call".into(),
            prefer: prefer.map(Into::into),
            avoid: avoid.map(Into::into),
            stored_rank: 0,
        }
    }

    fn proposal(lesson: Lesson, label: &str, verb: DirectiveVerb) -> Proposal {
        let id = lesson.id.clone();
        Proposal {
            lesson,
            directive: Directive {
                label: label.into(),
                verb,
                reason: "it loops".into(),
                raw: format!("{} {label}: it loops", verb.as_str().to_uppercase()),
                lesson_id: id,
            },
        }
    }

    /// The flag is off by default — the load-bearing property (#640 §13).
    #[test]
    fn default_is_off() {
        let settings = ReasoningSettings::default();
        assert!(!settings.is_on(), "the gate must default OFF");
        assert!(!settings.parts, "the PARTS switch must default OFF");
    }

    /// With nothing set the resolver keeps it OFF; a falsy spelling is OFF; only an explicit truthy
    /// value turns it on.
    #[test]
    fn off_env_resolves_off() {
        assert!(
            !ReasoningSettings::from_get(|_| None).is_on(),
            "an unset environment must leave the gate OFF"
        );
        for falsy in ["0", "false", "no", "off", "disabled", ""] {
            let settings = ReasoningSettings::from_get(|key| {
                (key == ENV_REASONING_AGENT).then(|| falsy.to_string())
            });
            assert!(!settings.is_on(), "{falsy:?} must resolve OFF");
        }
        let on = ReasoningSettings::from_get(|key| {
            (key == ENV_REASONING_AGENT).then(|| "1".to_string())
        });
        assert!(on.is_on(), "an explicit truthy value turns it on");
    }

    /// The PARTS switch is independent, so arming it cannot silently arm the main gate (§11.1).
    #[test]
    fn parts_switch_is_independent() {
        let settings = ReasoningSettings::from_get(|key| {
            (key == ENV_REASONING_AGENT_PARTS).then(|| "1".to_string())
        });
        assert!(!settings.is_on(), "PARTS alone must not arm the agent");
        assert!(settings.parts);
    }

    /// The two call ceilings are overridable per run, and the override is what the choice actually
    /// carries — the resolver setting a field nothing reads would pass a shape test while leaving
    /// the first experiment unreproducible (note 36649 on #640).
    #[test]
    fn call_ceilings_are_overridable_and_reach_the_choice() {
        // Unset: the tested defaults.
        let defaults = ReasoningSettings::from_get(|_| None);
        assert_eq!(defaults.decision_ms, JACK_DECISION_TIMEOUT_MS);
        assert_eq!(defaults.directive_ms, JACK_DIRECTIVE_TIMEOUT_MS);

        // The raised decision default must clear the latency measured against the container
        // endpoint (565–600 ms), or the next experiment aborts every call exactly as the first did.
        // Written as a branch rather than `assert!`: the comparison is between constants, and
        // `clippy::assertions_on_constants` is right that the assert macro is the wrong tool for a
        // compile-time fact — the failure this guards against is a later edit, which arrives as a
        // build that must not pass silently.
        if JACK_DECISION_TIMEOUT_MS <= 600 {
            panic!(
                "the decision ceiling must exceed the measured 565-600 ms container latency, \
                 got {JACK_DECISION_TIMEOUT_MS} ms"
            );
        }

        // Both set: both honoured. The gate is on because the producer hands back `None` when it is
        // off — that byte-identity guarantee is a different test's property, not this one's.
        let overridden = ReasoningSettings::from_get(|key| match key {
            ENV_REASONING_AGENT => Some("1".to_string()),
            ENV_REASONING_DECISION_MS => Some("2500".to_string()),
            ENV_REASONING_DIRECTIVE_MS => Some("900".to_string()),
            _ => None,
        });
        assert_eq!(overridden.decision_ms, 2_500);
        assert_eq!(overridden.directive_ms, 900);

        // And the bounds a choice is built from carry them rather than the constants.
        let choice = recovery_choice(&a_recovery_state(), overridden)
            .expect("an armed gate with a failed call produces a choice");
        match choice.domain.bounds.latency {
            LatencyBound::Budget {
                directive_ms,
                decision_ms,
                ..
            } => {
                assert_eq!(
                    directive_ms, 900,
                    "the directive ceiling must be the overridden one"
                );
                assert_eq!(
                    decision_ms, 2_500,
                    "the decision ceiling must be the overridden one"
                );
            }
            LatencyBound::None => panic!("the Jack recovery domain always declares a budget"),
        }
    }

    /// A ceiling that cannot be read as a positive count leaves the tested default in place.
    ///
    /// `0` is the case that matters: a zero ceiling aborts every call at once, which is the exact
    /// failure the knob exists to fix, so an operator writing `0` must not get one.
    #[test]
    fn unreadable_ceilings_keep_the_default() {
        for value in ["0", "", "  ", "-5", "soon", "1.5", "1500ms"] {
            let settings = ReasoningSettings::from_get(|key| match key {
                ENV_REASONING_DECISION_MS | ENV_REASONING_DIRECTIVE_MS => Some(value.to_string()),
                _ => None,
            });
            assert_eq!(
                settings.decision_ms, JACK_DECISION_TIMEOUT_MS,
                "{value:?} must leave the decision ceiling at the tested default"
            );
            assert_eq!(
                settings.directive_ms, JACK_DIRECTIVE_TIMEOUT_MS,
                "{value:?} must leave the directive ceiling at the tested default"
            );
        }
    }

    /// A raised ceiling must not make every choice overrun: the whole-choice budget is the sum of
    /// the two ceilings or the tested budget, whichever is larger (M6 headroom).
    #[test]
    fn raised_ceilings_widen_the_choice_budget() {
        let bounds = jack_bounds_with(2_000, 3_000);
        match bounds.latency {
            LatencyBound::Budget { choice_ms, .. } => assert_eq!(
                choice_ms, 5_000,
                "a budget below the sum of the ceilings would abort every choice by construction"
            ),
            LatencyBound::None => panic!("jack_bounds always declares a budget"),
        }
        // The tested pair still gets the tested budget: no regression for the default run.
        match jack_bounds().latency {
            LatencyBound::Budget {
                choice_ms,
                directive_ms,
                decision_ms,
            } => {
                assert_eq!(directive_ms, JACK_DIRECTIVE_TIMEOUT_MS);
                assert_eq!(decision_ms, JACK_DECISION_TIMEOUT_MS);
                assert_eq!(choice_ms, JACK_CHOICE_BUDGET_MS);
            }
            LatencyBound::None => panic!("jack_bounds always declares a budget"),
        }
    }

    /// The measured latency and the ceiling verdict are journaled, not only computed.
    ///
    /// The first experiment's runs were undiagnosable: every call was aborted on the ceiling and the
    /// record said only that the parser had fallen back. These two fields are the fix, so their
    /// round trip through the journal is the property that matters.
    #[test]
    fn decision_latency_and_ceiling_are_journaled() {
        let record = ChoiceRecord {
            seq: 4,
            ts: 10,
            domain: "recovery".to_string(),
            goal_id: "goal".to_string(),
            generation: Option::None,
            options: Vec::new(),
            completing: Option::None,
            prefilter: Prefilter::default(),
            matched: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Some("A".to_string()),
            source: Option::None,
            fell_back: true,
            decision_failed: true,
            abstained: false,
            abstain_reason: Option::None,
            calls: Calls::default(),
            prompt_tokens: 0,
            output_tokens: 0,
            decision_ms_actual: Some(612),
            decision_hit_ceiling: true,
            inert_reason: Option::None,
        };
        let parsed = ChoiceRecord::from_value(&record.to_value()).expect("round trip");
        assert_eq!(
            parsed.decision_ms_actual,
            Some(612),
            "a harness must be able to read the latency it was aborted at"
        );
        assert!(
            parsed.decision_hit_ceiling,
            "the ceiling verdict must survive the journal, or the arm stays undiagnosable"
        );

        // A record written before the fields existed reads as "not measured", never as 0 ms.
        // Both keys are removed: an older writer had neither, and leaving the ceiling verdict in
        // place would test a hybrid no writer ever produced.
        let mut value = record.to_value();
        {
            let object = value
                .as_object_mut()
                .expect("the record renders as an object");
            object.remove("decision_ms_actual");
            object.remove("decision_hit_ceiling");
        }
        let older = ChoiceRecord::from_value(&value).expect("an older record still replays");
        assert_eq!(
            older.decision_ms_actual, None,
            "an unmeasured latency must not read as an instant call"
        );
        assert!(
            !older.decision_hit_ceiling,
            "a record with no ceiling verdict must not claim one"
        );
    }

    /// Acceptance 1 (v2): PREFER and AVOID on the same option — AVOID wins, in code.
    #[test]
    fn avoid_beats_prefer_on_the_same_option() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        let proposals = vec![
            proposal(
                lesson("l-prefer", Some("retry"), None),
                "A",
                DirectiveVerb::Prefer,
            ),
            proposal(
                lesson("l-avoid", None, Some("retry")),
                "A",
                DirectiveVerb::Avoid,
            ),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(
            verdict.removed.iter().any(|r| r.label == "A"),
            "the avoided option must be removed"
        );
        // Item A: the AVOID that removed A STAYS in the verdict — the rewrite must see it as
        // "your memories said: AVOID A". Only the DECISION call's shown list drops it.
        assert!(
            verdict
                .directives
                .iter()
                .any(|d| d.label == "A" && d.verb == DirectiveVerb::Avoid),
            "the AVOID that removed the option is kept for the rewrite"
        );
        assert!(
            !shown(&verdict).iter().any(|d| d.label == "A"),
            "the decision call is not shown an option that is no longer on the table"
        );
        assert!(
            verdict
                .dropped
                .iter()
                .any(|d| d.check == DropCheck::NamesRemovedOption && d.directive.label == "A"),
            "the PREFER naming the removed option is dropped with its check"
        );
    }

    /// Acceptance 3 (v4): a directive naming an option of a kind other than the lesson's declared
    /// kind is dropped — the check that stops a goal lesson removing a safe exit.
    #[test]
    fn kind_mismatch_is_dropped() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let proposals = vec![proposal(
            lesson("l", None, Some("stop")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.removed.is_empty());
        assert_eq!(verdict.dropped.len(), 1);
        assert_eq!(verdict.dropped[0].check, DropCheck::KindMismatch);
    }

    /// #641: an option carrying **no** kind abstains under its own check, not under `KindMismatch`.
    ///
    /// The shape here is the one the old code got wrong: `option.kind (None) != Some(declared)` is
    /// true, so before #641 this fell through the mismatch comparison and reported `KindMismatch` —
    /// the same word a genuine disagreement gets. Both lessons below declare a real kind, so the
    /// ONLY reason either is dropped is the unkinded option.
    #[test]
    fn an_unkinded_option_is_dropped_under_its_own_check() {
        let mut unkinded = alternative("A", "retry");
        unkinded.kind = None;
        let options = vec![unkinded, alternative("B", "narrow")];
        let proposals = vec![
            proposal(lesson("l", None, Some("retry")), "A", DirectiveVerb::Avoid),
            proposal(lesson("m", Some("retry"), None), "A", DirectiveVerb::Prefer),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.removed.is_empty(), "nothing may be removed");
        assert!(verdict.directives.is_empty(), "nothing may stand");
        assert_eq!(verdict.dropped.len(), 2);
        assert!(
            verdict
                .dropped
                .iter()
                .all(|d| d.check == DropCheck::OptionKindUnassigned),
            "got {:?}",
            verdict.dropped.iter().map(|d| d.check).collect::<Vec<_>>()
        );
        // And the reason is distinguishable from a real mismatch on the SAME table: `B` is
        // `narrow`, so a lesson declaring `retry` against `B` is a genuine `KindMismatch`.
        let mismatched = adjudicate(
            &options,
            &[proposal(
                lesson("n", None, Some("retry")),
                "B",
                DirectiveVerb::Avoid,
            )],
            None,
        );
        assert_eq!(mismatched.dropped[0].check, DropCheck::KindMismatch);
    }

    /// A kinded option beside an unkinded one is judged on its own kind: the abstention is per
    /// OPTION, not a blanket effect on the table.
    #[test]
    fn an_unkinded_option_does_not_disable_its_kinded_siblings() {
        let mut unkinded = alternative("A", "retry");
        unkinded.kind = None;
        let options = vec![unkinded, alternative("B", "retry")];
        let proposals = vec![proposal(
            lesson("l", None, Some("retry")),
            "B",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.dropped.is_empty());
        assert_eq!(verdict.removed.len(), 1);
        assert_eq!(verdict.removed[0].label, "B");
    }

    /// Acceptance 4 (v5a): an AVOID from a lesson with a prefer-kind stands only if an option of
    /// that preferred kind is actually on offer.
    #[test]
    fn avoid_needs_its_preferred_kind_on_offer() {
        let proposals = vec![proposal(
            lesson("l", Some("narrow"), Some("retry")),
            "A",
            DirectiveVerb::Avoid,
        )];

        let without = vec![alternative("A", "retry"), alternative("B", "stop")];
        let verdict = adjudicate(&without, &proposals, None);
        assert!(
            verdict.removed.is_empty(),
            "without the preferred kind, no removal"
        );
        assert_eq!(verdict.dropped[0].check, DropCheck::PreferredKindAbsent);

        let with = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        let verdict = adjudicate(&with, &proposals, None);
        assert!(verdict.removed.iter().any(|r| r.label == "A"));
    }

    /// Item B: the option of the preferred kind must be a **different** option — the avoided option
    /// cannot vouch for itself. A lesson whose prefer and avoid kinds are the same keeps its AVOID
    /// alive on the strength of the very option it is avoiding, which is the failure v5a meant to
    /// stop.
    #[test]
    fn the_avoided_option_cannot_satisfy_its_own_prefer_kind() {
        // One lesson: prefer `retry`, avoid `retry`. The only retry option is the one being avoided.
        let proposals = vec![proposal(
            lesson("l", Some("retry"), Some("retry")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "stop"),
            alternative("C", "narrow"),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(
            verdict.removed.is_empty(),
            "a self-referential prefer kind must not license its own AVOID"
        );
        assert_eq!(
            verdict.dropped[0].check,
            DropCheck::PreferredKindAbsent,
            "dropped for the same reason as a wholly absent preferred kind"
        );
    }

    /// Acceptance 5: the last option is never removed.
    #[test]
    fn last_option_is_never_removed() {
        let options = vec![alternative("A", "retry")];
        let proposals = vec![proposal(
            lesson("l", None, Some("retry")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        // A single option is a forced step, so nothing is adjudicated at all.
        assert!(verdict.removed.is_empty(), "the only option must survive");
        assert_eq!(verdict.source, Some(PickSource::Code(CodePick::OnlyOption)));

        // With two options the rule itself is what keeps the last one: the AVOID removes A, and B
        // is then the last option, which a second AVOID may not take.
        let two = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let both = vec![
            proposal(
                lesson("l-1", None, Some("retry")),
                "A",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-2", None, Some("narrow")),
                "B",
                DirectiveVerb::Avoid,
            ),
        ];
        let verdict = adjudicate(&two, &both, None);
        // Both are avoided, so the every-avoided rule removes none at all.
        assert!(verdict.removed.is_empty());
    }

    /// §4: among PARTS nothing is removed — the mandatory-work invariant survives intact.
    #[test]
    fn parts_are_never_removed() {
        let options = vec![part("A", "edit"), part("B", "check")];
        let proposals = vec![proposal(
            lesson("l", None, Some("edit")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(
            verdict.removed.is_empty(),
            "a PART is ranked later, never removed"
        );
    }

    /// §7.3.3 (A.2): the maze experiment's agent refuses both directions, and v1 must not copy that
    /// behaviour for a lesson declaring no kind — a lesson declaring no kind may issue neither a
    /// PREFER nor an AVOID.
    #[test]
    fn undeclared_kind_issues_nothing() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let proposals = vec![
            proposal(lesson("l", None, None), "A", DirectiveVerb::Prefer),
            proposal(lesson("l", None, None), "B", DirectiveVerb::Avoid),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.directives.is_empty());
        assert_eq!(verdict.dropped.len(), 2);
        assert!(verdict
            .dropped
            .iter()
            .all(|d| d.check == DropCheck::NoKindDeclared));
    }

    /// A PREFER from a lesson that only declared `avoid` is an unchecked prefer, and is dropped.
    #[test]
    fn prefer_without_a_declared_prefer_kind_is_dropped() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let proposals = vec![proposal(
            lesson("l", None, Some("stop")),
            "A",
            DirectiveVerb::Prefer,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.directives.is_empty());
        assert_eq!(verdict.dropped[0].check, DropCheck::NoKindDeclared);
    }

    /// §7.4.1 / A.1: a code-proved completion is taken with no model call, and is exempt from AVOID.
    #[test]
    fn proved_completion_is_taken_by_code_and_is_exempt_from_avoid() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "goal"),
        ];
        let proposals = vec![proposal(
            lesson("l", None, Some("goal")),
            "C",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, Some("C"));
        assert!(
            verdict.removed.is_empty(),
            "a code-proved completion is exempt from AVOID"
        );
        assert_eq!(
            verdict.pick,
            Some("C".to_string()),
            "code takes the proved completion"
        );
        assert_eq!(verdict.source, Some(PickSource::Code(CodePick::Completed)));
    }

    /// A.5: one option left after removals is taken with no decision call.
    #[test]
    fn one_option_left_is_taken_by_code() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let proposals = vec![proposal(
            lesson("l", None, Some("retry")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert_eq!(verdict.removed.len(), 1);
        assert_eq!(verdict.pick, Some("B".to_string()));
        assert_eq!(
            verdict.source,
            Some(PickSource::Code(CodePick::LastRemaining))
        );
    }

    /// A.2 + §9.3 / A.10: a single option is no choice — the agent is not consulted, yet the step
    /// is still a journal record, sourced `only-option`, spending **zero** calls.
    #[test]
    fn forced_single_option_is_a_zero_call_record() {
        let options = vec![alternative("A", "retry")];
        assert!(!consults(&options, None));
        assert!(consults(
            &[alternative("A", "retry"), alternative("B", "stop")],
            None
        ));
        // Item C: a code-proved completion is taken before any recall or model call.
        let with_completion = [alternative("A", "retry"), alternative("B", "goal")];
        assert!(
            !consults(&with_completion, Some("B")),
            "a proved completion spends no call"
        );
        assert!(
            consults(&with_completion, Some("Z")),
            "a completing label that is not on the table does not suppress the consult"
        );

        let record = forced(&options).expect("a single option is a forced step");
        assert_eq!(record.pick, Some("A".to_string()));
        assert_eq!(record.source, Some(PickSource::Code(CodePick::OnlyOption)));
        assert!(record.removed.is_empty());
        assert!(record.directives.is_empty());
        // No call was made, so no directive could be issued or dropped.
        assert!(record.dropped.is_empty());

        // `adjudicate` refuses to invent rules for it: the same forced record comes back, even
        // though a proposal would have avoided the only option.
        let proposals = vec![proposal(
            lesson("l", None, Some("retry")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert_eq!(verdict.source, Some(PickSource::Code(CodePick::OnlyOption)));
        assert!(verdict.removed.is_empty());

        assert!(forced(&[]).is_none(), "no options is not a forced step");
    }

    /// The review's carry-over from !1650: when **every** option is avoided, none is removed — a
    /// set of confident beliefs may not empty the table the decision call is about to pick from.
    #[test]
    fn every_option_avoided_removes_none() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        let proposals = vec![
            proposal(
                lesson("l-a", None, Some("retry")),
                "A",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-b", None, Some("narrow")),
                "B",
                DirectiveVerb::Avoid,
            ),
            proposal(lesson("l-c", None, Some("stop")), "C", DirectiveVerb::Avoid),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(
            verdict.removed.is_empty(),
            "avoiding everything removes nothing: {:?}",
            verdict.removed
        );
        // Nothing was removed, so the AVOIDs ARE shown (§7.4.3) — they are the only signal left.
        assert_eq!(verdict.directives.len(), 3);
        assert_eq!(
            verdict.pick, None,
            "the decision call still has a choice to make"
        );
    }

    /// A.4: a PREFER naming an option a standing AVOID removed is dropped with its check. The AVOID
    /// that removed it does **not** drop — it stood and took effect (item A) — so it stays in the
    /// verdict for the rewrite while [`shown`] withholds it from the decision call.
    #[test]
    fn after_removal_prefers_drop_and_avoids_leave_the_shown_list() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
            alternative("D", "edit"),
        ];
        let proposals = vec![
            proposal(
                lesson("l-avoid-a", None, Some("retry")),
                "A",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-prefer-a", Some("retry"), None),
                "A",
                DirectiveVerb::Prefer,
            ),
            proposal(
                lesson("l-prefer-b", Some("narrow"), None),
                "B",
                DirectiveVerb::Prefer,
            ),
            proposal(
                lesson("l-avoid-c", None, Some("stop")),
                "C",
                DirectiveVerb::Avoid,
            ),
        ];
        let verdict = adjudicate(&options, &proposals, None);

        // Each AVOID removes its alternative sibling, because others remain each time.
        assert_eq!(
            verdict.removed.len(),
            2,
            "the two avoided options are removed: {:?}",
            verdict.removed
        );
        assert!(verdict.removed.iter().any(|r| r.label == "A"));
        assert!(verdict.removed.iter().any(|r| r.label == "C"));
        // §10.1: the removal event names the lesson that caused it, not just the label.
        assert!(verdict
            .removed
            .iter()
            .any(|r| r.label == "A" && r.lesson_id == "l-avoid-a"));

        // A's PREFER is dropped WITH its check — it named an option the removals already took.
        assert_eq!(
            verdict
                .dropped
                .iter()
                .filter(|d| d.check == DropCheck::NamesRemovedOption)
                .count(),
            1,
            "the PREFER naming A is dropped: {:?}",
            verdict.dropped
        );

        // Item A: the two AVOIDs that removed options stay in `directives` — the rewrite must see
        // them — so the verdict holds three. What the DECISION CALL sees is `shown`, and that is
        // just the PREFER for a surviving option.
        assert_eq!(
            verdict.directives.len(),
            3,
            "the verdict keeps the AVOIDs that took effect: {:?}",
            verdict.directives
        );
        let shown = shown(&verdict);
        assert_eq!(
            shown.len(),
            1,
            "only the PREFER for a surviving option is shown to the decision call"
        );
        assert_eq!(shown[0].label, "B");
        assert_eq!(shown[0].verb, DirectiveVerb::Prefer);
        // Two options survive (B and D), so the decision call still happens.
        assert_eq!(verdict.pick, None);
    }

    /// The other half of A.4: AVOIDs ARE shown when nothing was removed (here, a PART), because
    /// then they are the only signal the decision call gets.
    #[test]
    fn avoids_are_shown_when_nothing_was_removed() {
        let options = vec![part("A", "edit"), part("B", "check")];
        let proposals = vec![proposal(
            lesson("l", None, Some("edit")),
            "A",
            DirectiveVerb::Avoid,
        )];
        let verdict = adjudicate(&options, &proposals, None);
        assert!(verdict.removed.is_empty());
        assert_eq!(verdict.directives.len(), 1);
        assert_eq!(verdict.directives[0].verb, DirectiveVerb::Avoid);
    }

    /// The two halves of "labels are never re-lettered" (item 3 of the #640 prompt).
    ///
    /// Removing an option leaves the others under **their original letters**: `B` and `D` stay `B`
    /// and `D`, never `A` and `B`. This matters because the labels are the wire between three
    /// messages — the directive call named the option, the decision call answers with its letter, and
    /// the journal pairs the answer back by it. Compacting the survivors would silently re-point all
    /// three at different options.
    ///
    /// And with nothing removed the labels are all still there, unchanged.
    #[test]
    fn remaining_labels_keep_their_original_letters() {
        let all = ["A", "B", "C", "D"];
        let choice = Choice {
            domain: maze_domain_spec(),
            goal: ChoiceGoal {
                id: "maze-1".to_string(),
                summary: "A.?\n..G".to_string(),
            },
            known: Vec::new(),
            options: all
                .iter()
                .map(|label| maze_option(label, "unexplored", "leading into an unexplored cell"))
                .collect(),
            completing: None,
        };

        // Nothing removed: every label, in the order offered.
        let untouched = adjudicate(&choice.options, &[], None);
        assert_eq!(
            remaining_labels(&choice, &untouched),
            all.iter().map(|l| (*l).to_string()).collect::<Vec<_>>(),
            "with nothing removed every label survives in place"
        );
        assert_eq!(shown(&untouched).len(), 0, "and there is nothing to show");

        // A and C removed: B and D survive, under their OWN letters.
        let proposals = vec![
            proposal(
                lesson("l-a", None, Some("unexplored")),
                "A",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-c", None, Some("unexplored")),
                "C",
                DirectiveVerb::Avoid,
            ),
        ];
        let verdict = adjudicate(&choice.options, &proposals, None);
        assert_eq!(
            verdict.removed.len(),
            2,
            "the two avoided options are removed: {:?}",
            verdict.removed
        );
        assert_eq!(
            remaining_labels(&choice, &verdict),
            vec!["B".to_string(), "D".to_string()],
            "the survivors keep B and D; they are not compacted to A and B"
        );
    }

    /// Review M3: a three-option maze frame. `AVOID B` stands and removes `B`, so the decision call
    /// is offered `A` and `C` **under their own letters** — never re-lettered to `A` and `B` — and
    /// is shown no AVOID line (the option it spoke about is gone). A `PREFER B` is dropped with its
    /// check, because `B` is no longer on the table.
    #[test]
    fn a_maze_frame_after_a_removal_lists_the_survivors_by_their_own_letters() {
        let choice = Choice {
            domain: maze_domain_spec(),
            goal: ChoiceGoal {
                id: "maze-1".to_string(),
                summary: "A.?\n..G".to_string(),
            },
            known: Vec::new(),
            options: vec![
                maze_option("A", "unexplored", "leading into an unexplored cell"),
                maze_option("B", "one-way", "leading onto a one-way tile"),
                maze_option("C", "beacon", "leading onto a beacon tile"),
            ],
            completing: None,
        };
        let proposals = vec![
            proposal(
                lesson("l-avoid", None, Some("one-way")),
                "B",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-prefer", Some("one-way"), None),
                "B",
                DirectiveVerb::Prefer,
            ),
        ];
        let verdict = adjudicate(&choice.options, &proposals, None);

        assert!(
            verdict.removed.iter().any(|r| r.label == "B"),
            "the avoided alternative is removed: {:?}",
            verdict.removed
        );

        // The decision call's frame: A and C, in order, with no B and no re-lettering.
        let remaining = remaining_labels(&choice, &verdict);
        assert_eq!(remaining, vec!["A".to_string(), "C".to_string()]);
        let shown = shown(&verdict);
        assert!(
            !shown.iter().any(|d| d.verb == DirectiveVerb::Avoid),
            "no AVOID line names an option that is no longer on the table"
        );
        let frame = decision_user_text(&choice, &remaining, &shown);
        assert!(
            frame.contains("\nOptions:\nA: "),
            "the survivors lead the list under their own letters; got:\n{frame}"
        );
        assert!(
            frame.contains("C: "),
            "the frame lists C under its original letter; got:\n{frame}"
        );
        assert!(
            !frame.contains("\nB: "),
            "the removed option is not offered; got:\n{frame}"
        );
        assert!(
            !frame.contains("AVOID B"),
            "the AVOID that took B is not re-stated: it is no longer actionable; got:\n{frame}"
        );

        // And the PREFER that named the removed B is dropped with its check.
        assert!(
            verdict
                .dropped
                .iter()
                .any(|d| d.check == DropCheck::NamesRemovedOption && d.directive.label == "B"),
            "the PREFER naming the removed option is dropped: {:?}",
            verdict.dropped
        );
    }

    /// Review M3, other half: when **every** option is avoided, nothing is removed and every AVOID
    /// is still shown. A set of confident beliefs must not empty the table (§4 / §7.4.2).
    #[test]
    fn a_maze_frame_with_every_option_avoided_removes_nothing_and_shows_all() {
        let choice = Choice {
            domain: maze_domain_spec(),
            goal: ChoiceGoal {
                id: "maze-1".to_string(),
                summary: "A.?\n..G".to_string(),
            },
            known: Vec::new(),
            options: vec![
                maze_option("A", "unexplored", "leading into an unexplored cell"),
                maze_option("B", "one-way", "leading onto a one-way tile"),
            ],
            completing: None,
        };
        let proposals = vec![
            proposal(
                lesson("l-a", None, Some("unexplored")),
                "A",
                DirectiveVerb::Avoid,
            ),
            proposal(
                lesson("l-b", None, Some("one-way")),
                "B",
                DirectiveVerb::Avoid,
            ),
        ];
        let verdict = adjudicate(&choice.options, &proposals, None);

        assert!(
            verdict.removed.is_empty(),
            "an agent that avoids everything has said nothing useful: nothing is removed"
        );
        assert_eq!(
            remaining_labels(&choice, &verdict),
            vec!["A".to_string(), "B".to_string()],
            "both options remain on the table"
        );
        assert_eq!(
            shown(&verdict).len(),
            2,
            "both AVOIDs are shown: here they are the only signal the call gets"
        );
    }

    /// Review M2: the DIRECTIVE and DECISION user messages are rendered from the fixture's own
    /// `examples.*.values` and must equal its recorded `rendered_user` byte for byte.
    ///
    /// In these two frames an option line carries its **label** (`A: exit E …`), unlike the rewrite
    /// message's `your memories said:` lines. Both frames share one shape with the code: options
    /// with their label and description, then the memory or the directives block, then the closing
    /// cue.
    #[test]
    fn the_directive_and_decision_user_messages_reproduce_the_recorded_messages() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/maze-prompts.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable ({error})", path.display()));
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let domain = maze_domain_spec();

        // --- DIRECTIVE: one option pair and one lesson, both spelled in the fixture's values.
        let directive_values = &pinned["examples"]["directive"]["values"];
        let directive_options: Vec<ChoiceOption> = directive_values["options_block"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let (label, description) = line
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("an option line with no `: `: {line}"));
                // `directive_user_text` renders label + description only, so the kind is immaterial
                // to this frame; it is set to a domain kind so the choice would still validate.
                maze_option(label, "unexplored", description)
            })
            .collect();
        let directive_choice = Choice {
            domain: domain.clone(),
            goal: ChoiceGoal {
                id: "maze-1".to_string(),
                summary: String::new(),
            },
            known: Vec::new(),
            options: directive_options,
            completing: None,
        };
        // The memory block is `When: …` / `Do: …`; the lesson is that pair.
        let memory = directive_values["memory_block"]
            .as_str()
            .unwrap_or_default();
        let when = memory
            .lines()
            .find_map(|l| l.strip_prefix("When: "))
            .unwrap_or_default();
        let task = memory
            .lines()
            .find_map(|l| l.strip_prefix("Do: "))
            .unwrap_or_default();
        let directive_lesson = Lesson {
            id: "L1".to_string(),
            cue: when.to_string(),
            instruction: task.to_string(),
            prefer: None,
            avoid: Some("one-way".to_string()),
            stored_rank: 1,
        };
        assert_eq!(
            directive_user_text(&directive_choice, &directive_lesson),
            pinned["examples"]["directive"]["rendered_user"]
                .as_str()
                .unwrap_or_default(),
            "the directive user message drifted from prompts.json"
        );

        // --- DECISION: the recorded map, the live options, one standing PREFER.
        let decision_values = &pinned["examples"]["decision"]["values"];
        let live: Vec<ChoiceOption> = decision_values["live_options_block"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let (label, description) = line
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("an option line with no `: `: {line}"));
                maze_option(label, "unexplored", description)
            })
            .collect();
        let decision_choice = Choice {
            domain,
            goal: ChoiceGoal {
                id: "maze-2".to_string(),
                summary: decision_values["map"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            },
            known: Vec::new(),
            options: live,
            completing: None,
        };
        let remaining: Vec<String> = decision_choice
            .options
            .iter()
            .map(|o| o.label.clone())
            .collect();
        // `- PREFER A: unexplored exits safer than one-way tiles` — the raw first line, minus the
        // `- ` the frame adds.
        let raw_line = decision_values["directives_block"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("- ")
            .trim_end();
        let standing = [Directive {
            label: "A".to_string(),
            verb: DirectiveVerb::Prefer,
            reason: "unexplored exits safer than one-way tiles".to_string(),
            raw: raw_line.to_string(),
            lesson_id: "L1".to_string(),
        }];
        let standing_refs: Vec<&Directive> = standing.iter().collect();
        assert_eq!(
            decision_user_text(&decision_choice, &remaining, &standing_refs),
            pinned["examples"]["decision"]["rendered_user"]
                .as_str()
                .unwrap_or_default(),
            "the decision user message drifted from prompts.json"
        );
    }

    /// Acceptance 2 (v3): matching is per option, so the lesson about the dangerous option is never
    /// crowded out by lessons about easier ones.
    #[test]
    fn matching_is_per_option_so_the_dangerous_lesson_survives() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        let mut lessons = Vec::new();
        for i in 0..3u32 {
            lessons.push(Lesson {
                id: format!("narrow-{i}"),
                cue: "narrow the approach".into(),
                instruction: "prefer narrowing".into(),
                prefer: Some("narrow".into()),
                avoid: None,
                stored_rank: i,
            });
        }
        lessons.push(Lesson {
            id: "retry-danger".into(),
            cue: "retry loops forever".into(),
            instruction: "avoid retry".into(),
            prefer: None,
            avoid: Some("retry".into()),
            stored_rank: 3,
        });
        let selected = select(&test_domain(), &options, &lessons, &TokenOverlap).unwrap();
        assert!(
            selected.iter().any(|s| s.lesson_id == "retry-danger"),
            "the dangerous option's lesson must survive the cut: {selected:?}"
        );
        assert!(selected.len() <= LESSONS_PER_CHOICE);
    }

    /// A.3: a lesson whose declared kinds are not on the table is not matched at all, and the
    /// pre-filter leaving nothing means **no** directive call.
    #[test]
    fn kind_prefilter_is_zero_cost_when_nothing_matches() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let lessons = vec![lesson("l", Some("goal"), Some("unexplored"))];
        assert!(
            select(&test_domain(), &options, &lessons, &TokenOverlap)
                .unwrap()
                .is_empty(),
            "a lesson from another domain's kinds matches nothing"
        );
        assert_eq!(directive_calls(0), 0, "no matched lesson means no call");
        let verdict = prefilter(&options, &lessons);
        assert!(!verdict.passed, "nothing eligible means no directive call");
        assert_eq!(verdict.survivors, 0);
    }

    /// A similarity that reads a fixed table, so a selection test pins the **rule** and not the
    /// token metric. Keyed by a marker in the query (which option) and the lesson's cue prefix.
    struct Table(Vec<(String, String, f32)>);

    impl Table {
        fn new(rows: &[(&str, &str, f32)]) -> Self {
            Self(
                rows.iter()
                    .map(|(marker, cue, score)| ((*marker).to_string(), (*cue).to_string(), *score))
                    .collect(),
            )
        }
    }

    impl Similarity for Table {
        fn rank(&self, query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
            Ok(lessons
                .iter()
                .enumerate()
                .map(|(index, lesson)| {
                    let record = lesson.record_text();
                    let score = self
                        .0
                        .iter()
                        .find(|(marker, cue, _)| {
                            query.contains(marker.as_str()) && record.starts_with(cue.as_str())
                        })
                        .map_or(0.0, |(_, _, score)| *score);
                    (index, score)
                })
                .collect())
        }
    }

    fn scored_lesson(id: &str, cue: &str, avoid: &str, rank: u32) -> Lesson {
        Lesson {
            id: id.into(),
            cue: cue.into(),
            instruction: format!("avoid {avoid}"),
            prefer: None,
            avoid: Some(avoid.into()),
            stored_rank: rank,
        }
    }

    /// [`scored_lesson`], but with an instruction **distinct per lesson**.
    ///
    /// `scored_lesson` derives the instruction from the avoid-kind alone, so two lessons that avoid
    /// the same kind share an instruction — and the de-duplication key is the instruction text
    /// (item J). A fixture that means "two separate lessons" therefore has to say two separate
    /// things, or [`select`] correctly collapses them into one and the test measures the wrong set.
    /// The cue goes in parentheses so the advice still reads as advice.
    fn scored_lesson_distinct(id: &str, cue: &str, avoid: &str, rank: u32) -> Lesson {
        Lesson {
            instruction: format!("avoid {avoid} ({cue})"),
            ..scored_lesson(id, cue, avoid, rank)
        }
    }

    /// Item I (BLOCKER): the per-option quota is spent **before** de-duplication. Option B's top two
    /// include a lesson A already took; that seen lesson still counts against B's two, so B adds ONE
    /// lesson and stops — it must not walk down its ranking hunting for a second new one.
    ///
    /// The distinction is invisible in a count that does not fix the ranking, which is why the
    /// similarity is a table here rather than the token metric.
    #[test]
    fn a_seen_lesson_spends_the_option_quota() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let lessons = vec![
            scored_lesson_distinct("l0", "retry one", "retry", 0),
            scored_lesson_distinct("l1", "retry two", "retry", 1),
            scored_lesson_distinct("l2", "narrow one", "narrow", 2),
            scored_lesson_distinct("l3", "narrow two", "narrow", 3),
        ];
        let table = Table::new(&[
            ("retry", "retry one", 1.0),
            ("retry", "retry two", 0.9),
            ("retry", "narrow one", 0.1),
            ("retry", "narrow two", 0.05),
            // For B, `l0` is genuinely in the top two — the seen lesson is not an edge case.
            ("narrow", "narrow one", 1.0),
            ("narrow", "retry one", 0.9),
            ("narrow", "narrow two", 0.2),
            ("narrow", "retry two", 0.1),
        ]);
        let selected = select(&test_domain(), &options, &lessons, &table).unwrap();
        let ids: Vec<_> = selected.iter().map(|s| s.lesson_id.as_str()).collect();
        assert_eq!(
            ids,
            ["l0", "l1", "l2"],
            "B's top two are l2 and the seen l0, so B adds only l2 — not l3 as well"
        );
    }

    /// Item J: the de-duplication key is the **instruction alone** — what the scored run keyed on —
    /// not the whole record and not the cue. Two lessons giving the same advice collapsed even when
    /// their `when` cues were worded differently and their declared kinds differ.
    #[test]
    fn dedup_key_is_the_instruction_not_the_cue_or_the_kinds() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let lessons = vec![
            Lesson {
                id: "same-advice-avoid".into(),
                cue: "after a repetition loop".into(),
                instruction: "avoid retrying the same call".into(),
                prefer: None,
                avoid: Some("retry".into()),
                stored_rank: 0,
            },
            Lesson {
                id: "same-advice-prefer".into(),
                // A DIFFERENT cue on purpose: the key is the instruction, so a reworded `when`
                // must not keep the same advice alive as a second, separate lesson.
                cue: "when the same call keeps looping".into(),
                instruction: "avoid retrying the same call".into(),
                prefer: Some("narrow".into()),
                avoid: None,
                stored_rank: 1,
            },
        ];
        let selected = select(&test_domain(), &options, &lessons, &Table::new(&[])).unwrap();
        assert_eq!(
            selected.len(),
            1,
            "the same lesson text is one lesson even when the declared kinds differ: {selected:?}"
        );
        assert_eq!(
            selected[0].lesson_id, "same-advice-avoid",
            "every score ties, so the stored rank decides and the first occurrence is kept"
        );
    }

    /// Item K: the query is the domain's prefix **plus** the option's match text, space included —
    /// not the match text alone.
    #[test]
    fn the_query_is_the_domain_prefix_plus_the_match_text() {
        struct Recorder(std::cell::RefCell<Vec<String>>);
        impl Similarity for Recorder {
            fn rank(&self, query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
                self.0.borrow_mut().push(query.to_string());
                Ok(lessons.iter().enumerate().map(|(i, _)| (i, 0.0)).collect())
            }
        }
        let recorder = Recorder(std::cell::RefCell::new(Vec::new()));
        let options = vec![alternative("A", "retry")];
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let _ = select(&test_domain(), &options, &lessons, &recorder);
        let seen = recorder.0.borrow();
        assert_eq!(
            seen.first().map(String::as_str),
            Some("an option leads retry after a repetition loop"),
            "the prefix and the match text are joined with the prefix's own trailing space"
        );
    }

    /// The cut never exceeds four distinct lessons: each option takes its top two, and the third
    /// option's pair is never reached.
    #[test]
    fn selection_dedups_and_cuts_to_four() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        let lessons: Vec<Lesson> = (0..6u32)
            .map(|i| scored_lesson_distinct(&format!("l{i}"), &format!("cue{i}"), "retry", i))
            .collect();
        // Each option's own top two are a distinct pair, so four distinct lessons fill the cut and
        // the third option is never consulted.
        let table = Table::new(&[
            ("retry", "cue0", 1.0),
            ("retry", "cue1", 0.9),
            ("narrow", "cue2", 1.0),
            ("narrow", "cue3", 0.9),
            ("stop", "cue4", 1.0),
            ("stop", "cue5", 0.9),
        ]);
        let selected = select(&test_domain(), &options, &lessons, &table).unwrap();
        assert_eq!(selected.len(), LESSONS_PER_CHOICE, "cut to four");
        let mut ids: Vec<_> = selected.iter().map(|s| s.lesson_id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), LESSONS_PER_CHOICE, "no lesson appears twice");
        assert_eq!(
            ids,
            ["l0", "l1", "l2", "l3"],
            "each option spends its two before the cut"
        );
    }

    /// The similarity is behind a trait, so the tested embedding metric drops in without touching
    /// the selection rule. A stub implementation proves the seam is real, not decorative.
    #[test]
    fn similarity_is_behind_a_trait() {
        struct AlwaysZero;
        impl Similarity for AlwaysZero {
            fn rank(&self, _query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
                Ok(lessons.iter().enumerate().map(|(i, _)| (i, 0.0)).collect())
            }
        }
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let lessons = vec![lesson("l", None, Some("retry"))];
        // Every score equal, so the deterministic tie-break decides — the rule still works with an
        // arbitrary metric.
        let selected = select(&test_domain(), &options, &lessons, &AlwaysZero).unwrap();
        assert!(!selected.is_empty(), "the metric scores, it does not gate");
        assert_eq!(selected[0].similarity, 0.0);
    }

    /// Item L: a failed ranking is an **abstention with its reason**, not an empty selection. An
    /// empty selection reads in the A/B as "no lesson matched", which is a different fact.
    #[test]
    fn a_failed_ranking_abstains_with_its_reason() {
        struct Down;
        impl Similarity for Down {
            fn rank(&self, _query: &str, _lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
                Err("embedding call timed out".into())
            }
        }
        let options = vec![alternative("A", "retry")];
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let failed = select(&test_domain(), &options, &lessons, &Down);
        assert_eq!(
            failed,
            Err("embedding call timed out".to_string()),
            "the failure is carried out, not flattened to an empty match"
        );
        // And the abstain value the caller builds from it names the same reason.
        let verdict = abstain(&failed.unwrap_err());
        assert!(verdict.abstained);
        assert_eq!(
            verdict.abstain_reason.as_deref(),
            Some("embedding call timed out")
        );
        assert_eq!(verdict.pick, None, "an abstention decides nothing");
    }

    /// A ranking that is not a ranking — a duplicated index — must be refused, not silently
    /// de-duplicated. Dropping the second pair would shrink an option's candidate list with no
    /// trace, which reads as "fewer lessons matched" when the truth is "the ranking was malformed".
    #[test]
    fn a_duplicated_index_is_refused_not_dropped() {
        struct Duplicates;
        impl Similarity for Duplicates {
            fn rank(&self, _query: &str, _lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
                Ok(vec![(0, 1.0), (0, 0.5)])
            }
        }
        let options = vec![alternative("A", "retry")];
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let refused = select(&test_domain(), &options, &lessons, &Duplicates);
        assert!(
            refused.is_err(),
            "a duplicated index is not a ranking: {refused:?}"
        );
        // And the reason names the duplication, so the abstain trace says what was wrong.
        let reason = refused.unwrap_err();
        assert!(
            reason.contains("more than once"),
            "the reason must say what was malformed: {reason}"
        );
    }

    /// An index outside `lessons` is refused for the same reason: the pair cannot be resolved to a
    /// lesson, so silently skipping it would look like a lesson that did not match.
    #[test]
    fn an_out_of_range_index_is_refused() {
        struct OutOfRange;
        impl Similarity for OutOfRange {
            fn rank(&self, _query: &str, _lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
                Ok(vec![(0, 1.0), (7, 0.9)])
            }
        }
        let options = vec![alternative("A", "retry")];
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let refused = select(&test_domain(), &options, &lessons, &OutOfRange);
        assert!(
            refused.is_err(),
            "index 7 does not exist among one lesson: {refused:?}"
        );
    }

    /// A non-finite score (a NaN from a zero vector, or an infinity) is refused: it cannot be sorted
    /// against the others, and `partial_cmp` would silently order it as equal to everything.
    #[test]
    fn a_non_finite_score_is_refused() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            struct NonFinite(f32);
            impl Similarity for NonFinite {
                fn rank(
                    &self,
                    _query: &str,
                    lessons: &[Lesson],
                ) -> Result<Vec<(usize, f32)>, String> {
                    Ok(lessons
                        .iter()
                        .enumerate()
                        .map(|(i, _)| (i, self.0))
                        .collect())
                }
            }
            let options = vec![alternative("A", "retry")];
            let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
            let refused = select(&test_domain(), &options, &lessons, &NonFinite(bad));
            assert!(
                refused.is_err(),
                "{bad} is not a score the selector can order: {refused:?}"
            );
        }
    }

    /// Item D: the directive list follows **selection** order, not completion order. The calls run
    /// concurrently, so the provider answers them in an arbitrary order; the directive list must not.
    #[test]
    fn proposals_follow_selection_order_not_completion_order() {
        let lessons = vec![
            scored_lesson("first", "retry one", "retry", 0),
            scored_lesson("second", "narrow one", "narrow", 1),
        ];
        let selected = vec![
            MatchedLesson {
                lesson_id: "first".into(),
                similarity: 1.0,
                stored_rank: 0,
            },
            MatchedLesson {
                lesson_id: "second".into(),
                similarity: 0.9,
                stored_rank: 1,
            },
        ];
        // The provider answered the SECOND lesson first — the completion order is the reverse.
        let answers = vec![
            (
                "second".to_string(),
                ParsedDirective::Instruction {
                    verb: DirectiveVerb::Avoid,
                    label: "B".into(),
                    reason: "it loops".into(),
                    raw: "AVOID B: it loops".into(),
                },
            ),
            (
                "first".to_string(),
                ParsedDirective::Instruction {
                    verb: DirectiveVerb::Prefer,
                    label: "A".into(),
                    reason: "it is cheap".into(),
                    raw: "PREFER A: it is cheap".into(),
                },
            ),
        ];
        let (proposals, unanswered) = proposals_in_selection_order(&lessons, &selected, &answers)
            .expect("one answer per lesson is a valid join");
        let ids: Vec<_> = proposals.iter().map(|p| p.lesson.id.as_str()).collect();
        assert_eq!(
            ids,
            ["first", "second"],
            "selection order wins over the order the calls finished in"
        );
        assert_eq!(proposals[0].directive.label, "A");
        // The join is by lesson id, so the body comes from the live set.
        assert_eq!(proposals[1].lesson.instruction, "avoid narrow");
        assert!(
            unanswered.is_empty(),
            "every selected lesson was answered: {unanswered:?}"
        );
    }

    /// A lesson the provider answered "not relevant" for issues no proposal — the call was spent, and
    /// the caller counts it, but it adds nothing to the directive list. Crucially it is **not**
    /// unanswered: the provider answered.
    #[test]
    fn a_not_relevant_answer_contributes_no_proposal() {
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let selected = vec![MatchedLesson {
            lesson_id: "l".into(),
            similarity: 1.0,
            stored_rank: 0,
        }];
        let answers = vec![("l".to_string(), ParsedDirective::NotRelevant)];
        let (proposals, unanswered) = proposals_in_selection_order(&lessons, &selected, &answers)
            .expect("one answer per lesson is a valid join");
        assert!(proposals.is_empty());
        assert!(
            unanswered.is_empty(),
            "`not relevant` was an answer; it must not be counted as a missing call"
        );
    }

    /// A selected lesson with no answer at all is a **failed or dropped call**, and it is reported
    /// separately from `not relevant` so the directive-call counter cannot overstate what the
    /// provider served.
    #[test]
    fn a_selected_lesson_with_no_answer_is_reported_apart_from_not_relevant() {
        let lessons = vec![
            scored_lesson("asked", "retry one", "retry", 0),
            scored_lesson("dropped", "narrow one", "narrow", 1),
        ];
        let selected = vec![
            MatchedLesson {
                lesson_id: "asked".into(),
                similarity: 1.0,
                stored_rank: 0,
            },
            MatchedLesson {
                lesson_id: "dropped".into(),
                similarity: 0.9,
                stored_rank: 1,
            },
        ];
        // Only the first was answered — and with `not relevant`. The second never answered.
        let answers = vec![("asked".to_string(), ParsedDirective::NotRelevant)];
        let (proposals, unanswered) = proposals_in_selection_order(&lessons, &selected, &answers)
            .expect("duplicate ids are the only error");
        assert!(proposals.is_empty());
        assert_eq!(
            unanswered,
            ["dropped"],
            "the unanswered lesson is named, and the `not relevant` one is not"
        );
    }

    /// Two answers for one lesson cannot be joined deterministically, so they are refused rather
    /// than resolved by keeping the first — which would discard an answer the provider gave.
    #[test]
    fn two_answers_for_one_lesson_are_refused() {
        let lessons = vec![scored_lesson("l", "retry one", "retry", 0)];
        let selected = vec![MatchedLesson {
            lesson_id: "l".into(),
            similarity: 1.0,
            stored_rank: 0,
        }];
        let answers = vec![
            (
                "l".to_string(),
                ParsedDirective::Instruction {
                    verb: DirectiveVerb::Prefer,
                    label: "A".into(),
                    reason: "it is cheap".into(),
                    raw: "PREFER A: it is cheap".into(),
                },
            ),
            ("l".to_string(), ParsedDirective::NotRelevant),
        ];
        let refused = proposals_in_selection_order(&lessons, &selected, &answers);
        assert!(
            refused.is_err(),
            "two answers for one lesson must be an error, not a silent first-wins: {refused:?}"
        );
    }

    /// Item N: outcomes rank by **class**, and by fewer steps **only inside `completed`**. A cheaper
    /// `stuck` run did not do better than a dearer one — it gave up sooner — so it must not win.
    #[test]
    fn the_outcome_rank_breaks_ties_on_cost() {
        let spec = jack_domain_spec("ladder", &["retry"], "recovery");
        let rank = &spec.outcome_rank;
        // Class beats cost: a completed run is better than a cheaper stuck one.
        assert_eq!(
            attempt_order((Outcome::Completed, 30), (Outcome::Stuck, 2), rank),
            Ordering::Greater
        );
        // Within the same class, fewer steps is better.
        assert_eq!(
            attempt_order((Outcome::Completed, 8), (Outcome::Completed, 20), rank),
            Ordering::Greater,
            "the cheaper completed attempt is the better one"
        );
        assert_eq!(
            attempt_order((Outcome::Completed, 20), (Outcome::Completed, 8), rank),
            Ordering::Less,
            "the dearer completed attempt is worse and is not adopted"
        );
        assert_eq!(
            attempt_order((Outcome::Completed, 12), (Outcome::Completed, 12), rank),
            Ordering::Equal,
            "equal outcome and equal cost is a tie — and a tie adopts the candidate (§9.5)"
        );
        // The cost rule does NOT reach the other classes: two stuck runs are a tie whatever their
        // step counts, and a tie adopts the **candidate** — the rewritten set goes live unless its
        // trial is strictly worse. Making the cheaper one "better" would adopt
        // a set because it failed sooner (§9.5 ranks `completed (fewer steps better) > out of
        // budget > stuck` — the parenthesised rule belongs to `completed` alone).
        assert_eq!(
            attempt_order((Outcome::Stuck, 40), (Outcome::Stuck, 55), rank),
            Ordering::Equal,
            "steps do not rank one stuck run above another"
        );
        assert_eq!(
            attempt_order((Outcome::OutOfBudget, 40), (Outcome::OutOfBudget, 55), rank),
            Ordering::Equal,
            "steps do not rank one out-of-budget run above another"
        );
        // The same holds for a Jack-only tier, where the absence of a cost rule is equally load
        // bearing: a stalled-out run is a wall, not a better or worse attempt.
        assert_eq!(
            attempt_order((Outcome::StalledOut, 12), (Outcome::StalledOut, 90), rank),
            Ordering::Equal,
            "steps do not rank one stalled-out run above another"
        );
        // An outcome the domain forgot to rank is treated as WORST, not best.
        assert_eq!(
            attempt_order(
                (Outcome::StalledOut, 1),
                (Outcome::Stuck, 99),
                &[Outcome::Stuck]
            ),
            Ordering::Less,
            "an unranked outcome must never win by being absent"
        );
    }

    /// A.6: the directive parser takes the first line only, and anything not starting PREFER/AVOID
    /// is "not relevant".
    #[test]
    fn directive_parser_takes_the_first_line_only() {
        assert_eq!(
            parse_directive("PREFER B: narrowing avoids the loop\nAVOID A: extra chatter"),
            ParsedDirective::Instruction {
                verb: DirectiveVerb::Prefer,
                label: "B".into(),
                reason: "narrowing avoids the loop".into(),
                raw: "PREFER B: narrowing avoids the loop".into(),
            }
        );
        assert_eq!(
            parse_directive("not relevant"),
            ParsedDirective::NotRelevant
        );
        assert_eq!(parse_directive(""), ParsedDirective::NotRelevant);
        assert_eq!(
            parse_directive("Sure! Here is the instruction: AVOID A"),
            ParsedDirective::NotRelevant,
            "a preamble means the first line is not an instruction"
        );
    }

    /// #721 phase 2: THE SIX SPEC CASES for the kind-name fallback, verbatim from the note.
    ///
    /// Five are mappings and one is the refusal; every one is asserted against the option list the
    /// producer would actually offer, so the test cannot pass by matching a name this code invented.
    #[test]
    fn a_named_directive_maps_to_its_label_when_the_switch_is_on() {
        let options = vec![
            option("A", "retry", Relation::Part),
            option("B", "read-the-docs", Relation::Part),
            option("C", "run-it", Relation::Part),
            option("D", "search-the-web", Relation::Alternative),
            option("E", "search-the-code", Relation::Alternative),
        ];
        // 1. the measured failure, plain.
        assert_eq!(
            map_named_directive("PREFER read-the-docs: x", &options),
            Some(ParsedDirective::Instruction {
                verb: DirectiveVerb::Prefer,
                label: "B".into(),
                reason: "x".into(),
                raw: "PREFER B: x".into(),
            }),
            "the option's kind name must resolve to its label"
        );
        // 2. the same rule on AVOID.
        assert_eq!(
            map_named_directive("AVOID search-the-web: no", &options),
            Some(ParsedDirective::Instruction {
                verb: DirectiveVerb::Avoid,
                label: "D".into(),
                reason: "no".into(),
                raw: "AVOID D: no".into(),
            })
        );
        // 3. the surrounding decoration a model wraps names in is stripped.
        assert_eq!(
            map_named_directive("PREFER <run-it>: x", &options).map(|parsed| parsed_label(&parsed)),
            Some("C".to_string())
        );
        // 4. the case is folded, so a capitalised name still matches.
        assert_eq!(
            map_named_directive("PREFER Read-The-Docs: x", &options)
                .map(|parsed| parsed_label(&parsed)),
            Some("B".to_string())
        );
        // 5. NO PREFIX MATCHING: "search" names neither of the two search kinds, and guessing one
        // would turn an ambiguous reply into a confident wrong pick.
        assert_eq!(
            map_named_directive("PREFER search: vague", &options),
            None,
            "a prefix must never resolve to one of search-the-code / search-the-web"
        );
        // 6. a letter is already the normal form, so the fallback leaves it alone. It cannot be
        // reached for this reply (the letter parse accepted it), and if it were asked it declines
        // rather than inventing a kind-to-label mapping for a letter.
        assert_eq!(
            map_named_directive("PREFER B: ok", &options),
            None,
            "the fallback only ever translates a NAME; a letter is not a kind"
        );
    }

    /// #721 phase 2: the fallback is refused wherever the spec says it must be, so that turning the
    /// switch on can never turn an unusable reply into a guess.
    ///
    /// Each arm is a distinct way to be ambiguous or malformed, kept separate so a future change
    /// that breaks exactly one of them is named by the failing assertion.
    #[test]
    fn a_named_directive_that_does_not_resolve_stays_malformed() {
        let options = vec![
            option("A", "retry", Relation::Part),
            option("B", "read-the-docs", Relation::Part),
        ];
        // Two offered options carrying the SAME kind: a tie is not broken, it is refused.
        let duplicated = vec![
            option("A", "retry", Relation::Part),
            option("B", "retry", Relation::Alternative),
        ];
        assert_eq!(
            map_named_directive("PREFER retry: x", &duplicated),
            None,
            "two exact matches is an ambiguous reply, not a tie to break"
        );
        // A name that matches no offered kind resolves to nothing.
        assert_eq!(
            map_named_directive("PREFER search-the-web: x", &options),
            None
        );
        // An option code could not assign a kind to is invisible, so it can never be matched.
        let kindless = vec![ChoiceOption {
            kind: None,
            ..option("A", "retry", Relation::Part)
        }];
        assert_eq!(map_named_directive("PREFER retry: x", &kindless), None);
        // Rule 3: the head must be exactly two parts — verb plus ONE name.
        assert_eq!(
            map_named_directive("PREFER read-the-docs extra: x", &options),
            None,
            "a three-part head is not a name"
        );
        // No verb at all is not an attempt, so it is not the fallback's business.
        assert_eq!(
            map_named_directive("I do not think this lesson applies here", &options),
            None
        );
        assert_eq!(map_named_directive("", &options), None);
    }

    /// #721 phase 2: the decoration stripping is exactly the set the spec names, and an empty name
    /// is not a name.
    #[test]
    fn a_named_directive_strips_only_the_surrounding_decoration() {
        let options = vec![option("B", "read-the-docs", Relation::Part)];
        for raw in [
            "PREFER <read-the-docs>: x",
            "PREFER *read-the-docs*: x",
            "PREFER `read-the-docs`: x",
            "PREFER 'read-the-docs': x",
            "PREFER \"read-the-docs\": x",
        ] {
            assert_eq!(
                map_named_directive(raw, &options).map(|parsed| parsed_label(&parsed)),
                Some("B".to_string()),
                "decoration around the name must be stripped: {raw}"
            );
        }
        // A colon-less head is still a name, with an empty reason: the measured failure wrote both.
        assert_eq!(
            map_named_directive("PREFER Read-The-Docs", &options),
            Some(ParsedDirective::Instruction {
                verb: DirectiveVerb::Prefer,
                label: "B".into(),
                reason: String::new(),
                raw: "PREFER B:".into(),
            })
        );
        // Stripping everything leaves no name to match.
        assert_eq!(map_named_directive("PREFER <>: x", &options), None);
    }

    /// Read the label a parsed directive carries, so a mapping assertion names the label rather than
    /// re-asserting the whole `raw` rewrite in every arm.
    fn parsed_label(parsed: &ParsedDirective) -> String {
        match parsed {
            ParsedDirective::Instruction { label, .. } => label.clone(),
            other => panic!("expected an instruction, got {other:?}"),
        }
    }

    /// #721: a reply that OPENS with a verb and then fails is `Malformed`, never `NotRelevant`.
    ///
    /// The three shapes below are the ones a name-answering model actually produced. The point of
    /// the test is the BOUNDARY, not the shapes: a reply that never names a verb is still a decline,
    /// and a reply that names one and then breaks is a directive attempt that failed. Behaviourally
    /// the two are identical — neither issues a proposal, neither is `unanswered` — so the only
    /// thing this pins is that the MEASUREMENT can tell them apart.
    #[test]
    fn a_directive_attempt_without_a_usable_label_is_malformed() {
        // The measured failure: the option's NAME where the grammar wants its letter.
        assert_eq!(
            parse_directive("PREFER retry-once: retry once before changing approach"),
            ParsedDirective::Malformed {
                raw: "PREFER retry-once: retry once before changing approach".into(),
            },
            "a multi-character label is an attempt that failed, not a decline"
        );
        // A verb line with no colon at all is a truncated instruction.
        assert_eq!(
            parse_directive("AVOID A"),
            ParsedDirective::Malformed {
                raw: "AVOID A".into(),
            }
        );
        // A non-alphabetic single character is not a label either.
        assert_eq!(
            parse_directive("PREFER 1: nonsense"),
            ParsedDirective::Malformed {
                raw: "PREFER 1: nonsense".into(),
            }
        );
        // The BOUNDARY: prose that never opens with a verb is still a decline, and the variant must
        // not swallow it — otherwise "the lesson had nothing to say" would become "the parser
        // failed", which is the same conflation in the other direction.
        assert_eq!(
            parse_directive("I do not think this lesson applies here"),
            ParsedDirective::NotRelevant,
            "no verb means no attempt, so it stays a decline"
        );
        assert_eq!(parse_directive(""), ParsedDirective::NotRelevant);
    }

    /// #721: the counters accumulate a consultation's four buckets into the run's tally.
    ///
    /// Counters are `AtomicU64` bumped from the loop's threads, so the one thing worth pinning
    /// here is that a SECOND consultation ADDS rather than replaces: a `store` instead of a
    /// `fetch_add` would still pass a single-consult test while silently reporting only the last
    /// choice of a two-turn run.
    #[test]
    fn directive_counts_accumulate_across_consultations() {
        let counters = DecisionCounters::new();
        counters.bump_directives(DirectiveCounts {
            asked: 3,
            applied: 1,
            not_relevant: 1,
            malformed: 1,
            // #721 phase 2: one of the applied replies arrived through the name fallback, so
            // `mapped` accumulates too — and as a SUBSET, which the final assertion pins.
            mapped: 1,
        });
        counters.bump_directives(DirectiveCounts {
            asked: 2,
            applied: 0,
            not_relevant: 1,
            malformed: 1,
            mapped: 0,
        });
        // A consultation that asked nothing must add nothing, not inflate `asked`.
        counters.bump_directives(DirectiveCounts::default());

        let tally = counters.tally();
        assert_eq!(
            tally.directives,
            DirectiveCounts {
                asked: 5,
                applied: 1,
                not_relevant: 2,
                malformed: 2,
                mapped: 1,
            },
            "the two consultations add up, and a no-call consultation is a no-op"
        );
        // The partition invariant the summary's reader relies on, stated as a number: the three
        // reply buckets can never exceed the requests that were made.
        let c = tally.directives;
        assert!(
            c.applied + c.not_relevant + c.malformed <= c.asked,
            "the reply buckets are a partition of the requests: {c:?}"
        );
        // #721 phase 2: `mapped` is a subset of `applied`, never a fifth bucket of its own.
        assert!(
            c.mapped <= c.applied,
            "mapped is not a fifth bucket: every mapped reply is an applied one: {c:?}"
        );
        // And the rendered fields carry every count, so a reader cannot miss one.
        let fields = c.to_fields();
        for field in [
            "directives_asked=5",
            "directives_applied=1",
            "directives_not_relevant=2",
            "directives_malformed=2",
        ] {
            assert!(fields.contains(field), "missing {field} in {fields:?}");
        }
    }

    /// The review's carry-over from !1650: the RAW first line is kept **verbatim** — not trimmed and
    /// not re-rendered from the parsed fields, because the maze experiment's agent shows that string
    /// on.
    #[test]
    fn raw_directive_line_is_kept_verbatim() {
        let reply = "  AVOID A: it loops forever  \nsecond line ignored";
        let ParsedDirective::Instruction { label, raw, .. } = parse_directive(reply) else {
            panic!("the first line is a usable instruction");
        };
        assert_eq!(label, "A");
        assert_eq!(
            raw, "  AVOID A: it loops forever  ",
            "the raw first line keeps its own spacing"
        );
        // The checkable statement: the raw line is NOT what a re-render would produce.
        assert_ne!(raw, format!("AVOID {label}: it loops forever"));
    }

    /// A.6: an invalid or missing decision label takes the first remaining option — and the pick is
    /// FLAGGED as the fallback, so an A/B cannot read a parser failure as agreement (item H).
    #[test]
    fn decision_parser_falls_back_to_the_first_remaining() {
        let remaining = vec!["B".to_string(), "C".to_string()];
        assert_eq!(
            parse_decision("C", &remaining),
            Some(("C".to_string(), false)),
            "a label the model actually wrote is not a fallback"
        );
        assert_eq!(
            parse_decision("the answer is b", &remaining),
            Some(("B".to_string(), false))
        );
        assert_eq!(
            parse_decision("nonsense", &remaining),
            Some(("B".to_string(), true)),
            "an invalid label takes the first remaining option, and says so"
        );
        assert_eq!(
            parse_decision("A", &remaining),
            Some(("B".to_string(), true)),
            "a label that is no longer on the table is a fallback"
        );
        assert_eq!(parse_decision("anything", &[]), None);
    }

    /// Item F: the leaked end-of-text token and surrounding whitespace are stripped before EITHER
    /// parser sees the reply. With thinking off the model does leak it, and left in place a decision
    /// reply's `text` letters read as labels.
    #[test]
    fn leaked_end_of_text_token_is_stripped_before_parsing() {
        // A leading leaked token and a leading newline: the directive still parses.
        assert!(
            matches!(
                parse_directive("<|endoftext|>\n\nPREFER B: narrowing avoids the loop"),
                ParsedDirective::Instruction {
                    verb: DirectiveVerb::Prefer,
                    ..
                }
            ),
            "a leaked token before the instruction must not read as 'not relevant'"
        );
        // Without the strip this reply picks E/D/F from the token's own letters; with it, the real
        // label B is the answer and it is not a fallback.
        let remaining = vec!["B".to_string(), "E".to_string()];
        assert_eq!(
            parse_decision("<|endoftext|>B", &remaining),
            Some(("B".to_string(), false)),
            "the token's letters must not be read as a label"
        );
    }

    /// A.12: the Jack wording states the required output forms, names the schema keys, and carries
    /// no kind hint. The rewrite prompt naming the kind list is vocabulary, not a hint.
    #[test]
    fn jack_prompts_pass_the_structural_test() {
        let kinds = ["retry", "narrow", "change-approach", "stop"];
        let prompts = jack_prompts("recovery ladder", &kinds, JACK_LESSONS_PER_SET);
        assert_eq!(
            structural_violations(&prompts, &kinds),
            Vec::new(),
            "the Jack wording must satisfy its own structural test"
        );
    }

    /// A prompt that hints at a kind fails the test — which is what stops a new domain
    /// reintroducing the hint that lost the experiment's A/B.
    #[test]
    fn a_kind_hint_fails_the_structural_test() {
        let kinds = ["retry", "narrow"];
        let mut prompts = jack_prompts("recovery ladder", &kinds, JACK_LESSONS_PER_SET);
        prompts
            .directive
            .push_str(" Remember: retry is NOT the goal.");
        assert!(structural_violations(&prompts, &kinds).contains(&PromptDefect::KindHint));
    }

    /// Item M: the test is a **statement about a kind**, not the bare word. A bare-word test rejects
    /// the scored maze prompt ("reach the goal" with `goal` a maze kind) and misfires on Jack's plain
    /// words the moment prose uses one — here "retry later, narrow only when you must".
    #[test]
    fn a_bare_kind_word_in_prose_is_not_a_hint() {
        let kinds = ["retry", "narrow"];
        let mut prompts = jack_prompts("recovery ladder", &kinds, JACK_LESSONS_PER_SET);
        prompts.decision.push_str(
            " If the same call fails twice, retry later; narrow only when the error names a field.",
        );
        assert_eq!(
            structural_violations(&prompts, &kinds),
            Vec::new(),
            "naming a kind in ordinary prose is not telling the model about the kind"
        );
        // The same words in a predicating frame ARE the hint.
        prompts
            .directive
            .push_str(" Narrow is the wrong move here.");
        assert!(structural_violations(&prompts, &kinds).contains(&PromptDefect::KindHint));
    }

    /// **#695's requirement, as a test, from the side that CONSTRUCTS the domains.**
    ///
    /// The recovery ladder — the choice point where ranking was measured to HURT (49 vs 64) — is
    /// built by [`jack_domain_spec`] and therefore declares a closed situation list, so outcome
    /// ranking must be OFF for its consults. The decisions tier is built by
    /// [`jack_decisions_spec`] and must be ON, because with no situation list the recorded outcomes
    /// are the only signal that can order its table.
    ///
    /// Asserted through the predicate the consult path calls, not through the enum, so a future edit
    /// that decoupled the two fails here.
    #[test]
    fn recovery_turns_outcome_ranking_off_while_a_free_form_decision_turns_it_on() {
        let recovery = jack_domain_spec(
            "ladder",
            &["retry", "narrow", "change-approach", "stop"],
            "recovery",
        );
        assert!(
            !recovery.ranks_recall_outcomes(),
            "recovery declares a closed situation list, so ranking is OFF for its consults"
        );
        assert_eq!(recovery.situations, Situations::CodeKnown);

        let decisions = jack_decisions_spec("decision", &["approach"], "decisions");
        assert!(
            decisions.ranks_recall_outcomes(),
            "the decisions tier has no closed situation list, so ranking is ON"
        );
        assert_eq!(decisions.situations, Situations::FreeForm);

        // The pair differs in ONE field: a `kinds`-based predicate could not tell them apart.
        assert_eq!(
            jack_domain_spec("decision", &["approach"], "decisions").kinds,
            decisions.kinds,
            "the two constructors agree on the closed kinds; only the declaration differs"
        );
        // Everything else is the same tested default, so the switch is not accidentally re-tuning
        // the domain it is meant to leave alone.
        assert_eq!(decisions.bounds, recovery.bounds);
        assert_eq!(decisions.outcome_rank, recovery.outcome_rank);
        assert_eq!(decisions.lessons_per_set, recovery.lessons_per_set);
        assert_eq!(
            decisions.min_tasks_for_comparison,
            recovery.min_tasks_for_comparison
        );
    }

    /// The parameter table (§9.6) is an acceptance item: every tested value is asserted here, so a
    /// later edit that "tidies" a number fails a test rather than a frozen run.
    ///
    /// The bounds are asserted **through a `DomainSpec`**, because that is where they live now: the
    /// constants are the values [`jack_domain_spec`] fills in, and no rule reads them directly.
    #[test]
    fn parameter_table_matches_the_spec() {
        assert_eq!(DIRECTIVE_TEMPERATURE_TENTHS, 3);
        assert_eq!(DECISION_TEMPERATURE_TENTHS, 3);
        assert_eq!(REWRITE_TEMPERATURE_TENTHS, 2);
        assert_eq!(LESSONS_PER_OPTION, 2, "per option top 2");
        assert_eq!(LESSONS_PER_CHOICE, 4, "cut to 4");
        assert_eq!(REWRITE_CONTEXT_CHOICES, 60);
        assert_eq!(
            REWRITE_LADDER,
            [(true, 5_000), (true, 8_000), (false, 1_400)],
            "A.7: on 5000, on 8000, then one off at 1400"
        );

        let spec = jack_domain_spec("ladder", &["retry", "narrow"], "recovery");
        assert_eq!(spec.bounds.tokens.directive, 32);
        assert_eq!(spec.bounds.tokens.decision, 4);
        assert_eq!(
            spec.bounds.latency,
            LatencyBound::Budget {
                // #640 note 36649: the decision ceiling was 400 ms and the endpoint answers in
                // 565–600 ms from inside a container, so EVERY decision call was aborted and the
                // first experiment measured the parser fallback instead of the model. 1 500 ms is
                // the smallest default that clears that with margin; the whole-choice budget moved
                // with it so 800 + 1 500 still fits with headroom (the M6 assertion below).
                choice_ms: 3_000,
                directive_ms: 800,
                decision_ms: 1_500,
            }
        );
        // The parallel fan-out plus the decision call must fit the budget with headroom (M6).
        let LatencyBound::Budget {
            choice_ms,
            directive_ms,
            decision_ms,
        } = spec.bounds.latency
        else {
            panic!("a Jack domain has a latency budget");
        };
        assert!(
            directive_ms + decision_ms <= choice_ms,
            "the parallel fan-out must fit the budget with headroom (M6)"
        );
        assert_eq!(spec.lessons_per_set, 8);
        assert_eq!(spec.min_tasks_for_comparison, 5);
        assert_eq!(spec.adoptions_per_phase, Adoptions::Limited(3));
        assert_eq!(
            spec.completing_kind, None,
            "completion comes from the proof"
        );
    }

    /// The review's item 2 as a test: the rules read the spec they are handed, so a domain that sets
    /// different bounds gets different behaviour with no code change.
    #[test]
    fn bounds_come_from_the_spec_not_from_this_module() {
        let mut maze = jack_domain_spec("maze", &["goal"], "maze");
        // The maze declares no latency budget and consults every choice.
        maze.bounds.latency = LatencyBound::None;
        maze.bounds.choices = ChoiceBound::Unlimited;
        maze.lessons_per_set = 12;

        assert_eq!(maze.bounds.latency, LatencyBound::None);
        assert!(maze.bounds.choices.allows(999, 1_000));
        assert_eq!(maze.lessons_per_set, 12);

        // A share is spent in choice order: half of ten consults exactly the first five.
        let half = ChoiceBound::Share(0.5);
        assert!(half.allows(4, 10));
        assert!(!half.allows(5, 10));
        assert!(!half.allows(0, 0));
    }

    /// §8.3: overrun abstains with a reason, and the abstain share is what makes a run INCONCLUSIVE
    /// rather than negative.
    #[test]
    fn overrun_abstains_and_a_high_abstain_share_is_inconclusive() {
        assert!(!overran(2_000, 1_999));
        assert!(overran(2_000, 2_000));
        assert!(overran(2_000, 2_001));

        let abstained = abstain("directive deadline exceeded");
        assert!(abstained.abstained);
        assert_eq!(
            abstained.abstain_reason.as_deref(),
            Some("directive deadline exceeded")
        );
        assert!(abstained.removed.is_empty());
        assert!(abstained.directives.is_empty());
        assert_eq!(abstained.pick, None);

        let mut counters = Counters {
            eligible: 100,
            ..Counters::default()
        };
        counters.abstained = 10;
        assert!(
            !counters.inconclusive(),
            "exactly 10% is at the threshold, not above it"
        );
        counters.abstained = 11;
        assert!(
            counters.inconclusive(),
            "above 10% the run did not test the mechanism"
        );
        assert_eq!(counters.to_value()["inconclusive"], json!(true));
    }

    /// §6.2: lessons must NOT be written under the memory gate's facts domain — a lesson filed as a
    /// fact could be judged and rejected irreversibly before the trial mechanism saw it.
    #[test]
    fn lessons_are_outside_the_facts_domain() {
        let scope = LessonScope {
            project: "jack".into(),
            role: "jack-dev".into(),
            domain: "recovery".into(),
        };
        assert_eq!(scope.lesson_domain(), "jack-lessons/jack/jack-dev/recovery");
        assert!(!scope.lesson_domain().starts_with("facts"));
    }

    /// The trace carries prompt and output tokens SEPARATELY, and states the sum (S6).
    #[test]
    fn counters_keep_both_token_directions() {
        let counters = Counters {
            prompt_tokens: 900,
            output_tokens: 100,
            ..Counters::default()
        };
        let value = counters.to_value();
        assert_eq!(value["prompt_tokens"], json!(900));
        assert_eq!(value["output_tokens"], json!(100));
        assert_eq!(value["tokens"], json!(1_000));
    }

    /// §10.3: a dropped directive is never silently discarded — the check is available and the raw
    /// line survives.
    #[test]
    fn every_drop_carries_its_check() {
        let options = vec![alternative("A", "retry"), alternative("B", "narrow")];
        let proposals = vec![
            proposal(lesson("l", None, Some("stop")), "A", DirectiveVerb::Avoid),
            proposal(lesson("l", None, Some("stop")), "Z", DirectiveVerb::Avoid),
        ];
        let verdict = adjudicate(&options, &proposals, None);
        assert_eq!(verdict.dropped.len(), 2);
        assert_eq!(verdict.dropped[0].check, DropCheck::KindMismatch);
        assert_eq!(verdict.dropped[1].check, DropCheck::UnknownLabel);
        for dropped in &verdict.dropped {
            assert!(!dropped.check.as_str().is_empty());
            assert!(
                !dropped.directive.raw.is_empty(),
                "the raw line survives the drop, so the trace can show what was refused"
            );
        }
    }

    // --- the store half: generations, the pointer, the loaded set -----------------------------
    //
    // The rules are pinned on `MemoryLessonStore`, which is the same code the durable store runs,
    // so the numbering/commit/load rules are tested once without a disk. The file store gets one
    // round-trip test of its own, because being the SAME rules on disk is the one thing it claims.

    fn store_scope() -> LessonScope {
        LessonScope {
            project: "jack".into(),
            role: "jack-dev".into(),
            domain: "recovery".into(),
        }
    }

    fn a_lesson(id: &str) -> Lesson {
        Lesson {
            id: id.into(),
            cue: "the prompt is too long".into(),
            instruction: format!("prefer narrowing ({id})"),
            prefer: Some("narrow".into()),
            avoid: None,
            stored_rank: 0,
        }
    }

    /// A generation built through the one door, so a fixture cannot accidentally hold a ninth.
    fn a_generation(gen: u64, ids: &[&str]) -> Generation {
        let lessons = ids.iter().map(|id| a_lesson(id)).collect();
        Generation::new(gen, lessons, None, JACK_LESSONS_PER_SET)
            .expect("the fixture is within the cap")
    }

    /// A store that COUNTS its reads and writes, so "no store call" is measured rather than
    /// assumed (§13.2 T4). Counting reads and writes apart names which half of the off path leaked.
    #[derive(Default)]
    struct CountingStore {
        inner: MemoryLessonStore,
        reads: Mutex<u64>,
        writes: Mutex<u64>,
    }

    impl CountingStore {
        fn reads(&self) -> u64 {
            *self.reads.lock_ok()
        }

        fn writes(&self) -> u64 {
            *self.writes.lock_ok()
        }

        /// Zero the counters, so a test can assert about the calls IT causes.
        fn reset(&self) {
            *self.reads.lock_ok() = 0;
            *self.writes.lock_ok() = 0;
        }
    }

    impl LessonStorage for CountingStore {
        fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
            *self.reads.lock_ok() += 1;
            self.inner.generations(scope)
        }

        fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
            *self.reads.lock_ok() += 1;
            self.inner.pointer(scope)
        }

        fn put_generation(
            &self,
            scope: &LessonScope,
            generation: &Generation,
        ) -> Result<(), StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner.put_generation(scope, generation)
        }

        fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner.put_pointer(pointer)
        }

        fn commit_pointer(
            &self,
            pointer: &LessonPointer,
            expected_live: Option<u64>,
        ) -> Result<(), StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner.commit_pointer(pointer, expected_live)
        }

        fn append_generation(
            &self,
            scope: &LessonScope,
            lessons: Vec<Lesson>,
            from_failure: Option<String>,
            cap: usize,
        ) -> Result<Generation, StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner
                .append_generation(scope, lessons, from_failure, cap)
        }

        fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
            *self.reads.lock_ok() += 1;
            self.inner.trial_of(scope, gen)
        }

        fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner.put_trial(scope, gen, trial)
        }

        fn bump_trial(
            &self,
            scope: &LessonScope,
            gen: u64,
            successes: u64,
            tasks: u64,
            matched_tasks: u64,
        ) -> Result<Trial, StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner
                .bump_trial(scope, gen, successes, tasks, matched_tasks)
        }

        fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
            *self.reads.lock_ok() += 1;
            self.inner.status_of(scope, gen)
        }

        fn paired_of(
            &self,
            scope: &LessonScope,
            gen: u64,
        ) -> Result<Option<PairedOutcome>, StoreError> {
            *self.reads.lock_ok() += 1;
            self.inner.paired_of(scope, gen)
        }

        fn put_status(
            &self,
            scope: &LessonScope,
            gen: u64,
            status: GenerationStatus,
            paired: Option<PairedOutcome>,
        ) -> Result<(), StoreError> {
            *self.writes.lock_ok() += 1;
            self.inner.put_status(scope, gen, status, paired)
        }
    }

    /// A store that RECORDS WHICH pointer method ran, so "adoption never calls `put_pointer`" is
    /// measured rather than asserted from a comment (review carry-over 1).
    ///
    /// `CountingStore` cannot serve this: it counts reads and writes, and `put_pointer` and
    /// `commit_pointer` are both one write. The distinction that matters is *which* write, because
    /// only `commit_pointer` compares the expected live generation — the whole reason a racing lane
    /// can lose safely rather than overwrite a peer's adoption.
    struct PointerSpy {
        inner: MemoryLessonStore,
        pointer_calls: Mutex<Vec<&'static str>>,
    }

    impl PointerSpy {
        fn new() -> Self {
            Self {
                inner: MemoryLessonStore::new(),
                pointer_calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<&'static str> {
            self.pointer_calls.lock_ok().clone()
        }
    }

    impl LessonStorage for PointerSpy {
        fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
            self.inner.generations(scope)
        }

        fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
            self.inner.pointer(scope)
        }

        fn put_generation(
            &self,
            scope: &LessonScope,
            generation: &Generation,
        ) -> Result<(), StoreError> {
            self.inner.put_generation(scope, generation)
        }

        fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
            self.pointer_calls.lock_ok().push("put_pointer");
            self.inner.put_pointer(pointer)
        }

        fn commit_pointer(
            &self,
            pointer: &LessonPointer,
            expected_live: Option<u64>,
        ) -> Result<(), StoreError> {
            self.pointer_calls.lock_ok().push("commit_pointer");
            self.inner.commit_pointer(pointer, expected_live)
        }

        fn append_generation(
            &self,
            scope: &LessonScope,
            lessons: Vec<Lesson>,
            from_failure: Option<String>,
            cap: usize,
        ) -> Result<Generation, StoreError> {
            self.inner
                .append_generation(scope, lessons, from_failure, cap)
        }

        fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
            self.inner.trial_of(scope, gen)
        }

        fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
            self.inner.put_trial(scope, gen, trial)
        }

        fn bump_trial(
            &self,
            scope: &LessonScope,
            gen: u64,
            successes: u64,
            tasks: u64,
            matched_tasks: u64,
        ) -> Result<Trial, StoreError> {
            self.inner
                .bump_trial(scope, gen, successes, tasks, matched_tasks)
        }

        fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
            self.inner.status_of(scope, gen)
        }

        fn paired_of(
            &self,
            scope: &LessonScope,
            gen: u64,
        ) -> Result<Option<PairedOutcome>, StoreError> {
            self.inner.paired_of(scope, gen)
        }

        fn put_status(
            &self,
            scope: &LessonScope,
            gen: u64,
            status: GenerationStatus,
            paired: Option<PairedOutcome>,
        ) -> Result<(), StoreError> {
            self.inner.put_status(scope, gen, status, paired)
        }
    }

    /// Carry-over 1, the load-bearing half: adoption moves the pointer **only** through
    /// `commit_pointer`. A `put_pointer` here would be an unconditional write, so a lane that
    /// trialled against generation 2 could overwrite a peer's adoption of generation 3.
    #[test]
    fn the_adoption_path_never_calls_put_pointer() {
        let store = PointerSpy::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        let candidate = store
            .append_generation(
                &scope,
                vec![a_lesson("l1")],
                Some("fail-1".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        // Only the calls the ADOPTION makes are under test, not the fixture's own setup.
        *store.pointer_calls.lock_ok() = Vec::new();

        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 40), (Outcome::Completed, 12));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        let wrote = apply_adoption(
            &store,
            &scope,
            Some(1),
            candidate.gen,
            trial,
            decision,
            domain.min_tasks_for_comparison,
        )
        .unwrap();
        assert_eq!(wrote, AdoptionWrite::Adopted);
        assert_eq!(
            store.calls(),
            vec!["commit_pointer"],
            "the adoption pointer write is the compare-and-set, never the unconditional write"
        );
        assert_eq!(store.pointer(&scope).unwrap().unwrap().live, candidate.gen);
    }

    /// B1: **cold start can adopt.** An empty scope has no live set, so there is nothing for the
    /// first candidate to be worse than; without this, no scope could ever write its first live set
    /// and the whole learning half would be unreachable on a fresh install.
    #[test]
    fn the_first_candidate_of_an_empty_scope_goes_live() {
        let store = PointerSpy::new();
        let scope = store_scope();
        // The scope has never been written: no pointer, no generations.
        assert_eq!(
            store.pointer(&scope).unwrap(),
            None,
            "a cold scope has no pointer"
        );

        let candidate = store
            .append_generation(
                &scope,
                vec![a_lesson("l0")],
                Some("fail-1".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        *store.pointer_calls.lock_ok() = Vec::new();

        let domain = test_domain();
        // A cold start is still TRIALLED (review R1): with no live generation, the yardstick is the
        // attempt made holding no lessons. Here that attempt was stuck, and the candidate completed.
        let trial = TrialRun::first((Outcome::Stuck, 20), (Outcome::Completed, 9));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert!(
            decision.adopted,
            "a cold start adopts when the candidate beats the lesson-less attempt"
        );
        assert_eq!(
            decision.reason,
            AdoptionReason::ColdStart,
            "the reason says why, so the trace does not read it as beating a live generation"
        );

        let wrote = apply_adoption(
            &store,
            &scope,
            None,
            candidate.gen,
            trial,
            decision,
            domain.min_tasks_for_comparison,
        )
        .unwrap();

        assert_eq!(wrote, AdoptionWrite::Adopted);
        assert_eq!(
            store.calls(),
            vec!["commit_pointer"],
            "even the first commit is the compare-and-set, with expected None"
        );
        let pointer = store
            .pointer(&scope)
            .unwrap()
            .expect("the pointer now exists");
        assert_eq!(pointer.live, candidate.gen, "the first candidate is live");
        assert_eq!(
            pointer.best, candidate.gen,
            "with nothing to rank against, the only generation is also the best"
        );
    }

    /// B1, the other half: a cold-start adoption still honours the **cap**. A cold scope is not a
    /// loop-hole around `adoptions_per_phase`.
    #[test]
    fn a_cold_start_still_obeys_the_adoption_cap() {
        let domain = test_domain();
        let trial = TrialRun::first((Outcome::Stuck, 20), (Outcome::Completed, 9));
        let budget = PhaseBudget {
            adoptions: Adoptions::Limited(1),
            adopted_so_far: 1,
            kind: RunKind::Training,
            tie_rule: TieRule::Candidate,
            cost: CostTieBreak::CompletedOnly,
        };
        let decision = consider_adoption(trial, &domain.outcome_rank, budget);
        assert!(!decision.adopted, "the cap is spent");
        assert_eq!(decision.reason, AdoptionReason::CapReached);
    }

    /// Carry-over 2: on a stale commit the candidate is recorded `rejected-stale`, the peer's
    /// pointer is left exactly where the peer put it, and there is **no retry**.
    #[test]
    fn a_stale_commit_records_rejected_stale_and_does_not_retry() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        // The candidate this lane measured against generation 1...
        let stale = store
            .append_generation(
                &scope,
                vec![a_lesson("l1")],
                Some("fail-1".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        // ...while a PEER adopted its own candidate, moving the pointer to generation 2.
        let peer = store
            .append_generation(
                &scope,
                vec![a_lesson("l2")],
                Some("fail-2".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        store
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: peer.gen,
                    best: peer.gen,
                },
                Some(1),
            )
            .unwrap();

        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 40), (Outcome::Completed, 12));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        let wrote = apply_adoption(
            &store,
            &scope,
            // The trial measured against generation 1, which is no longer live.
            Some(1),
            stale.gen,
            trial,
            decision,
            domain.min_tasks_for_comparison,
        )
        .unwrap();

        assert_eq!(
            wrote,
            AdoptionWrite::RejectedStale,
            "a peer that moved the pointer makes this lane's candidate stale, not adopted"
        );
        assert_eq!(
            store.status_of(&scope, stale.gen).unwrap(),
            GenerationStatus::RejectedStale,
            "the stale candidate is kept, numbered and marked rejected-stale"
        );
        assert_eq!(
            store.pointer(&scope).unwrap().unwrap().live,
            peer.gen,
            "the peer's decision stands: a stale lane must not overwrite it"
        );
    }

    /// §6.3: a generation holds at most the scope's cap, refused at the one door it comes in by.
    #[test]
    fn a_generation_refuses_a_ninth_lesson() {
        let nine: Vec<Lesson> = (0..JACK_LESSONS_PER_SET + 1)
            .map(|i| a_lesson(&format!("l{i}")))
            .collect();
        let refused = Generation::new(1, nine, None, JACK_LESSONS_PER_SET);
        assert!(
            matches!(refused, Err(StoreError::TooManyLessons { held, cap })
                if held == JACK_LESSONS_PER_SET + 1 && cap == JACK_LESSONS_PER_SET),
            "the ninth lesson is refused: {refused:?}"
        );
        let exactly: Vec<Lesson> = (0..JACK_LESSONS_PER_SET)
            .map(|i| a_lesson(&format!("l{i}")))
            .collect();
        assert!(
            Generation::new(1, exactly, None, JACK_LESSONS_PER_SET).is_ok(),
            "exactly the cap is allowed"
        );
    }

    /// §6.3: numbers are never reused — the next candidate is `max + 1`, not `len + 1`. With a
    /// rejected generation leaving a gap, `len + 1` would hand out a number already taken.
    #[test]
    fn generation_numbering_is_max_plus_one_never_a_reused_number() {
        assert_eq!(next_generation(&[]), 1, "an empty scope starts at 1");
        let stored = vec![a_generation(1, &["a"]), a_generation(3, &["b"])];
        assert_eq!(
            next_generation(&stored),
            4,
            "the gap at 2 is not refilled, because nothing is deleted"
        );
    }

    /// A.8 / §6.3: a written generation is INERT. Storing it does not make it live; only the
    /// pointer write does. This is what makes a half-written set unreadable rather than unlikely.
    #[test]
    fn a_generation_is_not_live_until_the_pointer_moves() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0", "l1"]))
            .unwrap();
        assert_eq!(store.stored(&scope).len(), 1, "the whole set is stored");
        assert_eq!(store.pointer(&scope).unwrap(), None, "and nothing is live");
        assert!(
            LessonSet::load(&store, scope.clone()).unwrap().is_empty(),
            "no pointer = no lessons"
        );

        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        let loaded = LessonSet::load(&store, scope).unwrap();
        assert_eq!(loaded.generation(), Some(1), "the pointer made it live");
        assert_eq!(loaded.lessons().len(), 2);
    }

    /// §6.3: the pointer cannot name a set that is not stored. It is refused rather than loaded as
    /// empty, and the generation that was live stays live.
    #[test]
    fn a_pointer_to_an_unstored_generation_is_refused() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let refused = store.put_pointer(&LessonPointer {
            scope: scope.clone(),
            live: 2,
            best: 2,
        });
        assert!(
            matches!(refused, Err(StoreError::MissingGeneration { gen: 2, .. })),
            "a pointer to a set that is not there is refused: {refused:?}"
        );
        assert_eq!(
            store.pointer(&scope).unwrap().unwrap().live,
            1,
            "the previous generation is still live"
        );
    }

    /// §13.2 T4, the load-bearing one: with the gate OFF the store is never touched. Measured on a
    /// counting store, so a refactor that reads the pointer first and checks the flag second fails
    /// here instead of silently costing a read on the off path.
    #[test]
    fn the_gate_off_makes_no_store_call_at_session_start() {
        let store = CountingStore::default();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        store.reset();

        let loaded = LessonSet::load_at_session_start(&store, scope, ReasoningSettings::default())
            .expect("off is not a store fault");
        assert!(loaded.is_none(), "off is no set at all, not an empty one");
        assert_eq!(store.reads(), 0, "off must not read the store");
        assert_eq!(store.writes(), 0, "off must not write the store");
    }

    /// A.9 / §6.3: the agent ON with a scope that has never learned anything is the empty set at
    /// the cost of ONE pointer read — no generation read, and nothing per choice afterwards.
    #[test]
    fn the_gate_on_with_no_pointer_loads_empty_after_one_pointer_read() {
        let store = CountingStore::default();
        let loaded = LessonSet::load_at_session_start(&store, store_scope(), on())
            .unwrap()
            .expect("the gate is on, so there is a set");
        assert!(loaded.is_empty(), "no pointer = no lessons");
        assert_eq!(loaded.generation(), None, "and no generation number");
        assert_eq!(store.reads(), 1, "one pointer read is the whole cost");
        assert_eq!(store.writes(), 0, "loading never writes");
    }

    /// #640 item 3: a seed with a generation and **no pointer** is refused loudly rather than
    /// loading as empty.
    ///
    /// This is the defect the design note calls out as the easiest way to lose a day: with the
    /// pointer line missing, [`LessonSet::load`] answers the empty set, `consult_recovery` returns
    /// `None`, and the run spends zero calls — indistinguishable from "the switch is off". The
    /// experiment then reports "no effect" with full confidence.
    ///
    /// The contrast arms matter as much as the error: an **empty** scope is still the ordinary cold
    /// start and must NOT be an error, or every first run would fail.
    #[test]
    fn a_seed_without_a_pointer_is_refused_while_an_empty_scope_is_not() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        // A generation, and deliberately NO pointer: the malformed-seed shape.
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();

        let refused = LessonSet::load_seeded(&store, scope.clone());
        assert!(
            matches!(refused, Err(StoreError::SeedWithoutPointer { .. })),
            "a generation with no pointer must be refused, not loaded as empty: {refused:?}"
        );
        // The message has to name the scope, because the operator's next act is to find the file.
        let message = refused.unwrap_err().to_string();
        assert!(
            message.contains(&scope.lesson_domain()),
            "the error must name the scope so the seed can be found: {message}"
        );

        // The plain loader still answers empty for the same store: the strictness is a SEED rule,
        // not a change to the trial path (a candidate generation has no pointer until adoption).
        assert!(
            LessonSet::load(&store, scope.clone())
                .expect("load still tolerates a pointerless generation")
                .is_empty(),
            "the trial path must keep tolerating a candidate with no pointer"
        );

        // A cold scope — nothing at all — is NOT a problem, in either constructor.
        let cold = store_scope();
        let empty_store = MemoryLessonStore::new();
        let cold_set = LessonSet::load_seeded(&empty_store, cold)
            .expect("a scope that has never learned anything is not a seed fault");
        assert!(cold_set.is_empty(), "and it is the empty set");
        assert_eq!(cold_set.generation(), None);
    }

    /// #640 item 3: [`ReasoningWindow::seed_problem`] reports only when the gate is ON — an
    /// ordinary launch must print nothing, because it has no seed to be wrong about.
    #[test]
    fn the_seed_problem_is_silent_with_the_gate_off() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();

        let window = ReasoningWindow::new(
            // No route is scripted: `seed_problem` decides from the store alone and must never
            // reach a model, so a provider that would refuse any call is the right witness.
            Arc::new(SideProvider::new(Vec::new())),
            "window-model",
            Box::new(TokenOverlap),
            Arc::new(store),
            scope,
            // Gate OFF: the malformed seed is not this run's business.
            ReasoningSettings::default(),
        );
        assert_eq!(
            window.seed_problem(),
            None,
            "with the gate off nothing is expected to load, so a broken seed must not be reported"
        );
    }

    /// §6.4 point 3: while the pointer still names the loaded generation the reload is UNCHANGED
    /// and reads only the pointer. The in-memory set stands — which is what keeps the per-choice
    /// path a slice iteration.
    #[test]
    fn a_reload_while_the_pointer_stands_is_unchanged() {
        let store = CountingStore::default();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        let loaded = LessonSet::load(&store, scope).unwrap();
        store.reset();

        assert_eq!(
            loaded.reload_if_moved(&store).unwrap(),
            Reload::Unchanged,
            "the pointer did not move, so the trial is not stale"
        );
        assert_eq!(store.reads(), 1, "a pointer read, and no generation read");
    }

    /// §6.4 S4: if a peer lane moved the pointer, this lane's paired trial is STALE. The reload
    /// reports the generation the trial began under as well as the set that is live now, so the
    /// candidate can be stored as `rejected-stale` without moving the pointer.
    #[test]
    fn a_pointer_move_makes_the_trial_stale() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        let loaded = LessonSet::load(&store, scope.clone()).unwrap();

        store
            .put_generation(&scope, &a_generation(2, &["l1"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 2,
                best: 1,
            })
            .unwrap();

        let Reload::Moved { set, previous } = loaded.reload_if_moved(&store).unwrap() else {
            panic!("a moved pointer must report the stale trial");
        };
        assert_eq!(previous, Some(1), "the generation the trial began under");
        assert_eq!(set.generation(), Some(2), "and the set that is live now");
    }

    /// The durable store is the same rules on disk: an append-only log per scope, where the pointer
    /// line is what makes a generation live, and a second reader over the directory sees it.
    #[test]
    fn the_file_store_round_trips_a_generation_and_its_pointer() {
        let root = std::env::temp_dir().join(format!(
            "jack-640-lessons-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0", "l1"]))
            .unwrap();
        assert!(
            store.pointer(&scope).unwrap().is_none(),
            "a written generation is not live"
        );
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let loaded = LessonSet::load(&store, scope.clone()).unwrap();
        assert_eq!(loaded.generation(), Some(1));
        assert_eq!(
            loaded
                .lessons()
                .iter()
                .map(|lesson| lesson.id.as_str())
                .collect::<Vec<_>>(),
            vec!["l0", "l1"],
            "the lesson order is the stored order"
        );

        let reopened = LessonFileStore::open(root.join(LESSONS_DIR));
        assert_eq!(reopened.generations(&scope).unwrap().len(), 1);
        assert_eq!(reopened.pointer(&scope).unwrap().unwrap().live, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// §6.1: one file per scope is what stops one lane's pointer being read as another's. A pointer
    /// line written for a different scope is ignored rather than adopted.
    #[test]
    fn a_pointer_for_another_scope_is_ignored() {
        let root =
            std::env::temp_dir().join(format!("jack-640-scope-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(&root);
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();

        // Write ANOTHER scope's pointer line into this scope's file, then read it back.
        let other = LessonScope {
            project: "jack".into(),
            role: "someone-else".into(),
            domain: "recovery".into(),
        };
        let line = serde_json::to_string(
            &LessonPointer {
                scope: other,
                live: 1,
                best: 1,
            }
            .to_value(),
        )
        .unwrap();
        let path = store.path_for(&scope);
        let mut body = std::fs::read_to_string(&path).unwrap();
        body.push_str(&line);
        body.push('\n');
        std::fs::write(&path, body).unwrap();

        assert_eq!(
            store.pointer(&scope).unwrap(),
            None,
            "another scope's pointer is not this scope's"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// §10: the counters name the generation the run actually loaded, so a trace can attribute a
    /// choice to the set it was made under — and a cold start reports `0`, not a stale number.
    #[test]
    fn stamp_records_the_live_generation_in_the_counters() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(3, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 3,
                // `best` must name a STORED generation: `put_pointer` refuses one that is not, and
                // this fixture stores only generation 3 (a `best: 1` here panicked the unwrap).
                best: 3,
            })
            .unwrap();
        let loaded = LessonSet::load(&store, scope).unwrap();
        let mut counters = Counters::default();
        loaded.stamp(&mut counters);
        assert_eq!(counters.live_generation, 3);

        let mut cold = Counters {
            live_generation: 7,
            ..Counters::default()
        };
        LessonSet::empty(store_scope()).stamp(&mut cold);
        assert_eq!(cold.live_generation, 0, "no lessons reports 0");
    }

    /// §6.3 S3: the `best` ranking. A challenger below the minimum sample is recorded but never
    /// ranked; a tie goes to the EARLIER generation so the pointer cannot oscillate; a strictly
    /// higher rate wins. Adoption is a different test and never calls this.
    #[test]
    fn best_ranks_by_rate_and_ties_go_to_the_earlier_generation() {
        let mut incumbent = a_generation(1, &["a"]);
        incumbent.trial = Trial {
            successes: 6,
            tasks: 8,
            matched_tasks: 8,
        };
        let mut challenger = a_generation(2, &["b"]);

        challenger.trial = Trial {
            successes: 2,
            tasks: 2,
            matched_tasks: 2,
        };
        assert_eq!(
            best_of(&incumbent, &challenger, 3),
            1,
            "below the minimum sample it is never ranked, however good the rate"
        );

        challenger.trial = Trial {
            successes: 3,
            tasks: 4,
            matched_tasks: 4,
        };
        assert_eq!(
            best_of(&incumbent, &challenger, 3),
            1,
            "equal rates go to the earlier generation"
        );

        challenger.trial = Trial {
            successes: 4,
            tasks: 4,
            matched_tasks: 4,
        };
        assert_eq!(best_of(&incumbent, &challenger, 3), 2, "a higher rate wins");
    }

    // --- the call half, driven through a stub provider ---------------------------------------
    //
    // The half makes real threads and real joins, so its tests drive the SAME seam the judge path
    // does rather than reaching for a network or a second transport: one `Provider` implementation
    // answering from a route table.

    /// A provider that answers each side call from a route table keyed by a marker in the user text.
    ///
    /// Routing by what the call **asks** — a lesson's instruction for a directive call, `state:`
    /// for the decision call — keeps every assertion a property of the request rather than of the
    /// race: the directive calls run in parallel, so a stub answering in dispatch order would make
    /// the expectations depend on thread scheduling.
    struct SideProvider {
        routes: Vec<(&'static str, Result<&'static str, &'static str>)>,
        usage: Option<(u32, u32)>,
        /// How long every call takes to answer, for the arm whose subject is the CLOCK.
        ///
        /// Only the abandonment test sets it: a call that is slow on purpose is the only way to
        /// reach the group ceiling without depending on a provider that happens to be down.
        delay: Option<Duration>,
        seen: Mutex<Vec<(String, u32, CallOptions)>>,
    }

    impl SideProvider {
        fn new(routes: Vec<(&'static str, Result<&'static str, &'static str>)>) -> Self {
            Self {
                routes,
                usage: None,
                delay: None,
                seen: Mutex::new(Vec::new()),
            }
        }

        /// Report token usage on every answering call.
        fn reporting_usage(mut self, input: u32, output: u32) -> Self {
            self.usage = Some((input, output));
            self
        }

        /// Take `delay` before answering, so a ceiling below it ABANDONS the call.
        fn sleeping(mut self, delay: Duration) -> Self {
            self.delay = Some(delay);
            self
        }

        /// Every call received, as `(user text, output cap, options)`.
        fn calls(&self) -> Vec<(String, u32, CallOptions)> {
            self.seen.lock_ok().clone()
        }

        fn answer(
            &self,
            request: &Request,
            options: CallOptions,
        ) -> Result<EventStream, ProviderError> {
            let user = request
                .messages
                .first()
                .and_then(|message| message.content.first())
                .and_then(|block| match block {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            self.seen
                .lock_ok()
                .push((user.clone(), request.max_tokens, options));
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
            let route = self
                .routes
                .iter()
                .find(|(marker, _)| user.contains(marker))
                .map(|(_, answer)| *answer)
                .unwrap_or(Err("no route was scripted for this call"));
            match route {
                Ok(reply) => {
                    let mut frames = vec![Ok(Event::TextDelta {
                        text: reply.to_string(),
                    })];
                    if let Some((input_tokens, output_tokens)) = self.usage {
                        frames.push(Ok(Event::Usage {
                            input_tokens,
                            output_tokens,
                            reasoning_tokens: 0,
                            cache_read_input_tokens: None,
                            cache_creation_input_tokens: None,
                        }));
                    }
                    frames.push(Ok(Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    }));
                    let stream: EventStream = Box::pin(futures_util::stream::iter(frames));
                    Ok(stream)
                }
                // A setup failure, which `one_call` reports as the call not starting.
                Err(reason) => Err(ProviderError::Transport(reason.to_string())),
            }
        }
    }

    impl Provider for SideProvider {
        fn name(&self) -> &str {
            "side-stub"
        }

        fn quirks(&self) -> Quirks {
            Quirks::VANILLA
        }

        fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
            self.answer(&request, CallOptions::NONE)
        }

        fn stream_with(
            &self,
            request: Request,
            options: CallOptions,
        ) -> Result<EventStream, ProviderError> {
            self.answer(&request, options)
        }
    }

    /// A lesson with its own instruction, so a route can target this call and no other.
    fn lesson_saying(
        id: &str,
        instruction: &str,
        prefer: Option<&str>,
        avoid: Option<&str>,
    ) -> Lesson {
        Lesson {
            id: id.into(),
            cue: "choosing between running the check and editing more".into(),
            instruction: instruction.into(),
            prefer: prefer.map(Into::into),
            avoid: avoid.map(Into::into),
            stored_rank: 0,
        }
    }

    fn choice_of(options: Vec<ChoiceOption>) -> Choice {
        Choice {
            domain: test_domain(),
            goal: ChoiceGoal {
                id: "goal".into(),
                summary: "the acceptance criteria".into(),
            },
            known: Vec::new(),
            options,
            completing: None,
        }
    }

    fn on() -> ReasoningSettings {
        ReasoningSettings {
            gate: true,
            parts: false,
            fixed_rule: false,
            situation_match: false,
            // The two call ceilings are a deployment setting, not an arm: these tests exercise the
            // rules, so they take the tested defaults rather than pinning a number that would have
            // to be edited every time the ceiling is.
            ..Default::default()
        }
    }

    /// Drive [`consult`] through the seam, keeping the concrete handle so a test can inspect what
    /// the provider was actually asked.
    ///
    /// `consult` takes `&Arc<dyn Provider>`; a `&Arc<SideProvider>` does not coerce to that, so the
    /// unsizing happens once here rather than at eight call sites. It has to be two steps: the
    /// coercion applies to an **owned** `Arc<SideProvider>` being assigned to `Arc<dyn Provider>`,
    /// not to `Arc::clone`'s own argument, which must already be the trait-object type.
    fn ask(
        seq: u64,
        provider: &Arc<SideProvider>,
        choice: &Choice,
        lessons: &[Lesson],
        settings: ReasoningSettings,
    ) -> Option<Consultation> {
        ask_with_situation(seq, provider, choice, lessons, settings, SituationRule::Off)
    }

    /// [`ask`] with an explicit situation rule, so the §5 arm can be driven through the real
    /// `consult` seam instead of only through [`adjudicate_with`].
    fn ask_with_situation(
        seq: u64,
        provider: &Arc<SideProvider>,
        choice: &Choice,
        lessons: &[Lesson],
        settings: ReasoningSettings,
        situation: SituationRule<'_>,
    ) -> Option<Consultation> {
        let concrete: Arc<SideProvider> = Arc::clone(provider);
        let seam: Arc<dyn Provider> = concrete;
        consult(
            seq,
            choice,
            lessons,
            &seam,
            "m",
            &TokenOverlap,
            settings,
            situation,
            // A test's own ledger, fresh per call: exploration is chapter 3's behaviour and this
            // seam's tests drive the code half, so nothing here may carry state between calls.
            &ExplorationLedger::new(),
        )
    }

    /// The gate is the whole off path: off means no call, no record, nothing to journal.
    #[test]
    fn the_gate_off_makes_no_call_and_returns_no_consultation() {
        let provider = Arc::new(SideProvider::new(vec![(
            "Memory:",
            Ok("PREFER A: it loops"),
        )]));
        let lessons = vec![lesson_saying("l1", "avoid retrying", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consulted = ask(
            0,
            &provider,
            &choice,
            &lessons,
            ReasoningSettings::default(),
        );
        assert!(consulted.is_none(), "off must produce nothing at all");
        assert!(
            provider.calls().is_empty(),
            "off must spend no model call, which is the load-bearing property"
        );
    }

    /// No lesson whose kind is on the table is the zero-cost case: a record, and no call.
    #[test]
    fn a_choice_with_no_eligible_lesson_makes_no_call() {
        let provider = Arc::new(SideProvider::new(vec![]));
        // Its declared kind (`stop`) is not among the options' kinds.
        let lessons = vec![lesson_saying("l1", "stop early", Some("stop"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(7, &provider, &choice, &lessons, on())
            .expect("the gate is on, so a record is produced");
        assert!(
            provider.calls().is_empty(),
            "the pre-filter must short-circuit BEFORE any call (A.3)"
        );
        assert!(!consultation.record.prefilter.passed);
        assert_eq!(consultation.record.calls, Calls::default());
        assert_eq!(consultation.record.seq, 7);
    }

    /// A single option is no choice: recorded, and it spends nothing.
    #[test]
    fn a_forced_step_is_recorded_and_spends_nothing() {
        let provider = Arc::new(SideProvider::new(vec![]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry")]);
        let consultation =
            ask(0, &provider, &choice, &lessons, on()).expect("a record is still produced");
        assert!(provider.calls().is_empty(), "a forced step spends nothing");
        assert_eq!(consultation.verdict.pick.as_deref(), Some("A"));
        assert_eq!(consultation.record.calls.total(), 0);
        assert_eq!(consultation.verdict.removed.len(), 0);
    }

    /// B2: the tested user frames, pinned **byte for byte**.
    ///
    /// The scorer's run fed these exact strings. A near-copy is a different experiment, and with a
    /// 4-token cap the closing cue is what makes the reply come back as a letter rather than prose —
    /// so the frame is asserted as a whole literal, not by substring, because a substring check
    /// passes for every near-copy that motivated this test.
    ///
    /// The two frames the review named are reproduced here: the directive's (`Options:` lines with
    /// labels, `Memory:`, `When:` only when the cue is non-empty, `Do:`, `\n\nInstruction:`) and the
    /// decision's (`Map:` + the producer's state block, labelled options, the `(none)` instructions
    /// section, `\n\nYour choice (one letter):`).
    #[test]
    fn the_user_frames_are_the_tested_strings() {
        let lesson = Lesson {
            id: "l1".into(),
            cue: "when the sweep starts".into(),
            instruction: "avoid retrying the same call".into(),
            prefer: None,
            avoid: Some("retry".into()),
            stored_rank: 0,
        };
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);

        let directive = directive_user_text(&choice, &lesson);
        assert_eq!(
            directive,
            "Options:\n\
             A: retry — after a repetition loop, 41% of budget left\n\
             B: narrow — after a repetition loop, 41% of budget left\n\
             \n\
             Memory:\n\
             When: when the sweep starts\n\
             Do: avoid retrying the same call\n\
             \n\
             Instruction:"
        );

        // An empty cue omits the `When:` line entirely — the tested frame shows no blank line there.
        let no_cue = Lesson {
            cue: "   ".into(),
            ..lesson
        };
        assert!(
            !directive_user_text(&choice, &no_cue).contains("When:"),
            "an empty cue must drop the `When:` line, not print it empty"
        );

        let standing = [Directive {
            label: "A".into(),
            verb: DirectiveVerb::Avoid,
            reason: "it loops".into(),
            raw: "AVOID A: it loops".into(),
            lesson_id: "l1".into(),
        }];
        let decision = decision_user_text(
            &choice,
            &["A".to_string(), "B".to_string()],
            &[&standing[0]],
        );
        assert_eq!(
            decision,
            "Map:\n\
             the acceptance criteria\n\
             \n\
             Options:\n\
             A: retry — after a repetition loop, 41% of budget left\n\
             B: narrow — after a repetition loop, 41% of budget left\n\
             \n\
             Instructions from your past experience:\n\
             - AVOID A: it loops\n\
             \n\
             Your choice (one letter):"
        );

        // Nothing standing is the tested CONTROL arm: `(none)`, not an omitted section (§8.1 / N1).
        let control = decision_user_text(&choice, &["A".to_string()], &[]);
        assert!(control.contains("\nInstructions from your past experience:\n(none)\n"));
    }

    /// The whole path: one directive call, then the short decision call, then the record.
    #[test]
    fn the_decision_call_makes_the_pick_and_the_record_carries_both_halves() {
        let provider = Arc::new(
            SideProvider::new(vec![
                ("retry later", Ok("PREFER A: it loops")),
                ("Map:", Ok("B")),
            ])
            .reporting_usage(900, 7),
        );
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(3, &provider, &choice, &lessons, on()).expect("the gate is on");

        let verdict = &consultation.verdict;
        assert_eq!(verdict.directives.len(), 1, "the checked directive stands");
        assert_eq!(verdict.directives[0].label, "A");
        assert_eq!(
            verdict.pick.as_deref(),
            Some("B"),
            "the model's label is taken"
        );
        assert_eq!(verdict.source, Some(PickSource::DecisionCall));
        assert!(!verdict.fell_back, "a real model label is not a fallback");
        assert!(!verdict.abstained);

        let record = &consultation.record;
        assert_eq!(
            record.calls,
            Calls {
                directive: 1,
                decision: 1
            }
        );
        // Both directions, and the decision call reports too: the total is the sum over calls.
        assert_eq!(record.prompt_tokens, 1_800);
        assert_eq!(record.output_tokens, 14);
        assert!(consultation.unanswered.is_empty());

        // The wire knobs are the spec's, not the session's: thinking off, 0.3, and the caps.
        let calls = provider.calls();
        let directive = calls
            .iter()
            .find(|(user, _, _)| user.contains("retry later"))
            .expect("the directive call was made");
        assert_eq!(directive.1, JACK_DIRECTIVE_MAX_TOKENS);
        assert_eq!(
            directive.2,
            CallOptions::side("disabled", DIRECTIVE_TEMPERATURE_TENTHS)
        );
        let decision = calls
            .iter()
            .find(|(user, _, _)| user.starts_with("Map:"))
            .expect("the decision call was made");
        assert_eq!(decision.1, JACK_DECISION_MAX_TOKENS);
        assert_eq!(
            decision.2,
            CallOptions::side("disabled", DECISION_TEMPERATURE_TENTHS)
        );
    }

    /// A2: a **failed** decision call and a **parser fallback** are not the same fact, though both
    /// leave `fell_back: true` on the same label.
    ///
    /// Without the marker a harness could not void the unit: "the model answered and the parser
    /// could not read it" is a parser result, while "the call never came back" is a broken unit
    /// that must be discarded rather than scored as a first-option pick.
    #[test]
    fn a_failed_decision_call_is_marked_apart_from_a_parser_fallback() {
        // The parser fallback: the call worked, the reply carried no usable label.
        let worked = Arc::new(SideProvider::new(vec![
            ("retry later", Ok("PREFER A: it loops")),
            ("Map:", Ok("???")),
        ]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let parsed = ask(0, &worked, &choice, &lessons, on()).expect("the gate is on");
        assert!(parsed.verdict.fell_back, "the parser fell back");
        assert!(
            !parsed.verdict.decision_failed,
            "a worked call is NOT a failed one, even though the parser fell back"
        );
        assert!(!parsed.record.decision_failed);

        // The failed call: the provider refused to start the decision call at all.
        let broken = Arc::new(SideProvider::new(vec![
            ("retry later", Ok("PREFER A: it loops")),
            ("Map:", Err("the gateway closed the connection")),
        ]));
        let failed = ask(0, &broken, &choice, &lessons, on()).expect("the gate is on");
        assert!(
            failed.verdict.decision_failed,
            "a call that never answered must be marked, or a broken unit reads as agreement"
        );
        assert!(
            failed.record.decision_failed,
            "the marker has to reach the journal, where a harness can void the unit"
        );
        assert!(
            failed.verdict.fell_back,
            "the choice still proceeds on the definite fallback, as before"
        );
        assert_eq!(failed.verdict.pick.as_deref(), Some("A"));
    }

    /// **#640 item 3: a call that never answered and a reply that arrived EMPTY are different
    /// facts with OPPOSITE consequences**, and this pins them apart.
    ///
    /// The tested run scored empty decision replies — the first remaining option, like any other
    /// answer — so voiding one would throw away real units. A call that fails at the call level
    /// answered nothing at all, so it cannot be scored and must void/retry the unit under a named
    /// reason. `decision_failed` remains the union for replay; a harness reads the two.
    #[test]
    fn an_empty_reply_is_scored_and_a_failed_call_is_not() {
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);

        // An EMPTY reply: the call worked and said nothing. Never a void.
        let empty = Arc::new(SideProvider::new(vec![
            ("retry later", Ok("PREFER A: it loops")),
            ("Map:", Ok("")),
        ]));
        let scored = ask(0, &empty, &choice, &lessons, on()).expect("the gate is on");
        assert!(
            scored.verdict.decision_reply_empty,
            "an empty reply must be marked as an empty reply"
        );
        assert!(
            !scored.verdict.decision_call_failed,
            "a reply that ARRIVED is not a call-level failure — compressing the two voids real units"
        );
        assert!(
            scored.decision_call_error.is_none(),
            "an answer has no error to name, so nothing may be reported as one"
        );
        assert_eq!(
            scored.verdict.pick.as_deref(),
            Some("A"),
            "an empty reply takes the first remaining option and is SCORED, as the tested run did"
        );

        // A call that never answered at all. This one cannot be scored.
        let broken = Arc::new(SideProvider::new(vec![
            ("retry later", Ok("PREFER A: it loops")),
            ("Map:", Err("the gateway closed the connection")),
        ]));
        let void = ask(0, &broken, &choice, &lessons, on()).expect("the gate is on");
        assert!(
            void.verdict.decision_call_failed,
            "a call-level failure is what makes the unit retryable/void"
        );
        assert!(
            !void.verdict.decision_reply_empty,
            "nothing arrived, so there is no empty reply to report"
        );
        let reason = void
            .decision_call_error
            .as_deref()
            .expect("a failed call must carry its reason, or a retry cannot say what failed");
        assert!(
            reason.contains("the gateway closed the connection"),
            "the underlying cause travels into the named reason, so a retry names what failed; \
             got {reason:?}"
        );
        assert!(
            void.verdict.decision_failed,
            "the union flag still reports both halves, so a replay keeps reading one field"
        );
    }

    /// A reply with no usable label still produces a pick — flagged as the fallback (§9.2 / A.6).
    #[test]
    fn a_fallback_pick_is_recorded_as_one() {
        let provider = Arc::new(SideProvider::new(vec![
            ("retry later", Ok("PREFER A: it loops")),
            // Deliberately free of any A–F letter: a reply that merely *contained* a label would be
            // a model pick, and this test is about the fallback.
            ("Map:", Ok("???")),
        ]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert_eq!(
            consultation.verdict.pick.as_deref(),
            Some("A"),
            "an unusable reply takes the first remaining option"
        );
        assert!(
            consultation.verdict.fell_back,
            "the flag is what keeps a parser failure from reading as agreement"
        );
        assert!(consultation.record.fell_back);
    }

    /// An answered `not relevant` is a spent call with nothing to say — never "unanswered".
    #[test]
    fn a_not_relevant_answer_is_a_spent_call_and_not_unanswered() {
        let provider = Arc::new(SideProvider::new(vec![(
            "retry later",
            Ok("this lesson does not apply"),
        )]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert_eq!(consultation.record.calls.directive, 1, "the call was spent");
        assert!(consultation.verdict.directives.is_empty());
        assert!(
            consultation.verdict.dropped.is_empty(),
            "declining is not a refused directive"
        );
        assert!(
            consultation.unanswered.is_empty(),
            "the lesson ANSWERED; it simply had nothing to say"
        );
    }

    /// A call that failed is spent but unanswered — the two absences counted apart.
    #[test]
    fn a_failed_call_is_spent_and_unanswered() {
        let provider = Arc::new(SideProvider::new(vec![(
            "retry later",
            Err("the transport refused"),
        )]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert_eq!(
            consultation.record.calls.directive, 1,
            "a dispatched call is spent even when it fails"
        );
        assert_eq!(
            consultation.unanswered,
            vec!["l1".to_string()],
            "the lesson never answered, which is a different fact from `not relevant`"
        );
        assert_eq!(
            consultation.record.prompt_tokens, 0,
            "a call that produced no answer billed no tokens"
        );
    }

    /// #640 item 3b: **a failed directive call is recorded as its own code**, never as
    /// `nothing-relevant`.
    ///
    /// This is the whole point of the change. `nothing-relevant` is the code for "the lessons were
    /// asked and declined" — the mechanism working, the 41 % #640 note 36788 measured. A call that
    /// died at the transport is the opposite fact: a broken unit whose arm measured nothing. The two
    /// used to write the same record, so an A/B on a dead endpoint reported a diluted arm instead of
    /// a void run.
    #[test]
    fn a_failed_directive_call_is_recorded_as_unanswered_not_as_declined() {
        let provider = Arc::new(SideProvider::new(vec![(
            "retry later",
            Err("the transport refused"),
        )]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert!(
            consultation.verdict.directives.is_empty(),
            "the call produced nothing, so nothing stands"
        );
        assert_eq!(
            consultation.record.inert_reason.as_deref(),
            Some(INERT_DIRECTIVE_UNANSWERED),
            "the code must name the unanswered call, not the declining lesson set. record: {}",
            consultation.record.to_value()
        );
        assert_ne!(
            consultation.record.inert_reason.as_deref(),
            Some(ChoiceRecord::INERT_NOTHING_RELEVANT),
            "a dead endpoint must never read as a lesson set that had nothing to say"
        );
        // The other half of item 3b: the Err is PRINTED with its reason rather than dropped at the
        // join. The line function is exercised directly because a unit test cannot read its own
        // process's stderr without serialising every other test's output.
        let line = directive_problem_line(0, "l1", "failed: the transport refused");
        assert!(
            line.contains("choice 0") && line.contains("l1") && line.contains("the transport"),
            "the diagnostic must name the choice, the lesson and the cause; got {line:?}"
        );
    }

    /// The other half of the same silence: a store that could not be LOADED now says so.
    ///
    /// #640's scored run recorded zero choices while the agent was on, and nothing in the output
    /// distinguished "the store failed to load" from "the store holds nothing to say". The consult
    /// path is deliberately silent (a lesson is an optimisation), so the error used to leave through
    /// `.ok()` and be printed nowhere. `consult_recovery` still answers `None` — it must not fail a
    /// run it is meant to serve — but it prints this line first, which is what makes the breakage
    /// attributable after the fact.
    #[test]
    fn a_store_that_cannot_be_loaded_is_named_not_swallowed() {
        let line = store_problem_line(
            "jack-lessons/app/A1/recovery",
            "the lesson seed for jack-lessons/app/A1/recovery holds a generation but no pointer",
        );
        assert!(
            line.contains("jack-lessons/app/A1/recovery"),
            "the line must name the scope that failed, or an operator cannot tell WHICH store broke; \
             got {line:?}"
        );
        assert!(
            line.contains("failed to load"),
            "it must say the store failed to LOAD rather than reading as a lesson that declined; \
             got {line:?}"
        );
        assert!(
            line.contains("pointer"),
            "the underlying reason must survive into the line, not be summarised away; got {line:?}"
        );
    }

    /// #721: a reply that opened with a verb and was still unusable is WRITTEN DOWN, not only
    /// counted.
    ///
    /// The variant is the count; this line is the evidence. The two failure modes it has to tell
    /// apart are a truncated instruction and an option NAME where a letter belonged, and neither is
    /// reconstructible from a number that went up. It goes through the debug seam, so this test
    /// asserts the rendered line rather than a captured sink — the same reason its two siblings do.
    #[test]
    fn a_malformed_directive_reply_is_logged_with_what_the_model_wrote() {
        // The exact shape #721 was filed about: the model answers with the option's name.
        let raw = "PREFER read-the-docs: it explains the loop";
        let line = malformed_directive_line(7, "l1", raw);
        assert!(
            line.contains("choice 7") && line.contains("l1"),
            "the line must name the choice and the lesson, or an operator cannot find the call; \
             got {line:?}"
        );
        assert!(
            line.contains("read-the-docs"),
            "the raw reply must survive into the line: it is the whole evidence for WHICH malformed \
             shape the model produced; got {line:?}"
        );
        assert!(
            line.contains("malformed"),
            "it must say malformed rather than reading as a lesson that declined; got {line:?}"
        );
        // The other arm of the same variant: a verb line with no colon at all.
        let truncated = malformed_directive_line(7, "l1", "AVOID A");
        assert!(
            truncated.contains("AVOID A"),
            "a truncated verb line is logged verbatim too; got {truncated:?}"
        );
    }

    /// The debug file is the OPERATOR's surface and outlives the session, so a reply that happened
    /// to echo a credential must not reach it. The line redacts through `redact_for_log` instead of
    /// logging the raw text (#721, and the same promise `#680` made for `Bash`).
    #[test]
    fn a_malformed_directive_reply_does_not_carry_a_credential_into_the_log() {
        let line = malformed_directive_line(
            0,
            "l1",
            "PREFER A: my key is AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        );
        assert!(
            !line.contains("wJalrXUtnFEMI"),
            "the secret must be masked before it reaches the debug file; got {line:?}"
        );
        assert!(
            line.contains("[REDACTED]"),
            "the redaction must be visible as a mask rather than the value vanishing; got {line:?}"
        );
    }

    /// #640: the `match=` field is a RAW comparison of the lesson's trigger with the situation this
    /// decision is in — the fact the A/B splits directives on.
    ///
    /// The measured failure: every wrong applied PREFER came from a lesson whose `when` names a
    /// DIFFERENT situation. Nothing in the tree reported that, so an arm could not tell a
    /// right-situation directive from an other-situation one.
    #[test]
    fn an_other_situation_lesson_is_a_mismatch() {
        let situations = recovery_situations();
        // The decision is in `invalid tool call`; the lesson's trigger names a repetition loop.
        let matched = situation_match(
            &situations,
            SITUATION_INVALID_TOOL_CALL,
            "a repetition loop, first time asked, budget high",
        );
        assert_eq!(
            matched,
            Some(false),
            "a cue naming a different closed situation must be a MISMATCH, which is the bucket the \
             wrong-application count lives in"
        );
        let same = situation_match(
            &situations,
            SITUATION_INVALID_TOOL_CALL,
            "an invalid tool call, first time asked, budget high",
        );
        assert_eq!(
            same,
            Some(true),
            "and the same situation must read as a match, or the field cannot discriminate"
        );
    }

    /// The three ways the comparison is IMPOSSIBLE answer `unknown` — never `no`.
    ///
    /// This is the distinction the whole line depends on: filling the other-situation bucket with
    /// lessons that named nothing would corrupt the very count the harness weighs.
    #[test]
    fn an_uncomparable_situation_is_unknown_and_never_a_mismatch() {
        let situations = recovery_situations();
        // 1. Code could not place this decision in the closed list (a `file-not-found`, say).
        assert_eq!(
            situation_match(&situations, "", "a repetition loop"),
            None,
            "no current situation means no comparison, not a mismatch"
        );
        // 2. The cue names no situation in the closed list at all.
        assert_eq!(
            situation_match(&situations, SITUATION_INVALID_TOOL_CALL, "a call failed"),
            None,
            "an unscoped cue named nothing to compare, which is not the same as naming another"
        );
        // 3. The domain has no closed list.
        assert_eq!(
            situation_match(&[], SITUATION_INVALID_TOOL_CALL, "an invalid tool call"),
            None,
            "a domain with no closed list cannot classify anything"
        );
    }

    /// THE DEFAULT RUN. The `match=` comparison is independent of whether [`SituationRule`] is
    /// armed, which is the whole point: `JACK_REASONING_SITUATION_MATCH` ships **off**, so the #640
    /// A/B runs with the guard unarmed — and a line that only reported the guard's verdict would
    /// print nothing at all on exactly the runs being measured.
    #[test]
    fn a_default_run_still_reports_the_mismatch_and_says_the_rule_is_off() {
        let situations = recovery_situations();
        let cue = "a repetition loop, first time asked, budget high";
        let line = directive_situation_line(
            7,
            DirectiveVerb::Prefer,
            "l1",
            cue,
            SITUATION_INVALID_TOOL_CALL,
            situation_match(&situations, SITUATION_INVALID_TOOL_CALL, cue),
            // Off is the shipped state: the guard would not act on this directive.
            false,
        );
        assert!(
            line.contains("match=no"),
            "the raw comparison must be reported with the rule unarmed; got {line:?}"
        );
        assert!(
            line.contains("rule=off"),
            "the guard's own arming is a SEPARATE field, so it cannot gate the comparison; got \
             {line:?}"
        );
        // Every field the A/B reads, by name: a prefix-only grep would accept a useless line.
        for field in [
            "choice 7",
            "verb=prefer",
            "lesson=l1",
            "lesson_when=",
            "current=",
        ] {
            assert!(
                line.contains(field),
                "the line must carry `{field}`; got {line:?}"
            );
        }
        assert!(
            line.contains("invalid tool call") && line.contains("repetition loop"),
            "both situations must be legible, or an operator cannot see WHICH pair mismatched; got \
             {line:?}"
        );
    }

    /// The other arm: an armed rule on the same directive, and an AVOID, so neither the verb nor the
    /// `rule=` value is hard-coded in the line.
    #[test]
    fn an_armed_rule_and_an_avoid_render_their_own_words() {
        let situations = recovery_situations();
        let cue = "an invalid tool call, asked before, budget low";
        let line = directive_situation_line(
            2,
            DirectiveVerb::Avoid,
            "l9",
            cue,
            SITUATION_INVALID_TOOL_CALL,
            situation_match(&situations, SITUATION_INVALID_TOOL_CALL, cue),
            true,
        );
        assert!(
            line.contains("match=yes") && line.contains("rule=armed"),
            "a same-situation lesson under an armed rule must read match=yes rule=armed; got \
             {line:?}"
        );
        assert!(
            line.contains("verb=avoid"),
            "the verb must be the directive's own; got {line:?}"
        );
    }

    /// `unknown` is rendered as its own word, so a reader can never mistake "no comparison was
    /// possible" for "the situations differed".
    #[test]
    fn an_impossible_comparison_renders_as_unknown() {
        let line = directive_situation_line(
            0,
            DirectiveVerb::Prefer,
            "l1",
            "a call failed",
            // A `file-not-found` cannot be placed in the closed list, so the current side is empty.
            "",
            situation_match(&recovery_situations(), "", "a call failed"),
            false,
        );
        assert!(
            line.contains("match=unknown"),
            "an absent comparison must not render as a mismatch; got {line:?}"
        );
    }

    /// The other direction of the same distinction: an ANSWERED `not relevant` keeps the
    /// `nothing-relevant` code, so the new code does not swallow the measurement it was built for.
    #[test]
    fn an_answered_not_relevant_still_reads_as_declined() {
        let provider = Arc::new(SideProvider::new(vec![(
            "retry later",
            Ok("this lesson does not apply"),
        )]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert_eq!(
            consultation.record.inert_reason.as_deref(),
            Some(ChoiceRecord::INERT_NOTHING_RELEVANT),
            "a lesson that WAS heard from and declined is the note's 41 %, not a fault. record: {}",
            consultation.record.to_value()
        );
    }

    /// A call ABANDONED at the group ceiling is recorded as unanswered too, and is named apart from
    /// a failed one **in its diagnostic**, because the remedies are opposite: retry the endpoint, or
    /// raise `JACK_REASONING_DIRECTIVE_MS`.
    #[test]
    fn an_abandoned_directive_call_is_unanswered_and_says_which_ceiling() {
        let provider = Arc::new(
            SideProvider::new(vec![("retry later", Ok("PREFER A: it loops"))])
                // Slower than the ceiling below, so the join abandons it rather than waiting.
                .sleeping(Duration::from_millis(250)),
        );
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let mut choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        // A whole-choice budget large enough that the choice is not overrun, while the DIRECTIVE
        // ceiling is far below the call's 250 ms. That isolates the abandonment from the separate
        // whole-choice overrun arm.
        choice.domain.bounds.latency = LatencyBound::Budget {
            choice_ms: 60_000,
            directive_ms: 5,
            decision_ms: 60_000,
        };
        // The gate is on and the domain declares `TodaysPath`, so no decision call is made and the
        // record is inert — the state in which the code is read.
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert!(
            !consultation.verdict.abstained,
            "the directive ceiling was cut off, not the whole choice: this is the abandonment arm"
        );
        assert_eq!(
            consultation.record.calls.directive, 1,
            "the abandoned call is still spent — the provider was asked and did the work"
        );
        assert_eq!(
            consultation.unanswered,
            vec!["l1".to_string()],
            "nothing arrived, so the lesson was never heard from"
        );
        assert_eq!(
            consultation.record.inert_reason.as_deref(),
            Some(INERT_DIRECTIVE_UNANSWERED),
            "an abandoned call is a broken unit, not a lesson set with nothing to say. record: {}",
            consultation.record.to_value()
        );
        let line = directive_problem_line(0, "l1", "was abandoned at its 5 ms group ceiling");
        assert!(
            line.contains("5 ms group ceiling"),
            "the diagnostic must name the number the operator has to raise; got {line:?}"
        );
    }

    /// The overrun abstains, names the overrun, and still journals what it spent (§8.3).
    #[test]
    fn an_overrun_abstains_with_its_reason_and_journals_the_cost() {
        let provider = Arc::new(SideProvider::new(vec![(
            "retry later",
            Ok("PREFER A: it loops"),
        )]));
        let lessons = vec![lesson_saying("l1", "retry later", Some("retry"), None)];
        let mut choice = choice_of(vec![alternative("A", "retry"), alternative("B", "narrow")]);
        // A zero budget is overrun by any elapsed time, so the arm is reached deterministically.
        choice.domain.bounds.latency = LatencyBound::Budget {
            choice_ms: 0,
            directive_ms: 8_000,
            decision_ms: 8_000,
        };
        let consultation = ask(0, &provider, &choice, &lessons, on()).expect("the gate is on");
        assert!(consultation.verdict.abstained, "an overrun abstains");
        let reason = consultation
            .verdict
            .abstain_reason
            .as_deref()
            .expect("the reason is named, not inferred");
        assert!(
            reason.contains("overran"),
            "the reason must name the overrun so the abstain share is attributable; got {reason:?}"
        );
        assert!(
            consultation.verdict.pick.is_none(),
            "an abstention picks nothing"
        );
        assert!(consultation.record.abstained);
        assert_eq!(
            consultation.record.calls.directive, 1,
            "the record keeps the cost the overrun already paid"
        );
        // A4: the record keeps what the DIRECTIVES said even though the verdict hands the choice
        // back. Erasing it made "the budget ran out" and "the calls said nothing" indistinguishable
        // after the fact, and threw away the work the overrun had already been billed for.
        assert_eq!(
            consultation.record.directives.len(),
            1,
            "the directive the call produced is journalled, not discarded on overrun"
        );
        assert_eq!(consultation.record.directives[0].label, "A");
        // The abstain VALUE still carries nothing: it is the hand-back today's path acts on, and a
        // pick there would be a decision the overrun was supposed to prevent.
        assert!(
            consultation.record.abstain_reason.is_some(),
            "the record names its own overrun rather than relying on the verdict"
        );
    }

    // --- the review's blockers and gaps, each pinned --------------------------------

    /// B1: the COLD START is not stale. A scope that has never had a pointer, loaded as the empty
    /// set, must report `Unchanged` at commit time — otherwise its first candidate is stored
    /// `rejected-stale` and the pointer never moves, so no scope could ever get its first live set.
    /// The whole first-adoption path follows from this one branch.
    #[test]
    fn the_cold_start_commit_is_not_stale() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        let loaded = LessonSet::load(&store, scope.clone()).unwrap();
        assert_eq!(
            loaded.generation(),
            None,
            "the cold start has no generation"
        );

        assert_eq!(
            loaded.reload_if_moved(&store).unwrap(),
            Reload::Unchanged,
            "pointer None and generation None is the cold start, not a moved pointer"
        );

        // And the cold start's first candidate can then be committed like any other.
        let candidate = store
            .append_generation(
                &scope,
                vec![a_lesson("l0")],
                Some("fail-1".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        assert_eq!(candidate.gen, 1, "the first generation of a scope is 1");
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        assert_eq!(
            LessonSet::load(&store, scope).unwrap().generation(),
            Some(1),
            "the first candidate is live, which is what the cold-start branch protects"
        );
    }

    /// B1, the other half: a pointer that was REMOVED after this lane loaded a set is still stale.
    /// The fix must not turn "the pointer vanished" into "nothing moved".
    #[test]
    fn a_vanished_pointer_after_a_load_is_still_stale() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        let loaded = LessonSet::load(&store, scope.clone()).unwrap();
        assert_eq!(loaded.generation(), Some(1));

        // A peer removes the pointer by writing a scope state with none — the file store's shape.
        let bare = MemoryLessonStore::new();
        bare.put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        assert!(
            matches!(loaded.reload_if_moved(&bare).unwrap(), Reload::Moved { .. }),
            "a loaded set whose pointer vanished is stale, not unchanged"
        );
    }

    /// B2: allocation is atomic — concurrent writers on one scope get DISTINCT numbers. Without
    /// the lock both compute max+1 and the loser's generation is silently dropped by the reader.
    #[test]
    fn concurrent_appends_on_one_scope_never_share_a_number() {
        let root =
            std::env::temp_dir().join(format!("jack-640-race-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&root);
        let store = std::sync::Arc::new(LessonFileStore::open(&root));
        let scope = store_scope();

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = std::sync::Arc::clone(&store);
                let scope = scope.clone();
                std::thread::spawn(move || {
                    store
                        .append_generation(
                            &scope,
                            vec![a_lesson(&format!("l{i}"))],
                            Some(format!("fail-{i}")),
                            JACK_LESSONS_PER_SET,
                        )
                        .unwrap()
                        .gen
                })
            })
            .collect();
        let mut numbers: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        numbers.sort_unstable();
        assert_eq!(
            numbers,
            (1..=8).collect::<Vec<u64>>(),
            "eight concurrent writers take eight distinct numbers"
        );
        assert_eq!(
            store.generations(&scope).unwrap().len(),
            8,
            "and every one of them is readable afterwards"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// G1: a generation can be loaded by NUMBER without the pointer moving, which is how the trial
    /// runs a candidate while the incumbent stays live.
    #[test]
    fn a_stored_generation_loads_by_number_without_moving_the_pointer() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["old"]))
            .unwrap();
        store
            .put_generation(&scope, &a_generation(2, &["new"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let candidate = LessonSet::from_generation(&store, scope.clone(), 2).unwrap();
        assert_eq!(candidate.generation(), Some(2));
        assert_eq!(
            candidate
                .lessons()
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["new"],
            "the candidate's own lessons are loaded"
        );
        assert_eq!(
            store.pointer(&scope).unwrap().unwrap().live,
            1,
            "and the pointer still names the incumbent — a trial is not a commit"
        );
        assert!(
            matches!(
                LessonSet::from_generation(&store, scope, 9),
                Err(StoreError::MissingGeneration { gen: 9, .. })
            ),
            "a number the store does not hold is refused rather than invented"
        );
    }

    /// G2: a generation's trial score is its own record and the LAST one wins, so a score is
    /// updated without editing the immutable lesson list.
    #[test]
    fn a_trial_score_is_its_own_record_and_the_last_one_wins() {
        let root =
            std::env::temp_dir().join(format!("jack-640-trial-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(&root);
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        assert_eq!(
            store.trial_of(&scope, 1).unwrap(),
            Trial::default(),
            "no score yet is an all-zero trial, not an error"
        );

        let first = Trial {
            successes: 1,
            tasks: 2,
            matched_tasks: 2,
        };
        store.put_trial(&scope, 1, first).unwrap();
        let second = Trial {
            successes: 3,
            tasks: 4,
            matched_tasks: 4,
        };
        store.put_trial(&scope, 1, second).unwrap();
        assert_eq!(
            store.trial_of(&scope, 1).unwrap(),
            second,
            "the last written score is the one read back"
        );
        assert_eq!(
            store.generations(&scope).unwrap()[0].lessons.len(),
            1,
            "and the generation's lesson list is untouched by a score update"
        );
        assert!(
            matches!(
                store.put_trial(&scope, 7, first),
                Err(StoreError::MissingGeneration { gen: 7, .. })
            ),
            "a score for a generation that is not stored is refused"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// G3: a generation carries a lifecycle status, last write wins, defaulting to `candidate`.
    #[test]
    fn a_generation_status_is_recorded_and_last_write_wins() {
        let root = std::env::temp_dir().join(format!(
            "jack-640-status-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(&root);
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        assert_eq!(
            store.status_of(&scope, 1).unwrap(),
            GenerationStatus::Candidate,
            "a freshly stored generation is a candidate"
        );

        store
            .put_status(&scope, 1, GenerationStatus::Rejected, None)
            .unwrap();
        assert_eq!(
            store.status_of(&scope, 1).unwrap(),
            GenerationStatus::Rejected
        );

        store
            .put_status(&scope, 1, GenerationStatus::Adopted, None)
            .unwrap();
        assert_eq!(
            store.status_of(&scope, 1).unwrap(),
            GenerationStatus::Adopted,
            "the last status written is the one read back"
        );
        for status in [
            GenerationStatus::Candidate,
            GenerationStatus::Adopted,
            GenerationStatus::Rejected,
            GenerationStatus::RejectedStale,
        ] {
            assert_eq!(
                GenerationStatus::from_stored(status.as_str()).unwrap(),
                status,
                "every status round-trips through its stored spelling"
            );
        }
        assert!(
            GenerationStatus::from_stored("triumphant").is_err(),
            "an unknown status is reported, not defaulted to candidate"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// S1: ONLY a truncated FINAL line is tolerated. A bad line in the middle is corruption, and
    /// skipping it can hide a generation number that max+1 would then hand out again.
    #[test]
    fn only_a_truncated_final_line_is_tolerated() {
        let root =
            std::env::temp_dir().join(format!("jack-640-trunc-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(&root);
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        let path = store.path_for(&scope);

        // A truncated tail is what a crash leaves: the earlier record still reads.
        let mut body = std::fs::read_to_string(&path).unwrap();
        body.push_str("{\"record\":\"generation\",\"gen\":2,\"lessons\":[{\"id\"");
        std::fs::write(&path, &body).unwrap();
        assert_eq!(
            store.generations(&scope).unwrap().len(),
            1,
            "the truncated FINAL line is dropped and the whole line before it survives"
        );

        // A corrupt line with a good one after it is not a crash shape: refuse it.
        std::fs::write(&path, "not json\n{\"record\":\"pointer\",\"live\":1}\n").unwrap();
        assert!(
            matches!(store.generations(&scope), Err(StoreError::Malformed(_))),
            "an unparseable line that is not the final one is corruption, not a crash tail"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// S3: the scope-to-file mapping is INJECTIVE. A lossy sanitiser mapped `a/b` and `a_b` to one
    /// file, which would have shared generations numbers between two unrelated scopes.
    #[test]
    fn two_distinct_scopes_never_share_a_file() {
        let store = LessonFileStore::open("/tmp/jack-640-injective");
        let scope = |project: &str, role: &str, domain: &str| LessonScope {
            project: project.into(),
            role: role.into(),
            domain: domain.into(),
        };
        let pairs = [
            (scope("a/b", "r", "d"), scope("a_b", "r", "d")),
            (scope("a%b", "r", "d"), scope("a/b", "r", "d")),
            (scope("a~b", "c", "d"), scope("a", "b~c", "d")),
        ];
        for (left, right) in pairs {
            assert_ne!(
                store.path_for(&left),
                store.path_for(&right),
                "{} and {} must not collide",
                left.lesson_domain(),
                right.lesson_domain()
            );
        }
        assert_eq!(
            store.path_for(&scope("jack", "jack-dev", "recovery")),
            store.path_for(&scope("jack", "jack-dev", "recovery")),
            "and one scope always maps to one file"
        );
    }

    /// S3: a round-trip through the file store really does keep two scopes apart, not just their
    /// names — the end-to-end version of the injectivity proof above.
    #[test]
    fn two_scopes_round_trip_through_separate_files() {
        let root = std::env::temp_dir().join(format!(
            "jack-640-two-scopes-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let store = LessonFileStore::open(&root);
        let first = LessonScope {
            project: "a/b".into(),
            role: "r".into(),
            domain: "d".into(),
        };
        let second = LessonScope {
            project: "a_b".into(),
            role: "r".into(),
            domain: "d".into(),
        };
        store
            .put_generation(&first, &a_generation(1, &["first"]))
            .unwrap();
        store
            .put_generation(&second, &a_generation(1, &["second"]))
            .unwrap();
        assert_eq!(store.generations(&first).unwrap()[0].lessons[0].id, "first");
        assert_eq!(
            store.generations(&second).unwrap()[0].lessons[0].id,
            "second"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// S2: the INCUMBENT must also clear the minimum sample. Checking only the challenger let an
    /// incumbent at 1-of-1 outrank a comparable challenger at 7-of-8.
    #[test]
    fn best_never_ranks_an_incumbent_below_the_minimum_sample() {
        let mut incumbent = a_generation(1, &["a"]);
        incumbent.trial = Trial {
            successes: 1,
            tasks: 1,
            matched_tasks: 1,
        };
        let mut challenger = a_generation(2, &["b"]);
        challenger.trial = Trial {
            successes: 7,
            tasks: 8,
            matched_tasks: 8,
        };
        assert_eq!(
            best_of(&incumbent, &challenger, 5),
            2,
            "a 1-of-1 incumbent is not ranked against a comparable 7-of-8 challenger"
        );

        // Neither comparable: nothing is ranked, and the earlier generation is named so the
        // pointer cannot oscillate between two unmeasured sets.
        let mut small = a_generation(3, &["c"]);
        small.trial = Trial {
            successes: 2,
            tasks: 2,
            matched_tasks: 2,
        };
        assert_eq!(best_of(&incumbent, &small, 5), 1);
    }

    /// S3: a taken number is a REFUSED WRITE with its own error, not a "malformed line" — the
    /// caller re-reads and allocates again, rather than reporting corruption.
    #[test]
    fn a_taken_generation_number_is_a_refused_write() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        assert!(
            matches!(
                store.put_generation(&scope, &a_generation(1, &["other"])),
                Err(StoreError::NumberTaken { gen: 1, .. })
            ),
            "the duplicate is its own variant, not Malformed"
        );
    }

    // -----------------------------------------------------------------------------------------
    // B2b: compare-and-set commit. The stale check is INSIDE the lock, so a peer lane moving the
    // pointer between this lane's measurement and its commit refuses the commit instead of being
    // overwritten by it.
    // -----------------------------------------------------------------------------------------

    fn temp_root() -> std::path::PathBuf {
        // A counter, not `line!()`: `line!()` here is this function's own line, so every caller
        // would get the SAME path and the `remove_dir_all` below would delete a sibling's root.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nth = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("jack-640-cas-{}-{nth}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    /// Two lanes on one scope. Lane A measures generation 1 as live and commits its candidate;
    /// lane B measured the SAME generation 1 but now finds A's commit there, so its own commit is
    /// refused as stale — and its candidate is still stored and numbered.
    #[test]
    fn two_lanes_race_and_the_second_commit_is_refused() {
        let root = temp_root();
        let lane_a = LessonFileStore::open(root.join(LESSONS_DIR));
        let lane_b = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        lane_a
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        lane_a
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: 1,
                    best: 1,
                },
                None,
            )
            .unwrap();
        // Both lanes now hold the same live generation in their loaded set.
        assert_eq!(lane_b.pointer(&scope).unwrap().unwrap().live, 1);

        // Lane A commits its trialled candidate.
        lane_a
            .put_generation(&scope, &a_generation(2, &["l1"]))
            .unwrap();
        lane_a
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: 2,
                    best: 2,
                },
                Some(1),
            )
            .unwrap();

        // Lane B was trialled against generation 1 too, and tries to commit generation 3.
        lane_b
            .put_generation(&scope, &a_generation(3, &["l2"]))
            .unwrap();
        let refused = lane_b.commit_pointer(
            &LessonPointer {
                scope: scope.clone(),
                live: 3,
                best: 3,
            },
            Some(1),
        );
        assert!(
            matches!(
                refused,
                Err(StoreError::Stale {
                    expected: Some(1),
                    found: Some(2),
                    ..
                })
            ),
            "the second commit is refused against the state it measured: {refused:?}"
        );
        assert_eq!(
            lane_b.pointer(&scope).unwrap().unwrap().live,
            2,
            "the refused commit did not move the pointer"
        );
        assert_eq!(
            lane_b.generations(&scope).unwrap().len(),
            3,
            "the refused candidate stays stored and numbered (§6.4 S4)"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The cold start is a compare too: `expected_live = None` succeeds only while no pointer has
    /// ever been written. If one has, it is stale rather than a silent overwrite.
    #[test]
    fn the_cold_start_commit_expects_an_absent_pointer() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: 1,
                    best: 1,
                },
                None,
            )
            .unwrap();
        assert_eq!(store.pointer(&scope).unwrap().unwrap().live, 1);

        let refused = store.commit_pointer(
            &LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            },
            None,
        );
        assert!(
            matches!(
                refused,
                Err(StoreError::Stale {
                    expected: None,
                    found: Some(1),
                    ..
                })
            ),
            "a cold-start commit over a written pointer is stale: {refused:?}"
        );
    }

    // -----------------------------------------------------------------------------------------
    // N1: a crash tail must not poison the file. A truncated final line is legal to READ (S1), but
    // appending onto it would make one line out of two records, and that line is not final any
    // more — so the reader would refuse the whole file.
    // -----------------------------------------------------------------------------------------

    #[test]
    fn a_crash_tail_does_not_poison_the_next_write() {
        let root = temp_root();
        let store = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_generation(&scope, &a_generation(2, &["l1"]))
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        // A crash: a partial record with no trailing newline.
        let path = store.path_for(&scope);
        let mut body = std::fs::read_to_string(&path).unwrap();
        body.push_str("{\"record\":\"pointer\",\"scope\":");
        std::fs::write(&path, &body).unwrap();

        // The next write must cut the tail first, not append onto it.
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 2,
                best: 2,
            })
            .unwrap();
        assert_eq!(
            store.pointer(&scope).unwrap().unwrap().live,
            2,
            "the pointer committed after a crash tail is live"
        );
        assert_eq!(
            store.generations(&scope).unwrap().len(),
            2,
            "and the scope still reads"
        );

        // And another append after that is still readable, which is what "not poisoned" means.
        store.put_trial(&scope, 2, Trial::default()).unwrap();
        assert_eq!(
            store.pointer(&scope).unwrap().unwrap().live,
            2,
            "a later append reads the file it just wrote"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------------------------
    // The small items.
    // -----------------------------------------------------------------------------------------

    /// `bump_trial` is read-add-write in ONE locked section, so two live runs both count. Writing
    /// an absolute trial back would lose one of them.
    #[test]
    fn bump_trial_accumulates_under_the_lock() {
        let root = temp_root();
        let store = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        let first = store.bump_trial(&scope, 1, 1, 1, 1).unwrap();
        assert_eq!(
            first,
            Trial {
                successes: 1,
                tasks: 1,
                matched_tasks: 1,
            }
        );
        let second = store.bump_trial(&scope, 1, 0, 1, 0).unwrap();
        assert_eq!(
            second,
            Trial {
                successes: 1,
                tasks: 2,
                matched_tasks: 1,
            },
            "the second run adds to the first rather than replacing it"
        );
        assert_eq!(store.trial_of(&scope, 1).unwrap(), second);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The status record carries HOW the paired trial ended — **both sides** — so an adoption is
    /// auditable after the fact (§9.5), not just that it happened.
    #[test]
    fn a_status_record_carries_the_paired_trial_result() {
        let root = temp_root();
        let store = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        assert_eq!(
            store.paired_of(&scope, 1).unwrap(),
            None,
            "nothing recorded yet"
        );
        let paired = PairedOutcome {
            incumbent_gen: Some(1),
            incumbent: Some(Attempt {
                outcome: Outcome::Stuck,
                steps: 40,
            }),
            candidate: Attempt {
                outcome: Outcome::Completed,
                steps: 12,
            },
        };
        store
            .put_status(&scope, 1, GenerationStatus::Adopted, Some(paired))
            .unwrap();
        assert_eq!(
            store.status_of(&scope, 1).unwrap(),
            GenerationStatus::Adopted
        );
        assert_eq!(
            store.paired_of(&scope, 1).unwrap(),
            Some(paired),
            "both sides of the trial are recorded with the status"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The paired record names the generation it measured against, so a rejection can be told from
    /// a trial against a set the pointer had already left. A one-sided record predates the
    /// incumbent's side and is refused rather than read as a guess.
    #[test]
    fn a_one_sided_paired_record_is_refused() {
        let legacy = serde_json::json!({ "outcome": "stuck", "steps": 40 });
        assert!(
            matches!(
                PairedOutcome::from_value(&legacy),
                Err(StoreError::Malformed(_))
            ),
            "a record without the incumbent's side must not be read as if it had one"
        );
    }

    /// `best` names a generation, so it must be one that is stored (S3): a recorded best that is
    /// not there makes a revert an unloadable pointer.
    #[test]
    fn a_pointer_whose_best_is_not_stored_is_refused() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        let refused = store.put_pointer(&LessonPointer {
            scope: scope.clone(),
            live: 1,
            best: 7,
        });
        assert!(
            matches!(refused, Err(StoreError::MissingGeneration { gen: 7, .. })),
            "the recorded best must be stored: {refused:?}"
        );
        assert_eq!(
            store.pointer(&scope).unwrap(),
            None,
            "and the pointer did not move"
        );
    }

    /// A valid-JSON line that is not the record it claims to be is CORRUPTION unless it is the
    /// final line. Skipping it in the middle would hide a generation number, and `max + 1` would
    /// then hand that number out again — the reuse §6.3 forbids.
    #[test]
    fn a_mid_file_line_that_is_not_a_generation_is_corruption() {
        let root = temp_root();
        let store = LessonFileStore::open(root.join(LESSONS_DIR));
        let scope = store_scope();
        store
            .put_generation(&scope, &a_generation(1, &["l0"]))
            .unwrap();
        store
            .put_generation(&scope, &a_generation(2, &["l1"]))
            .unwrap();

        // A valid-JSON line that claims to be a generation but has no number, in the MIDDLE.
        let path = store.path_for(&scope);
        let body = std::fs::read_to_string(&path).unwrap();
        let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
        lines.insert(1, "{\"record\":\"generation\"}".to_string());
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();

        let read = store.generations(&scope);
        assert!(
            matches!(read, Err(StoreError::Malformed(_))),
            "a mid-file non-generation is an error, not skipped: {read:?}"
        );

        // The SAME line at the END is STILL an error. Only an UNPARSEABLE final line is a crash
        // tail; a well-formed object with a field missing is a schema bug, and a crash cannot
        // produce one.
        let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
        lines.push("{\"record\":\"generation\"}".to_string());
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let read = store.generations(&scope);
        assert!(
            matches!(read, Err(StoreError::Malformed(_))),
            "a schema-bad FINAL line is corruption too: {read:?}"
        );

        // What the tail tolerance is actually for: bytes a crash cut in half. This one does not
        // parse as JSON at all, and the whole records before it still read.
        let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
        lines.push("{\"record\":\"generation\",\"gen\":3,\"lessons\":[{\"id\"".to_string());
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        assert_eq!(
            store.generations(&scope).unwrap().len(),
            2,
            "an unparseable final line is the crash tail S1 tolerates"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------------------------------
    // The LEARNING half — the rewrite, the trial and the adoption (#640 §9.3, §9.5, §6.3).
    // -----------------------------------------------------------------------------------------

    /// The ladder is the merged tuple: two rungs thinking **ON**, the third **OFF** (§9.3, A.7), and
    /// it is the only call in the module that ever thinks on.
    ///
    /// Pinned to [`rewrite_rung_in`] with the effort switch **off**, because that is the ladder this
    /// test is about: the DEFAULT one. Reading it through `rewrite_rung` would let an ambient
    /// `JACK_REASONING_REWRITE_EFFORT` in the environment swap in the two-rung effort ladder and fail
    /// an assertion that has nothing to do with the environment.
    #[test]
    fn the_rewrite_ladder_thinks_on_until_the_last_rung() {
        let first = rewrite_rung_in(false, 0).expect("rung 0 exists");
        assert_eq!(first.0, 5_000);
        assert_eq!(
            first.1,
            CallOptions::side("enabled", REWRITE_TEMPERATURE_TENTHS),
            "the first rung thinks on at the tested rewrite temperature"
        );
        assert_eq!(
            rewrite_rung_in(false, 1).expect("rung 1 exists").1.thinking,
            Some("enabled"),
            "the second rung still thinks on"
        );
        let last = rewrite_rung_in(false, 2).expect("rung 2 exists");
        assert_eq!(last.0, 1_400);
        assert_eq!(
            last.1.thinking,
            Some("disabled"),
            "the third rung thinks off"
        );
        assert!(
            rewrite_rung_in(false, 3).is_none(),
            "the ladder is exactly three rungs"
        );
    }

    /// The effort ladder (#640): ONE thinking rung with room, plus the think-off rung.
    #[test]
    fn the_effort_ladder_is_one_thinking_rung_with_room_and_an_off_rung() {
        // Replayed against the live gateways, both thinking rungs of REWRITE_LADDER came back
        // `finish=length` with EMPTY content on DeepSeek V4.1 Flash and Qwen3.8 Flash Next — about
        // 13k tokens per rewrite for no reply. One thinking rung with the effort hint finished in
        // 3.6k-6.3k with valid JSON, so the ladder gives that rung room instead of a second chance
        // at a cap that starves it.
        assert_eq!(REWRITE_LADDER_EFFORT, [(true, 20_000), (false, 1_400)]);

        let thinking = rewrite_rung_in(true, 0).expect("rung 0 exists");
        assert_eq!(thinking.0, 20_000, "the thinking rung gets the wider cap");
        assert_eq!(thinking.1.thinking, Some("enabled"));
        assert_eq!(
            thinking.1.effort,
            Some("low"),
            "the hint rides the thinking rung"
        );
        assert_eq!(
            thinking.1.temperature_tenths,
            Some(REWRITE_TEMPERATURE_TENTHS),
            "the tested rewrite temperature is unchanged by the ladder"
        );

        let off = rewrite_rung_in(true, 1).expect("rung 1 exists");
        assert_eq!(off.0, 1_400);
        assert_eq!(off.1.thinking, Some("disabled"));
        assert_eq!(
            off.1.effort, None,
            "a thinking-off rung states no reasoning effort: it describes a pass not being made"
        );
        assert!(
            rewrite_rung_in(true, 2).is_none(),
            "the effort ladder is exactly two rungs"
        );
    }

    /// With the switch off — the default — the walked ladder is the tested three rungs.
    #[test]
    fn with_the_switch_off_the_ladder_is_the_tested_three_rungs() {
        assert_eq!(rewrite_ladder(false), &REWRITE_LADDER[..]);
        assert_eq!(rewrite_rung_in(false, 0).expect("rung 0 exists").0, 5_000);
        assert_eq!(rewrite_rung_in(false, 1).expect("rung 1 exists").0, 8_000);
        assert_eq!(
            rewrite_rung_in(false, 2).expect("rung 2 exists").1.thinking,
            Some("disabled")
        );
        assert!(
            rewrite_rung_in(false, 3).is_none(),
            "the default ladder is exactly three rungs"
        );
        // And no rung of it states an effort hint: that is what makes the off state the pre-#640
        // behaviour rather than a differently-shaped request.
        for rung in 0..3 {
            let (_, options) = rewrite_rung_in(false, rung).expect("rung exists");
            assert_eq!(options.effort, None, "rung {rung} must state no effort");
        }
    }

    /// The switch is off unless the value is explicitly truthy, so a typo cannot arm it.
    #[test]
    fn the_effort_switch_is_off_unless_explicitly_truthy() {
        for on in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(
                rewrite_effort_enabled(Some(on)),
                "{on:?} enables the switch"
            );
        }
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("off"),
            Some("disabled"),
            Some("tru"),
            Some("2"),
        ] {
            assert!(
                !rewrite_effort_enabled(off),
                "{off:?} must leave the switch off"
            );
        }
    }

    /// The switch alone is not enough: a wire that cannot honour the hint keeps today's ladder.
    #[test]
    fn the_effort_ladder_applies_only_where_the_wire_accepts_effort() {
        assert!(
            effort_ladder_applies(true, true),
            "switch on + wire honours it"
        );
        assert!(
            !effort_ladder_applies(true, false),
            "switch on but the wire cannot honour the hint -> walk the tested ladder"
        );
        assert!(
            !effort_ladder_applies(false, true),
            "switch off -> walk the tested ladder whatever the wire accepts"
        );
        assert!(!effort_ladder_applies(false, false));
    }

    /// A completed task never triggers a rewrite (§5.1, §5.3): success is not evidence of a wall.
    #[test]
    fn a_completed_task_never_rewrites() {
        let trigger = RewriteTrigger::new(Outcome::Completed, 0, true);
        assert!(!trigger.task_failed());
        assert!(!trigger.fires(), "a success must not teach a lesson (§4.3)");
        assert!(
            !rewrite_permitted(
                ReasoningSettings {
                    gate: true,
                    parts: false,
                    fixed_rule: false,
                    situation_match: false,
                    ..Default::default()
                },
                RunKind::Training,
                trigger,
            ),
            "even with the gate on, a completed task does not rewrite"
        );
    }

    /// Exactly **one** rewrite per failed task (§6.3): the parse ladder is one rewrite retried.
    #[test]
    fn one_rewrite_per_failed_task() {
        let first = RewriteTrigger::new(Outcome::Stuck, 0, true);
        assert!(first.fires(), "a failed task rewrites once");
        let spent = RewriteTrigger::new(Outcome::Stuck, MAX_REWRITES_PER_TASK, true);
        assert!(
            !spent.fires(),
            "the one rewrite this task has is already spent"
        );
    }

    /// A rewrite is never started mid-task, whatever the outcome (§5.1).
    #[test]
    fn no_rewrite_before_the_task_ends() {
        assert!(
            !RewriteTrigger::new(Outcome::Stuck, 0, false).fires(),
            "the rewrite fires at task END only"
        );
    }

    /// The gate stays off by default, so a default run never learns (#640 §13).
    #[test]
    fn the_gate_off_permits_no_rewrite() {
        assert!(!rewrite_permitted(
            ReasoningSettings::default(),
            RunKind::Training,
            RewriteTrigger::new(Outcome::Stuck, 0, true),
        ));
    }

    /// The tie rule is a SETTING, and its default is the tested one. `PhaseBudget::training()`
    /// carries it, so every existing caller gets the tested direction without saying so.
    #[test]
    fn the_tie_rule_is_a_setting_whose_default_adopts_the_candidate() {
        assert_eq!(
            TieRule::default(),
            TieRule::Candidate,
            "the tested rule is the default: a rewritten set goes live unless it is strictly worse"
        );
        assert_eq!(
            PhaseBudget::training().tie_rule,
            TieRule::Candidate,
            "an uncapped training budget carries the default tie rule"
        );
    }

    /// The OTHER tie rule is reachable, so the setting is a real setting and not a constant with a
    /// doc comment. With `Incumbent`, an `Equal` trial keeps the live set.
    #[test]
    fn the_incumbent_tie_rule_keeps_the_live_set_on_a_tie() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 40), (Outcome::Stuck, 55));
        let budget = PhaseBudget {
            tie_rule: TieRule::Incumbent,
            ..PhaseBudget::training()
        };
        let decision = consider_adoption(trial, &domain.outcome_rank, budget);
        assert_eq!(
            decision.reason,
            AdoptionReason::Tie,
            "the reason is still a tie: the setting decides what a tie DOES"
        );
        assert!(
            !decision.adopted,
            "under the incumbent rule a tie keeps the live set"
        );
        assert!(
            decision.stores_generation(),
            "the candidate is stored and numbered whatever the tie rule says"
        );
    }

    /// #640: the complete truth table over `(rule, live set)`, as a table rather than as three
    /// separate stories. `CandidateOnColdStart` is the rule the other two cannot express, and the
    /// six rows
    /// below are the research track's section-5 table: with a live set only a strictly better
    /// candidate goes live, with no live set a tie ADOPTS, and `better`/`worse` never consult a
    /// rule at all.
    #[test]
    fn the_tie_rule_truth_table_is_pinned_row_by_row() {
        // (rule, live set) -> what an EQUAL trial does. Every row is named so a failure says which
        // one moved.
        for (rule, cold_start, expect) in [
            (TieRule::Candidate, false, true),
            (TieRule::Candidate, true, true),
            (TieRule::Incumbent, false, false),
            (TieRule::Incumbent, true, false),
            // The two rows that make this a third rule and not a second: the SAME rule answers
            // differently depending only on whether a live set exists.
            (TieRule::CandidateOnColdStart, false, false),
            (TieRule::CandidateOnColdStart, true, true),
        ] {
            assert_eq!(
                rule.adopts_on_tie(cold_start),
                expect,
                "{rule:?} with live_set={} on a tie",
                !cold_start
            );
        }

        // The other two directions are rule-independent: no rule can make a strictly better
        // candidate refused or a strictly worse one adopted.
        let domain = test_domain();
        for rule in [
            TieRule::Candidate,
            TieRule::Incumbent,
            TieRule::CandidateOnColdStart,
        ] {
            for cold_start in [true, false] {
                let budget = PhaseBudget {
                    tie_rule: rule,
                    ..PhaseBudget::training()
                };
                let trial = if cold_start {
                    // Better: completed in fewer steps than the incumbent completed.
                    TrialRun::first((Outcome::Completed, 40), (Outcome::Completed, 30))
                } else {
                    TrialRun::paired((Outcome::Completed, 40), (Outcome::Completed, 30))
                };
                let better = consider_adoption(trial, &domain.outcome_rank, budget);
                assert!(
                    better.adopted,
                    "{rule:?} cold_start={cold_start}: a strictly better candidate always goes live"
                );

                let trial = if cold_start {
                    TrialRun::first((Outcome::Completed, 30), (Outcome::Completed, 40))
                } else {
                    TrialRun::paired((Outcome::Completed, 30), (Outcome::Completed, 40))
                };
                let worse = consider_adoption(trial, &domain.outcome_rank, budget);
                assert!(
                    !worse.adopted,
                    "{rule:?} cold_start={cold_start}: a strictly worse candidate is always refused"
                );
                assert_eq!(worse.reason, AdoptionReason::StrictlyWorse);
            }
        }
    }

    /// #640: the new rule seen through `consider_adoption` on the two directions that differ, with
    /// the recorded reason checked as well as the decision — a rule that flipped the boolean but
    /// kept labelling a refusal a `Tie` would still tell the truth about what happened.
    #[test]
    fn the_cold_start_tie_rule_adopts_only_when_no_set_is_live() {
        let domain = test_domain();
        let budget = PhaseBudget {
            tie_rule: TieRule::CandidateOnColdStart,
            ..PhaseBudget::training()
        };

        // No live set: the first set goes live on a tie (a refused candidate does not make the next
        // attempt warm — this is `TrialRun::first`, which is what a scope with no pointer gets).
        let cold = TrialRun::first((Outcome::Stuck, 61), (Outcome::Stuck, 220));
        let decision = consider_adoption(cold, &domain.outcome_rank, budget);
        assert_eq!(
            decision.reason,
            AdoptionReason::Tie,
            "equal attempts are a tie whatever the rule decides to do about one"
        );
        assert!(
            decision.adopted,
            "with no live set there is nothing to keep, so a cold-start tie adopts"
        );

        // A live set: the same equal attempt now keeps the incumbent.
        let warm = TrialRun::paired((Outcome::Stuck, 61), (Outcome::Stuck, 220));
        let decision = consider_adoption(warm, &domain.outcome_rank, budget);
        assert_eq!(decision.reason, AdoptionReason::Tie);
        assert!(
            !decision.adopted,
            "with a live set a tie keeps it; only a strictly better candidate goes live"
        );

        // Two failures of the same kind are EQUAL whatever their step counts. Pinned here because
        // the rule above turns on equality: if steps leaked into the comparison for non-completed
        // outcomes, the cold-start row would still pass and the live-set row would silently stop
        // being exercised.
        for (a, b) in [(40, 55), (61, 220), (3, 4)] {
            assert_eq!(
                attempt_order(
                    (Outcome::Stuck, a),
                    (Outcome::Stuck, b),
                    &domain.outcome_rank
                ),
                Ordering::Equal,
                "Stuck@{a} vs Stuck@{b}: two failures of one kind are equal, steps notwithstanding"
            );
        }
    }

    /// #640: a REFUSED candidate changes nothing observable — the pointer does not move, the live
    /// set stays live, and the candidate's set number is still used up so the next candidate gets
    /// the next number. Run through the store, because "changed nothing" is a claim about the store
    /// rather than about a return value.
    #[test]
    fn a_refused_candidate_leaves_the_pointer_alone_and_still_spends_its_number() {
        let store = MemoryLessonStore::new();
        let scope = store_scope();
        let domain = test_domain();
        let budget = PhaseBudget {
            tie_rule: TieRule::CandidateOnColdStart,
            ..PhaseBudget::training()
        };

        // A live set exists, so this tie is refused under the new rule.
        let live = store
            .append_generation(
                &scope,
                vec![a_lesson("l0")],
                Some("fail-0".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        store
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: live.gen,
                best: live.gen,
            })
            .unwrap();
        let pointer_before = store.pointer(&scope).unwrap();

        let dismissed = store
            .append_generation(
                &scope,
                vec![a_lesson("l1")],
                Some("fail-1".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        assert_eq!(
            dismissed.gen,
            live.gen + 1,
            "a candidate gets a number before its trial, not after it is adopted"
        );

        let trial = TrialRun::paired((Outcome::Stuck, 61), (Outcome::Stuck, 220));
        let decision = consider_adoption(trial, &domain.outcome_rank, budget);
        assert!(
            !decision.adopted,
            "the tie keeps the live set under this rule"
        );
        let wrote = apply_adoption(
            &store,
            &scope,
            Some(live.gen),
            dismissed.gen,
            trial,
            decision,
            domain.min_tasks_for_comparison,
        )
        .unwrap();
        assert_eq!(wrote, AdoptionWrite::Rejected);

        assert_eq!(
            store.pointer(&scope).unwrap(),
            pointer_before,
            "a refusal does not move the pointer, so the live set is still live"
        );
        assert_eq!(
            store.status_of(&scope, dismissed.gen).unwrap(),
            GenerationStatus::Rejected,
            "the refused set is recorded as refused, and stays in the store"
        );

        // The number was spent: the next candidate is the NEXT one, not a reuse of the refused
        // number. A store that reclaimed it would let a refusal rewrite history.
        let next = store
            .append_generation(
                &scope,
                vec![a_lesson("l2")],
                Some("fail-2".into()),
                JACK_LESSONS_PER_SET,
            )
            .unwrap();
        assert_eq!(
            next.gen,
            dismissed.gen + 1,
            "the refused candidate's number is used up, so the next candidate takes the next number"
        );

        // And a strictly better candidate then goes live against the SAME incumbent generation,
        // which proves the refusal above left the pointer in a state a later commit accepts.
        let trial = TrialRun::paired((Outcome::Completed, 40), (Outcome::Completed, 30));
        let decision = consider_adoption(trial, &domain.outcome_rank, budget);
        assert!(decision.adopted, "a strictly better candidate goes live");
        let wrote = apply_adoption(
            &store,
            &scope,
            Some(live.gen),
            next.gen,
            trial,
            decision,
            domain.min_tasks_for_comparison,
        )
        .unwrap();
        assert_eq!(wrote, AdoptionWrite::Adopted);
        assert_eq!(
            store.pointer(&scope).unwrap().expect("a pointer").live,
            next.gen,
            "the strictly better candidate is live, and no earlier refusal blocked it"
        );
    }

    /// #640: the vendored slice of the research track's per-unit record replays to the SAME
    /// decisions this implementation reaches on its own.
    ///
    /// The fixture (`conformance/fixtures/core/adoption-record.json`) holds three units, twelve
    /// training mazes each. For every written rewrite the test recomputes `attempt_order`
    /// from the two attempts and then `consider_adoption` under the new rule — the record's own
    /// `compare` and `adopted` columns are the expectation, never the input. A unit's `live_set_after`
    /// is carried to the next event, so a refused cold-start candidate leaves the following attempt
    /// cold, which is the claim "a refusal does not make it warm" tested rather than asserted.
    #[test]
    fn the_adoption_record_replays_every_decision() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/adoption-record.json");
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            // Loud, never a silent skip: a missing fixture must FAIL, not pass.
            Err(error) => panic!(
                "{} is unreadable ({error}); the vendored adoption record must be in the tree",
                path.display()
            ),
        };
        let record: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));

        let rank: Vec<Outcome> = record["provenance"]["rank"]
            .as_array()
            .expect("provenance.rank")
            .iter()
            .map(|word| {
                Outcome::parse(word.as_str().expect("rank word")).expect("a known outcome word")
            })
            .collect();
        assert_eq!(
            rank,
            maze_domain_spec().outcome_rank,
            "the record is the maze's three-class rank; the replay must use the domain it came \
             from or it is measuring another experiment"
        );
        let budget = PhaseBudget {
            tie_rule: TieRule::CandidateOnColdStart,
            ..PhaseBudget::training()
        };

        let mut trials = 0;
        let mut cells = std::collections::BTreeSet::new();
        for unit in record["units"].as_array().expect("units") {
            let name = unit["name"].as_str().unwrap_or("<unnamed>");
            let mut live: u64 = 0;
            for event in unit["events"].as_array().expect("events") {
                let attempt = |key: &str| -> (Outcome, u32) {
                    let value = &event[key];
                    (
                        Outcome::parse(value["outcome"].as_str().expect("outcome"))
                            .expect("a known outcome word"),
                        u32::try_from(value["steps"].as_u64().expect("steps"))
                            .expect("steps fit u32"),
                    )
                };
                assert_eq!(
                    event["live_set_before"].as_u64().expect("live_set_before"),
                    live,
                    "{name} event {}: the fixture's live set does not carry over from the previous \
                     event, so the record's own chain is broken",
                    event["event"]
                );

                if event["rewrite"] != "written" {
                    // A clean solve rewrites nothing: no trial, and the live set is untouched.
                    live = event["live_set_after"].as_u64().expect("live_set_after");
                    continue;
                }

                // Recomputed from the two attempts — the record's `compare` is the assertion below,
                // not an input.
                let cold_start = live == 0;
                let trial = if cold_start {
                    TrialRun::first(attempt("attempt"), attempt("trial"))
                } else {
                    TrialRun::paired(attempt("attempt"), attempt("trial"))
                };
                let decision = consider_adoption(trial, &rank, budget);
                trials += 1;

                let got = match attempt_order(attempt("trial"), attempt("attempt"), &rank) {
                    Ordering::Greater => ">",
                    Ordering::Equal => "=",
                    Ordering::Less => "<",
                };
                let want = event["compare"].as_str().expect("compare");
                assert_eq!(
                    got, want,
                    "{name} event {}: the trial was ranked {got}, the record says {want}",
                    event["event"]
                );
                assert_eq!(
                    decision.adopted,
                    event["adopted"].as_bool().expect("adopted"),
                    "{name} event {} (live_set={live}, compare={want}): the record adopted={}, \
                     this implementation adopted={}",
                    event["event"],
                    event["adopted"],
                    decision.adopted
                );
                assert!(
                    decision.stores_generation(),
                    "a trialled candidate is always stored, adopted or not"
                );

                cells.insert((cold_start, want.to_string()));
                let after = event["live_set_after"].as_u64().expect("live_set_after");
                assert_eq!(
                    after,
                    if decision.adopted {
                        event["candidate_set"].as_u64().expect("candidate_set")
                    } else {
                        live
                    },
                    "{name} event {}: the live set after the decision does not follow from it",
                    event["event"]
                );
                live = after;
            }
        }

        // The replay is only worth something if the record exercises every row, so this fails if a
        // later edit trims the fixture down to the easy cases.
        assert!(trials >= 12, "the fixture should hold a real training run");
        assert_eq!(
            cells.len(),
            6,
            "all six rows — cold/live x better/tie/worse — must be exercised, got {cells:?}"
        );
    }

    /// The default's direction is asserted through the setting, so flipping the default fails here
    /// rather than silently changing what ships.
    #[test]
    fn the_default_tie_rule_still_adopts_the_candidate() {
        let domain = test_domain();
        for (incumbent, candidate) in [
            ((Outcome::Stuck, 40), (Outcome::Stuck, 55)),
            ((Outcome::OutOfBudget, 12), (Outcome::OutOfBudget, 99)),
            ((Outcome::StalledOut, 3), (Outcome::StalledOut, 4)),
        ] {
            let trial = TrialRun::paired(incumbent, candidate);
            let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
            assert_eq!(decision.reason, AdoptionReason::Tie);
            assert!(
                decision.adopted,
                "{incumbent:?} vs {candidate:?}: the default tie rule adopts the candidate"
            );
        }
    }

    /// **A tie adopts the CANDIDATE** (§9.5). `Stuck@40` old vs `Stuck@55` new is `Equal`, because
    /// `attempt_order` compares steps only inside `Completed`, so the rewritten set goes live.
    /// Pinned deliberately: the prose drifted once in the other direction.
    #[test]
    fn a_tie_adopts_the_candidate() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 40), (Outcome::Stuck, 55));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert_eq!(
            decision.reason,
            AdoptionReason::Tie,
            "two stuck attempts are Equal whatever their step counts"
        );
        assert!(
            decision.adopted,
            "a tie adopts the candidate, not the incumbent"
        );
        assert!(
            decision.moves_pointer(),
            "an adopted candidate moves the pointer"
        );
        assert!(decision.stores_generation());
    }

    /// The same rule holds in the other two non-completed classes, so the step count never decides
    /// there either.
    #[test]
    fn ties_in_every_non_completed_class_adopt_the_candidate() {
        let domain = test_domain();
        for outcome in [Outcome::OutOfBudget, Outcome::StalledOut] {
            let trial = TrialRun::paired((outcome, 12), (outcome, 99));
            let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
            assert_eq!(
                decision.reason,
                AdoptionReason::Tie,
                "{outcome:?} vs {outcome:?} is not a step comparison"
            );
            assert!(decision.adopted, "{outcome:?}: a tie adopts the candidate");
        }
    }

    /// A strictly worse candidate is refused — and is still a stored, numbered generation (§6.3).
    #[test]
    fn a_strictly_worse_candidate_is_rejected_but_still_stored() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Completed, 10), (Outcome::Stuck, 5));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert_eq!(decision.reason, AdoptionReason::StrictlyWorse);
        assert!(!decision.adopted);
        assert!(
            !decision.moves_pointer(),
            "the pointer is the single commit point"
        );
        assert!(
            decision.stores_generation(),
            "a rejected candidate is stored and numbered, not discarded"
        );
    }

    /// A better candidate goes live.
    #[test]
    fn a_better_candidate_is_adopted() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 5), (Outcome::Completed, 10));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert_eq!(decision.reason, AdoptionReason::Better);
        assert!(decision.adopted);
    }

    /// Inside `Completed`, fewer steps is better — the one class where the step count decides.
    #[test]
    fn fewer_steps_wins_inside_the_completed_class() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Completed, 10), (Outcome::Completed, 11));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert_eq!(
            decision.reason,
            AdoptionReason::StrictlyWorse,
            "a slower completion is worse, so it is not a tie"
        );
        assert!(!decision.adopted);
    }

    /// A task that cannot be replayed is never trialled, so its candidate never goes live (§9.5, S3).
    #[test]
    fn an_untrialled_candidate_never_goes_live() {
        let domain = test_domain();
        let trial = TrialRun::untrialled((Outcome::Stuck, 5));
        let decision = consider_adoption(trial, &domain.outcome_rank, PhaseBudget::training());
        assert_eq!(decision.reason, AdoptionReason::Untrialled);
        assert!(!decision.adopted, "untrialled means rejected-untrialled");
    }

    /// An evaluation run writes **nothing**: no rewrite, no adoption, no generation (§12.4).
    #[test]
    fn an_evaluation_run_writes_nothing() {
        let domain = test_domain();
        let budget = PhaseBudget {
            adoptions: Adoptions::Unlimited,
            adopted_so_far: 0,
            kind: RunKind::Evaluation,
            tie_rule: TieRule::Candidate,
            cost: CostTieBreak::CompletedOnly,
        };
        let trial = TrialRun::paired((Outcome::Completed, 10), (Outcome::Completed, 2));
        let decision = consider_adoption(trial, &domain.outcome_rank, budget);
        assert_eq!(decision.reason, AdoptionReason::NotTraining);
        assert!(!decision.adopted, "a scored run must not adopt");
        assert!(
            !decision.stores_generation(),
            "a scored run must persist no generation"
        );
        assert!(!RunKind::Evaluation.may_write());
        assert!(
            !rewrite_permitted(
                ReasoningSettings {
                    gate: true,
                    parts: false,
                    fixed_rule: false,
                    situation_match: false,
                    ..Default::default()
                },
                RunKind::Evaluation,
                RewriteTrigger::new(Outcome::Stuck, 0, true),
            ),
            "a scored run must not rewrite"
        );
    }

    /// The adoption cap is a DOMAIN PARAMETER counted per scope per phase (§6.3, S3).
    #[test]
    fn the_adoption_cap_is_the_domains() {
        let domain = test_domain();
        let trial = TrialRun::paired((Outcome::Stuck, 1), (Outcome::Stuck, 2));
        let under = PhaseBudget {
            adoptions: Adoptions::Limited(3),
            adopted_so_far: 2,
            kind: RunKind::Training,
            tie_rule: TieRule::Candidate,
            cost: CostTieBreak::CompletedOnly,
        };
        assert!(
            consider_adoption(trial, &domain.outcome_rank, under).adopted,
            "two of three adoptions spent still allows one"
        );
        let spent = PhaseBudget {
            adoptions: Adoptions::Limited(3),
            adopted_so_far: 3,
            kind: RunKind::Training,
            tie_rule: TieRule::Candidate,
            cost: CostTieBreak::CompletedOnly,
        };
        let decision = consider_adoption(trial, &domain.outcome_rank, spent);
        assert_eq!(decision.reason, AdoptionReason::CapReached);
        assert!(!decision.adopted);
        assert!(
            decision.stores_generation(),
            "a capped candidate is still stored and numbered"
        );
    }

    /// The revert is a domain parameter, applies only at the phase boundary, and never on a scored
    /// run (§6.3).
    #[test]
    fn the_end_of_phase_revert_is_a_domain_parameter() {
        let domain = test_domain();
        assert!(
            end_of_phase_revert(&domain, RunKind::Training, Some(0.4), Some(0.6)),
            "a live rate below best reverts to best"
        );
        assert!(
            !end_of_phase_revert(&domain, RunKind::Training, Some(0.6), Some(0.6)),
            "equal is not below, so the pointer stays put (ties go to the earlier set)"
        );
        assert!(
            !end_of_phase_revert(&domain, RunKind::Training, None, Some(0.6)),
            "a generation below the comparison minimum has no rate to revert on"
        );
        assert!(
            !end_of_phase_revert(&domain, RunKind::Evaluation, Some(0.4), Some(0.6)),
            "a scored run writes nothing, including a revert"
        );
        let mut declines = test_domain();
        declines.end_of_phase_revert = false;
        assert!(
            !end_of_phase_revert(&declines, RunKind::Training, Some(0.1), Some(0.9)),
            "a domain that declines the revert never gets one"
        );
    }

    /// A well-formed reply becomes the candidate set (§9.3).
    #[test]
    fn a_valid_rewrite_is_accepted() {
        let domain = test_domain();
        let reply = r#"[{"when":"after a repetition loop","lesson":"AVOID retry after a loop","prefer":null,"avoid":"retry"}]"#;
        match parse_rewrite(&domain, reply) {
            Rewrite::Accepted(lessons) => {
                assert_eq!(lessons.len(), 1);
                assert_eq!(lessons[0].avoid.as_deref(), Some("retry"));
                assert_eq!(lessons[0].prefer, None);
                assert!(lessons[0].instruction.starts_with("AVOID"));
                assert_eq!(lessons[0].stored_rank, 0);
            }
            Rewrite::Rejected(reason) => panic!("a valid set must be accepted, got {reason:?}"),
        }
    }

    /// An unparseable reply keeps the **old** set: it must never blank the lessons (§9.3).
    #[test]
    fn an_unparseable_rewrite_keeps_the_old_set() {
        let domain = test_domain();
        let old = vec![lesson("l0", None, Some("retry"))];
        for reply in [
            "",
            "not json at all",
            "{oops}",
            "[{bad json}]",
            "no array here",
        ] {
            let parsed = parse_rewrite(&domain, reply);
            assert!(!parsed.is_accepted(), "reply {reply:?} must be refused");
            assert_eq!(
                parsed.live_or(old.clone()),
                old,
                "an unparseable rewrite keeps the old set, never blanks it"
            );
        }
    }

    /// A declared kind outside the domain's closed list is refused (§3.2, M1).
    #[test]
    fn a_kind_outside_the_closed_list_is_rejected() {
        let domain = test_domain();
        let reply =
            r#"[{"when":"x","lesson":"PREFER escalate always","prefer":"escalate","avoid":null}]"#;
        match parse_rewrite(&domain, reply) {
            Rewrite::Rejected(RewriteRejection::KindOutsideList(message)) => {
                assert!(
                    message.contains("escalate"),
                    "the refusal names the kind: {message}"
                );
            }
            other => panic!("`escalate` is not a recovery kind, got {other:?}"),
        }
    }

    /// A lesson carrying a task-specific identifier is refused (§9.3 "No identifiers, no labels").
    #[test]
    fn a_task_specific_identifier_is_rejected() {
        let domain = test_domain();
        for reply in [
            r#"[{"when":"x","lesson":"AVOID running `cargo_test_runner` again","prefer":null,"avoid":"retry"}]"#,
            r#"[{"when":"x","lesson":"AVOID editing /src/planner.rs again","prefer":null,"avoid":"retry"}]"#,
            r#"[{"when":"x","lesson":"AVOID retrying issue #647","prefer":null,"avoid":"retry"}]"#,
        ] {
            match parse_rewrite(&domain, reply) {
                Rewrite::Rejected(RewriteRejection::TaskSpecificIdentifier(message)) => {
                    assert!(!message.is_empty(), "the refusal names what it saw");
                }
                other => panic!("{reply} names something task-specific, got {other:?}"),
            }
        }
    }

    /// More lessons than the domain's set holds is refused (§9.3 "At most 8").
    #[test]
    fn too_many_lessons_is_rejected() {
        let domain = test_domain();
        let items = (0..domain.lessons_per_set + 1)
            .map(|i| {
                format!(
                    r#"{{"when":"situation {i}","lesson":"AVOID retry in case {i}","prefer":null,"avoid":"retry"}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        match parse_rewrite(&domain, &format!("[{items}]")) {
            Rewrite::Rejected(RewriteRejection::TooMany { found, limit }) => {
                assert_eq!(found, domain.lessons_per_set + 1);
                assert_eq!(limit, domain.lessons_per_set);
            }
            other => panic!("one lesson over the set must be refused, got {other:?}"),
        }
    }

    /// The rewrite is shown the last 60 choices — and the **newest** ones, because the fatal choice is
    /// often late (§9.3, A.10).
    #[test]
    fn the_rewrite_input_keeps_the_newest_sixty_choices() {
        let lines = (0..70_u64)
            .map(|i| ChoiceLine {
                seq: i,
                state: String::new(),
                options: vec![OptionLine {
                    label: "A".into(),
                    kind: Some("retry".into()),
                    description: "A: retry the same call".into(),
                }],
                forced: false,
                taken: None,
                memory: Vec::new(),
                pick: Some("A".into()),
                outcome: None,
                result: None,
                cost: None,
                names_criteria: Some(true),
            })
            .collect::<Vec<_>>();
        let input = RewriteInput::new(
            lines,
            "final".into(),
            Outcome::Stuck,
            "wasted".into(),
            Vec::new(),
        );
        assert_eq!(input.choices.len(), REWRITE_CONTEXT_CHOICES);
        assert_eq!(
            input.choices.first().map(|line| line.seq),
            Some(10),
            "the first ten are dropped, not the last ten"
        );
        assert_eq!(input.choices.last().map(|line| line.seq), Some(69));
    }

    /// The message carries the whole attempt, including what each lesson's directive **said** and what
    /// happened after the pick — without that the rewrite cannot blame and drop a bad lesson (§9.3).
    #[test]
    fn the_rewrite_message_shows_the_attempt_and_the_lessons_held() {
        let line = ChoiceLine {
            seq: 3,
            state: "step 3".into(),
            options: vec![
                OptionLine {
                    label: "A".into(),
                    kind: Some("retry".into()),
                    description: "A: run the same failing check again".into(),
                },
                OptionLine {
                    label: "B".into(),
                    kind: Some("narrow".into()),
                    description: "B: narrow the check to one file".into(),
                },
            ],
            forced: false,
            taken: None,
            memory: vec![
                ("l0".into(), "AVOID A: it loops".into(), true),
                ("l1".into(), "PREFER B: it narrows".into(), false),
            ],
            pick: Some("A".into()),
            outcome: Some(Outcome::Stuck),
            result: Some("the gate was still red".into()),
            cost: Some("1200 prompt tokens".into()),
            names_criteria: Some(true),
        };
        let input = RewriteInput::new(
            vec![line],
            "gate still red".into(),
            Outcome::Stuck,
            "two turns".into(),
            vec![lesson("l0", None, Some("retry"))],
        );
        let message = rewrite_user_message(&input);
        for expected in [
            // The outcome sentence LEADS the message (review, small item).
            "You ended this attempt stuck.",
            // B2 + S4: the FULL description of every option, not a `label=kind` pair — and the label
            // is printed once, so the description's own `A:` prefix is stripped rather than doubled.
            "A [retry]: run the same failing check again",
            "B [narrow]: narrow the check to one file",
            "state: step 3",
            "memory [l0]: AVOID A: it loops",
            "memory (dropped) [l1]: PREFER B: it narrows",
            // B3 + S4: the picked option's own text, its result and its cost — and the label is
            // rendered ONCE, since the description already begins with it.
            "picked A: run the same failing check again -> the gate was still red (1200 prompt tokens)",
            "outcome of the attempt so far: stuck",
            "Final state:\ngate still red",
            "Work wasted: two turns",
            "Lessons held:",
            "when choosing between running the check and editing more: avoid retrying the same call",
        ] {
            assert!(
                message.contains(expected),
                "the rewrite message must carry {expected:?}; got {message}"
            );
        }
        assert!(
            message.starts_with("You ended this attempt stuck."),
            "the outcome sentence is the FIRST thing the rewrite reads; got {message}"
        );
        assert_eq!(
            message.matches("stuck").count(),
            2,
            "the outcome is stated once in the lead sentence and once per choice; got {message}"
        );
    }

    /// A FORCED step is its own line (§9.3 / A.10, review): one option is no choice, and the rewrite
    /// must still see the step — the one that trapped the attempt is often exactly this one.
    #[test]
    fn a_forced_step_renders_as_its_own_line_with_its_result_and_cost() {
        let line = ChoiceLine {
            seq: 7,
            state: String::new(),
            options: vec![OptionLine {
                label: "A".into(),
                kind: Some("stop".into()),
                description: "A: stop and report the gate is red".into(),
            }],
            forced: true,
            taken: None,
            memory: Vec::new(),
            pick: Some("A".into()),
            outcome: Some(Outcome::Stuck),
            result: Some("nothing else was startable".into()),
            cost: Some("40 prompt tokens".into()),
            names_criteria: Some(true),
        };
        assert!(line.forced_step(), "the producer set this step forced");
        let input = RewriteInput::new(
            vec![line],
            "gate still red".into(),
            Outcome::Stuck,
            "two turns".into(),
            Vec::new(),
        );
        let message = rewrite_user_message(&input);
        // S5: the line is numbered by the step's OWN journal position, not by its place in the window.
        assert!(
            message.contains(
                "7. only one option: A: stop and report the gate is red -> nothing else was \
                 startable (40 prompt tokens)"
            ),
            "a forced step is one line naming the taken option, its result and its cost; got {message}"
        );
        assert!(
            !message.contains("options:"),
            "a forced step has no option list to show; got {message}"
        );
    }

    /// R3, the case a count cannot see: code took a completing option while several were on the
    /// table. That step is forced too, and its line carries the **taken** option's text — not
    /// `options[0]`, which is a different option.
    #[test]
    fn a_code_forced_step_with_several_options_names_the_taken_option() {
        let line = ChoiceLine {
            seq: 4,
            state: String::new(),
            options: vec![
                OptionLine {
                    label: "A".into(),
                    kind: Some("retry".into()),
                    description: "A: run the check again".into(),
                },
                OptionLine {
                    label: "B".into(),
                    kind: Some("finish".into()),
                    description: "B: report the gate is green".into(),
                },
            ],
            forced: true,
            // R3: the producer states the taken option's text. On this step the option WAS offered,
            // so a lookup would also work — the field is set anyway, because the producer is the
            // source the renderer trusts, and the A.1 test below covers the case where it is not.
            taken: Some("B: report the gate is green".into()),
            memory: Vec::new(),
            pick: Some("B".into()),
            outcome: Some(Outcome::Completed),
            result: Some("the gate went green".into()),
            cost: Some("12 steps".into()),
            names_criteria: Some(true),
        };
        assert!(
            line.forced_step(),
            "several options, but code took the completing one: still forced"
        );
        let input = RewriteInput::new(
            vec![line],
            "green".into(),
            Outcome::Completed,
            "none".into(),
            Vec::new(),
        );
        let message = rewrite_user_message(&input);
        assert!(
            message.contains("4. forced by code: B: report the gate is green -> the gate went green (12 steps)"),
            "a code-forced step names the TAKEN option and says why it is not a choice; got {message}"
        );
    }

    /// R3, the case no lookup can serve: §7.4.1 lets code take a completing option that was **never
    /// among those shown**. The pick then names no offered option, so the text can only come from the
    /// producer's `taken` field — without it the line would render a bare label.
    #[test]
    fn a_completing_option_taken_outside_the_shown_set_still_renders_its_text() {
        let line = ChoiceLine {
            seq: 9,
            state: String::new(),
            // Neither option is the one code took.
            options: vec![
                OptionLine {
                    label: "A".into(),
                    kind: Some("retry".into()),
                    description: "A: run the check again".into(),
                },
                OptionLine {
                    label: "B".into(),
                    kind: Some("narrow".into()),
                    description: "B: narrow to one file".into(),
                },
            ],
            forced: true,
            taken: Some("C: the acceptance surface was satisfied outright".into()),
            memory: Vec::new(),
            pick: Some("C".into()),
            outcome: Some(Outcome::Completed),
            result: Some("the gate went green".into()),
            cost: Some("3 steps".into()),
            names_criteria: Some(true),
        };
        assert_eq!(
            line.picked_label_text(),
            "C: the acceptance surface was satisfied outright",
            "the producer's taken text is used, not a lookup that cannot find `C`"
        );
        let input = RewriteInput::new(
            vec![line],
            "green".into(),
            Outcome::Completed,
            "none".into(),
            Vec::new(),
        );
        let message = rewrite_user_message(&input);
        assert!(
            message.contains(
                "9. forced by code: C: the acceptance surface was satisfied outright -> the gate went green (3 steps)"
            ),
            "an unshown completing option still names its own text on the forced line; got {message}"
        );
    }

    /// S3: an absent result or cost is **omitted**, not rendered as `unrecorded` — a missing fact and
    /// a fact whose value is "unrecorded" are different claims.
    #[test]
    fn an_absent_result_or_cost_is_omitted_rather_than_rendered_as_unrecorded() {
        let line = ChoiceLine {
            seq: 2,
            state: String::new(),
            options: vec![OptionLine {
                label: "A".into(),
                kind: Some("retry".into()),
                description: "A: run the check again".into(),
            }],
            forced: false,
            taken: None,
            memory: Vec::new(),
            pick: Some("A".into()),
            outcome: None,
            result: None,
            cost: None,
            names_criteria: Some(true),
        };
        let input = RewriteInput::new(
            vec![line],
            "red".into(),
            Outcome::Stuck,
            "one turn".into(),
            Vec::new(),
        );
        let message = rewrite_user_message(&input);
        assert!(
            message.contains("   picked A: run the check again\n"),
            "a step with no result or cost renders as the pick alone; got {message}"
        );
        assert!(
            !message.contains("unrecorded"),
            "an absent fact is omitted, never asserted as the value `unrecorded`; got {message}"
        );
        assert!(
            !message.contains("outcome of the attempt so far"),
            "an unknown outcome is omitted rather than printed as a word; got {message}"
        );
    }

    /// The step count is rendered when the producer counts steps, because "fewer steps wins inside
    /// completed" is only visible to the rewrite if the count is in front of it (review, small item).
    #[test]
    fn the_outcome_sentence_carries_the_step_count_when_there_is_one() {
        assert_eq!(
            outcome_sentence(Outcome::Completed, Some(9)),
            "You ended this attempt successfully after 9 steps."
        );
        assert_eq!(
            outcome_sentence(Outcome::Stuck, None),
            "You ended this attempt stuck.",
            "an uncounted attempt renders without a count rather than with a fake zero"
        );
    }

    /// The free-text track-record slot exists and renders AFTER the lessons held, so adding a
    /// code-counted track record later is a producer change and not a change to this shape.
    #[test]
    fn the_track_record_slot_renders_after_the_lessons_held() {
        let input = RewriteInput {
            track_record: Some("best so far: 14/20 at 9 steps".into()),
            ..RewriteInput::new(
                Vec::new(),
                "final".into(),
                Outcome::Stuck,
                "none".into(),
                vec![lesson("l0", None, Some("retry"))],
            )
        };
        let message = rewrite_user_message(&input);
        let held_at = message
            .find("when choosing")
            .expect("the lesson held is rendered");
        let lessons_at = message.find("Lessons held:").expect("the lessons section");
        let record_at = message
            .find("Track record:")
            .expect("the track-record slot");
        assert!(
            record_at > held_at && record_at > lessons_at,
            "the track record follows the lessons held, and those follow the header; got {message}"
        );

        // With NO lessons the tested wording is `(none yet)`, not `(none)`.
        let empty = RewriteInput::new(
            Vec::new(),
            "final".into(),
            Outcome::Stuck,
            "none".into(),
            Vec::new(),
        );
        let empty_message = rewrite_user_message(&empty);
        assert!(
            empty_message.contains("Lessons held:\n(none yet)\n"),
            "a first attempt says so, which is when a whole-set rewrite is expected; got \
             {empty_message}"
        );
        assert!(
            !empty_message.contains("Track record:"),
            "an unset track record renders nothing rather than an empty heading; got \
             {empty_message}"
        );
    }

    // --- D1: the trigger as a domain parameter ------------------------------------------------

    /// Jack's default rule is unchanged: a clean success never rewrites, and the tested rule is a
    /// value a domain opts into (§9.3, D1).
    #[test]
    fn the_tested_trigger_is_a_setting_and_jack_defaults_to_failed_only() {
        assert_eq!(TriggerPolicy::default(), TriggerPolicy::FailedOnly);
        let clean = RewriteTrigger::new(Outcome::Completed, 0, true).with_lessons_held(4);
        assert!(
            !clean.fires(),
            "Jack's rule: a completed task does not rewrite, lessons held or not"
        );
        assert!(
            !clean.with_policy(TriggerPolicy::Tested).fires(),
            "the tested rule skips exactly this case: a clean success WITH lessons held"
        );
    }

    /// The tested rule fires on a **wasteful** success: more than 1.5x the route now known (§9.3,
    /// D1 — two of the three reference sets were shaped by exactly this case).
    #[test]
    fn a_wasteful_success_fires_under_the_tested_rule() {
        let wasteful = RewriteTrigger::new(Outcome::Completed, 0, true)
            .with_policy(TriggerPolicy::Tested)
            .with_route(Some(16), Some(10))
            .with_lessons_held(3);
        assert!(wasteful.wasteful_success(), "16 steps against a known 10");
        assert!(
            wasteful.fires(),
            "a wasteful success is the case the tested rule exists to learn from"
        );

        // Exactly 1.5x is NOT more than 1.5x.
        let at_factor = RewriteTrigger::new(Outcome::Completed, 0, true)
            .with_policy(TriggerPolicy::Tested)
            .with_route(Some(15), Some(10))
            .with_lessons_held(3);
        assert!(
            !at_factor.wasteful_success(),
            "15 is not MORE than 1.5x of 10"
        );

        // With no route known there is no yardstick, so a success cannot be wasteful.
        let unknown = RewriteTrigger::new(Outcome::Completed, 0, true)
            .with_policy(TriggerPolicy::Tested)
            .with_route(Some(99), None)
            .with_lessons_held(3);
        assert!(
            !unknown.wasteful_success(),
            "reading a missing yardstick as wasteful would rewrite after every first success"
        );
    }

    /// With no lessons held, the tested rule fires even on a clean success: the attempt had no
    /// guidance at all, so what happened is worth learning from (§9.3, D1).
    #[test]
    fn the_tested_rule_fires_on_a_first_success_while_holding_no_lessons() {
        let bare = RewriteTrigger::new(Outcome::Completed, 0, true)
            .with_policy(TriggerPolicy::Tested)
            .with_lessons_held(0);
        assert!(!bare.clean_success_with_lessons());
        assert!(bare.fires(), "no lessons held, so nothing was learned yet");
    }

    /// The one-rewrite-per-task cap and the task-end rule hold under BOTH policies: the policy
    /// decides which attempts fire, never whether the cap can be exceeded (§6.3).
    #[test]
    fn the_cap_and_task_end_hold_under_the_tested_policy() {
        assert!(
            !RewriteTrigger::new(Outcome::Stuck, MAX_REWRITES_PER_TASK, true)
                .with_policy(TriggerPolicy::Tested)
                .fires(),
            "the tested policy does not grant a second rewrite"
        );
        assert!(
            !RewriteTrigger::new(Outcome::Stuck, 0, false)
                .with_policy(TriggerPolicy::Tested)
                .fires(),
            "and it still fires at task END only"
        );
    }

    // --- D2: parsing leniency as a setting ----------------------------------------------------

    /// Jack's strict value is unchanged: one defect refuses the set. Both refused shapes here are
    /// the ones the tested agent repairs (§9.3, D2).
    #[test]
    fn strict_parsing_refuses_what_lenient_parsing_repairs() {
        let domain = test_domain();

        // More lessons than the cap.
        let over = format!(
            "[{}]",
            (0..domain.lessons_per_set + 1)
                .map(|i| format!(r#"{{"when":"w{i}","lesson":"AVOID retry {i}","avoid":null}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(matches!(
            parse_rewrite(&domain, &over),
            Rewrite::Rejected(RewriteRejection::TooMany { .. })
        ));
        // Lenient keeps the FIRST cap-many and accepts.
        match parse_rewrite_with(&domain, &over, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons.len(),
                domain.lessons_per_set,
                "the tested rule truncates to the cap rather than refusing"
            ),
            other => panic!("a lenient read truncates, it does not refuse; got {other:?}"),
        }

        // An unknown kind.
        let unknown = r#"[{"when":"x","lesson":"PREFER escalate always","prefer":"escalate"}]"#;
        assert!(matches!(
            parse_rewrite(&domain, unknown),
            Rewrite::Rejected(RewriteRejection::KindOutsideList(_))
        ));
        match parse_rewrite_with(&domain, unknown, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].prefer, None,
                "an unresolvable kind is nulled and the lesson KEPT"
            ),
            other => panic!("a lenient read keeps the lesson; got {other:?}"),
        }

        // An item with no lesson text.
        let empty = r#"[{"when":"x","lesson":""}]"#;
        assert!(matches!(
            parse_rewrite(&domain, empty),
            Rewrite::Rejected(RewriteRejection::Unparseable(_))
        ));
        assert!(
            matches!(
                parse_rewrite_with(&domain, empty, ParseStrictness::Lenient),
                Rewrite::Rejected(RewriteRejection::NoUsableLessons)
            ),
            "lenient skips the bad item, and a set left empty is refused, not accepted"
        );
    }

    /// The leniency resolves a kind case-insensitively, then by the **tested** prefix rule: the reply
    /// starts with the first five characters of a known kind (review R2). The direction is NOT
    /// symmetric, and the reverse one is what r2 had.
    #[test]
    fn lenient_parsing_resolves_a_kind_by_case_and_prefix() {
        let domain = test_domain();
        let cased = r#"[{"when":"x","lesson":"AVOID Retrying","avoid":"RETRY"}]"#;
        match parse_rewrite_with(&domain, cased, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].avoid.as_deref(),
                Some("retry"),
                "`RETRY` resolves to the domain's own spelling"
            ),
            other => panic!("a case difference must not lose the kind; got {other:?}"),
        }

        // R2: a REAL reply is the LONG form — the kind followed by the situation word — so the reply
        // starts with the kind's first five characters and resolves. `narrow` is 6 characters, so the
        // head is `narro`.
        let long_form = r#"[{"when":"x","lesson":"PREFER narrowing only the failing test","prefer":"narrowing"}]"#;
        match parse_rewrite_with(&domain, long_form, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].prefer.as_deref(),
                Some("narrow"),
                "`narrowing` starts with `narro` and resolves to the domain's own spelling"
            ),
            other => panic!("the long form is the real reply and must resolve; got {other:?}"),
        }

        // The REVERSE direction must NOT match (that was r2's defect): `narr` is a truncation of
        // `narrow`, not a reply that starts with it. It resolves to nothing and the lesson is kept
        // with a null kind rather than being silently bound to a kind the reply did not name.
        let truncated = r#"[{"when":"x","lesson":"PREFER narr","prefer":"narr"}]"#;
        match parse_rewrite_with(&domain, truncated, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].prefer, None,
                "a truncated declaration is NOT the tested match; the lesson is kept with null"
            ),
            other => panic!("an unmatched kind nulls and keeps the lesson; got {other:?}"),
        }

        // Whitespace-only resolves to nothing rather than to the first kind in the list.
        let blank = r#"[{"when":"x","lesson":"AVOID loops","avoid":"  "}]"#;
        match parse_rewrite_with(&domain, blank, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].avoid, None,
                "an empty declaration names nothing and must not match the first kind"
            ),
            other => panic!("the lesson is still kept with a null kind; got {other:?}"),
        }
    }

    /// #776: two kinds sharing a five-character head made a truncated reply ambiguous, and the old
    /// rule silently took whichever was listed first — the shape that stored `search-the-web` as
    /// `search-the-code` in the peer harness. An exact match now wins outright, and a prefix that
    /// fits more than one kind resolves to nothing.
    #[test]
    fn kinds_sharing_a_head_resolve_exactly_and_refuse_an_ambiguous_prefix() {
        let domain = jack_domain_spec(
            "search",
            &["search-the-web", "search-the-code"],
            "searching",
        );
        assert_eq!(
            kind_prefix_collisions(&domain.kinds),
            vec![(
                "searc".to_string(),
                "search-the-web".to_string(),
                "search-the-code".to_string()
            )],
            "the shared head is what makes these ambiguous"
        );

        // The exact name resolves, in either order, whichever way the list happens to be built.
        for (reply, expected) in [
            ("search-the-web", "search-the-web"),
            ("search-the-code", "search-the-code"),
            ("SEARCH-THE-CODE", "search-the-code"),
        ] {
            let set = format!(r#"[{{"when":"x","lesson":"PREFER it","prefer":"{reply}"}}]"#);
            match parse_rewrite_with(&domain, &set, ParseStrictness::Lenient) {
                Rewrite::Accepted(lessons) => assert_eq!(
                    lessons[0].prefer.as_deref(),
                    Some(expected),
                    "`{reply}` names the kind outright and must not lose to list order"
                ),
                other => panic!("an exact kind resolves; got {other:?}"),
            }
        }

        // A prefix that fits both is ambiguous: the lesson is kept with a null kind rather than
        // being bound to whichever one is listed first. Note this is EVERY prefix reply with a
        // colliding pair — both heads are `searc`, so any reply opening that way fits both. That is
        // why the exact match above has to exist: with the pair alone, exact is the only way in.
        let ambiguous = r#"[{"when":"x","lesson":"PREFER the search","prefer":"searc"}]"#;
        match parse_rewrite_with(&domain, ambiguous, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].prefer, None,
                "`searc` fits both kinds, so it names neither"
            ),
            other => panic!("an ambiguous prefix nulls and keeps the lesson; got {other:?}"),
        }

        // The unique-prefix rule is not a blanket refusal of every prefix: in a domain whose heads
        // differ, a reply fitting only one still resolves.
        let distinct = jack_domain_spec("mixed", &["search-the-web", "retry"], "mixed");
        let unique = r#"[{"when":"x","lesson":"PREFER retrying","prefer":"retrying"}]"#;
        match parse_rewrite_with(&distinct, unique, ParseStrictness::Lenient) {
            Rewrite::Accepted(lessons) => assert_eq!(
                lessons[0].prefer.as_deref(),
                Some("retry"),
                "`retrying` fits only `retry`'s head and still resolves"
            ),
            other => panic!("a unique prefix resolves; got {other:?}"),
        }
    }

    /// #776: the construction-time refusal, and that it does NOT fire on the domains that exist.
    #[test]
    fn a_lenient_domain_refuses_kinds_that_share_a_head() {
        // The live lenient domain is clean, so its constructor does not panic.
        assert!(kind_prefix_collisions(&maze_domain_spec().kinds).is_empty());
        assert!(kind_prefix_collisions(&test_domain().kinds).is_empty());

        // Three kinds, two of them sharing a head: the pair is named, the odd one is not.
        assert_eq!(
            kind_prefix_collisions(&[
                "search-the-web".to_string(),
                "retry".to_string(),
                "search-the-code".to_string(),
            ]),
            vec![(
                "searc".to_string(),
                "search-the-web".to_string(),
                "search-the-code".to_string()
            )]
        );

        // And the assert actually fires on such a list.
        let fired = std::panic::catch_unwind(|| {
            assert_lenient_kinds_distinct(&["search-the-web", "search-the-code"]);
        });
        assert!(
            fired.is_err(),
            "a colliding list must be refused at construction"
        );
    }

    /// The task-specific check is a Jack-domain rule with no tested counterpart, so the leniency
    /// omits it: a maze reply is judged by the tested checks alone (§9.3, D2).
    #[test]
    fn the_task_specific_check_runs_only_under_strict_parsing() {
        let domain = test_domain();
        let named = r#"[{"when":"x","lesson":"AVOID retrying the call in /src/main.rs"}]"#;
        assert!(matches!(
            parse_rewrite(&domain, named),
            Rewrite::Rejected(RewriteRejection::TaskSpecificIdentifier(_))
        ));
        assert!(
            matches!(
                parse_rewrite_with(&domain, named, ParseStrictness::Lenient),
                Rewrite::Accepted(_)
            ),
            "the leniency has no equivalent check, so it applies none"
        );
    }

    // --- D4: the ladder LOOP ------------------------------------------------------------------

    /// A provider that answers each call with the next scripted reply, in call order.
    ///
    /// The ladder sends the SAME user text on every rung, so a stub that routed by text could not
    /// distinguish them; this one answers by sequence, which is what a ladder test needs.
    struct RungProvider {
        replies: Mutex<Vec<Result<&'static str, &'static str>>>,
        seen: Mutex<Vec<(u32, CallOptions)>>,
    }

    impl RungProvider {
        fn new(replies: Vec<Result<&'static str, &'static str>>) -> Self {
            Self {
                replies: Mutex::new(replies),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(u32, CallOptions)> {
            self.seen.lock_ok().clone()
        }
    }

    impl Provider for RungProvider {
        fn name(&self) -> &str {
            "rung-stub"
        }

        fn quirks(&self) -> Quirks {
            Quirks::VANILLA
        }

        fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
            self.stream_with(request, CallOptions::NONE)
        }

        fn stream_with(
            &self,
            request: Request,
            options: CallOptions,
        ) -> Result<EventStream, ProviderError> {
            self.seen.lock_ok().push((request.max_tokens, options));
            let next = {
                let mut replies = self.replies.lock_ok();
                if replies.is_empty() {
                    None
                } else {
                    Some(replies.remove(0))
                }
            };
            match next {
                Some(Ok(reply)) => {
                    let frames = vec![
                        Ok(Event::TextDelta {
                            text: reply.to_string(),
                        }),
                        Ok(Event::MessageStop {
                            stop_reason: StopReason::EndTurn,
                        }),
                    ];
                    let stream: EventStream = Box::pin(futures_util::stream::iter(frames));
                    Ok(stream)
                }
                Some(Err(reason)) => Err(ProviderError::Transport(reason.to_string())),
                None => Err(ProviderError::Transport(
                    "the ladder asked for more rungs than were scripted".to_string(),
                )),
            }
        }
    }

    fn a_rewrite_input() -> RewriteInput {
        RewriteInput::new(
            Vec::new(),
            "final".into(),
            Outcome::Stuck,
            "one turn".into(),
            Vec::new(),
        )
    }

    /// The tested ladder rule: a garbage rung advances, and the next usable rung is adopted
    /// (§9.3, D4). The rung that produced the set is reported so the trace can say which one.
    #[test]
    fn the_ladder_advances_past_a_garbage_rung_to_the_next_usable_one() {
        let provider = RungProvider::new(vec![
            Ok("no array here at all"),
            Ok(r#"[{"when":"after a loop","lesson":"AVOID retrying","avoid":"retry"}]"#),
        ]);
        let domain = test_domain();
        let run = rewrite_with_ladder(
            &provider,
            "m",
            "S",
            &domain,
            &a_rewrite_input(),
            ParseStrictness::Strict,
        );
        assert_eq!(
            run.attempts.len(),
            2,
            "rung 0 was tried and refused, rung 1 accepted"
        );
        assert!(
            run.attempts[0].refusal.is_some(),
            "the first rung's refusal is recorded, not discarded"
        );
        assert!(run.outcome.writes(), "a usable set is written");
        match &run.outcome {
            LadderOutcome::Accepted { rung, .. } => {
                assert_eq!(*rung, 1, "the set came from rung 1");
            }
            other => panic!("a usable rung must be accepted; got {other:?}"),
        }
        let calls = provider.calls();
        assert_eq!(
            calls.len(),
            2,
            "one call per rung, and it stopped at the first usable one"
        );
        assert_eq!(
            calls[0].0, REWRITE_LADDER[0].1,
            "the first call used rung 0's output cap"
        );
        assert_eq!(calls[1].0, REWRITE_LADDER[1].1);
        // S5: the THINKING flag per rung, asserted on the calls the ladder actually made rather than
        // only on the ladder tuple. Rung 0 is refused and rung 1 accepted, so these are the two
        // calls the loop made — and both must have thought ON, because the off rung is the third.
        assert_eq!(
            calls[0].1.thinking,
            Some("enabled"),
            "rung 0 thinks on; the off rung is only ever the last"
        );
        assert_eq!(
            calls[1].1.thinking,
            Some("enabled"),
            "rung 1 also thinks on — a refusal does not drop the ladder onto the cheap rung"
        );
    }

    /// All three rungs failing leaves the OLD set live and writes **nothing** (§9.3, D3/D4).
    #[test]
    fn a_ladder_that_exhausts_every_rung_keeps_the_old_set_and_writes_nothing() {
        let provider = RungProvider::new(vec![
            Ok("garbage"),
            Err("the call could not start"),
            Ok("still not json"),
        ]);
        let domain = test_domain();
        let old = vec![lesson("l0", None, Some("retry"))];
        let run = rewrite_with_ladder(
            &provider,
            "m",
            "S",
            &domain,
            &a_rewrite_input(),
            ParseStrictness::Strict,
        );
        assert_eq!(
            run.attempts.len(),
            REWRITE_LADDER.len(),
            "every rung was tried"
        );
        assert!(
            !run.outcome.writes(),
            "three bad rungs write nothing: no generation is numbered"
        );
        assert_eq!(
            run.outcome.clone().live_or(old.clone()),
            old,
            "and the old set is exactly what stays live"
        );
        assert_eq!(
            provider.calls().len(),
            REWRITE_LADDER.len(),
            "the ladder spends one call per rung and no more"
        );
    }

    /// A **validation** refusal advances the rung exactly like a parse failure (§9.3, D2/D4): the
    /// rule is about producing no usable set, not about which check refused it.
    #[test]
    fn the_ladder_advances_on_a_validation_refusal_too() {
        let provider = RungProvider::new(vec![
            // Parses, but names a kind outside the domain's closed list.
            Ok(r#"[{"when":"x","lesson":"PREFER escalate always","prefer":"escalate"}]"#),
            Ok(r#"[{"when":"x","lesson":"AVOID retrying","avoid":"retry"}]"#),
        ]);
        let domain = test_domain();
        let run = rewrite_with_ladder(
            &provider,
            "m",
            "S",
            &domain,
            &a_rewrite_input(),
            ParseStrictness::Strict,
        );
        assert!(
            matches!(
                &run.attempts[0].refusal,
                Some(RewriteRejection::KindOutsideList(_))
            ),
            "the first rung was refused by VALIDATION, not by parsing"
        );
        match &run.outcome {
            LadderOutcome::Accepted { rung, .. } => assert_eq!(
                *rung, 1,
                "and it advanced to the rung that produced a usable set"
            ),
            other => panic!("a validation refusal must still advance; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------------------------
    // The MAZE domain (§2.4 for the values; PROTOCOL.md and the repo spec §9 for the structure —
    // the prompt STRINGS come from research brief §5 — see the PROVENANCE block above).
    // -----------------------------------------------------------------------------------------

    /// §9.4 + §9: the maze's three prompts carry the forms their parsers depend on, the rewrite's
    /// declared keys, and NO statement about an option kind outside the rewrite's output
    /// vocabulary. This is the same regression test the Jack prompts pass, run over the maze's
    /// literals — a transcribed prompt that drifted would fail here rather than in the run.
    #[test]
    fn the_maze_prompts_pass_the_structural_test() {
        assert_eq!(
            structural_violations(&maze_prompts(), &MAZE_KINDS),
            Vec::new(),
            "the maze prompts must be structurally sound with no kind hint"
        );
    }

    /// Pin the three system prompts against the vendored `prompts.json`, byte for byte.
    ///
    /// The fixture at `conformance/fixtures/core/maze-prompts.json` is the research track's file
    /// vendored into this tree (CI cannot read the operator's path), keeping the file's own
    /// structure: the three strings live under `system_prompts`.
    #[test]
    fn maze_prompts_match_prompts_json() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/maze-prompts.json");
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            // Loud, never a silent skip: a missing fixture must FAIL, not pass.
            Err(error) => panic!(
                "{} is unreadable ({error}); the vendored prompts.json must be in the tree",
                path.display()
            ),
        };
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let prompts = maze_prompts();
        // Each prompt against its key under `system_prompts`, exactly as the file spells it.
        for (key, got) in [
            ("directive_system", &prompts.directive),
            ("decision_system", &prompts.decision),
            ("rewrite_system", &prompts.rewrite),
        ] {
            let want = pinned["system_prompts"][key]
                .as_str()
                .unwrap_or_else(|| panic!("{} has no string system_prompts.{key}", path.display()));
            assert_eq!(
                got, want,
                "the {key} drifted from prompts.json; the maze domain must run the tested \
                 wording byte for byte"
            );
        }
    }

    /// Build the rewrite input from the fixture's **structured** steps and values.
    ///
    /// Nothing here is the recorded message: every field comes from `steps`, `values` and
    /// `memory_set`, so a test that renders from this and matches `rendered_user` has proved the
    /// layout is reproduced from data rather than transcribed.
    fn maze_rewrite_input_from_fixture(
        pinned: &serde_json::Value,
        path: &std::path::Path,
    ) -> RewriteInput {
        let example = &pinned["examples"]["rewrite"];
        let steps = example["steps"]
            .as_array()
            .unwrap_or_else(|| panic!("{} has no examples.rewrite.steps", path.display()));
        let choices: Vec<ChoiceLine> = steps
            .iter()
            .map(|step| {
                let took = step["chose"].as_str().unwrap_or_default().to_string();
                let label = took.split(':').next().unwrap_or_default().to_string();
                let options: Vec<OptionLine> = step["options"]
                    .as_array()
                    .map(|offered| {
                        offered
                            .iter()
                            .map(|option| {
                                let text = option.as_str().unwrap_or_default().to_string();
                                let label = text.split(':').next().unwrap_or_default().to_string();
                                OptionLine {
                                    label,
                                    kind: None,
                                    description: text,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // Every recorded directive STOOD at the time: the fixture keeps only what was shown.
                let memory: Vec<(String, String, bool)> = step["directives"]
                    .as_array()
                    .map(|said| {
                        said.iter()
                            .map(|raw| {
                                (
                                    String::new(),
                                    raw.as_str().unwrap_or_default().to_string(),
                                    true,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                ChoiceLine {
                    seq: step["n"].as_u64().unwrap_or_default(),
                    state: String::new(),
                    options,
                    forced: step["forced"].as_bool().unwrap_or(false),
                    taken: Some(took),
                    memory,
                    pick: Some(label),
                    outcome: None,
                    result: step["result"]
                        .as_str()
                        .map(std::string::ToString::to_string),
                    cost: step["moves_spent"].as_u64().map(|moves| moves.to_string()),
                    // Review 3: the vendored step records carry no criteria fact; the producer that
                    // holds the task's criteria sets it, and silence here is not "names nothing".
                    names_criteria: None,
                }
            })
            .collect();
        let lessons: Vec<Lesson> = pinned["examples"]["memory_set"]
            .as_array()
            .map(|set| {
                set.iter()
                    .enumerate()
                    .map(|(index, lesson)| Lesson {
                        id: format!("L{}", index + 1),
                        cue: lesson["when"].as_str().unwrap_or_default().to_string(),
                        instruction: lesson["lesson"].as_str().unwrap_or_default().to_string(),
                        prefer: lesson["prefer"]
                            .as_str()
                            .map(std::string::ToString::to_string),
                        avoid: lesson["avoid"]
                            .as_str()
                            .map(std::string::ToString::to_string),
                        stored_rank: index as u32 + 1,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let values = &example["values"];
        // Built through the real constructor so the DB trailing-60 window is applied by the code
        // that owns it rather than re-implemented here: the recorded attempt has 61 steps and the
        // recorded message starts at step 2, which is exactly that cut.
        let mut input = RewriteInput::new(
            choices,
            values["map"].as_str().unwrap_or_default().to_string(),
            // The recorded `how` is the out-of-budget phrase; the class is what the renderer maps.
            Outcome::OutOfBudget,
            values["waste"].as_str().unwrap_or_default().to_string(),
            lessons,
        );
        input.steps = values["moves"].as_u64().map(|moves| moves as u32);
        input
    }

    /// The maze rewrite user message, rendered from the fixture's **structured** steps, must equal
    /// the recorded message byte for byte.
    ///
    /// This is the gate for [`DomainSpec::rewrite_layout`]: it proves the two layouts are genuinely
    /// different and that the maze's is the recorded one — the step numbers, the forced
    /// `only one option:` form, the ` | ` option join, the `your memories said:` line and the three
    /// headers all have to be right for 34,800 characters to match.
    #[test]
    fn the_maze_rewrite_user_message_reproduces_the_recorded_message() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/maze-prompts.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable ({error})", path.display()));
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let input = maze_rewrite_input_from_fixture(&pinned, &path);
        let want = pinned["examples"]["rewrite"]["rendered_user"]
            .as_str()
            .unwrap_or_else(|| panic!("{} has no rendered_user", path.display()));
        let got = maze_rewrite_user_message(&input);
        assert_eq!(
            got, want,
            "the maze rewrite user message drifted from prompts.json"
        );
        // And the two layouts must not be interchangeable: the default renderer says none of this.
        let default = rewrite_user_message(&input);
        assert_ne!(
            default, want,
            "the default layout cannot be the maze layout"
        );
        assert!(
            want.starts_with("Outcome: "),
            "the maze message leads with the outcome"
        );
        // The window is a trailing cut, so the first line keeps the SECOND step's own number.
        assert!(
            want.contains("\n\nYour choices in order:\n2. only one option:"),
            "steps keep their own numbers"
        );
    }

    /// Review M5: the reserved `track_record` block is appended after the memories as two newlines
    /// plus the text, and changing nothing else. Nothing writes it yet, so this pins the placement
    /// for whichever producer does — a silently dropped block would be invisible otherwise.
    #[test]
    fn the_maze_rewrite_appends_the_track_record_after_the_memories() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/maze-prompts.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable ({error})", path.display()));
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let input = maze_rewrite_input_from_fixture(&pinned, &path);

        // With no track record the recorded message is reproduced exactly (M5 changes nothing here).
        let without = maze_rewrite_user_message(&input);
        assert_eq!(
            without,
            pinned["examples"]["rewrite"]["rendered_user"]
                .as_str()
                .unwrap_or_default()
        );

        // With one, it lands after the memories: two newlines, then the text, at the very end.
        let mut with = input.clone();
        with.track_record = Some("Generation 3: 2 tasks, 1 improved, 0 worse.".to_string());
        let rendered = maze_rewrite_user_message(&with);
        assert_eq!(
            rendered,
            format!("{without}\n\nGeneration 3: 2 tasks, 1 improved, 0 worse."),
            "the track record is appended after the memories block, separated by two newlines"
        );
    }

    /// The frozen parameters, each in one place so a change is a deliberate edit rather than a
    /// quiet drift.
    #[test]
    fn the_maze_domain_declares_the_frozen_parameters() {
        let domain = maze_domain_spec();
        assert_eq!(
            domain.kinds,
            vec![
                "unexplored".to_string(),
                "one-way".to_string(),
                "beacon".to_string(),
                "goal".to_string()
            ],
            "the kinds, in the tested order (PROTOCOL.md:69-70)"
        );
        assert_eq!(
            domain.completing_kind.as_deref(),
            Some("goal"),
            "a reachable option onto the goal is taken by code"
        );
        assert_eq!(domain.match_text, MAZE_MATCH_TEXT);
        assert_eq!(domain.match_text, "an option leads ");
        assert_eq!(
            domain.when_no_directive,
            WhenNoDirective::DecisionCall,
            "the tested control arm was this call with (none)"
        );
        assert_eq!(domain.decides, Decides::DecisionCall);
        assert_eq!(domain.bounds.choices, ChoiceBound::Unlimited);
        assert_eq!(domain.bounds.latency, LatencyBound::None, "no wall clock");
        assert_eq!(domain.bounds.tokens.directive, 32);
        assert_eq!(domain.bounds.tokens.decision, 4);
        assert_eq!(domain.adoptions_per_phase, Adoptions::Unlimited);
        assert!(!domain.end_of_phase_revert, "no automatic revert");
        assert_eq!(domain.lessons_per_set, 8);
        assert_eq!(
            domain.outcome_rank,
            vec![Outcome::Completed, Outcome::OutOfBudget, Outcome::Stuck],
            "three tiers: no maze verdict is a harness cap"
        );
        assert_eq!(MAZE_PARSE_STRICTNESS, ParseStrictness::Lenient);
        assert_eq!(MAZE_TIE_RULE, TieRule::Candidate);
        assert_eq!(
            domain.rewrite_layout,
            RewriteLayout::Maze,
            "the maze runs the recorded rewrite layout, not Jack's default"
        );
        assert_eq!(
            jack_domain_spec("ladder", &["retry"], "recovery").rewrite_layout,
            RewriteLayout::Default,
            "Jack's own domains keep the default layout unchanged"
        );
    }

    /// Review note 1: the WHOLE rendered map goes in `goal.summary` with `known` empty, and a
    /// multi-line summary must survive into the decision message intact. The bug this pins is a
    /// summary shape that only accepts one line: the map is the state, so flattening it or
    /// re-rendering it into bullets would show the model a string the scored run never used.
    #[test]
    fn a_multi_line_map_survives_into_the_goal_summary_intact() {
        // PROTOCOL.md:95-98: one character per cell, then the position line, then the legend.
        let map = "A.?\n..G\n\nat (0, 0); exits here: ES\n\
                   A=you .=visited *=frontier b=beacon o=one-way-tile G=goal ?=unknown";
        let choice = Choice {
            domain: maze_domain_spec(),
            goal: ChoiceGoal {
                id: "maze-1".to_string(),
                summary: map.to_string(),
            },
            // The map is the state; a `known` fact list is empty, so the map cannot be bulleted or
            // re-ordered by the fact renderer.
            known: Vec::new(),
            options: vec![
                maze_option(
                    "A",
                    "unexplored",
                    "exit E from the cell you are in, leading into an \
                                                 unexplored cell; 3 cells from the nearest beacon",
                ),
                maze_option(
                    "B",
                    "one-way",
                    "exit S from the cell you are in, leading onto a \
                                              one-way tile (you cannot see from outside which way \
                                              it lets you leave)",
                ),
            ],
            completing: None,
        };
        choice.validate().expect("the choice is well formed");
        assert_eq!(choice.goal.summary, map, "the summary is the map, verbatim");
        assert!(choice.known.is_empty(), "and `known` is empty");

        let text = decision_user_text(&choice, &["A".to_string(), "B".to_string()], &[]);
        assert!(
            text.contains(map),
            "every map line survives, unbulleted and in order; got:\n{text}"
        );
        assert!(
            text.starts_with("Map:\nA.?"),
            "the map is the first thing under the Map heading; got:\n{text}"
        );
    }

    /// Review note 2: `cold_start` and `incumbent_gen` are one fact from ONE pointer read. Two
    /// reads let a peer lane move the pointer between them, so a trial could record "no incumbent"
    /// beside an incumbent generation number.
    #[test]
    fn cold_start_and_incumbent_gen_come_from_one_pointer_read() {
        let scope = store_scope();

        // COLD: an absent pointer is the cold start, and it costs exactly ONE store read.
        // `CountingStore` counts every read, so a second `pointer` call would show up as two.
        let store = CountingStore::default();
        let cold = TrialBaseline::read(&store, &scope).unwrap();
        assert_eq!(cold.incumbent_gen, None);
        assert!(cold.cold_start, "absent pointer IS the cold start");
        assert_eq!(store.reads(), 1, "one pointer read, not two");

        // LIVE: still one read, and both fields are derived from it, so they cannot disagree.
        let live_store = MemoryLessonStore::new();
        let generation = live_store
            .append_generation(&scope, vec![maze_lesson("l0", "one-way")], None, 8)
            .unwrap();
        live_store
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: generation.gen,
                    best: generation.gen,
                },
                None,
            )
            .unwrap();

        let live = TrialBaseline::read(&live_store, &scope).unwrap();
        assert_eq!(live.incumbent_gen, Some(generation.gen));
        assert!(!live.cold_start);
    }

    /// Review note 3a: a first candidate that does WORSE than the attempt made holding no lessons
    /// is refused. A cold start is not an automatic adoption.
    #[test]
    fn a_worse_cold_start_candidate_is_refused_strictly_worse() {
        let rank = maze_domain_spec().outcome_rank;
        let trial = TrialBaseline {
            incumbent_gen: None,
            cold_start: true,
        }
        .trial((Outcome::Completed, 10), Some((Outcome::Stuck, 5)));
        let decision = consider_adoption(trial, &rank, maze_phase_budget(0, RunKind::Training));
        assert!(!decision.adopted, "a worse first set must not go live");
        assert_eq!(decision.reason, AdoptionReason::StrictlyWorse);
    }

    /// Review note 3b: a cold-start TIE follows the configured rule. `attempt_order` says the two
    /// attempts are equal and nothing more, so this test reads the maze's own setting rather than
    /// asserting one hardcoded direction — and it checks the OTHER direction too, which is what
    /// makes it a test of the setting.
    #[test]
    fn a_cold_start_tie_follows_the_configured_tie_rule() {
        let rank = maze_domain_spec().outcome_rank;
        let trial = TrialBaseline {
            incumbent_gen: None,
            cold_start: true,
        }
        .trial((Outcome::Stuck, 40), Some((Outcome::Stuck, 55)));

        let adopting = consider_adoption(trial, &rank, maze_phase_budget(0, RunKind::Training));
        assert_eq!(MAZE_TIE_RULE, TieRule::Candidate);
        assert!(adopting.adopted, "a tie adopts the candidate");
        assert_eq!(adopting.reason, AdoptionReason::Tie);

        let keeping = consider_adoption(
            trial,
            &rank,
            PhaseBudget {
                tie_rule: TieRule::Incumbent,
                ..maze_phase_budget(0, RunKind::Training)
            },
        );
        assert!(
            !keeping.adopted,
            "the same trial is refused when the setting says so"
        );
    }

    /// Review note 3c: the third rung is thinking-DISABLED. The ladder's first two rungs run with
    /// thinking on; the third is the last chance and runs it off.
    ///
    /// Pinned to [`rewrite_rung_in`] with the effort switch **off**: this asserts the DEFAULT A.7
    /// ladder, so it must not read the ambient `JACK_REASONING_REWRITE_EFFORT`, whose two-rung
    /// ladder would fail it for a reason unrelated to what it tests.
    #[test]
    fn the_third_rewrite_rung_is_thinking_disabled() {
        let (first_tokens, first) = rewrite_rung_in(false, 0).expect("rung 1 exists");
        assert_eq!(first_tokens, 5_000);
        assert_eq!(first.thinking, Some("enabled"));
        let (second_tokens, second) = rewrite_rung_in(false, 1).expect("rung 2 exists");
        assert_eq!(second_tokens, 8_000);
        assert_eq!(second.thinking, Some("enabled"));
        let (third_tokens, third) = rewrite_rung_in(false, 2).expect("rung 3 exists");
        assert_eq!(third_tokens, 1_400);
        assert_eq!(
            third.thinking,
            Some("disabled"),
            "the third rung runs thinking OFF (A.7)"
        );
        assert!(
            rewrite_rung_in(false, 3).is_none(),
            "the ladder has three rungs"
        );
    }

    /// The maze's trigger is the tested one: a failure fires, a wasteful success fires, a clean
    /// success WITH lessons held is skipped, and an attempt holding none always fires.
    #[test]
    fn the_maze_trigger_is_the_tested_policy() {
        assert!(
            maze_trigger(Outcome::OutOfBudget, 0, true, 3, None, None).fires(),
            "a failure fires"
        );
        assert!(
            maze_trigger(Outcome::Completed, 0, true, 3, Some(70), Some(45)).fires(),
            "45 * 1.5 = 67.5, and 70 moves is more than that"
        );
        assert!(
            !maze_trigger(Outcome::Completed, 0, true, 3, Some(45), Some(45)).fires(),
            "a clean success with lessons held is the one skipped case"
        );
        assert!(
            maze_trigger(Outcome::Completed, 0, true, 0, Some(45), Some(45)).fires(),
            "with no lessons there was no guidance, so the attempt is worth learning from"
        );
    }

    /// The maze reads replies leniently (D2): keep the first eight, null an unknown kind and keep
    /// the lesson, skip a bad item — and never refuse the set for any of those.
    #[test]
    fn maze_rewrites_are_read_leniently() {
        let domain = maze_domain_spec();
        let items = (0..10)
            .map(|i| {
                if i == 2 {
                    // An unknown kind is nulled and the lesson KEPT.
                    format!("{{\"when\":\"w{i}\",\"lesson\":\"PREFER unexplored x\",\"prefer\":\"teleport\"}}")
                } else if i == 3 {
                    // A bad item is SKIPPED, and leaves no hole in the positional ids. It must be
                    // VALID JSON that is merely not an object (`123`): a bare non-JSON item would
                    // fail the whole-array parse instead of reaching the per-item skip.
                    "123".to_string()
                } else {
                    format!(
                        "{{\"when\":\"w{i}\",\"lesson\":\"PREFER unexplored {i}\",\
                         \"prefer\":\"unexplored\",\"avoid\":null}}"
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let reply = format!("[{items}]");
        let Rewrite::Accepted(lessons) = parse_maze_rewrite(&domain, &reply) else {
            panic!("a lenient read keeps what it can: {reply}");
        };
        assert_eq!(
            lessons.len(),
            8,
            "the first eight are kept, the rest dropped"
        );
        assert_eq!(
            lessons[0].id, "l0",
            "ids are positions in the SET, so a skipped item leaves no hole"
        );
        assert_eq!(lessons[2].id, "l2");
        assert_eq!(
            lessons[2].prefer, None,
            "the unknown kind is nulled and the lesson kept"
        );
        // The same reply is REFUSED by the strict door, which is what makes the two doors distinct.
        assert!(matches!(
            parse_rewrite(&domain, &reply),
            Rewrite::Rejected(_)
        ));
    }

    /// A maze option with the shape the producer supplies.
    ///
    /// `relation` is **`Alternative`**, not `Part`. The options are the open exits of the visited
    /// cells — up to six, nearest first — and an untaken exit stays open at the next step; they are
    /// not one-shot siblings. `Alternative` is still the right value because what `Relation` decides
    /// is what a directive may do at **this** choice: an AVOID must be able to take an option off
    /// the table, and only an alternative may be removed (§4). Under `Part` a directive only ranks
    /// and **nothing is ever removed**, so no AVOID could ever remove an option and the whole
    /// removal half of §7.4.3 would be dead code against the maze.
    ///
    /// All offered exits share the group `"exits"`, because validation requires an alternative to
    /// name a group and a group to hold at least two members. A **forced step** — one option, no
    /// choice — therefore cannot be an `Alternative` at all; see the note on
    /// [`maze_domain_spec`] for what the driver does there.
    fn maze_option(label: &str, kind: &str, description: &str) -> ChoiceOption {
        ChoiceOption {
            label: label.to_string(),
            kind: Some(kind.to_string()),
            description: description.to_string(),
            match_text: description
                .split_once("leading ")
                .map_or_else(|| description.to_string(), |(_, rest)| rest.to_string()),
            relation: Relation::Alternative,
            group: Some("exits".to_string()),
        }
    }

    /// A maze lesson of `kind`, with a distinct instruction so de-duplication keeps them apart.
    fn maze_lesson(id: &str, kind: &str) -> Lesson {
        Lesson {
            id: id.to_string(),
            cue: format!("choosing between an unexplored exit and a {kind} tile"),
            instruction: format!("PREFER unexplored exits over {kind} tiles ({id})"),
            prefer: Some("unexplored".to_string()),
            avoid: Some(kind.to_string()),
            stored_rank: 0,
        }
    }

    /// The attempt a fixture attempt object describes.
    fn attempt_from_json(value: &serde_json::Value) -> TrackAttempt {
        TrackAttempt {
            steps: value["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .map(|step| TrackStep {
                    kind: step["kind"].as_str().map(str::to_string),
                    failed: step["failed"].as_bool().unwrap_or(false),
                    sources: step["sources"]
                        .as_array()
                        .expect("sources")
                        .iter()
                        .map(|source| TrackSource {
                            lesson: source["lesson"].as_str().unwrap_or_default().to_string(),
                            obeyed: source["obeyed"].as_bool().unwrap_or(false),
                        })
                        .collect(),
                })
                .collect(),
            outcome: fixture_outcome(value["end"].as_str().expect("end")),
            moves: value["moves"].as_u64().unwrap_or(0),
            set_number: value["set_number_in_use"].as_u64().unwrap_or(0),
        }
    }

    /// The fixture's ending word as an [`Outcome`].
    ///
    /// The recorded record spells endings in the maze's own three-class words (`goal`, `budget`,
    /// `no_option`), not the wire words this module uses, so the mapping is explicit rather than a
    /// guess — an unknown word fails loudly instead of silently counting nothing.
    fn fixture_outcome(word: &str) -> Outcome {
        match word {
            "goal" => Outcome::Completed,
            "budget" => Outcome::OutOfBudget,
            "no_option" => Outcome::Stuck,
            other => panic!("unknown ending {other} in the fixture"),
        }
    }

    /// `to_value` with the attempt endings spelled the fixture's way.
    ///
    /// The two differ only in that spelling (`completed` vs `goal`), so normalising both sides keeps
    /// the assertion about the counts rather than about vocabulary.
    fn normalised_counts(value: &serde_json::Value) -> serde_json::Value {
        let mut value = value.clone();
        if let Some(attempts) = value["attempts"].as_array_mut() {
            for attempt in attempts {
                let spelled = match attempt["end"].as_str() {
                    Some("completed") => "goal",
                    Some("out-of-budget") => "budget",
                    Some("stuck") => "no_option",
                    other => other.unwrap_or_default(),
                };
                attempt["end"] = serde_json::Value::String(spelled.to_string());
            }
        }
        value
    }

    /// The track-record block, replayed from the two real examples the research track vendored.
    ///
    /// Each example is a real unit's step records, the record the run itself saved after recounting
    /// them, and the block the research track's renderer produced from that record. The producer here must
    /// turn the steps into the same counts and then the same text, character for character — no
    /// tolerance, because a block the model reads has to be reproducible from what was counted.
    #[test]
    fn the_track_record_renders_the_two_real_examples() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/track-record-block.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable ({error})", path.display()));
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let wording = maze_track_record_wording();

        let examples = pinned["examples"]
            .as_object()
            .expect("examples is an object");
        assert_eq!(examples.len(), 2, "both real examples are replayed");

        for (name, example) in examples {
            let mut record = TrackRecord::new(&wording);
            for attempt in example["attempts"].as_array().expect("attempts") {
                record.add_attempt(attempt_from_json(attempt));
            }

            assert_eq!(
                normalised_counts(&record.to_value()),
                normalised_counts(&example["counts"]),
                "{name}: the record counted from the step records must match the run's own"
            );

            let memories: Vec<Lesson> = example["memories_held"]
                .as_array()
                .expect("memories_held")
                .iter()
                .enumerate()
                .map(|(rank, held)| Lesson {
                    id: format!("m{rank}"),
                    cue: held["when"].as_str().unwrap_or_default().to_string(),
                    instruction: held["lesson"].as_str().unwrap_or_default().to_string(),
                    prefer: None,
                    avoid: None,
                    stored_rank: u32::try_from(rank).unwrap_or(0),
                })
                .collect();

            assert_eq!(
                record.render(&wording, &memories),
                example["rendered_block"].as_str().expect("rendered_block"),
                "{name}: the block must be reproduced character for character"
            );
        }
    }

    /// The maze wording and its section-4 prompt, byte for byte against the vendored file.
    ///
    /// The same gate the three call prompts get: an edit here that is not also in the recorded file
    /// fails, so the block cannot drift from the wording the scored run used.
    #[test]
    fn maze_track_record_wording_matches_the_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/fixtures/core/track-record-block.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} is unreadable ({error})", path.display()));
        let pinned: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));

        let wording = maze_track_record_wording();
        let recorded = &pinned["wording"];
        assert_eq!(
            wording.line_1,
            recorded["line_1"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.line_2,
            recorded["line_2"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.kind_heading,
            recorded["kind_heading"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.kind_line,
            recorded["kind_line"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.lesson_heading,
            recorded["lesson_heading"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.lesson_line_with_record,
            recorded["lesson_line_with_record"]
                .as_str()
                .unwrap_or_default()
        );
        assert_eq!(
            wording.lesson_line_without_record,
            recorded["lesson_line_without_record"]
                .as_str()
                .unwrap_or_default()
        );
        assert_eq!(
            wording.no_memories_line,
            recorded["no_memories_line"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.missing_kind,
            recorded["missing_kind"].as_str().unwrap_or_default()
        );
        assert_eq!(
            wording.ends_shown,
            usize::try_from(recorded["ends_shown"].as_u64().expect("ends_shown")).unwrap_or(0)
        );
        assert_eq!(
            wording.near_end_tail,
            usize::try_from(recorded["near_end_tail"].as_u64().expect("near_end_tail"))
                .unwrap_or(0)
        );
        for (outcome, phrase) in recorded["end_phrases"].as_object().expect("end_phrases") {
            assert_eq!(
                wording.end_phrases.get(outcome).map(String::as_str),
                phrase.as_str(),
                "the phrase for {outcome} must be the recorded one"
            );
        }
        assert_eq!(
            wording.rewrite_system_with_track,
            pinned["system_prompts"]["rewrite_system_track"]
                .as_str()
                .unwrap_or_default(),
            "the section-4 prompt is sent verbatim"
        );
    }

    /// Supplying a record swaps the system prompt; supplying none keeps the old one byte for byte.
    ///
    /// The swap is keyed on the **input**, so a domain that declares a record still sends the old
    /// prompt on a rewrite that carries none — and a domain that declares no record (Jack's own)
    /// keeps its own prompt even when a block is supplied.
    #[test]
    fn the_rewrite_system_prompt_swaps_only_when_a_record_is_supplied() {
        let plain = RewriteInput::new(
            Vec::new(),
            "final".into(),
            Outcome::Stuck,
            "none".into(),
            Vec::new(),
        );
        let maze = maze_domain_spec();
        assert_eq!(
            rewrite_system_for(&maze, &plain),
            maze.prompts.rewrite,
            "no record: the old prompt, byte for byte"
        );

        let mut with = plain.clone();
        with.track_record = Some("Attempts: 3 reached the goal.".into());
        assert_eq!(
            rewrite_system_for(&maze, &with),
            maze_track_record_wording().rewrite_system_with_track,
            "a record: the section-4 prompt"
        );

        let jack = jack_domain_spec("ladder", &["retry", "stop"], "recovery");
        assert_eq!(
            rewrite_system_for(&jack, &with),
            jack.prompts.rewrite,
            "a domain that declares no track record keeps its own prompt even with a block"
        );
    }

    /// The counting rules the two real examples do not exercise.
    ///
    /// A missing kind counts as the domain's catch-all, a one-step failed attempt counts that step
    /// as near the end, a blocked step is not also a `next_failed` for the step before it, and a
    /// lesson is keyed by its exact text so a reworded one starts with no record.
    #[test]
    fn the_record_counts_the_small_cases_the_real_examples_do_not() {
        let wording = maze_track_record_wording();
        let mut record = TrackRecord::new(&wording);

        record.add_attempt(TrackAttempt {
            steps: vec![TrackStep {
                kind: None,
                failed: false,
                sources: Vec::new(),
            }],
            outcome: Outcome::OutOfBudget,
            moves: 1,
            set_number: 0,
        });
        let counts = record.to_value();
        let unexplored = &counts["kinds"]["unexplored"];
        assert_eq!(
            unexplored["taken"].as_u64(),
            Some(1),
            "a step with no kind of its own counts as the domain's catch-all, not as an empty kind"
        );
        assert_eq!(
            unexplored["near_end"].as_u64(),
            Some(1),
            "a one-step failed attempt counts its only step as near the end"
        );

        // A blocked step is its own `blocked`, and the step before it takes the `next_failed`.
        let mut blocked = TrackRecord::new(&wording);
        blocked.add_attempt(TrackAttempt {
            steps: vec![
                TrackStep {
                    kind: Some("beacon".into()),
                    failed: false,
                    sources: Vec::new(),
                },
                TrackStep {
                    kind: Some("beacon".into()),
                    failed: true,
                    sources: Vec::new(),
                },
            ],
            outcome: Outcome::Stuck,
            moves: 2,
            set_number: 0,
        });
        let counts = blocked.to_value();
        assert_eq!(
            counts["kinds"]["beacon"]["blocked"].as_u64(),
            Some(1),
            "the blocked step counts itself"
        );
        assert_eq!(
            counts["kinds"]["beacon"]["next_failed"].as_u64(),
            Some(1),
            "and the step it followed takes the next_failed, counted once"
        );

        // The lesson key is the exact text: a reworded lesson is a different lesson.
        let mut lessons = TrackRecord::new(&wording);
        lessons.add_attempt(TrackAttempt {
            steps: vec![TrackStep {
                kind: Some("goal".into()),
                failed: false,
                sources: vec![TrackSource {
                    lesson: "PREFER the goal option".into(),
                    obeyed: true,
                }],
            }],
            outcome: Outcome::Completed,
            moves: 1,
            set_number: 0,
        });
        let counts = lessons.to_value();
        assert_eq!(
            counts["lessons"]["PREFER the goal option"]["obeyed"].as_u64(),
            Some(1)
        );
        assert_eq!(
            counts["lessons"]["PREFER the goal option"]["attempts"].as_u64(),
            Some(1),
            "obeyed in one attempt"
        );
        assert_eq!(
            counts["lessons"]["PREFER the goal option"]["reached"].as_u64(),
            Some(1),
            "and that attempt reached the goal"
        );
        assert!(
            counts["lessons"]["PREFER goal options instead"].is_null(),
            "a reworded lesson is a different key and starts with no record"
        );
    }

    /// An attempt of `steps` choices, all `kind`, ending with `outcome`.
    fn attempt_of(steps: usize, kind: &str, outcome: Outcome, set_number: u64) -> TrackAttempt {
        TrackAttempt {
            steps: (0..steps)
                .map(|_| TrackStep {
                    kind: Some(kind.to_string()),
                    failed: false,
                    sources: Vec::new(),
                })
                .collect(),
            outcome,
            moves: u64::try_from(steps).unwrap_or(0),
            set_number,
        }
    }

    /// The counts run over every attempt; only the `In order:` list is cut to the last 30.
    ///
    /// The real examples have 1 and 5 attempts, so neither can show the cut. This one has 31: the
    /// counts must say 31 and the list must show 30, because a cut that also cut the counts would
    /// understate a record the model is told is over *all* attempts.
    #[test]
    fn the_ends_list_is_cut_to_the_last_thirty_but_the_counts_are_not() {
        let wording = maze_track_record_wording();
        let mut record = TrackRecord::new(&wording);
        // Thirty stuck attempts, then one that reached the goal: the cut must DROP the first
        // exactly one, so a list showing 31 or 29 fails either way.
        for _ in 0..30 {
            record.add_attempt(attempt_of(1, "unexplored", Outcome::Stuck, 0));
        }
        record.add_attempt(attempt_of(1, "unexplored", Outcome::Completed, 0));

        assert_eq!(record.attempts(), 31, "the counts see all 31 attempts");
        let block = record.render(&wording, &[]);
        assert!(
            block.starts_with(
                "BIGGER PICTURE — track record over all 31 attempts so far (counted by code):"
            ),
            "the opening line counts all 31: {block}"
        );
        assert!(
            block.contains("Attempts: 1 reached the goal, 30 got stuck, 0 ran out of moves."),
            "every count is over all 31 attempts: {block}"
        );
        let shown = block
            .split("In order: ")
            .nth(1)
            .and_then(|tail| tail.split('.').next())
            .unwrap_or_default();
        assert_eq!(
            shown.split(", ").count(),
            30,
            "the In order list shows the last 30 endings only: {shown}"
        );
        assert!(
            !shown.contains("reached the goal") || shown.matches("reached the goal").count() == 1,
            "the list is the LAST 30, so the final reached-the-goal ending is in it: {shown}"
        );
    }

    /// Two kinds whose `taken` is equal render in the order they were **first seen**.
    ///
    /// Sorting by count alone would let a stable sort decide ties by insertion order and a
    /// count-only sort leave it to the map — either way the block could reshuffle between rewrites
    /// over a fixed record. First-seen is stated and must be what the renderer uses, so a kind that
    /// appeared first but was overtaken still leads its tie.
    #[test]
    fn kinds_with_equal_taken_keep_the_order_they_were_first_seen() {
        let wording = maze_track_record_wording();
        let mut record = TrackRecord::new(&wording);
        // beacon seen first, then one-way; equal taken counts afterwards.
        record.add_attempt(TrackAttempt {
            steps: vec![
                TrackStep {
                    kind: Some("beacon".into()),
                    failed: false,
                    sources: Vec::new(),
                },
                TrackStep {
                    kind: Some("one-way".into()),
                    failed: false,
                    sources: Vec::new(),
                },
            ],
            outcome: Outcome::Completed,
            moves: 2,
            set_number: 0,
        });

        let counts = record.to_value();
        assert_eq!(counts["kinds"]["beacon"]["taken"].as_u64(), Some(1));
        assert_eq!(
            counts["kinds"]["one-way"]["taken"].as_u64(),
            Some(1),
            "the two kinds are tied on taken, which is the case this test is about"
        );

        let block = record.render(&wording, &[]);
        let beacon_at = block.find("- beacon:").expect("beacon renders");
        let one_way_at = block.find("- one-way:").expect("one-way renders");
        assert!(
            beacon_at < one_way_at,
            "a tie keeps first-seen order, so beacon (seen first) renders before one-way"
        );
    }

    /// One lesson obeyed in attempts under two different set numbers is one row, not two.
    ///
    /// The key is the text alone, so a lesson carried from the incumbent set into the candidate set
    /// keeps accumulating: its counts run across generations rather than restarting when the set
    /// number changes. Keying by (text, set) would split it and show each half as a lesson with a
    /// short history.
    #[test]
    fn the_same_lesson_text_accumulates_across_set_numbers() {
        let wording = maze_track_record_wording();
        let mut record = TrackRecord::new(&wording);
        let lesson = "PREFER the unexplored option";

        for set_number in [0_u64, 1, 1] {
            record.add_attempt(TrackAttempt {
                steps: vec![TrackStep {
                    kind: Some("unexplored".into()),
                    failed: false,
                    sources: vec![TrackSource {
                        lesson: lesson.to_string(),
                        obeyed: true,
                    }],
                }],
                outcome: Outcome::Completed,
                moves: 1,
                set_number,
            });
        }

        let counts = record.to_value();
        let row = &counts["lessons"][lesson];
        assert_eq!(
            row["obeyed"].as_u64(),
            Some(3),
            "all three attempts counted, though they ran under set 0 and set 1"
        );
        assert_eq!(
            row["attempts"].as_u64(),
            Some(3),
            "obeyed in three attempts across two set numbers"
        );
        assert_eq!(
            counts["lessons"].as_object().map(serde_json::Map::len),
            Some(1),
            "one row keyed by text, not one per set number"
        );
        assert_eq!(
            record.render(&wording, &[]),
            record.render(&wording, &[]),
            "rendering this record is deterministic"
        );
    }

    // --- #640 items 1 and 3: the counter and the producer's zero-cost arms ----------------------

    /// A state with one unproven criterion, the shape the A.4 site raises.
    fn one_unproven() -> DoneOrContinueState<'static> {
        static CRITERIA: [(&str, bool); 1] = [("criterion 1 report.html has no evidence", false)];
        // The state borrows the criteria; a `static` keeps the borrow alive for the call without
        // an allocation the test then has to free.
        static NAMES: std::sync::OnceLock<Vec<(String, bool)>> = std::sync::OnceLock::new();
        let criteria = NAMES.get_or_init(|| {
            CRITERIA
                .iter()
                .map(|(name, has)| ((*name).to_string(), *has))
                .collect()
        });
        DoneOrContinueState {
            goal_id: DONE_OR_CONTINUE_GOAL_ID,
            goal_summary: "1/1 acceptance criteria unproven",
            criteria,
            budget_share_left: 80,
            asked: 0,
            changed_since_last_ask: None,
        }
    }

    /// A lesson whose declared kind IS on this domain's table.
    ///
    /// The shared `a_lesson` fixture prefers `narrow`, which no done-or-continue option carries —
    /// so a set built from it is filtered out before any call and a "does it call?" test written
    /// over it would pass vacuously. This one is eligible by construction.
    fn an_eligible_lesson(id: &str) -> Lesson {
        Lesson {
            id: id.into(),
            cue: "half the criteria have no evidence yet".into(),
            instruction: format!("carry on rather than claim done ({id})"),
            prefer: Some(DONE_OR_CONTINUE_KINDS[1].to_string()),
            avoid: Some(DONE_OR_CONTINUE_KINDS[0].to_string()),
            stored_rank: 0,
        }
    }

    fn an_eligible_generation(gen: u64) -> Generation {
        Generation::new(
            gen,
            vec![an_eligible_lesson("l0")],
            None,
            JACK_LESSONS_PER_SET,
        )
        .expect("one lesson is within the cap")
    }

    fn a_window(
        provider: &Arc<SideProvider>,
        store: &Arc<CountingStore>,
        settings: ReasoningSettings,
    ) -> ReasoningWindow {
        let concrete: Arc<SideProvider> = Arc::clone(provider);
        let seam: Arc<dyn Provider> = concrete;
        // Two steps, the same reason the provider needs them: unsizing applies to an OWNED Arc
        // being assigned to the trait object, not to `Arc::clone`'s own argument.
        let concrete_store: Arc<CountingStore> = Arc::clone(store);
        let storage: Arc<dyn LessonStorage> = concrete_store;
        ReasoningWindow::new(
            seam,
            "window-model",
            Box::new(TokenOverlap),
            storage,
            done_or_continue_scope("jack", "jack-dev"),
            settings,
        )
    }

    /// **#640 item 3, off arm.** With `JACK_REASONING_AGENT` off the producer makes no model call
    /// AND does not read the lesson store — the two halves of the zero-extra-call guarantee, each
    /// asserted against a measured counter rather than a comment (§13.2).
    #[test]
    fn the_window_off_makes_no_call_and_reads_no_store() {
        let provider = Arc::new(SideProvider::new(vec![("", Ok("PREFER B: carry on"))]));
        let store = Arc::new(CountingStore::default());
        let window = a_window(&provider, &store, ReasoningSettings::default());
        let state = one_unproven();

        assert!(
            window.consult(0, &state).is_none(),
            "off produces no verdict at all"
        );
        assert!(
            provider.calls().is_empty(),
            "off must spend NO model call — the load-bearing property of the whole switch"
        );
        assert_eq!(
            store.reads(),
            0,
            "off must not even read the lesson store: a read is a cost the off arm cannot pay"
        );
        assert_eq!(store.writes(), 0, "off must never write the store");
    }

    /// **#640 item 3, on-with-no-lessons arm.** The gate is on but the scope has no live
    /// generation: the store IS read (so this is not the off path again) and the decision still
    /// makes no model call (§13.2's cost test).
    #[test]
    fn the_window_on_with_no_lessons_reads_the_store_and_makes_no_call() {
        let provider = Arc::new(SideProvider::new(vec![("", Ok("PREFER B: carry on"))]));
        let store = Arc::new(CountingStore::default());
        let window = a_window(&provider, &store, on());
        let state = one_unproven();

        assert!(
            window.consult(0, &state).is_none(),
            "no live lessons means no consulted verdict"
        );
        assert!(
            provider.calls().is_empty(),
            "an armed gate with an empty scope must still spend nothing"
        );
        assert!(
            store.reads() > 0,
            "the store must actually have been consulted — otherwise this test is the off test \
             again and proves nothing about the on arm"
        );
    }

    /// **The non-vacuity arm.** The same window, the same state, one live lesson whose kind is on
    /// the table: now a call IS made and a verdict IS reached. Without this, the two zero-call
    /// tests above would still pass if the consult path were dead altogether.
    #[test]
    fn the_window_on_with_a_live_lesson_does_call() {
        let provider = Arc::new(SideProvider::new(vec![
            ("Options:", Ok("PREFER B: carry on")),
            ("Your choice", Ok("B")),
        ]));
        let store = Arc::new(CountingStore::default());
        // Generation 1 is stored AND pointed at: a stored-but-unpointed set is inert (§6.3), so
        // the pointer is what makes this a live lesson.
        store
            .put_generation(
                &done_or_continue_scope("jack", "jack-dev"),
                &an_eligible_generation(1),
            )
            .unwrap();
        store
            .commit_pointer(
                &LessonPointer {
                    scope: done_or_continue_scope("jack", "jack-dev"),
                    live: 1,
                    best: 1,
                },
                None,
            )
            .unwrap();
        store.reset();

        let window = a_window(&provider, &store, on());
        let state = one_unproven();
        let consultation = window
            .consult(3, &state)
            .expect("a live, eligible lesson must reach a consulted verdict");

        assert!(
            !provider.calls().is_empty(),
            "the on arm with a live lesson MUST spend a call — this is what makes the zero-call \
             assertions above meaningful"
        );
        assert!(
            consultation.record.calls.total() > 0,
            "the journal must record the call the provider saw"
        );
        assert_eq!(consultation.record.seq, 3, "the seq is the caller's");
        assert!(store.reads() > 0, "the live set was loaded");
    }

    /// **#640 item 1: the counter's pricing rule.** A `declare-done` is a concession only while
    /// something is unproven; on a proved surface the same pick is the correct ending and must not
    /// be priced as a wrong-done cost.
    #[test]
    fn the_counter_prices_a_concession_only_while_something_is_unproven() {
        let done = DONE_OR_CONTINUE_LABELS[0];
        let cont = DONE_OR_CONTINUE_LABELS[1];

        let conceded = count_outcome(Some(done), true, true);
        assert_eq!(
            conceded.conceded, 1,
            "declare-done while unproven is a concession"
        );
        assert_eq!(conceded.continued, 0);

        let correct = count_outcome(Some(done), true, false);
        assert_eq!(
            correct.conceded, 0,
            "declare-done on a PROVED surface is the right ending, not a cost"
        );

        let carried = count_outcome(Some(cont), true, true);
        assert_eq!(carried.continued, 1);
        assert_eq!(carried.conceded, 0);

        // Nothing picked, and nothing consulted — the refusal's own shape.
        let bare = count_outcome(None, false, true);
        assert_eq!(bare, DoneOrContinueCounts::default());
    }

    /// The tally the frame carries accumulates by ONE rule, and `to_value` renders every number
    /// including the zeros — the "surface the zero" rule the other per-run counts follow.
    #[test]
    fn the_counter_folds_and_renders_every_number() {
        let mut total = DoneOrContinueCounts::default();
        let mut fold = count_outcome(Some(DONE_OR_CONTINUE_LABELS[1]), true, true);
        fold.raised = 1;
        total += fold;
        total += DoneOrContinueCounts {
            raised: 1,
            ..DoneOrContinueCounts::default()
        };

        assert_eq!(total.raised, 2);
        assert_eq!(total.consulted, 1);
        assert_eq!(total.continued, 1);

        let value = total.to_value();
        for key in ["raised", "consulted", "continued", "conceded"] {
            assert!(
                value.get(key).is_some(),
                "the frame shape carries `{key}`, zeros included"
            );
        }
        assert_eq!(value["conceded"], 0, "a zero is reported, not omitted");
    }

    /// **#640 item 2: arm (d) sits behind its OWN switch.** With `fixed_rule` off the rule says
    /// nothing even when the gate is on, so the A/B can isolate the arm.
    #[test]
    fn the_fixed_rule_is_behind_its_own_switch() {
        let criteria = vec![("criterion 1 report.html".to_string(), false)];
        let off = ReasoningSettings {
            fixed_rule: false,
            ..on()
        };
        assert!(
            fixed_rule_verdict(&criteria, off).is_none(),
            "the rule must not speak unless its own switch is set"
        );

        let armed = ReasoningSettings {
            fixed_rule: true,
            ..on()
        };
        let verdict = fixed_rule_verdict(&criteria, armed).expect("armed, so it speaks");
        assert_eq!(
            verdict.pick.as_deref(),
            Some(DONE_OR_CONTINUE_LABELS[1]),
            "unproven criteria mean carry on"
        );

        let proved = vec![("criterion 1 report.html".to_string(), true)];
        let verdict = fixed_rule_verdict(&proved, armed).expect("armed on a proved surface");
        assert_eq!(
            verdict.pick.as_deref(),
            Some(DONE_OR_CONTINUE_LABELS[0]),
            "every criterion proved means declare done"
        );

        assert!(
            fixed_rule_verdict(&[], armed).is_none(),
            "a task with no acceptance surface has no such choice at all"
        );
    }

    // --- #640 stage 1: the RECOVERY domain, the steer, and the situation-match rule (§1, §5) ----

    /// The recovery scope, which no shared helper builds: the store namespace is the third
    /// component, so a done-or-continue scope would silently point these tests at another domain.
    fn recovery_scope() -> LessonScope {
        LessonScope {
            project: "jack".into(),
            role: "jack-dev".into(),
            domain: RECOVERY_DOMAIN_ID.into(),
        }
    }

    /// One failed-call state, the shape the agent's seam builds.
    fn a_recovery_state() -> RecoveryState<'static> {
        RecoveryState {
            tool: "bash",
            failure: "nonzero-exit:2",
            current_situation: "repetition loop",
            budget_share_left: 70,
            asked: 0,
        }
    }

    /// A lesson whose kinds are on the recovery table, so it survives the eligibility filter and
    /// the window can actually reach a consultation.
    fn a_recovery_lesson(id: &str, cue: &str, prefer: &str, avoid: Option<&str>) -> Lesson {
        Lesson {
            id: id.into(),
            cue: cue.into(),
            instruction: format!("prefer {prefer} here ({id})"),
            prefer: Some(prefer.into()),
            avoid: avoid.map(Into::into),
            stored_rank: 0,
        }
    }

    /// §5.4's "projection, not invention": the closed list is the two existing enumerations and
    /// nothing new. Enumerating `DegenerateClass::ALL` is what keeps it from going short when a
    /// seventh class lands, so the count is asserted against that array rather than hard-coded.
    #[test]
    fn the_situation_list_projects_both_existing_enumerations() {
        let situations = recovery_situations();
        assert_eq!(
            situations.len(),
            crate::degenerate::DegenerateClass::ALL.len() + 4,
            "the six degenerate classes plus the four verify axes, and nothing else"
        );
        assert!(
            situations.contains(&"repetition loop")
                && situations.contains(&"invalid tool call")
                && situations.contains(&"verify axis A"),
            "the list must carry both families §5.4 names: {situations:?}"
        );
        assert!(
            !situations.contains(&"A"),
            "a bare wire letter would match almost any cue by substring, so the axes are spelled \
             as phrases"
        );
    }

    /// §5.4/§5.5: a failure is placed in the list or answers `""` — the inert case. The hyphen
    /// normalisation is asserted because both spellings reach this function in the tree.
    #[test]
    fn a_failure_is_placed_in_the_closed_list_or_answers_empty() {
        // The ONE tag that maps: the same event under two vocabularies. Both were already in the
        // tree — the failure side spelled it `invalid-arguments`, the situation side
        // `invalid tool call` — and until #640 nothing joined them.
        assert_eq!(
            recovery_situation_for(crate::tool_failure::TAG_INVALID_ARGUMENTS),
            "invalid tool call",
        );

        // Every OTHER real tag answers `""`. This is the assertion the old substring rule could not
        // have made, and the reason the situation switch was inert in production: the two closed
        // vocabularies share no name, so searching one for the other always found nothing.
        for tag in [
            crate::tool_failure::TAG_TIMEOUT,
            "cancelled",
            "permission",
            "confinement",
            "file-not-found",
            "dispatch-refused",
            "hook-blocked",
            "unavailable",
            "child-bound",
            "read-budget",
            "verification-budget",
            "other",
        ] {
            assert_eq!(
                recovery_situation_for(tag),
                "",
                "`{tag}` names how a CALL failed, which no reply- or axis-situation describes; \
                 it must fall through to the #570 ranking rather than be forced into the list"
            );
        }

        // A nonzero exit carries its code; the stem is what decides, so the code never changes the
        // answer.
        assert_eq!(recovery_situation_for("nonzero-exit:2"), "");
        assert_eq!(recovery_situation_for("nonzero-exit:127"), "");

        // Whatever the mapping answers must be a MEMBER of the closed list or empty — otherwise the
        // rule could be told a situation it could never then match.
        let situations = recovery_situations();
        for tag in [crate::tool_failure::TAG_INVALID_ARGUMENTS, "timeout", ""] {
            let situation = recovery_situation_for(tag);
            assert!(
                situation.is_empty() || situations.contains(&situation),
                "`{tag}` mapped to {situation:?}, which is not in the closed list"
            );
        }
    }

    /// §13.1: the recovery domain is off by default and off raises **no choice** — so nothing is
    /// matched, nothing journalled, no call reachable.
    #[test]
    fn the_recovery_choice_is_off_by_default_and_lists_the_four_kinds() {
        let state = a_recovery_state();
        assert!(
            recovery_choice(&state, ReasoningSettings::default()).is_none(),
            "with the gate off there is no recovery choice at all"
        );
        let choice = recovery_choice(&state, on()).expect("an armed gate raises the choice");
        choice
            .validate()
            .expect("the choice must pass the graph's own rules");
        assert_eq!(
            choice.options.len(),
            RECOVERY_KINDS.len(),
            "the four alternatives §1.3 names"
        );
        for (option, kind) in choice.options.iter().zip(RECOVERY_KINDS) {
            assert_eq!(
                option.kind.as_deref(),
                Some(kind),
                "code assigns every kind"
            );
        }
        assert_eq!(choice.completing, None, "recovery never completes a task");
        assert!(
            choice.options[0].description.contains("70% of budget left"),
            "the description carries the code-known budget band: {}",
            choice.options[0].description
        );
    }

    /// The steer is read off the journal record's **pick**, and names the option's code-assigned
    /// kind — never a fifth kind the model's prose might imply.
    #[test]
    fn the_steer_names_the_kind_of_the_picked_option() {
        let provider = Arc::new(SideProvider::new(vec![
            ("Options:", Ok("PREFER A: run it again once")),
            ("Your choice", Ok("A")),
        ]));
        let state = a_recovery_state();
        let choice = recovery_choice(&state, on()).expect("a choice");
        let lessons = vec![a_recovery_lesson("r0", "a call failed", "retry", None)];
        let consultation = ask(51, &provider, &choice, &lessons, on()).expect("consulted");
        assert_eq!(
            consultation.record.pick.as_deref(),
            Some(RECOVERY_LABELS[0]),
            "the fixture must reach a pick, or the steer below is vacuous"
        );
        let line =
            recovery_steer(&consultation.record, SteerMode::Order).expect("a pick must steer");
        assert!(
            line.contains(RECOVERY_KINDS[0]),
            "the line names the picked option's kind: {line}"
        );
        assert!(
            line.contains("[recovery]"),
            "the line is marked as the harness's own text, not the user's: {line}"
        );
    }

    /// #640: the two steer registers are pinned word for word, because the A/B they exist for
    /// compares an arm that says `order` against one that says `advise` and nothing else.
    ///
    /// Three claims, and each is the one a drifted string would break:
    ///
    /// 1. `order` is **the shipped sentence to the byte**. The literals below are written out
    ///    rather than compared to the code, so an edit to either arm has to be made twice.
    /// 2. `advise` recommends the **same pick** — same kind, same reason — in a register that
    ///    offers rather than orders.
    /// 3. `advise` cannot be mistaken for `order`: it does not carry the hard-order phrase, and it
    ///    is not equal to the order line. Without this the switch could be wired but inert, which
    ///    is the exact failure mode #640's first wiring shipped.
    #[test]
    fn the_steer_renders_either_a_hard_order_or_a_recommendation() {
        let provider = Arc::new(SideProvider::new(vec![
            ("Options:", Ok("PREFER A: run it again once")),
            ("Your choice", Ok("A")),
        ]));
        let state = a_recovery_state();
        let choice = recovery_choice(&state, on()).expect("a choice");
        let lessons = vec![a_recovery_lesson("r0", "a call failed", "retry", None)];
        let consultation = ask(52, &provider, &choice, &lessons, on()).expect("consulted");
        assert_eq!(
            consultation.record.pick.as_deref(),
            Some(RECOVERY_LABELS[0]),
            "the fixture must reach the retry pick, or both wordings below are vacuous"
        );

        let order =
            recovery_steer(&consultation.record, SteerMode::Order).expect("a pick must steer");
        let advise =
            recovery_steer(&consultation.record, SteerMode::Advise).expect("a pick must steer");

        // (1) `order` is the wording every prior trial was run against, written out in full.
        assert_eq!(
            order,
            "[recovery] The last call failed. Take the retry path: run the same call again once. \
             This is a hard instruction for the next call, not a suggestion.",
            "the default register must stay byte-identical to the shipped sentence"
        );

        // (2) `advise` names the same pick and the same reason, as a recommendation.
        assert!(
            advise.starts_with("[recovery] "),
            "both registers keep the marker a downstream grep keys on: {advise}"
        );
        assert!(
            advise.contains("the retry path"),
            "the recommendation must name the SAME kind the record picked: {advise}"
        );
        assert!(
            advise.contains("run the same call again once"),
            "and the same reason, or the two arms would differ in what they say: {advise}"
        );
        assert!(
            advise.to_ascii_lowercase().contains("suggest"),
            "the recommendation must read as advice, not as an order: {advise}"
        );
        assert!(
            advise.to_ascii_lowercase().contains("instead"),
            "the model must be free to decline it: {advise}"
        );

        // (3) The arm is distinguishable, which is what makes an A/B over this switch possible.
        assert_ne!(
            advise, order,
            "the two registers must not render the same line"
        );
        assert!(
            !advise.contains("This is a hard instruction"),
            "the advise arm must not carry the hard-order phrasing at all: {advise}"
        );
    }

    /// The switch itself: `order` by default, `advise` only when asked, and an unreadable value
    /// keeps the default rather than guessing a register nothing was measured against.
    #[test]
    fn the_steer_switch_defaults_to_order_and_env_arms_advise() {
        assert_eq!(
            ReasoningSettings::default().steer,
            SteerMode::Order,
            "the switch must ship at the wording every prior trial used"
        );
        assert_eq!(
            ReasoningSettings::from_get(|_| None).steer,
            SteerMode::Order,
            "an unset environment must leave the shipped wording in place"
        );
        let advised = ReasoningSettings::from_get(|key| {
            (key == ENV_REASONING_STEER).then(|| "advise".to_string())
        });
        assert_eq!(advised.steer, SteerMode::Advise, "its own switch arms it");
        assert_eq!(
            advised,
            ReasoningSettings {
                steer: SteerMode::Advise,
                ..ReasoningSettings::default()
            },
            "the steer register must move nothing else"
        );

        // Every other spelling — a typo, a falsy value, a blank — keeps the measured wording. In
        // particular a falsy value must NOT be read as "no steer": the line is still rendered.
        for value in [
            "order", "ORDER", " Order ", "advise ", "ADVISE", "0", "false", "", "typo",
        ] {
            let settings = ReasoningSettings::from_get(|key| {
                (key == ENV_REASONING_STEER).then(|| (*value).to_string())
            });
            let expected = if value.trim().eq_ignore_ascii_case("advise") {
                SteerMode::Advise
            } else {
                SteerMode::Order
            };
            assert_eq!(
                settings.steer, expected,
                "{value:?} must resolve to {expected:?}"
            );
        }
    }

    /// §5.1, the strict half: a cue naming **another** situation cannot remove the option.
    #[test]
    fn a_cue_naming_another_situation_cannot_remove() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        // The AVOID must name the kind it avoids ("retry"), or check 3 drops it as
        // `NoKindDeclared` before the situation rule is ever consulted — and then this test would
        // pass on an empty removal list for a reason that has nothing to do with §5.1.
        let lesson = a_recovery_lesson("l1", "after a repetition loop", "narrow", Some("retry"));
        let proposals = vec![proposal(lesson, "A", DirectiveVerb::Avoid)];
        let situations = ["wrong language", "repetition loop", "cut off"];
        let mut tally = SituationTally::default();
        let verdict = adjudicate_with(
            &options,
            &proposals,
            None,
            SituationRule::On {
                situations: &situations,
                current: "cut off",
            },
            &mut tally,
        );
        assert!(
            verdict.removed.is_empty(),
            "a lesson learned in another situation must not delete this escape"
        );
        assert_eq!(tally.overridden, 1, "the override is counted, not silent");
        assert!(
            tally.consulted(),
            "the rule engaged, so the arm is readable as live"
        );
    }

    /// §5.1, the permissive half: the same AVOID removes when the cue names the **current**
    /// situation, which is the case the rule exists for.
    #[test]
    fn a_cue_naming_the_current_situation_may_remove() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        // Same fixture requirement as the strict half: the AVOID must declare the kind it avoids,
        // or check 3 drops it before the situation rule runs and the "may remove" half proves
        // nothing.
        let lesson = a_recovery_lesson("l1", "after a repetition loop", "narrow", Some("retry"));
        let proposals = vec![proposal(lesson, "A", DirectiveVerb::Avoid)];
        let situations = ["wrong language", "repetition loop", "cut off"];
        let mut tally = SituationTally::default();
        let verdict = adjudicate_with(
            &options,
            &proposals,
            None,
            SituationRule::On {
                situations: &situations,
                current: "repetition loop",
            },
            &mut tally,
        );
        assert!(
            verdict.removed.iter().any(|r| r.label == "A"),
            "a lesson naming this situation is exactly what the removal path is for"
        );
        assert_eq!(tally.fired, 1, "the permitted removal is counted");
        assert_eq!(tally.overridden, 0);
    }

    /// §5.1's second clause, which is load-bearing and easy to drop: a cue naming **no** situation
    /// is unscoped and may still remove. The rule restricts situation-named lessons; it does not
    /// require every lesson to name one.
    #[test]
    fn an_unscoped_cue_may_still_remove() {
        let options = vec![
            alternative("A", "retry"),
            alternative("B", "narrow"),
            alternative("C", "stop"),
        ];
        // As above: the AVOID needs a declared kind to survive check 3. The CUE is what makes this
        // the unscoped arm, and it names no situation in the closed list.
        let lesson = a_recovery_lesson("l1", "the prompt is too long", "narrow", Some("retry"));
        let proposals = vec![proposal(lesson, "A", DirectiveVerb::Avoid)];
        let situations = ["wrong language", "repetition loop", "cut off"];
        let mut tally = SituationTally::default();
        let verdict = adjudicate_with(
            &options,
            &proposals,
            None,
            SituationRule::On {
                situations: &situations,
                current: "repetition loop",
            },
            &mut tally,
        );
        assert!(
            verdict.removed.iter().any(|r| r.label == "A"),
            "an unscoped lesson must keep its AVOID"
        );
        assert!(
            !tally.consulted(),
            "an unscoped cue is neither fired nor overridden, so it is not counted as either"
        );
    }

    /// §5.5: no code-known situation means the rule cannot engage, and that is a DIFFERENT fact
    /// from "it engaged and changed nothing". The window records it as inert.
    #[test]
    fn no_current_situation_makes_the_rule_inert() {
        let situations = ["repetition loop"];
        assert!(
            !SituationRule::On {
                situations: &situations,
                current: "",
            }
            .is_live(),
            "an empty current is the inert case, not a permissive one"
        );
        assert!(
            !SituationRule::Off.is_live(),
            "an unarmed rule is not live either"
        );
    }

    /// The switch itself: off by default, and `JACK_REASONING_SITUATION_MATCH` is the only thing
    /// that arms it — it is independent of the gate so the A/B varies this rule and nothing else.
    #[test]
    fn the_situation_match_switch_is_off_by_default_and_env_armed() {
        assert!(
            !ReasoningSettings::default().situation_match,
            "the rule must ship OFF"
        );
        let armed = ReasoningSettings::from_get(|key| {
            (key == ENV_REASONING_SITUATION_MATCH).then(|| "1".to_string())
        });
        assert!(armed.situation_match, "its own switch arms it");
        assert!(
            !armed.gate,
            "arming the rule must not arm the gate: the two switches are independent"
        );
    }

    /// The off arm of the recovery seam: no call and no store read, so the byte-identity guarantee
    /// is measured rather than asserted from a comment (§13.2).
    #[test]
    fn the_recovery_window_off_makes_no_call_and_reads_no_store() {
        let provider = Arc::new(SideProvider::new(vec![("", Ok("PREFER A: retry"))]));
        let store = Arc::new(CountingStore::default());
        let concrete: Arc<SideProvider> = Arc::clone(&provider);
        let seam: Arc<dyn Provider> = concrete;
        let concrete_store: Arc<CountingStore> = Arc::clone(&store);
        let storage: Arc<dyn LessonStorage> = concrete_store;
        let window = ReasoningWindow::new(
            seam,
            "window-model",
            Box::new(TokenOverlap),
            storage,
            recovery_scope(),
            ReasoningSettings::default(),
        );
        let state = a_recovery_state();

        assert!(
            window.consult_recovery(0, &state).is_none(),
            "off produces no recovery verdict at all"
        );
        assert!(
            provider.calls().is_empty(),
            "off must spend NO model call — the load-bearing property of the switch"
        );
        assert_eq!(store.reads(), 0, "off must not even read the lesson store");
    }

    /// **The hand-written lesson set the design's first experiment needs** (thinking off, a set a
    /// human wrote, 3-4 tasks): with the gate on and one live lesson on the recovery scope, the
    /// window reaches a real consultation. Without this the PUSH would have to be tested against
    /// the write path, which is the expensive half of the loop.
    #[test]
    fn a_hand_written_recovery_lesson_set_reaches_a_consultation() {
        let provider = Arc::new(SideProvider::new(vec![
            ("Options:", Ok("AVOID A: retrying this call loops")),
            ("Your choice", Ok("B")),
        ]));
        let store = Arc::new(CountingStore::default());
        let scope = recovery_scope();
        let generation = Generation::new(
            1,
            vec![a_recovery_lesson(
                "r0",
                "after a repetition loop",
                "narrow",
                Some("retry"),
            )],
            None,
            JACK_LESSONS_PER_SET,
        )
        .expect("one lesson is within the cap");
        store.put_generation(&scope, &generation).unwrap();
        store
            .commit_pointer(
                &LessonPointer {
                    scope: scope.clone(),
                    live: 1,
                    best: 1,
                },
                None,
            )
            .unwrap();
        store.reset();

        let concrete: Arc<SideProvider> = Arc::clone(&provider);
        let seam: Arc<dyn Provider> = concrete;
        let concrete_store: Arc<CountingStore> = Arc::clone(&store);
        let storage: Arc<dyn LessonStorage> = concrete_store;
        let window = ReasoningWindow::new(
            seam,
            "window-model",
            Box::new(TokenOverlap),
            storage,
            scope,
            on(),
        );

        let consultation = window
            .consult_recovery(7, &a_recovery_state())
            .expect("a live, hand-written lesson must reach a consultation");
        assert!(
            !provider.calls().is_empty(),
            "the on arm with a live lesson MUST spend a call"
        );
        assert_eq!(consultation.record.seq, 7, "the seq is the caller's");
        assert!(
            store.reads() > 0,
            "the live set was loaded, so this is not the off path again"
        );
    }
}

#[cfg(test)]
mod steer_wire_tests {
    use super::{steer_mode_or_default, SteerMode};

    /// #704: the summary's wire word and the switch's parser must be inverses, or a log line names
    /// an arm that `JACK_REASONING_STEER` cannot select (and the A/B reads the wrong arm).
    #[test]
    fn the_wire_word_is_the_word_the_parser_accepts() {
        for (mode, word) in [(SteerMode::Order, "order"), (SteerMode::Advise, "advise")] {
            assert_eq!(mode.as_str(), word);
            assert_eq!(steer_mode_or_default(word), mode, "round trip for {word}");
            assert_eq!(steer_mode_or_default(&word.to_ascii_uppercase()), mode);
            assert_eq!(steer_mode_or_default(&format!("  {word} ")), mode);
        }
        assert_eq!(
            SteerMode::default().as_str(),
            "order",
            "the default is unchanged"
        );
    }
}

#[cfg(test)]
mod outcome_grounded_752_tests {
    use super::*;

    fn a_line(seq: u64, pick: &str, text: &str) -> ChoiceLine {
        ChoiceLine {
            seq,
            state: String::new(),
            options: vec![OptionLine {
                label: pick.to_string(),
                kind: Some("retry".to_string()),
                description: text.to_string(),
            }],
            forced: false,
            taken: None,
            memory: Vec::new(),
            pick: Some(pick.to_string()),
            outcome: None,
            result: None,
            cost: None,
            names_criteria: None,
        }
    }

    /// The extraction rule: the failing step is the LAST step that did not progress, and the fix is
    /// the FIRST progress after it — a recovery, not merely the last thing that happened.
    #[test]
    fn the_failing_step_is_the_last_failure_and_the_fix_is_the_first_recovery() {
        let choices = vec![
            a_line(0, "A", "retry: try the same call again"),
            a_line(1, "B", "consult-docs: check the written guide"),
            a_line(2, "C", "escalate: hand the problem to a child"),
        ];
        // 0 progressed, 1 did not, 2 did. Two later failures must not be invented.
        let progressed = vec![(0, true), (1, false), (2, true)];
        let evidence =
            AttemptEvidence::from_run(&choices, &progressed, Some("it timed out".into()))
                .expect("there is a failure, so there is evidence");

        assert_eq!(
            evidence.failing_step.as_deref(),
            Some("step 1: picked B: consult-docs: check the written guide"),
            "the failing step must name the step that did not progress, not the last step"
        );
        assert_eq!(
            evidence.fix.as_deref(),
            Some("step 2: picked C: escalate: hand the problem to a child"),
            "the fix is the first progress AFTER the failure"
        );
        assert_eq!(evidence.failure.as_deref(), Some("it timed out"));
    }

    /// With two failures, the LAST one is the step to teach from and the fix is the first progress
    /// after it — progress that happened BEFORE the last failure is not a fix for it.
    #[test]
    fn a_fix_before_the_last_failure_is_not_a_fix() {
        let choices = vec![a_line(0, "A", "retry: one"), a_line(1, "B", "retry: two")];
        let progressed = vec![(0, true), (1, false)];
        let evidence = AttemptEvidence::from_run(&choices, &progressed, None)
            .expect("a failing step alone is evidence");
        assert_eq!(
            evidence.failing_step.as_deref(),
            Some("step 1: picked B: retry: two")
        );
        assert_eq!(
            evidence.fix, None,
            "the run never recovered after its last failure"
        );
    }

    /// A run that failed and never recovered is still evidence — and renders the honest "nothing"
    /// rather than omitting the line, so the writer can see that no fix was found.
    #[test]
    fn an_unrecovered_run_renders_the_absence_of_a_fix() {
        let message = rewrite_user_message(
            &RewriteInput::new(
                vec![a_line(0, "A", "retry: one")],
                "final".into(),
                Outcome::Stuck,
                "one turn".into(),
                Vec::new(),
            )
            .with_evidence(Some(AttemptEvidence {
                failing_step: Some("step 0: picked A: retry: one".into()),
                failure: Some("the call failed twice".into()),
                fix: None,
            })),
        );
        assert!(
            message.contains("Outcome-grounded evidence:"),
            "the block must be rendered when evidence is attached; got {message}"
        );
        assert!(message.contains("the step that failed: step 0: picked A: retry: one"));
        assert!(message.contains("what the failure said: the call failed twice"));
        assert!(
            message.contains("what got it moving again: (nothing - the run never recovered)"),
            "an unrecovered run must say so rather than omit the line; got {message}"
        );
        assert!(
            message.contains("names the trigger of that step"),
            "the block must ask for a concrete trigger, which is the whole point of candidate 1"
        );
    }

    /// THE BYTE-IDENTITY GUARANTEE: with no evidence the message is exactly what it was before this
    /// feature existed. The block is appended only, never interleaved, so this compares the whole
    /// rendered message against the same input with the field left at its default.
    #[test]
    fn no_evidence_renders_none_of_the_block() {
        let input = RewriteInput::new(
            vec![a_line(0, "A", "retry: one")],
            "final".into(),
            Outcome::Stuck,
            "one turn".into(),
            Vec::new(),
        );
        let message = rewrite_user_message(&input);
        assert!(
            !message.contains("Outcome-grounded evidence:"),
            "an unarmed producer must add nothing; got {message}"
        );
        assert!(!message.contains("names the trigger of that step"));
        // And the block, when present, is appended AFTER the trace and BEFORE the lessons: the
        // lesson is written by joining what failed to what the agent already believes.
        let with = rewrite_user_message(&input.clone().with_evidence(Some(AttemptEvidence {
            failing_step: Some("step 0".into()),
            failure: None,
            fix: None,
        })));
        let block = with
            .find("Outcome-grounded evidence:")
            .expect("block present");
        let lessons = with.find("Lessons held:").expect("lessons section present");
        assert!(
            block < lessons,
            "the evidence must precede the lessons held"
        );
    }

    /// An empty evidence record is not attached at all: a producer with nothing to say must render
    /// nothing, or every armed run would carry an empty heading.
    #[test]
    fn an_empty_evidence_record_is_dropped() {
        let dropped = AttemptEvidence::from_run(&[], &[], None);
        assert_eq!(
            dropped, None,
            "no step, no failure and no fix is not evidence"
        );
        assert!(AttemptEvidence::default().is_empty());
    }
}

/// #752 candidate 2: the code-side count fill, and its give-up mirror.
///
/// These test the RULE ([`apply_count_fill`]) over inputs built by hand; the shipped-binary test
/// (`crates/jack-cli/tests/reasoning_count_fill_752.rs`) proves the switch reaches it in a real run.
/// Both are needed: a unit test alone would repeat the stage-3/4 failure where a correct rule was
/// never called, and a binary test alone could not pin the boundary cases cheaply.
#[cfg(test)]
mod count_fill_752_tests {
    use super::*;

    /// One witnessed step: the option `kind` was offered on one label and that label was taken.
    fn a_step(seq: u64, kind: &str) -> ChoiceLine {
        ChoiceLine {
            seq,
            state: String::new(),
            options: vec![OptionLine {
                label: "A".to_string(),
                kind: Some(kind.to_string()),
                description: String::new(),
            }],
            forced: false,
            taken: None,
            memory: Vec::new(),
            pick: Some("A".to_string()),
            outcome: None,
            result: None,
            cost: None,
            names_criteria: None,
        }
    }

    fn an_input(choices: Vec<ChoiceLine>, progressed: Vec<(u64, bool)>) -> RewriteInput {
        RewriteInput::new(
            choices,
            "gate still red".into(),
            Outcome::Stuck,
            "two turns".into(),
            Vec::new(),
        )
        .with_progressed(Some(progressed))
    }

    /// THE BRIEF'S CASE: `worked=2 / taken=2` and no DO written for it gets the PREFER.
    ///
    /// Two retries, both landing, is the boundary the operator named. The writer left `retry` out
    /// (its set is empty here), so the fill is the only thing that can produce this directive.
    #[test]
    fn worked_two_of_two_earns_the_prefer() {
        let input = an_input(
            vec![a_step(0, "retry"), a_step(1, "retry")],
            vec![(0, true), (1, true)],
        );
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert_eq!(filled.len(), 1, "one kind was supported; got {filled:?}");
        assert_eq!(filled[0].prefer.as_deref(), Some("retry"));
        assert_eq!(
            filled[0].instruction, "PREFER retry: it worked at least half the times it was taken",
            "the instruction is count-free so two different tallies collapse onto one lesson"
        );
    }

    /// THE OTHER BOUNDARY: `worked=1 / taken=2` is a passing RATE and still no PREFER.
    ///
    /// This is the case the `worked >= 2` floor exists for. A rate-only rule would fill here, and
    /// the peer's harness does not — which is exactly why the two experiments would stop being
    /// comparable if the floor were dropped.
    #[test]
    fn worked_once_is_not_enough_however_good_the_rate() {
        let input = an_input(
            vec![a_step(0, "retry"), a_step(1, "retry")],
            vec![(0, true), (1, false)],
        );
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert!(
            filled.is_empty(),
            "one success must not become a directive; got {filled:?}"
        );
    }

    /// The wrapper counts `worked = taken - blocked`, with `next_failed` NOT subtracted.
    ///
    /// That is the agreed definition, and it is what makes the two A/B results comparable at all: a
    /// stricter count here would fill fewer directives and the difference would read as a weaker
    /// mechanism rather than a different tally. The stricter reading stays visible in the debug
    /// line, which this pins by keeping the field itself.
    #[test]
    fn worked_is_taken_minus_blocked_and_ignores_next_failed() {
        let mut tally = CountFillTally {
            taken: 5,
            blocked: 2,
            // A step that landed whose very next call was blocked. Under the stricter reading this
            // would take `worked` to 1 and lose the directive; under the agreed one it does not.
            next_failed: 2,
        };
        assert_eq!(count_fill_worked(&tally), 3, "5 taken - 2 blocked");
        tally.blocked = 3;
        assert_eq!(count_fill_worked(&tally), 2, "the floor is still met at 2");
    }

    /// A DO the writer already wrote for that kind is never duplicated by the fill.
    #[test]
    fn a_kind_the_writer_already_prefers_is_left_alone() {
        let input = an_input(
            vec![a_step(0, "retry"), a_step(1, "retry")],
            vec![(0, true), (1, true)],
        );
        let existing = vec![Lesson {
            id: "l0".into(),
            cue: "when retry is one of the options".into(),
            instruction: "PREFER retry: it is the cheap first move".into(),
            prefer: Some("retry".into()),
            avoid: None,
            stored_rank: 0,
        }];
        let filled = apply_count_fill(&recovery_spec(), &input, existing);
        assert_eq!(filled.len(), 1, "the writer's own lesson, not a second one");
        assert_eq!(
            filled[0].instruction,
            "PREFER retry: it is the cheap first move"
        );
    }

    /// A kind outside the domain's closed list is refused rather than stored un-matchable.
    #[test]
    fn a_kind_the_domain_does_not_declare_is_refused() {
        let input = an_input(
            vec![a_step(0, "invented-kind"), a_step(1, "invented-kind")],
            vec![(0, true), (1, true)],
        );
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert!(filled.is_empty(), "got {filled:?}");
    }

    /// THE GIVE-UP MIRROR: every non-give-up kind tried, none worked -> prefer `stop`.
    ///
    /// This is the peer's rule, and the reason `DomainSpec` needed a `give_up_kind`: the directive
    /// names the domain's own give-up word rather than a hardcoded one.
    #[test]
    fn giving_up_is_filled_when_everything_else_was_tried_and_failed() {
        let input = an_input(
            vec![
                a_step(0, "retry"),
                a_step(1, "narrow"),
                a_step(2, "change-approach"),
            ],
            vec![(0, false), (1, false), (2, false)],
        );
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert_eq!(
            filled.len(),
            1,
            "only the give-up mirror fires here; got {filled:?}"
        );
        assert_eq!(filled[0].prefer.as_deref(), Some("stop"));
    }

    /// The mirror does NOT fire while any non-give-up kind has ever worked.
    ///
    /// "Everything else failed" is false the moment one alternative succeeded, so the mirror must
    /// stay silent even though the other kinds are all tried and failing.
    #[test]
    fn the_mirror_stays_silent_when_one_alternative_worked() {
        let input = an_input(
            vec![
                a_step(0, "retry"),
                a_step(1, "narrow"),
                a_step(2, "change-approach"),
            ],
            // `retry` worked once; the other two did not.
            vec![(0, true), (1, false), (2, false)],
        );
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert!(filled.is_empty(), "got {filled:?}");
    }

    /// The mirror also does not fire while a non-give-up kind is simply UNTRIED.
    ///
    /// An untried kind is not a failed one. Without this, a run that only ever retried would be
    /// taught to give up — the worst possible lesson from one narrow attempt.
    #[test]
    fn the_mirror_does_not_treat_an_untried_kind_as_a_failure() {
        let input = an_input(vec![a_step(0, "retry")], vec![(0, false)]);
        let filled = apply_count_fill(&recovery_spec(), &input, Vec::new());
        assert!(filled.is_empty(), "got {filled:?}");
    }

    /// A domain with no give-up kind never gets a give-up directive — the maze's case.
    ///
    /// Its four kinds are all ways of moving, so "give up" names no alternative it has. This is the
    /// test that would fail if the word were hardcoded instead of read from the spec.
    #[test]
    fn a_domain_with_no_give_up_kind_gets_none() {
        let spec = maze_domain_spec();
        // One seq per kind: the witness joins by `seq`, so reusing 0 would make every step resolve
        // against the first entry and quietly test one kind four times.
        let choices = MAZE_KINDS
            .iter()
            .enumerate()
            .map(|(index, kind)| a_step(index as u64, kind))
            .collect::<Vec<_>>();
        let progressed = MAZE_KINDS
            .iter()
            .enumerate()
            .map(|(index, _)| (index as u64, false))
            .collect::<Vec<_>>();
        let input = an_input(choices, progressed);
        let filled = apply_count_fill(&spec, &input, Vec::new());
        assert!(
            filled
                .iter()
                .all(|lesson| lesson.prefer.as_deref() != Some(MAZE_COMPLETING_KIND)),
            "the maze must never be told to give up; got {filled:?}"
        );
        assert!(filled.is_empty(), "got {filled:?}");
    }

    /// `worked = taken - blocked` with NO `next_failed` term is what makes the fill's rate agree
    /// with the peer's — pinned end-to-end, not just on `count_fill_worked`.
    #[test]
    fn a_witnessed_step_is_counted_only_when_both_halves_are_known() {
        // A choice whose pick names no option in the same line has no resolvable kind: it must be
        // excluded from the tally entirely, not counted as blocked.
        let unresolved = ChoiceLine {
            pick: Some("Z".to_string()),
            ..a_step(1, "retry")
        };
        let input = an_input(
            vec![a_step(0, "retry"), unresolved],
            vec![(0, false), (1, false)],
        );
        let tallies = count_fill_tallies(&input);
        assert_eq!(tallies.len(), 1, "only the resolvable step is tallied");
        assert_eq!(tallies[0].0, "retry");
        assert_eq!(
            tallies[0].1.taken, 1,
            "the unresolved step is not in the denominator"
        );
    }
}

#[cfg(test)]
mod exploration_tests {
    use super::*;
    use jack_graph::choice::{ChoiceGoal, Relation};

    fn an_option(label: &str, kind: &str) -> ChoiceOption {
        ChoiceOption {
            label: label.to_string(),
            kind: Some(kind.to_string()),
            description: format!("{label}: {kind} — 60% of budget left"),
            match_text: format!("{kind} after a failed call"),
            relation: Relation::Alternative,
            group: Some("exits".to_string()),
        }
    }

    /// The recovery domain: four kinds, `stop` declared the give-up kind (line 864).
    fn a_choice(kinds: &[(&str, &str)]) -> Choice {
        Choice {
            domain: recovery_spec(),
            goal: ChoiceGoal {
                id: RECOVERY_GOAL_ID.to_string(),
                summary: "how to recover from a failed call".to_string(),
            },
            known: Vec::new(),
            options: kinds.iter().map(|(l, k)| an_option(l, k)).collect(),
            completing: None,
        }
    }

    /// The armed explore settings, and TRAINING explicitly (#788): the default is now
    /// [`RunKind::Interactive`], which never explores, so every exploration test has to say training
    /// or it silently stops exercising the rule.
    fn exploring() -> ReasoningSettings {
        ReasoningSettings {
            gate: true,
            explore: true,
            run_kind: RunKind::Training,
            ..Default::default()
        }
    }

    fn a_lesson(id: &str, prefer: Option<&str>) -> Lesson {
        Lesson {
            id: id.to_string(),
            cue: "after a failed call".to_string(),
            instruction: "PREFER narrow".to_string(),
            prefer: prefer.map(str::to_string),
            avoid: None,
            stored_rank: 0,
        }
    }

    /// The switch is the whole off path: with it off nothing is forced, whatever the table looks
    /// like, and the ledger is never written.
    #[test]
    fn the_switch_off_forces_nothing() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow"), ("C", "change-approach")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let off = ReasoningSettings {
            gate: true,
            ..Default::default()
        };
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], off, &ledger),
            None,
            "off must be byte-identical to today: no forcing at all"
        );
    }

    /// The gap the fill cannot fill: an empty set has nothing to say about any kind, so code takes
    /// the first never-taken non-give-up option. The give-up kind (`stop`) is never forced.
    #[test]
    fn an_empty_set_forces_a_never_taken_kind_but_never_the_give_up() {
        let choice = a_choice(&[
            ("A", "stop"),
            ("B", "retry"),
            ("C", "narrow"),
            ("D", "change-approach"),
        ]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            Some("B".to_string()),
            "`stop` is the give-up kind (recovery_spec), so exploration starts at the next option"
        );
    }

    /// At most once per (situation, kind) per episode: the second ask of the same table forces
    /// nothing, because the ledger already spent that kind.
    #[test]
    fn a_kind_is_forced_at_most_once_per_episode() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow"), ("C", "change-approach")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let first = exploration_pick(&choice, &verdict, &[], exploring(), &ledger);
        assert_eq!(first, Some("A".to_string()));
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            Some("B".to_string()),
            "the same situation forces the NEXT untried kind, not the same one again"
        );
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            Some("C".to_string())
        );
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            None,
            "every kind has been explored once, so the episode is done exploring"
        );
    }

    /// A kind this episode already TOOK needs no exploring: the fill can already count it. The
    /// ledger's `taken` half is what carries that, and it is written by the window, not here.
    #[test]
    fn an_already_taken_kind_is_not_explored() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow"), ("C", "change-approach")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        // The window notes every pick, so record that `retry` was taken in an earlier step.
        ledger.note_taken(&choice, "A");
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            Some("B".to_string()),
            "`retry` was taken, so exploration moves past it to the next untried kind"
        );
    }

    /// Strong evidence stops exploration: a live PREFER for a kind still on the table means the
    /// set has something to say, and probing past it would override the memory this feature
    /// exists to serve.
    #[test]
    fn a_live_prefer_on_the_table_stops_exploration() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow"), ("C", "change-approach")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let lessons = vec![a_lesson("l-1", Some("narrow"))];
        assert_eq!(
            exploration_pick(&choice, &verdict, &lessons, exploring(), &ledger),
            None,
            "the set already prefers a kind that is offered, so there is no silence to probe"
        );
    }

    /// A PREFER for a kind NOT on the table says nothing about this choice, so exploration still
    /// runs: the test is what the set says about what is HERE.
    #[test]
    fn a_prefer_for_an_absent_kind_does_not_stop_exploration() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let lessons = vec![a_lesson("l-1", Some("change-approach"))];
        assert_eq!(
            exploration_pick(&choice, &verdict, &lessons, exploring(), &ledger),
            Some("A".to_string()),
            "`change-approach` is not offered, so its PREFER is silent about this choice"
        );
    }

    /// A scored evaluation is never steered by code (§12.4), even with the switch armed.
    #[test]
    fn an_evaluation_run_never_explores() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let eval = ReasoningSettings {
            gate: true,
            explore: true,
            run_kind: RunKind::Evaluation,
            ..Default::default()
        };
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], eval, &ledger),
            None,
            "a run being measured must not change while it is measured"
        );
    }

    /// #788 THE SAFETY FIX: an ordinary interactive run is never steered, even with the switch
    /// armed. Armed `EXPLORE` in a real session used to steer because the default run kind was
    /// training; a forced pick changes what the task actually does, and a real task must not be
    /// steered. Same choice and verdict as the positive test below, so only the kind differs.
    #[test]
    fn an_interactive_run_never_explores() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow"), ("C", "change-approach")]);
        let verdict = adjudicate(&choice.options, &[], None);
        let ledger = ExplorationLedger::new();
        let interactive = ReasoningSettings {
            gate: true,
            explore: true,
            run_kind: RunKind::Interactive,
            ..Default::default()
        };
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], interactive, &ledger),
            None,
            "an ordinary session must be left to run exactly the pick it decided"
        );
        assert!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger).is_some(),
            "and the SAME table under training still explores, so the kind is the only difference"
        );
    }

    /// #788: the interactive default and the safety gate agree on BOTH halves — writing stays wide,
    /// steering narrows. A safety fix that silently stopped lessons learning would be a second bug.
    #[test]
    fn an_interactive_run_still_writes_but_does_not_explore() {
        assert!(
            RunKind::default().may_write(),
            "lessons must keep learning in an ordinary session"
        );
        assert!(
            !RunKind::default().may_explore(),
            "but a never-tried option must not be forced onto a real task"
        );
        assert!(
            !lesson_write_permission(
                ReasoningSettings {
                    gate: true,
                    ..Default::default()
                },
                RunKind::Interactive,
                RewriteTrigger::new(Outcome::Stuck, 0, true),
            )
            .is_err(),
            "the interactive writer is permitted"
        );
        assert!(RunKind::Training.may_write() && RunKind::Training.may_explore());
        assert!(!RunKind::Evaluation.may_write() && !RunKind::Evaluation.may_explore());
    }

    /// #788: the three-way resolution, pinned on the injected lookup so no process environment is
    /// needed. Nothing set is interactive; the training flag is the only way to training; eval
    /// outranks training because a measurement must leave nothing behind.
    #[test]
    fn the_run_kind_is_resolved_three_ways() {
        assert_eq!(run_kind_from_get(|_| None), RunKind::Interactive);
        assert_eq!(
            run_kind_from_get(|key| (key == ENV_REASONING_TRAINING).then(|| "1".to_string())),
            RunKind::Training
        );
        assert_eq!(
            run_kind_from_get(|key| (key == ENV_REASONING_EVAL).then(|| "1".to_string())),
            RunKind::Evaluation
        );
        assert_eq!(
            run_kind_from_get(|key| {
                matches!(key, ENV_REASONING_EVAL | ENV_REASONING_TRAINING).then(|| "1".to_string())
            }),
            RunKind::Evaluation,
            "eval wins: the training switch left on by habit must not defeat a measurement"
        );
        for falsy in ["0", "false", "no", "off", "disabled", ""] {
            assert_eq!(
                run_kind_from_get(|key| (key == ENV_REASONING_TRAINING).then(|| falsy.to_string())),
                RunKind::Interactive,
                "{falsy:?} is not an explicit training mode"
            );
        }
        assert_eq!(
            ReasoningSettings::from_get(|_| None).run_kind,
            ReasoningSettings::default().run_kind,
            "from_get and Default must agree, or the two readings diverge"
        );
    }

    /// Code's own pick stands: exploration fills a vacuum rather than overruling a decision.
    #[test]
    fn a_code_pick_is_never_overruled() {
        let options = vec![an_option("A", "retry")];
        let verdict = adjudicate(&options, &[], None);
        assert_eq!(
            verdict.source,
            Some(PickSource::Code(CodePick::OnlyOption)),
            "a single option is forced by code, and that is the case under test"
        );
        let choice = a_choice(&[("A", "retry")]);
        let ledger = ExplorationLedger::new();
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            None,
            "exploration must not contradict a pick code already made"
        );
    }

    /// An abstention stands: a unit the A/B voids must never be laundered into a scored take.
    #[test]
    fn an_abstained_verdict_is_never_explored_past() {
        let choice = a_choice(&[("A", "retry"), ("B", "narrow")]);
        let mut verdict = adjudicate(&choice.options, &[], None);
        verdict.abstained = true;
        let ledger = ExplorationLedger::new();
        assert_eq!(
            exploration_pick(&choice, &verdict, &[], exploring(), &ledger),
            None,
            "an abstention is a decision not to pick, and exploration must not overturn it"
        );
    }

    /// The source records the pick as CODE's, so a lesson is never credited with — or blamed for —
    /// a pick it did not cause.
    #[test]
    fn an_exploratory_pick_is_recorded_as_codes() {
        assert_eq!(
            PickSource::Code(CodePick::Explore).as_str(),
            "code:explore",
            "the wire word the journal carries"
        );
        assert_eq!(
            PickSource::parse("code:explore"),
            Some(PickSource::Code(CodePick::Explore)),
            "and it round-trips, so a replay reads the same source"
        );
    }
}
