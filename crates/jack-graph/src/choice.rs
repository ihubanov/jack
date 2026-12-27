//! #642 — the reasoning agent's substrate: the choice DOMAIN as a parameter, and the record of
//! what a choice decided.
//!
//! ## Why this is a module of types and not an agent
//!
//! The reasoning agent (#640) is handed a **closed set** of options and picks one. It is a harness
//! component, not a plugin, not a tool and not a model-spawned subagent, and the whole point of the
//! type surface here is that it is called *through* these types and leaves *this* record behind.
//! The agent's own logic — matching, the kind check, the removal rule, the decision call — is
//! #640's; this module is the substrate both halves agree on.
//!
//! ## THE constraint: the domain is a parameter, not a branch
//!
//! The design's M1 correction (`docs/spec/dynmem/reasoning-agent.md` §2.4) is that a **choice
//! domain** is the closed set of parameters describing one *kind* of choice: the maze is a domain,
//! and each of Jack's code-created alternative sets is a domain. One mechanism, many domains.
//!
//! The failure this module exists to prevent is an earlier draft's four separate integrations.
//! Its shape in code is one line: **`if domain.id == ...`**. There is no such test anywhere here,
//! and none may be added. [`DomainSpec::id`] is an identifier carried for scoping and for the
//! journal record; it is never *read* to change behaviour. Everything the agent does — which kinds
//! are legal, which prompt it sends, how an option is matched, who picks, what the bounds are — is
//! read off the domain's own declared fields. A new domain is a new value, never a new branch.
//!
//! The same rule governs [`Choice::validate`]: every check it makes is derived from a declared
//! parameter (the domain's closed kind list, the completing kind, the relation of each option), so
//! adding a domain changes only the data a producer fills in.
//!
//! ## What is NOT journalled, and why
//!
//! [`DomainSpec`], [`Choice`] and [`Verdict`] are the *interface* values: they are passed in and
//! out of the agent and are never written to the journal. Only [`ChoiceRecord`] is, via
//! [`crate::GraphEvent::Choice`]. That split is deliberate: the domain is **code-owned**, so
//! recording its id plus what was actually offered is enough for a replay to reconstruct the
//! decision with the same code that made it — and it keeps the parameter list out of the journal,
//! where a stale copy could silently disagree with the live one.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{json, Value};

use crate::GraphError;

/// At most six options may be offered, labelled `A`–`F` (§2.2, §9.6).
pub const MAX_OPTIONS: usize = 6;

/// A run's inert-consult tally: how many choices produced nothing, and which code each gave
/// (#640 note 36788).
///
/// Derived from the folded [`ChoiceRecord`]s by [`crate::Graph::inert_counts`], never accumulated by
/// the writer — see that method for why. The shape is the one a harness prints and a person reads:
/// `inert` over `consults`, then a line per reason. `by_reason` is a `BTreeMap` so the output is
/// ordered and two runs compare without a sort.
///
/// Every number is present even when zero, on the "surface the zero" rule the rest of the journal
/// follows: `inert: 0` is the measurement that this arm was not diluted, and an absent key could
/// not say it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InertCounts {
    /// How many choices this run recorded — the ratio's denominator.
    pub consults: u32,
    /// How many of them produced nothing: no pick, no removal, no standing directive.
    pub inert: u32,
    /// The inert choices, by the code each recorded.
    pub by_reason: BTreeMap<String, u32>,
}

impl InertCounts {
    /// The inert share of this run's consults, or `None` when it consulted nothing.
    ///
    /// `None` rather than `0.0`: a run that never consulted has no share at all, and rendering one
    /// would read as a perfectly clean arm — the same defect `language_guard`'s `drift_rate` avoids
    /// by staying `null` until something was checked.
    #[must_use]
    pub fn share(&self) -> Option<f64> {
        if self.consults == 0 {
            return Option::None;
        }
        Some(f64::from(self.inert) / f64::from(self.consults))
    }

    /// The result-frame shape: every number present, zeros included, and the share as a `null`
    /// when no choice was recorded.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "consults": self.consults,
            "inert": self.inert,
            "share": self.share(),
            "by_reason": self.by_reason,
        })
    }
}

/// The option labels, in order. The agent is shown nothing but these letters (§9.2).
pub const OPTION_LABELS: [&str; MAX_OPTIONS] = ["A", "B", "C", "D", "E", "F"];

// ---------------------------------------------------------------------------------------------
// The domain — the parameterisation (§2.4).
// ---------------------------------------------------------------------------------------------

/// The three call prompts a domain owns, each a **COMPLETE prompt string** (§9).
///
/// Whole strings rather than a template with slots, and this is the M1 correction: a small fixed
/// slot set cannot reproduce the maze's tested wording, and the reproduction must run the wording
/// that was scored rather than a near-copy. The agent passes these through; it never inspects them,
/// so the required output form is checked by a structural test, not by the agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainPrompts {
    /// The directive call (§9.1): one option list plus one lesson in, one `PREFER`/`AVOID` line out.
    pub directive: String,
    /// The decision call (§9.2): state, remaining options and standing directives in, one label out.
    pub decision: String,
    /// The rewrite call (§9.3): the whole failed attempt in, a JSON lesson array out.
    pub rewrite: String,
    /// The **user-message frames** the two tested calls are wrapped in (§9.1, §9.2).
    ///
    /// A parameter, not a constant, because the frames are part of the wording the scored run used:
    /// the closing cue is what makes a 4-token reply come back as a letter, and the headings are
    /// what the model was shown. A domain that spelled them differently would be running a
    /// different experiment, so the maze supplies its tested strings
    /// ([`CallFrames::tested`]) rather than inheriting whatever an agent happened to hard-code.
    pub frames: CallFrames,
}

/// The headings and closing cues that frame the two user messages (§9.1, §9.2).
///
/// One field per literal string the tested frames contain, so reproducing them is filling in a
/// struct rather than matching an agent's formatting by eye. A **heading** is printed as
/// `<heading>\n`; a **prefix** as `<prefix> <value>`; a **cue** closes the message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallFrames {
    /// Directive call: the heading above the option list (`"Options:"`).
    pub directive_options: String,
    /// Directive call: the heading above the one lesson (`"Memory:"`).
    pub directive_memory: String,
    /// Directive call: the prefix before the lesson's `when` cue (`"When:"`). Printed **only** when
    /// the cue is non-empty — the tested frame omits the line entirely rather than showing it blank.
    pub directive_when: String,
    /// Directive call: the prefix before the lesson's instruction (`"Do:"`).
    pub directive_do: String,
    /// Directive call: the closing cue (`"Instruction:"`).
    pub directive_close: String,
    /// Decision call: the heading above the code-known state (`"Map:"`). The block under it is the
    /// producer's own state ([`crate::choice::Choice::known`]) joined by newlines — deliberately
    /// not the `- fact` bullet form, because the tested state is a multi-line map and a bulleted
    /// list would not be the same string.
    pub decision_state: String,
    /// Decision call: the heading above the remaining options (`"Options:"`).
    pub decision_options: String,
    /// Decision call: the heading above the standing directives
    /// (`"Instructions from your past experience:"`).
    pub decision_instructions: String,
    /// Decision call: what that section says when no directive stands (`"(none)"`). Not an
    /// omission: the tested control arm was exactly this call with `(none)` in it (§8.1 / N1).
    pub decision_none: String,
    /// Decision call: the closing cue (`"Your choice (one letter):"`).
    pub decision_close: String,
}

impl CallFrames {
    /// The frames the scored run used — the tested strings (§9.1, §9.2), verbatim.
    #[must_use]
    pub fn tested() -> Self {
        Self {
            directive_options: "Options:".to_string(),
            directive_memory: "Memory:".to_string(),
            directive_when: "When:".to_string(),
            directive_do: "Do:".to_string(),
            directive_close: "Instruction:".to_string(),
            decision_state: "Map:".to_string(),
            decision_options: "Options:".to_string(),
            decision_instructions: "Instructions from your past experience:".to_string(),
            decision_none: "(none)".to_string(),
            decision_close: "Your choice (one letter):".to_string(),
        }
    }
}

/// How good an attempt's ending was, best first, for trial and adoption (§9.5).
///
/// The rank is a **domain parameter** because the two domains genuinely disagree: the maze ranks
/// `completed > out of budget > stuck`, while Jack adds `stalled-out` (`ChildBound`/`MaxTurns` — a
/// wall, but not a stuck one) and `stopped-unproven` (the refusal limit accepting an unproven end of
/// turn) between the last two. Hard-coding either one silently adopts generations on the other's
/// axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The acceptance criteria were met.
    Completed,
    /// Spent the allowance without finishing.
    OutOfBudget,
    /// Hit a harness cap — the run stopped short of finishing, it did not wander.
    StalledOut,
    /// **Stopped with criteria still unproven**: the run ended on its own decision to finish while
    /// the acceptance surface was not proved, and the stop gate accepted that end of turn.
    ///
    /// This is not the turn allowance running out — that is [`Self::OutOfBudget`]. It is the
    /// refusal-budget ending: the gate refuses an unproven end of turn up to the run's limit
    /// (`verify.max_refusals`, default one) and then **lets the run end** (`BudgetExhausted`, or
    /// `JudgeUnreachable` when no judge could settle the block). The allowance was not spent; the
    /// run was allowed to stop with work left. It has its own variant because a per-trial record
    /// must count WHICH cause ended the run, and because conflating it with `out-of-budget` would
    /// record an accepted early stop as a burned budget.
    StoppedUnproven,
    /// No progress and no better explanation.
    Stuck,
}

impl Outcome {
    /// The wire word for this outcome.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::OutOfBudget => "out-of-budget",
            Self::StalledOut => "stalled-out",
            Self::StoppedUnproven => "stopped-unproven",
            Self::Stuck => "stuck",
        }
    }

    /// Parse a wire word; `None` for anything outside the five outcomes.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "completed" => Some(Self::Completed),
            "out-of-budget" => Some(Self::OutOfBudget),
            "stalled-out" => Some(Self::StalledOut),
            "stopped-unproven" => Some(Self::StoppedUnproven),
            "stuck" => Some(Self::Stuck),
            _ => None,
        }
    }
}

/// How many eligible choices in a scope may be consulted (§8.2).
///
/// A **share, not a count**, and the correction matters: the maze was consulted at every one of
/// 20–60 choices per attempt, and the fatal choice is often late. A cap of four would stop
/// listening exactly where the run is going wrong, so v1's default is every eligible choice
/// ([`Self::Share`]`(1.0)`) and the maze declares [`Self::Unlimited`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChoiceBound {
    /// Consulted at every choice, as the maze reproduction was.
    Unlimited,
    /// At most this fraction of the domain's eligible choices, scaled so it does not punish a long
    /// task. `1.0` is every eligible choice.
    Share(f32),
}

impl ChoiceBound {
    /// The wire form: `"unlimited"` or the share as a number.
    #[must_use]
    pub fn to_value(self) -> Value {
        match self {
            Self::Unlimited => json!("unlimited"),
            Self::Share(share) => json!(share),
        }
    }

    /// Parse the wire form.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_value(v: &Value) -> Option<Self> {
        if v.as_str() == Some("unlimited") {
            return Some(Self::Unlimited);
        }
        v.as_f64().map(|share| Self::Share(share as f32))
    }

    /// Whether the choice at `ordinal` (0-based) among `eligible` is inside the bound.
    ///
    /// A share is spent in choice order: the first `share × eligible` choices are consulted and the
    /// rest are not. The `EPSILON` is what makes a half share over ten choices consult exactly the
    /// first five — `3/6` and friends are not exact in binary, and a bound that consulted four of
    /// six at a half share would read as a bug in the trace.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn allows(self, ordinal: u64, eligible: u64) -> bool {
        match self {
            Self::Unlimited => true,
            Self::Share(_) if eligible == 0 => false,
            Self::Share(share) => (ordinal + 1) as f32 / eligible as f32 <= share + f32::EPSILON,
        }
    }
}

/// The per-call output caps, in tokens (§8.1, §9.6).
///
/// Both are *output* caps. They do not bound the cost: prompt tokens are the larger half (§8.1 S6),
/// which is why [`ChoiceRecord`] records the two directions separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenBound {
    /// Output cap on one directive call. `32` in the tested configuration.
    pub directive: u32,
    /// Output cap on the decision call. `4` in the tested configuration.
    pub decision: u32,
}

/// The wall-clock budget for one choice, or off (§8.3).
///
/// The maze switches this **off**: the frozen run had no such budget, so imposing one would
/// change the thing being reproduced and could manufacture abstentions that run never had.
/// That is a parameter, not a special case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyBound {
    /// No latency budget — the spec's `bounds.latency = None`.
    None,
    /// A deadline taken before the first call. On overrun the agent abstains (§8.3).
    Budget {
        /// The agent's whole contribution to one decision, ms.
        choice_ms: u64,
        /// One directive call, ms. The four run in **parallel** against one deadline, so this is
        /// not multiplied by four.
        directive_ms: u64,
        /// The decision call, ms.
        decision_ms: u64,
    },
}

/// The three bounds a domain declares (§2.4, §8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    /// How many eligible choices are consulted.
    pub choices: ChoiceBound,
    /// The per-call output caps.
    pub tokens: TokenBound,
    /// The per-choice wall-clock budget.
    pub latency: LatencyBound,
}

/// Who picks, when the domain is asked as §9.2 specifies (§2.4 `decides`).
///
/// The tested behaviour is that the **short thinking-off decision call** makes the pick. This
/// parameter exists because a domain may instead declare that *code* picks — the maze does not, but
/// the shape is what lets a future domain hand the pick back without touching the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decides {
    /// The short decision call picks (§9.2). This is the tested behaviour.
    DecisionCall,
    /// The domain declares a code default; no decision call is armed.
    DomainDefault,
}

impl Decides {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecisionCall => "decision-call",
            Self::DomainDefault => "domain-default",
        }
    }
}

/// What happens when **no directive stands** (§8.1, N1) — a domain parameter, not a policy.
///
/// The two values are not interchangeable, and the difference is the A/B's validity:
///
/// - the maze declares [`Self::DecisionCall`], because in the frozen run the tested **control arm**
///   was exactly that call with `(none)` as the instructions. Handing the maze back to "today's
///   path" would delete the control arm — and the maze has no path today to hand back to;
/// - Jack's domains declare [`Self::TodaysPath`], because otherwise a short call would replace a
///   code decision the domain already makes, with no memory input at all. The on-arm would then
///   differ from the off-arm for a reason that is not the lessons, which silently invalidates the
///   A/B — the one thing the gate exists to prevent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenNoDirective {
    /// Still make the short decision call, with `(none)` as the instructions.
    DecisionCall,
    /// Hand the choice to today's path unchanged: nothing removed, nothing emitted.
    TodaysPath,
}

impl WhenNoDirective {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecisionCall => "decision-call",
            Self::TodaysPath => "todays-path",
        }
    }
}

/// How many generations may be adopted per scope in one training phase (§6.3, S3).
///
/// The cap is on **adoptions**, not rewrites, and that is the correction: the churn was across
/// tasks, and a per-task rewrite cap limited nothing that hurt. The maze declares
/// [`Self::Unlimited`] so the reproduction is not stopped short of the frozen run's own rewrite
/// count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adoptions {
    /// No cap.
    Unlimited,
    /// At most `n` adopted generations per scope per phase.
    Limited(u32),
}

/// Whether a domain declares a **closed list of situations**, or has none (§7.5).
///
/// This is deliberately NOT [`DomainSpec::kinds`]. Kinds are a closed list of *what an option is*
/// (`retry` / `narrow` / `stop`), and every armed domain has one. A closed **situation** list is the
/// narrower property that code can render a fixed-wording `<situation>` for *this* choice's options:
/// `after a repetition loop`, `after the prompt was too long` or `after the verify axis said <axis>`
/// for the recovery ladder (§7.5's table); `after <n> turns with no progress` for stagnation; the
/// open acceptance criteria for done-or-continue; the observed work shape for agent type. A
/// **decisions-tier** choice point — a free-form decision whose options code cannot situate in fixed
/// wording — declares none, which is what §3.1 already records for free-form subtasks.
///
/// **What it decides is whether Jack reports recall outcomes for this choice point at all**, and
/// that is the only lever that can turn the SAGE node's outcome ranking off for one domain:
/// [`DomainSpec::ranks_recall_outcomes`] states why a per-consult switch is not available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Situations {
    /// The producer renders a code-known `<situation>` per option, in fixed wording (§7.5).
    CodeKnown,
    /// No closed situation list: the decisions tier, and any other free-form domain.
    FreeForm,
}

/// The closed set of parameters describing one kind of choice (§2.4).
///
/// Every field is supplied by the **producer** of the choice — the maze environment, or the code
/// that raises the alternative set — and the agent reads whatever the domain declares. Nothing in
/// this crate tests [`Self::id`]; see the module docs.
#[derive(Debug, Clone, PartialEq)]
pub struct DomainSpec {
    /// The domain's identifier, used for lesson scope `(project, role, domain)` (§6.1) and carried
    /// into the journal record. **Never tested to change behaviour.**
    pub id: String,
    /// The **closed** list of kinds for this domain, code-owned. For v1's sets these are the
    /// set's own members (`retry` / `narrow` / `change-approach` / `stop`, …), which is what makes
    /// a lesson able to tell them apart; for the maze they are the maze's four, verbatim.
    pub kinds: Vec<String>,
    /// Whether this domain declares a **closed situation list** (§7.5) — see [`Situations`].
    ///
    /// A field of its own rather than an inference from [`Self::kinds`], because a closed KIND list
    /// is not a closed SITUATION list: every armed domain has kinds, and only some can situate an
    /// option in fixed wording. Conflating them is what would put a free-form decisions-tier choice
    /// on the wrong side of [`Self::ranks_recall_outcomes`].
    pub situations: Situations,
    /// The three complete prompt strings (§9).
    pub prompts: DomainPrompts,
    /// The **query prefix** prepended to an option's own [`ChoiceOption::match_text`] to form the
    /// embedding query (§9.6 tested wording: `"an option leads " + match_text`). The per-option
    /// string itself is supplied by the producer, never derived from the graph — because lessons
    /// carry no task-specific identifiers, so a target token in the match text can only be noise
    /// (§7.5).
    pub match_text: String,
    /// The outcome ranking, **best → worst**, for trial and adoption (§9.5).
    pub outcome_rank: Vec<Outcome>,
    /// The per-choice cost bounds (§8).
    pub bounds: Bounds,
    /// The kind whose presence means code has *proved* completion, or `None` (§7.4.1, S1).
    ///
    /// The maze sets `goal` — the exit tile is a code-known completion. `done-or-continue` sets
    /// `None` and relies on the code proof alone, because treating `declare-done` as completing
    /// would exempt it from `AVOID` and make the most valuable lesson in that domain
    /// inexpressible.
    pub completing_kind: Option<String>,
    /// The kind that **gives up**, or `None` when the domain has no such kind (#752).
    ///
    /// Read by the code-side count fill's **give-up mirror**: a directive preferring the give-up
    /// kind is emitted only when every OTHER kind was tried in the window and none of them ever
    /// worked. Named per domain, exactly like [`Self::completing_kind`], because the word is the
    /// domain's own — `stop` in the recovery ladder, `declare-done` in done-or-continue — and a
    /// hardcoded one would put a recovery kind in a maze set.
    ///
    /// `None` means the fill never writes a give-up directive for this domain, which is the right
    /// answer for a domain whose kinds carry no "give up" meaning at all (the maze's four are all
    /// ways of moving).
    pub give_up_kind: Option<String>,
    /// Who picks (§9.2, M8).
    pub decides: Decides,
    /// What happens when no directive stands (§8.1, N1).
    pub when_no_directive: WhenNoDirective,
    /// The adoption cap per scope per phase (§6.3, S3).
    pub adoptions_per_phase: Adoptions,
    /// Whether to revert to `best` at a phase boundary (§6.3, S3).
    pub end_of_phase_revert: bool,
    /// The most lessons one stored **set** may hold, which is also the cap the rewrite prompt asks
    /// for (§6.3, §9.6: 8 in the tested configuration). A domain parameter because the rewrite
    /// prompt is the domain's own string: a prompt asking for more than the domain's set holds
    /// would produce sets the loader must truncate.
    pub lessons_per_set: usize,
    /// How a **lesson's** side of the similarity is rendered into the text that gets embedded.
    ///
    /// A parameter, not a constant: which text represents a lesson is part of what the scored run
    /// embedded, so a domain that spelled it differently would be measuring a different set of
    /// records. Jack's own domains keep [`LessonText::Default`]; the maze declares
    /// [`LessonText::RecordJson`], whose form is the stored record.
    ///
    /// The **implementation** of each form lives in `jack-core` (this crate cannot see `Lesson`,
    /// which is defined there), so this is a tag that picks a renderer rather than a function
    /// pointer. Keeping the choice here is what makes it a domain parameter instead of a special
    /// case keyed off [`Self::id`] — nothing in the tree inspects `id`.
    pub lesson_text: LessonText,
    /// How many tasks a generation must have been live for before it may be **ranked** against the
    /// incumbent for `best` (§6.3, S3: 5 in the tested configuration). It governs ranking only,
    /// **never** adoption — the two are deliberately separate tests, and merging them would let a
    /// single lucky task move the pointer.
    pub min_tasks_for_comparison: u64,
    /// How the rewrite call's **user message** lays the attempt out (`prompts.json`).
    ///
    /// A parameter, not a constant, for the same reason [`CallFrames`] is one: the layout is part of
    /// the wording the scored run used, and a domain that spelled it differently would be running a
    /// different experiment. Jack's own domains keep [`RewriteLayout::Default`]; the maze supplies
    /// [`RewriteLayout::Maze`], whose layout is the recorded one.
    ///
    /// The **implementation** of each layout lives in `jack-core` (this crate cannot see
    /// `RewriteInput`, which is defined there), so this is a tag that picks a renderer rather than a
    /// function pointer. Keeping the choice here is what makes it a domain parameter instead of a
    /// special case keyed off [`Self::id`] — nothing in the tree inspects `id`.
    pub rewrite_layout: RewriteLayout,
    /// The **track record** block's wording, or `None` when this domain shows no track record.
    ///
    /// The *mechanism* of the track record (§9.7) knows no kinds: which kind words appear, how an
    /// ending is phrased and how a lesson's tally reads are all read off this struct. A domain that
    /// declares none gets exactly today's rewrite message, byte for byte — which is what keeps the
    /// old prompt the default (§9.7: the replaced prompt is a parameter, not a rewrite).
    pub track_record: Option<TrackRecordWording>,
}

/// The wording of a domain's track-record block (§9.7), as **templates**, not sentences.
///
/// Every string here is the domain's own, so the renderer never spells a kind or an ending: it
/// substitutes counts into these and joins the results. Placeholders are the brace-free names
/// `{n_attempts}`, `{kind}`, `{taken}`, `{blocked}`, `{taken_minus_blocked}`, `{next_failed}`,
/// `{near_end}`, `{lesson}`, `{used}`, `{obeyed}`, `{attempts}`, `{reached}`, `{n_goal}`,
/// `{n_stalled}`, `{n_unproven}`, `{n_no_progress}`, `{n_no_option}`, `{n_budget}` and `{ends}` —
/// brace-free so a template is ordinary text and an unknown placeholder is left alone rather than
/// panicking. The renderer supplies one count per ending, so a domain's second line can show every
/// ending and sum to the number of tasks; `{n_no_option}` is the maze wording's name for the
/// no-progress count and is supplied beside `{n_no_progress}` for exactly that reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRecordWording {
    /// The block's opening line (`BIGGER PICTURE — track record over all {n_attempts} attempts…`).
    pub line_1: String,
    /// The counts line, including the `In order:` list of the last few endings.
    pub line_2: String,
    /// The heading above the per-kind lines.
    pub kind_heading: String,
    /// One per-kind line; the block emits this once per kind taken at least once.
    pub kind_line: String,
    /// The heading above the per-lesson lines.
    pub lesson_heading: String,
    /// One per-lesson line for a lesson the record has seen.
    pub lesson_line_with_record: String,
    /// One per-lesson line for a lesson with no record yet (new, or never applied).
    pub lesson_line_without_record: String,
    /// The whole lesson section when the domain holds no lessons at all.
    pub no_memories_line: String,
    /// How an ending is phrased, per [`Outcome`]. Every outcome the domain can end with needs an
    /// entry; a missing one renders as the outcome's wire word rather than dropping the attempt.
    pub end_phrases: BTreeMap<String, String>,
    /// How many of the most recent endings the `In order:` list shows. The counts stay over **all**
    /// attempts; only this list is cut.
    pub ends_shown: usize,
    /// How many of an attempt's final steps count as "near the end". The tested run uses 2, so an
    /// attempt's last two choices count and a one-step attempt counts its single step.
    pub near_end_tail: usize,
    /// The kind to count for a step whose producer assigned none.
    ///
    /// Domain data, not a constant: the maze's catch-all is `unexplored` ("anything else"), and a
    /// domain whose catch-all were spelled differently would otherwise have its unlabelled steps
    /// counted under the maze's word.
    pub missing_kind: String,
    /// The rewrite **system prompt** to send when a track record is supplied (§9.7, section 4).
    ///
    /// The replaced wording is a parameter for the same reason the original is
    /// ([`DomainPrompts::rewrite`]): the scored run wrote it, and a reproduction must send the
    /// wording that was scored. It is a **separate** field from [`DomainPrompts::rewrite`] so the
    /// no-track-record path keeps the old prompt byte for byte — supplying a record is what swaps
    /// the prompt, and nothing else.
    pub rewrite_system_with_track: String,
}

impl TrackRecordWording {
    /// The phrase for an ending, falling back to the outcome's wire word.
    ///
    /// A fallback rather than a panic: a domain that ends in an outcome it forgot to phrase must
    /// still be able to render its record, and the wire word is unambiguous.
    #[must_use]
    pub fn end_phrase(&self, outcome: Outcome) -> &str {
        self.end_phrases
            .get(outcome.as_str())
            .map_or_else(|| outcome.as_str(), String::as_str)
    }
}

/// Which layout the rewrite user message uses (`prompts.json`).
///
/// See [`DomainSpec::rewrite_layout`]. Two variants because two were recorded; a third is a new
/// variant plus its renderer, not a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RewriteLayout {
    /// The default: one numbered block per choice with its options, the memory lines, what was
    /// picked and what happened, then the final state, the waste and the lessons held.
    #[default]
    Default,
    /// The recorded maze layout: an `Outcome: …` lead line, `Your choices in order:` with one line
    /// per step (options joined by ` | `, an optional `your memories said:` line), then
    /// `Final map:` and `The memories you held going in:`.
    Maze,
}

/// Which text represents a **lesson** on the embedding side (§7.2).
///
/// See [`DomainSpec::lesson_text`]. Two forms because two were recorded; a third is a new variant
/// plus its renderer, not a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LessonText {
    /// Jack's default: the cue, the instruction, then each declared kind as a word
    /// (`"{cue} {instruction} prefer {kind} avoid {kind}"`). Byte-identical to the rendering this
    /// seam shipped with, so a domain that says nothing embeds exactly what it always did.
    #[default]
    Default,
    /// The **whole stored record** as compact JSON — eight keys in the recorded order `v`, `kind`,
    /// `family`, `gen`, `when`, `lesson`, `prefer`, `avoid`, so the text embedded *is* the record the
    /// store holds rather than a prose flattening of it. Two of the eight are the fields a loaded
    /// lesson calls cue and instruction (`when`, `lesson`), and four (`v`, `kind`, `family`, `gen`)
    /// come from the store's envelope rather than from the lesson at all; the loader's own `id` and
    /// `stored_rank` are deliberately absent from the text.
    RecordJson,
}

impl DomainSpec {
    /// Whether `kind` is one of this domain's closed kinds.
    ///
    /// The one place the closed list is consulted, and it is a membership test against **this
    /// domain's own data** — never against a global list and never against [`Self::id`].
    #[must_use]
    pub fn knows_kind(&self, kind: &str) -> bool {
        self.kinds.iter().any(|known| known == kind)
    }

    /// Whether the SAGE node's **recall outcome ranking** may act at this choice point (#695).
    ///
    /// `true` only when this domain has **no closed situation list** — the decisions tier and other
    /// free-form domains. When a domain declares situations, ranking is OFF for its consults, because
    /// stacking outcome ranking onto a choice whose options are already distinguished by a code-known
    /// situation measured **Worse**: 49 vs 64 against the situation rule alone (DeepSeek, #695). The
    /// two signals answer different questions — "which option is this" versus "which memory usually
    /// pays off" — and on a table that already carries a precise situation the second one only adds
    /// noise.
    ///
    /// **Why this is a predicate about REPORTING and not about the request.** The node's switch,
    /// `SAGE_RECALL_OUTCOME_RANKING`, is read by `outcomeRankingEnabled()` in
    /// `src/api/rest/memory_outcome.go:73-83` and is **process-wide environment**;
    /// `HybridSearchMemoryRequest` (`src/api/rest/memory_handler.go:3226`) carries no per-request
    /// ranking field, and `applyRecallOutcomes` runs unconditionally from the query, search and
    /// hybrid handlers. There is therefore no way to tell the node "do not rank this consult". The
    /// one lever Jack has is whether it reports an outcome at all: the per-result `Outcomes` counts
    /// are attached before the `if !outcomeRankingEnabled() { return results }` early return, so
    /// counts arrive either way and only the reordering is gated — a memory that is never reported
    /// has no counts, so it is never reordered and the ranking is inert for it.
    ///
    /// A `false` here means **do not report for this choice point**, which is what makes the ranking
    /// inert there. It is a pure function of the domain's own declaration; nothing reads
    /// [`Self::id`].
    #[must_use]
    pub fn ranks_recall_outcomes(&self) -> bool {
        self.situations == Situations::FreeForm
    }
}

// ---------------------------------------------------------------------------------------------
// The input — what the producer fills in (§2.2).
// ---------------------------------------------------------------------------------------------

/// How two sibling options relate (§3.4). Default `Part`, so an un-annotated graph is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Relation {
    /// A part of the work: every part must be done regardless of order. Among PARTS a directive
    /// ranks — `PREFER` means *first*, `AVOID` means *later* — and **nothing is removed**.
    #[default]
    Part,
    /// An alternative: taking one forecloses the others. Only here may a checked `AVOID` remove
    /// an option, and only while another remains.
    Alternative,
}

impl Relation {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Part => "part",
            Self::Alternative => "alternative",
        }
    }

    /// Parse a wire word; `None` for anything outside the two relations.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "part" => Some(Self::Part),
            "alternative" => Some(Self::Alternative),
            _ => None,
        }
    }
}

/// One option on the table — the spec's `Option` shape (§2.2).
///
/// Named `ChoiceOption` rather than `Option` on purpose: a type called `Option` in scope shadows
/// the prelude's, and every `Option<T>` in this module would then need a fully-qualified path. The
/// spec's name is reproduced here in the docs; the field names are the spec's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChoiceOption {
    /// The label the agent sees and answers with: `A`–`F`.
    pub label: String,
    /// The code-assigned kind, one of the domain's closed kinds. `None` means code could not assign
    /// one, and such an option is **invisible to the agent** — never matched, never removed, never
    /// given a directive — which is exactly today's behaviour for it (§3.3).
    pub kind: Option<String>,
    /// What the directive and decision calls are **shown**, including the task-specific target.
    /// Produced by code in fixed wording, and carrying the code-known *situation* of this choice
    /// (§7.5, M3) — without it a lesson could only ever say "avoid `retry`", never "avoid `retry`
    /// when the prompt was already too long twice".
    pub description: String,
    /// What the option is **matched** by: the situation and kind, with the target dropped (§7.5).
    pub match_text: String,
    /// Whether this option is a part or an alternative (§3.4).
    pub relation: Relation,
    /// The alternative group this option belongs to. Required for [`Relation::Alternative`],
    /// whose siblings are what a choice is made *between* (§2.3).
    pub group: Option<String>,
}

/// The acceptance criteria, code-rendered (§2.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChoiceGoal {
    /// The goal node's id.
    pub id: String,
    /// The acceptance criteria as code renders them into a prompt.
    pub summary: String,
}

/// Everything one choice is: the domain, the state code has proved, and the options (§2.2).
///
/// This is the **one shape** the reasoning agent may see. It is deliberately not the transcript, not
/// the history and not the graph: the directive call sees the options and one lesson, and the
/// decision call sees the known state, the remaining options and the standing directives (§9).
// No `Eq`: `DomainSpec::bounds` reaches `ChoiceBound::Share(f32)`, and a similarity/size share is
// a float by design. `PartialEq` is all the validation and the tests need.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// The parameters of this kind of choice (§2.4).
    pub domain: DomainSpec,
    /// What the choice is for.
    pub goal: ChoiceGoal,
    /// State facts code has proved — observations and artifacts, never prose.
    pub known: Vec<String>,
    /// The options on the table, at most [`MAX_OPTIONS`], labelled `A`–`F`.
    pub options: Vec<ChoiceOption>,
    /// The option whose **completion code has proved**, if one has (§7.4.1). This is the only
    /// exemption from `AVOID`, and it is set from the same acceptance-surface proof the stop gate
    /// uses — never from an option merely being called "done".
    ///
    /// **Producer rule (§7.4.1, acceptance A.1, "even if not among the options shown"):** when
    /// code proves a completing option, the producer MUST place it among the six it offers,
    /// replacing the sixth if the cost/position/direction cut had dropped it. This is what lets a
    /// completion beyond the six stay expressible without breaking the `A`–`F` label range: code
    /// takes a completing option without consulting a model, so no model ever sees the list, and
    /// the rewrite's forced line names only the option that was taken. Behaviour is therefore
    /// identical to taking it outside the six, and the record stays lossless.
    pub completing: Option<String>,
    /// #957 A: the closed situation KEY, `tool/class/family`, when the producer knows one.
    ///
    /// Carried on the choice so the journal — and the failure record built from it — can count the
    /// situation instead of reading the prose of `known`. `None` is the counted-miss case.
    pub situation_key: Option<String>,
}

impl Choice {
    /// The offered option with `label`, if it is on the table.
    #[must_use]
    pub fn option(&self, label: &str) -> Option<&ChoiceOption> {
        self.options.iter().find(|option| option.label == label)
    }

    /// Check the choice is structurally well-formed **against its own declared parameters**.
    ///
    /// This is the substrate's half of "the pick is validated by code": the agent may only be
    /// handed a choice whose labels run `A`–`F` in order, whose every kind is in the domain's
    /// closed list, whose alternatives carry a group, and whose `completing` names an offered
    /// option. No check reads [`DomainSpec::id`], so a new domain is validated by filling in a new
    /// `DomainSpec` — never by adding a branch here.
    ///
    /// # Errors
    ///
    /// [`ChoiceError`], naming the rule that failed.
    pub fn validate(&self) -> Result<(), ChoiceError> {
        if self.domain.id.is_empty() {
            return Err(ChoiceError::EmptyId("domain.id"));
        }
        if self.goal.id.is_empty() {
            return Err(ChoiceError::EmptyId("goal.id"));
        }
        if self.domain.kinds.is_empty() {
            return Err(ChoiceError::EmptyDomainKindList);
        }
        if let Some(kind) = &self.domain.completing_kind {
            if !self.domain.knows_kind(kind) {
                return Err(ChoiceError::CompletingKindNotInDomain {
                    kind: kind.clone(),
                    domain: self.domain.id.clone(),
                });
            }
        }
        if self.options.len() > MAX_OPTIONS {
            return Err(ChoiceError::TooManyOptions(self.options.len()));
        }

        // Labels must be A, B, C … in order. That single rule gives uniqueness, the A–F range and
        // the option order the per-option match rule depends on (§7.2) in one check.
        for (index, option) in self.options.iter().enumerate() {
            let expected = OPTION_LABELS.get(index).copied().unwrap_or("");
            if option.label != expected {
                return Err(ChoiceError::LabelOutOfOrder {
                    index,
                    expected: expected.to_string(),
                    found: option.label.clone(),
                });
            }
        }

        for option in &self.options {
            // An unkinded option is an explicit **skip of the kind rule only**, not a pass (§3.3,
            // #641). `None` is not "any kind": no directive may name this option, so there is no
            // domain membership to check. The skip covers this rule alone — the structural group
            // check below runs for every option whatever its kind, because a group-less
            // alternative has no siblings to be an alternative against either way. "Accepted" and
            // "abstained for" stay distinguishable to a reader, and to the drop check that mirrors
            // this in §7.3.
            if let Some(kind) = option
                .kind
                .as_ref()
                .filter(|kind| !self.domain.knows_kind(kind))
            {
                return Err(ChoiceError::KindNotInDomain {
                    label: option.label.clone(),
                    kind: kind.clone(),
                    domain: self.domain.id.clone(),
                });
            }
            if option.relation == Relation::Alternative && option.group.is_none() {
                return Err(ChoiceError::AlternativeWithoutGroup(option.label.clone()));
            }
        }

        // A group of one is not a choice: an alternative is only an alternative against a sibling
        // (§2.3), so a lone member is a producer bug rather than a one-option decision.
        let mut per_group: BTreeMap<&str, usize> = BTreeMap::new();
        for option in &self.options {
            if let Some(group) = &option.group {
                *per_group.entry(group.as_str()).or_insert(0) += 1;
            }
        }
        for (group, count) in per_group {
            if count < 2 {
                return Err(ChoiceError::GroupTooSmall(group.to_string()));
            }
        }

        if let Some(label) = &self.completing {
            if self.option(label).is_none() {
                return Err(ChoiceError::UnknownCompleting(label.clone()));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// The output — what the agent returns (§2.2).
// ---------------------------------------------------------------------------------------------

/// Which way a directive points (§7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectiveVerb {
    /// Rank this option first.
    Prefer,
    /// Remove this option from this decision (among alternatives, while another remains), or rank
    /// it later (among parts, where nothing is removed).
    Avoid,
}

impl DirectiveVerb {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prefer => "prefer",
            Self::Avoid => "avoid",
        }
    }

    /// Parse a wire word; `None` for anything outside the two verbs.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "prefer" => Some(Self::Prefer),
            "avoid" => Some(Self::Avoid),
            _ => None,
        }
    }
}

/// One instruction a lesson issued for this choice (§2.2, §7.3).
///
/// `lesson_id` is what makes the acceptance item satisfiable: if a run cannot answer *which lesson
/// pushed this pick*, the rewrite input (§9.3) does not exist and a lesson that caused wasted work
/// can never be blamed and dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directive {
    /// The option label the directive names.
    pub label: String,
    /// Which way it points.
    pub verb: DirectiveVerb,
    /// At most ten words, as the directive call was asked for.
    pub reason: String,
    /// The model's **raw first line**, verbatim, exactly as the directive call returned it. The
    /// reference shows this string — not a re-render — to the decision call and to the rewrite, so
    /// `PREFER B — reason` rebuilt from the fields above is close but is not the scored wording.
    /// Kept on dropped directives too.
    pub raw: String,
    /// The lesson that issued it.
    pub lesson_id: String,
}

impl Directive {
    /// Render the directive as its journal object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "label": self.label,
            "verb": self.verb.as_str(),
            "reason": self.reason,
            "raw": self.raw,
            "lesson_id": self.lesson_id,
        })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent or unparsable.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        let verb = v
            .get("verb")
            .and_then(Value::as_str)
            .and_then(DirectiveVerb::parse)
            .ok_or_else(|| malformed("directive: no `verb`"))?;
        Ok(Self {
            label: need_str(v, "label", "directive")?.to_string(),
            verb,
            reason: need_str(v, "reason", "directive")?.to_string(),
            raw: need_str(v, "raw", "directive")?.to_string(),
            lesson_id: need_str(v, "lesson_id", "directive")?.to_string(),
        })
    }
}

/// Which of the checks of §7.3 dropped a directive. Every drop is counted with its check — never
/// silently discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropCheck {
    /// Check 1: the label is not among the options on the table.
    UnknownLabel,
    /// Check 2: a `PREFER`/`AVOID` named an option outside the lesson's declared kinds, resolved
    /// within this domain's closed list.
    KindMismatch,
    /// Check 3: the lesson declared no kind at all, so it can issue neither verb.
    NoKindDeclared,
    /// Check 2b (#641): the **option** carries no kind, so no directive may name it. Distinct from
    /// [`Self::KindMismatch`] so the abstention is a stated reason rather than a coincidence of the
    /// comparison: an unkinded option is not "a kind that disagrees with the lesson", it is an
    /// option about which nothing can be asserted. Keeping them apart also means a later real
    /// mismatch still reports as one.
    OptionKindUnassigned,
    /// Check 4: an `AVOID` from a lesson that also declares a `prefer` kind was dropped because no
    /// option of that preferred kind is on offer — without the check, "prefer beacon, avoid
    /// unexplored" would remove the only safe exit when no beacon exit exists.
    PreferredKindAbsent,
    /// §7.4.3: a `PREFER` that named an option the removals already took.
    NamesRemovedOption,
    /// #825 / §5.1: the situation rule **refused** the directive because the lesson's cue names a
    /// different situation than the one this decision is in. The rule working as designed, and the
    /// check its AVOID half has dropped under since #640; #825 widened it to `PREFER` (the verb the
    /// measured harm used) and made the drop the record of it, since a `PREFER` that is only skipped
    /// would still be shown.
    SituationMismatch,
    /// #825 / §5.5: the situation rule was armed and could not decide, because the failure could
    /// not be placed in the closed situation list, so the directive was **withheld** rather than
    /// applied. Its own check rather than a reuse of a mismatch, because the two are different
    /// findings: a mismatch is the rule working, a withhold is the classifier failing to place the
    /// failure and is the number to drive down.
    SituationWithheld,
}

impl DropCheck {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownLabel => "unknown-label",
            Self::KindMismatch => "kind-mismatch",
            Self::NoKindDeclared => "no-kind-declared",
            Self::OptionKindUnassigned => "option-kind-unassigned",
            Self::PreferredKindAbsent => "preferred-kind-absent",
            Self::NamesRemovedOption => "names-removed-option",
            Self::SituationMismatch => "situation-mismatch",
            Self::SituationWithheld => "situation-withheld",
        }
    }

    /// Parse a wire word; `None` for anything outside the eight checks.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "unknown-label" => Some(Self::UnknownLabel),
            "kind-mismatch" => Some(Self::KindMismatch),
            "no-kind-declared" => Some(Self::NoKindDeclared),
            "option-kind-unassigned" => Some(Self::OptionKindUnassigned),
            "preferred-kind-absent" => Some(Self::PreferredKindAbsent),
            "names-removed-option" => Some(Self::NamesRemovedOption),
            "situation-mismatch" => Some(Self::SituationMismatch),
            "situation-withheld" => Some(Self::SituationWithheld),
            _ => None,
        }
    }
}

/// Why code decided, when code decided (§2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodePick {
    /// A code-**proved** completion was on the table, so code took it and no decision call happened
    /// (§7.4.1, A.1).
    Completed,
    /// Removals left exactly one option, so code took it and no decision call happened (§7.4.4,
    /// A.5).
    LastRemaining,
    /// Exactly one option was on the table to begin with, so the step was forced and no decision
    /// call happened. Recorded because §9.3 / A.10 put forced choices ("only one option: <option>
    /// -> <result>") into the rewrite input: the step must reach the journal even though it spent
    /// no calls.
    OnlyOption,
    /// #752: code **forced** one never-taken option to explore it, because no kind on the table had
    /// strong evidence. Recorded as code's pick, not the decision call's, so a lesson can never be
    /// credited with — or blamed for — a pick it did not cause.
    Explore,
}

impl CodePick {
    /// The wire word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::LastRemaining => "last-remaining",
            Self::OnlyOption => "only-option",
            Self::Explore => "explore",
        }
    }

    /// Parse a wire word.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "completed" => Some(Self::Completed),
            "last-remaining" => Some(Self::LastRemaining),
            "only-option" => Some(Self::OnlyOption),
            "explore" => Some(Self::Explore),
            _ => None,
        }
    }
}

/// Who produced the pick (§2.2, M8).
///
/// This is recorded rather than inferred, because "the agent decided" and "code did" are different
/// facts about a run and the trace must be able to tell them apart without guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickSource {
    /// Code decided by rule — the only two cases where it does (§7.4.1, §7.4.4).
    Code(CodePick),
    /// The short thinking-off decision call decided (§9.2). The tested behaviour.
    DecisionCall,
    /// The domain's declared fallback decided, for a domain that arms no decision call.
    DomainDefault,
}

impl PickSource {
    /// The wire form: `"code:completed"`, `"code:last-remaining"`, `"code:only-option"`,
    /// `"code:explore"`, `"decision-call"`, `"domain-default"`.
    #[must_use]
    pub fn as_str(self) -> String {
        match self {
            Self::Code(why) => format!("code:{}", why.as_str()),
            Self::DecisionCall => "decision-call".to_string(),
            Self::DomainDefault => "domain-default".to_string(),
        }
    }

    /// Parse the wire form; `None` for anything unrecognised.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "decision-call" => Some(Self::DecisionCall),
            "domain-default" => Some(Self::DomainDefault),
            _ => s
                .strip_prefix("code:")
                .and_then(CodePick::parse)
                .map(Self::Code),
        }
    }
}

/// What the agent returned for one choice (§2.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The options removed for this decision, **each with the lesson that removed it** — §10.1
    /// requires the removal event to name its cause, and a bare label could not be attributed to a
    /// lesson or priced against the A/B's removal risk (§4). Only ever among `ALTERNATIVE`
    /// siblings, and only while another remains — the last option is never removed, and when
    /// **every** option is avoided, none is. Among `PART`s, nothing is removed: the subtask stays
    /// open and is offered again next time.
    pub removed: Vec<Removal>,
    /// The directives that survived the checks — at most four, one line each.
    pub directives: Vec<Directive>,
    /// The directives the checks **refused**, each with the check that refused it. A directive is
    /// in exactly one of [`Self::directives`] and this list; "issued" is both together, and no drop
    /// is ever silently discarded (§7.3, §10.3).
    pub dropped: Vec<DroppedDirective>,
    /// The pick, or `None` when the choice was handed to today's path.
    pub pick: Option<String>,
    /// Who picked. `None` only alongside [`Self::abstained`], because an abstention decides
    /// nothing.
    pub source: Option<PickSource>,
    /// Whether the pick came from the decision call exactly as the model answered, or from the
    /// **fallback** — the first remaining option, taken because the reply carried no usable label
    /// (§9.2 / A.6). Recorded rather than inferred: a fallback pick and a model pick carry the same
    /// label, and an A/B that could not tell them apart would read a parser failure as agreement.
    /// Always `false` when code picked.
    pub fell_back: bool,
    /// Whether the decision call was made but produced **no usable answer** — it failed, stalled, or
    /// replied with no label at all (review A2). Kept apart from [`Self::fell_back`], which is also
    /// set when the model answered and only the parser fell back.
    pub decision_failed: bool,
    /// #640 item 3b: the decision call **failed at the CALL level** — a transport error, a stall, a
    /// worker that never reported. Nothing was answered, so nothing can be scored: this is the fact
    /// that makes a unit retryable/void, with a reason the caller names.
    ///
    /// Deliberately separate from [`Self::decision_reply_empty`]. Compressing the two into
    /// [`Self::decision_failed`] made "the gateway dropped the call" and "the model answered with
    /// nothing" the same bit, and they have opposite consequences: the first must discard the unit,
    /// the second must be scored.
    pub decision_call_failed: bool,
    /// #640 item 3b: a reply **arrived** and carried no usable content. This is **never** a void —
    /// the tested behaviour is that an empty decision reply takes the first remaining option and is
    /// scored like any other answer (spec §9.2 / A.6), so a harness that voided it would throw away
    /// real units.
    pub decision_reply_empty: bool,
    /// Whether the agent stood down. `true` means the choice is handed to today's path unchanged:
    /// nothing removed, nothing emitted (§8.3).
    pub abstained: bool,
    /// Why it stood down — the overrun reason, so the abstain *share* can be read against the A/B's
    /// 10 % validity gate rather than reported as "no effect" when the truth is "never ran" (§8.3).
    pub abstain_reason: Option<String>,
}

impl Verdict {
    /// Today's path: nothing removed, nothing emitted, no pick (used by the abstain and the
    /// `when_no_directive: TodaysPath` paths alike).
    ///
    /// A constructor rather than a literal at every call site, because "an abstention and a
    /// no-directive hand-back are the same value" is a fact worth stating once.
    #[must_use]
    pub fn todays_path() -> Self {
        Self {
            removed: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            pick: None,
            source: None,
            fell_back: false,
            decision_failed: false,
            decision_call_failed: false,
            decision_reply_empty: false,
            abstained: false,
            abstain_reason: None,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The journal record (§10.1) — replayable, not just logged.
// ---------------------------------------------------------------------------------------------

/// One option as it was **offered**, for the record (§10.1).
///
/// Only the four fields §10.1 names. `relation` and `group` are not recorded: they are properties of
/// the graph the replay already has, and copying them here would create a second place for them to
/// disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedOption {
    /// The label as offered.
    pub label: String,
    /// The kind as assigned, `None` when code could not assign one.
    pub kind: Option<String>,
    /// The description the calls were shown.
    pub description: String,
    /// The match text the option was matched by.
    pub match_text: String,
}

impl RecordedOption {
    /// Render the option as its journal object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "label": self.label,
            "kind": self.kind,
            "description": self.description,
            "match_text": self.match_text,
        })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent or unparsable.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        Ok(Self {
            label: need_str(v, "label", "option")?.to_string(),
            kind: opt_str(v, "kind"),
            description: need_str(v, "description", "option")?.to_string(),
            match_text: need_str(v, "match_text", "option")?.to_string(),
        })
    }
}

/// The pre-filter's decision (§7.2): whether any loaded lesson's kind was on the table at all.
///
/// Recorded because it is the **zero-cost** fact. With no lesson whose kind is on the table the
/// agent makes no directive call at all — an absence that is indistinguishable from "matched but
/// every directive was dropped" unless it is written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Prefilter {
    /// Whether at least one loaded lesson declared a kind in this domain's closed list.
    pub passed: bool,
    /// How many lessons survived the kind filter, **before** the cut to four.
    pub survivors: u32,
}

impl Prefilter {
    /// Render the pre-filter's decision as its journal object.
    #[must_use]
    pub fn to_value(self) -> Value {
        json!({ "passed": self.passed, "survivors": self.survivors })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        Ok(Self {
            passed: v
                .get("passed")
                .and_then(Value::as_bool)
                .ok_or_else(|| malformed("prefilter: no `passed`"))?,
            survivors: as_u32(v, "survivors", "prefilter")?,
        })
    }
}

/// One lesson the matcher selected, with **both** relevance numbers (§7.2, §10.1).
///
/// `stored_rank` is recorded although matching does not use it: the rewrite prompt asks for
/// "most important first", the experiment asked for that ordering but never used it, and this page
/// keeps it out of matching while logging it — so the A/B can test whether honouring it would help
/// rather than inheriting an accident.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchedLesson {
    /// The lesson's id, which the directives it issues cite.
    pub lesson_id: String,
    /// Embedding similarity of this option's match text against the lesson's whole record.
    pub similarity: f32,
    /// The lesson's position in its stored set, `0` being the most important.
    pub stored_rank: u32,
}

impl MatchedLesson {
    /// Render the matched lesson as its journal object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "lesson_id": self.lesson_id,
            "similarity": self.similarity,
            "stored_rank": self.stored_rank,
        })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent or unparsable.
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        let similarity = v
            .get("similarity")
            .and_then(Value::as_f64)
            .ok_or_else(|| malformed("matched: no `similarity`"))?;
        Ok(Self {
            lesson_id: need_str(v, "lesson_id", "matched")?.to_string(),
            similarity: similarity as f32,
            stored_rank: as_u32(v, "stored_rank", "matched")?,
        })
    }
}

/// A directive the checks dropped, **with the check that dropped it** (§7.3, §10.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedDirective {
    /// The directive as it was issued, before the check.
    pub directive: Directive,
    /// Which check refused it.
    pub check: DropCheck,
}

impl DroppedDirective {
    /// Render the dropped directive as its journal object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut v = self.directive.to_value();
        if let Some(map) = v.as_object_mut() {
            map.insert("check".to_string(), json!(self.check.as_str()));
        }
        v
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when the directive or its `check` is absent or unparsable.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        let check = v
            .get("check")
            .and_then(Value::as_str)
            .and_then(DropCheck::parse)
            .ok_or_else(|| malformed("dropped: no `check`"))?;
        Ok(Self {
            directive: Directive::from_value(v)?,
            check,
        })
    }
}

/// An option removed for this decision, **with the lesson that removed it** (§10.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The removed option's label.
    pub label: String,
    /// The lesson whose checked `AVOID` removed it.
    pub lesson_id: String,
}

impl Removal {
    /// Render the removal as its journal object.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({ "label": self.label, "lesson_id": self.lesson_id })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        Ok(Self {
            label: need_str(v, "label", "removal")?.to_string(),
            lesson_id: need_str(v, "lesson_id", "removal")?.to_string(),
        })
    }
}

/// The model calls one choice spent, by kind (§8.1, §10.1).
///
/// Split rather than totalled because the per-choice bound is *per kind*: directive calls cap at
/// four and the decision call at one, and a bare total cannot show which half ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Calls {
    /// Directive calls made. Zero when the pre-filter found nothing, or when a code rule picked.
    pub directive: u32,
    /// Decision calls made. Zero when code picked, or when the domain handed the choice back.
    pub decision: u32,
}

impl Calls {
    /// The total number of calls.
    #[must_use]
    pub fn total(self) -> u32 {
        self.directive + self.decision
    }

    /// Render the call counts as their journal object.
    #[must_use]
    pub fn to_value(self) -> Value {
        json!({ "directive": self.directive, "decision": self.decision })
    }

    /// Parse a journal object.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        Ok(Self {
            directive: as_u32(v, "directive", "calls")?,
            decision: as_u32(v, "decision", "calls")?,
        })
    }
}

/// Everything one choice did, as an ordinary append-only journal record (§10.1).
///
/// ## Why the record is this large, and why it must be
///
/// §10.1 requires that *every* choice be a journal event, and §10.3 that a run be able to answer
/// "which lesson pushed this pick". Without the dropped directives there is no way to tell "no
/// lesson applied" from "a lesson was refused by the kind check"; without the matched lessons there
/// is no way to tell "nothing was recalled" from "the recall was starved"; and without the prompt
/// and output tokens **separately** the cost claim is made on the wrong half — the measured ~5×
/// cost of the maze agent was *input* tokens, so a single token count understates it by the factor
/// that matters (§8.1, S6).
///
/// ## Replayable, not merely logged
///
/// The journal is append-only and folded by [`crate::Graph::apply`], so this record is an ordinary
/// event and a replay reproduces it: [`crate::Graph::choices`] returns them in applied order. Only
/// the domain's **id** is recorded, not the [`DomainSpec`]; the domain is code-owned, so replay
/// reconstructs the decision with the same code that made it instead of trusting a copy that could
/// go stale.
#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceRecord {
    /// This record's position in the journal, counting from 0. A later `choice-outcome` record
    /// points back with this number, so "what happened after the pick" can be attached to the
    /// choice that made it.
    pub seq: u64,
    /// Wall clock, milliseconds since the Unix epoch.
    pub ts: u64,
    /// The domain's id (§6.1 scope). Never interpreted; recorded so a replay can scope the lesson set.
    pub domain: String,
    /// The goal the choice served.
    pub goal_id: String,
    /// The lesson generation that was live, or `None` when there was no pointer — which is also the
    /// "no pointer = no lessons = zero extra calls" case (§6.3).
    pub generation: Option<u64>,
    /// The options as offered (§10.1: label, kind, description, match_text).
    pub options: Vec<RecordedOption>,
    /// The code-proved completing option, if any (§7.4.1).
    pub completing: Option<String>,
    /// #957 A: the situation KEY, `tool/class/family`, or `""` when the producer knew none.
    ///
    /// A closed field rather than prose, so a later pass counts a situation by lookup. Empty on
    /// every record written before the key existed, which reads as unknown rather than failing.
    pub situation_key: String,
    /// The pre-filter's decision (§7.2).
    pub prefilter: Prefilter,
    /// The lessons the matcher selected, per-option top two, de-duplicated, cut to four (§7.2).
    pub matched: Vec<MatchedLesson>,
    /// The directives that STOOD — the ones the checks passed. An `AVOID` that removed an option
    /// is among them: it was not refused, and the rewrite must see it.
    pub directives: Vec<Directive>,
    /// The directives the checks REFUSED, with the check that refused each (§7.3). A directive is
    /// in exactly one of `directives` and `dropped`; "issued" is both lists together.
    pub dropped: Vec<DroppedDirective>,
    /// Every option removed, with the lesson that removed it.
    pub removed: Vec<Removal>,
    /// The pick, when there was one.
    ///
    /// A record that **abstained** can still carry a pick: the calls reached a label and then the
    /// choice overran its budget, so the pick was never acted on (`abstained` and `abstain_reason`
    /// say so). Kept rather than erased so a replay can tell "the agent picked right and ran out of
    /// time" from "the agent never picked at all" (review A4). On an abstained record the `pick` is
    /// **informational only** — never a decision to replay.
    pub pick: Option<String>,
    /// Who picked (§2.2, M8).
    pub source: Option<PickSource>,
    /// Whether the pick came from the decision call exactly as the model answered, or from the
    /// **fallback** — the first remaining option, taken because the reply carried no usable label
    /// (§9.2 / A.6). Recorded rather than inferred: a fallback pick and a model pick are the same
    /// label, and an A/B that could not tell them apart would read a parser failure as agreement.
    /// Always `false` when code picked.
    pub fell_back: bool,
    /// Whether the decision call was **made and produced no usable answer** — it failed, stalled, or
    /// its reply carried no label (review A2).
    ///
    /// Recorded separately from [`Self::fell_back`] because both leave `fell_back: true` on the same
    /// label: without this, a harness cannot tell "the model answered and the parser fell back" from
    /// "the call never worked", and would silently take the first remaining option for a worked
    /// answer. `true` means the unit should be voided, not read.
    pub decision_failed: bool,
    /// Whether the agent stood down (§8.3).
    pub abstained: bool,
    /// Why it stood down, when it did.
    pub abstain_reason: Option<String>,
    /// The model calls this choice spent, by kind.
    pub calls: Calls,
    /// **Prompt** tokens — the larger half of the cost and the one a single count would hide (§8.1).
    ///
    /// A **lower bound** on a choice that overran: a directive call abandoned at its deadline is
    /// billed by the provider, but nothing arrives to count, so its tokens are absent while
    /// [`Self::calls`] still counts the request (review A3). Read as exact only when the choice did
    /// not abandon a call.
    pub prompt_tokens: u64,
    /// **Output** tokens — the half capped per call at 32 and 4. A lower bound under the same
    /// abandoned-at-the-deadline condition as [`Self::prompt_tokens`].
    pub output_tokens: u64,
    /// How long the decision call actually took, in milliseconds, when one was made.
    ///
    /// #640 note 36649: the first recovery experiment could not be diagnosed from the journal at
    /// all. Every call was aborted on a 400 ms ceiling against an endpoint that answers in 565–600
    /// ms from inside a container, so every pick was the parser fallback and the record said only
    /// that. The measured latency beside the ceiling it was judged against is what makes "the
    /// endpoint was too slow for the setting" and "the model answered badly" two findings instead
    /// of one.
    pub decision_ms_actual: Option<u64>,
    /// Whether the decision call was **abandoned at its ceiling** rather than answering.
    ///
    /// Kept apart from [`Self::decision_failed`]: a call that hit the ceiling is not a broken unit
    /// to retry, it is a setting too small for this deployment, and the remedy is to raise the
    /// ceiling. The first experiment's 400 ms ceiling against a 565–600 ms endpoint made this true
    /// on every call, which is exactly the fact the journal previously could not state.
    pub decision_hit_ceiling: bool,
    /// Why this choice produced **nothing** — no pick, no removal, no standing directive — or
    /// `None` when it produced something.
    ///
    /// #640 note 36788: 14 of 34 recovery consults (41 %) were INERT. The window fired and the loop
    /// then took exactly the path it would have taken with the agent off, so the two A/B arms were
    /// the same run at those points and the experiment was diluted without the journal being able to
    /// say why. An abstention already had a word for itself (`abstained` + `abstain_reason`); the
    /// inert choice is the case that had none.
    ///
    /// The value is one of [`Self::INERT_CODES`], or a code established outside this crate: a code
    /// rather than a sentence because a harness aggregates on it, and the count it aggregates is
    /// what the next A/B reads. Written on **every** record, unconditionally — with the recording
    /// behind a switch the next run would report the number only when that switch was on, which
    /// defeats the point of measuring dilution.
    ///
    /// `INERT_CODES` is the closed set of codes this **substrate** can establish. A cause only the
    /// caller knows — #640's `directive-unanswered`, where the calls left the process and nothing
    /// came back — is written as-is by the core that observed it rather than forced into one of the
    /// seven, because none of them is true: it was neither "nothing relevant" nor a decision
    /// declined, and remapping it would have made a dead endpoint read as a declining lesson set.
    pub inert_reason: Option<String>,
}

impl ChoiceRecord {
    /// Render the record as the JSON object one journal line holds.
    ///
    /// The `t` tag is written here rather than by [`crate::GraphEvent`] because this object **is**
    /// the journal line: the record is the unit a replay reads, and the tag is part of it.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "t": "choice",
            "seq": self.seq,
            "ts": self.ts,
            "situation_key": self.situation_key,
            "domain": self.domain,
            "goal_id": self.goal_id,
            "generation": self.generation,
            "options": self.options.iter().map(RecordedOption::to_value).collect::<Vec<_>>(),
            "completing": self.completing,
            "prefilter": self.prefilter.to_value(),
            "matched": self.matched.iter().map(MatchedLesson::to_value).collect::<Vec<_>>(),
            "directives": self.directives.iter().map(Directive::to_value).collect::<Vec<_>>(),
            "dropped": self.dropped.iter().map(DroppedDirective::to_value).collect::<Vec<_>>(),
            "removed": self.removed.iter().map(Removal::to_value).collect::<Vec<_>>(),
            "pick": self.pick,
            "source": self.source.map(PickSource::as_str),
            "fell_back": self.fell_back,
            "decision_failed": self.decision_failed,
            "abstained": self.abstained,
            "abstain_reason": self.abstain_reason,
            "calls": self.calls.to_value(),
            "prompt_tokens": self.prompt_tokens,
            "output_tokens": self.output_tokens,
            "decision_ms_actual": self.decision_ms_actual,
            "decision_hit_ceiling": self.decision_hit_ceiling,
            "inert_reason": self.inert_reason,
        })
    }

    /// The stable wire code for: no model was addressed, so no call could answer.
    ///
    /// A deployment fault rather than a design skip, and the only one of the seven that is not the
    /// mechanism working as intended — which is exactly why it needs its own code instead of
    /// reading as "the lessons had nothing to say".
    pub const INERT_CONFIGURATION: &'static str = "configuration";
    /// The stable wire code for: the step offers one option, or a code-proved completion pre-empts
    /// it, so the agent was never asked (§7.4.5 / A.2).
    pub const INERT_NO_CHOICE: &'static str = "no-choice";
    /// The stable wire code for: every loaded lesson's declared kind was off the table, so the
    /// pre-filter selected none and no directive call was made (§7.2: zero cost rather than four
    /// calls that all answer "not relevant"). Recorded apart from [`Self::INERT_NOTHING_RELEVANT`]
    /// because the fix differs: this one says the lesson set cannot speak to this choice's kinds,
    /// that one says the lessons were asked and declined.
    pub const INERT_PREFILTER: &'static str = "prefilter";
    /// The stable wire code for: the similarity could not rank the lessons, so the choice abstained
    /// with that reason (item L). Its own code because the abstention's reason is about the
    /// **matcher**, not about the lessons.
    pub const INERT_RANKING_FAILED: &'static str = "ranking-failed";
    /// The stable wire code for: the directive calls were made and their answers could not be joined
    /// (two answers for one lesson), so the choice abstained.
    pub const INERT_JOIN_FAILED: &'static str = "join-failed";
    /// The stable wire code for: the calls returned, **no directive stood**, and the domain hands a
    /// directive-less choice back to today's path, so no decision call was made (§8.1 / N1).
    ///
    /// **This is the arm #640 note 36788 measured at 41 %** — the recovery domain declares
    /// `WhenNoDirective::TodaysPath`, so a lesson set whose directives were all refused or
    /// `not relevant` leaves the loop on exactly its agent-off path. It is the one code that
    /// `JACK_REASONING_INERT_DECISION_CALL` can convert into a decision call.
    pub const INERT_NOTHING_RELEVANT: &'static str = "nothing-relevant";
    /// The stable wire code for: the decision call WAS made and its reply carried no usable label,
    /// so nothing was picked.
    ///
    /// Kept apart from [`Self::INERT_NOTHING_RELEVANT`] because the two need opposite fixes: that
    /// one is a skip before any call is spent, while this one spent the call and the reply was
    /// unusable (`decision_failed` / `fell_back` say which way).
    pub const INERT_DECISION_DECLINED: &'static str = "decision-declined";

    /// Every inert code, in the order a harness reports them.
    pub const INERT_CODES: [&'static str; 7] = [
        Self::INERT_CONFIGURATION,
        Self::INERT_NO_CHOICE,
        Self::INERT_PREFILTER,
        Self::INERT_RANKING_FAILED,
        Self::INERT_JOIN_FAILED,
        Self::INERT_NOTHING_RELEVANT,
        Self::INERT_DECISION_DECLINED,
    ];

    /// Whether this record produced **nothing**: no pick, no removal, no standing directive.
    ///
    /// This is the #640 note 36788 metric exactly — it counted a consult inert when
    /// `calls.decision` was 0, no directive stood, nothing was picked and nothing was removed — so
    /// an `abstained` record counts when its pick is absent. That is deliberate: an abstention also
    /// changed nothing, and excluding it would report a diluted arm as a clean one. What the
    /// abstention adds is a **reason** for itself (`abstain_reason`), not an exemption.
    #[must_use]
    pub fn is_inert(&self) -> bool {
        self.pick.is_none() && self.removed.is_empty() && self.directives.is_empty()
    }

    /// Parse one journal line's object back into a record.
    ///
    /// The list fields tolerate absence and read as empty, because a record written by an older
    /// writer that had fewer fields must still replay; the scalar fields do not, because a missing
    /// one means the line is damaged rather than older.
    ///
    /// # Errors
    ///
    /// [`GraphError::Malformed`] when a required field is absent or unparsable, or a nested record
    /// is.
    pub fn from_value(v: &Value) -> Result<Self, GraphError> {
        let source = match v.get("source").and_then(Value::as_str) {
            Some(text) => Some(
                PickSource::parse(text)
                    .ok_or_else(|| malformed(&format!("choice: unknown `source` `{text}`")))?,
            ),
            Option::None => Option::None,
        };
        let mut options = Vec::new();
        for item in opt_arr(v, "options") {
            options.push(RecordedOption::from_value(item)?);
        }
        let mut matched = Vec::new();
        for item in opt_arr(v, "matched") {
            matched.push(MatchedLesson::from_value(item)?);
        }
        let mut directives = Vec::new();
        for item in opt_arr(v, "directives") {
            directives.push(Directive::from_value(item)?);
        }
        let mut dropped = Vec::new();
        for item in opt_arr(v, "dropped") {
            dropped.push(DroppedDirective::from_value(item)?);
        }
        let mut removed = Vec::new();
        for item in opt_arr(v, "removed") {
            removed.push(Removal::from_value(item)?);
        }
        let calls = match v.get("calls") {
            Some(inner) => Calls::from_value(inner)?,
            Option::None => Calls::default(),
        };
        Ok(Self {
            seq: need_u64(v, "seq", "choice")?,
            ts: need_u64(v, "ts", "choice")?,
            domain: need_str(v, "domain", "choice")?.to_string(),
            goal_id: need_str(v, "goal_id", "choice")?.to_string(),
            generation: opt_u64(v, "generation"),
            options,
            completing: opt_str(v, "completing"),
            situation_key: v
                .get("situation_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            prefilter: match v.get("prefilter") {
                Some(inner) => Prefilter::from_value(inner)?,
                Option::None => Prefilter::default(),
            },
            matched,
            directives,
            dropped,
            removed,
            pick: opt_str(v, "pick"),
            source,
            fell_back: v.get("fell_back").and_then(Value::as_bool).unwrap_or(false),
            decision_failed: v
                .get("decision_failed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            abstained: v.get("abstained").and_then(Value::as_bool).unwrap_or(false),
            abstain_reason: opt_str(v, "abstain_reason"),
            calls,
            prompt_tokens: opt_u64(v, "prompt_tokens").unwrap_or(0),
            output_tokens: opt_u64(v, "output_tokens").unwrap_or(0),
            // Absent on a record written before the ceiling was reportable, which is the honest
            // "not measured" rather than a zero that would read as an instant call.
            decision_ms_actual: opt_u64(v, "decision_ms_actual"),
            decision_hit_ceiling: v
                .get("decision_hit_ceiling")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            // Absent on a record written before the reason was reportable, which reads as `None`:
            // "this writer did not say" rather than "this choice was not inert".
            inert_reason: opt_str(v, "inert_reason"),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// JSON helpers — hand-written, because this crate's records are built and read by hand.
// ---------------------------------------------------------------------------------------------

fn malformed(why: &str) -> GraphError {
    GraphError::Malformed(why.to_string())
}

fn need_str<'a>(v: &'a Value, key: &str, what: &str) -> Result<&'a str, GraphError> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(&format!("{what}: no `{key}`")))
}

fn need_u64(v: &Value, key: &str, what: &str) -> Result<u64, GraphError> {
    v.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed(&format!("{what}: no `{key}`")))
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
}

fn opt_u64(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn as_u32(v: &Value, key: &str, what: &str) -> Result<u32, GraphError> {
    let wide = need_u64(v, key, what)?;
    u32::try_from(wide).map_err(|_| malformed(&format!("{what}: `{key}` exceeds u32")))
}

fn opt_arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    match v.get(key).and_then(Value::as_array) {
        Some(items) => items.as_slice(),
        Option::None => &[],
    }
}

// ---------------------------------------------------------------------------------------------
// Why a choice was refused.
// ---------------------------------------------------------------------------------------------

/// Why [`Choice::validate`] refused a choice.
///
/// A distinct error per rule, because a producer that is told only "invalid" cannot fix its domain,
/// and the rule that failed is the whole diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceError {
    /// A required id was empty.
    EmptyId(&'static str),
    /// The domain declared no kinds, so no lesson could ever match and no directive could pass.
    EmptyDomainKindList,
    /// More options were offered than the six labels allow.
    TooManyOptions(usize),
    /// A label was not the letter its position requires, so the `A`–`F` range, uniqueness and the
    /// option order the matcher depends on do not hold.
    LabelOutOfOrder {
        /// The option's index.
        index: usize,
        /// The label that position requires.
        expected: String,
        /// The label the producer wrote.
        found: String,
    },
    /// An option's kind is not in this domain's closed list.
    KindNotInDomain {
        /// The offending option.
        label: String,
        /// Its kind.
        kind: String,
        /// The domain that does not know it.
        domain: String,
    },
    /// An `ALTERNATIVE` option carried no group, so it has no siblings to be an alternative to.
    AlternativeWithoutGroup(String),
    /// A group held fewer than two options, so it was not a choice (§2.3).
    GroupTooSmall(String),
    /// `completing` named an option that is not on the table.
    UnknownCompleting(String),
    /// `domain.completing_kind` is not one of the domain's own kinds.
    CompletingKindNotInDomain {
        /// The declared completing kind.
        kind: String,
        /// The domain that does not know it.
        domain: String,
    },
}

impl fmt::Display for ChoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId(field) => write!(f, "`{field}` is empty"),
            Self::EmptyDomainKindList => {
                write!(f, "the domain declares no kinds, so nothing could ever match")
            }
            Self::TooManyOptions(count) => write!(
                f,
                "{count} options offered; at most {MAX_OPTIONS} (labels A–F) may be"
            ),
            Self::LabelOutOfOrder {
                index,
                expected,
                found,
            } => write!(
                f,
                "option {index} must be labelled `{expected}` but is `{found}`; labels run A–F in order"
            ),
            Self::KindNotInDomain {
                label,
                kind,
                domain,
            } => write!(
                f,
                "option `{label}` has kind `{kind}`, which is not in domain `{domain}`'s closed list"
            ),
            Self::AlternativeWithoutGroup(label) => {
                write!(f, "option `{label}` is an ALTERNATIVE with no group to compete in")
            }
            Self::GroupTooSmall(group) => write!(
                f,
                "alternative group `{group}` has fewer than two members, so it is not a choice"
            ),
            Self::UnknownCompleting(label) => {
                write!(f, "`completing` names `{label}`, which is not on the table")
            }
            Self::CompletingKindNotInDomain { kind, domain } => write!(
                f,
                "`completing_kind` `{kind}` is not in domain `{domain}`'s closed list"
            ),
        }
    }
}

impl std::error::Error for ChoiceError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphError;

    /// A domain, filled in exactly as a producer would — no branch, just data.
    fn domain(id: &str, kinds: &[&str], completing_kind: Option<&str>) -> DomainSpec {
        DomainSpec {
            id: id.to_string(),
            kinds: kinds.iter().map(|k| (*k).to_string()).collect(),
            situations: Situations::CodeKnown,
            prompts: DomainPrompts {
                directive: "DIRECTIVE".to_string(),
                decision: "DECISION".to_string(),
                rewrite: "REWRITE".to_string(),
                frames: CallFrames::tested(),
            },
            match_text: "an option leads ".to_string(),
            outcome_rank: vec![Outcome::Completed, Outcome::OutOfBudget, Outcome::Stuck],
            bounds: Bounds {
                choices: ChoiceBound::Share(1.0),
                tokens: TokenBound {
                    directive: 32,
                    decision: 4,
                },
                latency: LatencyBound::Budget {
                    choice_ms: 2_000,
                    directive_ms: 800,
                    decision_ms: 400,
                },
            },
            completing_kind: completing_kind.map(std::string::ToString::to_string),
            // #752: this helper builds the domains the choice tests exercise, none of which carries
            // a give-up kind. A test that needs one sets `give_up_kind` on the returned spec.
            give_up_kind: None,
            decides: Decides::DecisionCall,
            when_no_directive: WhenNoDirective::TodaysPath,
            adoptions_per_phase: Adoptions::Limited(3),
            end_of_phase_revert: true,
            lessons_per_set: 8,
            lesson_text: LessonText::Default,
            min_tasks_for_comparison: 5,
            rewrite_layout: RewriteLayout::Default,
            // No track record: Jack's own domains keep the old rewrite prompt and message.
            track_record: None,
        }
    }

    fn alternative(label: &str, kind: &str, group: &str) -> ChoiceOption {
        ChoiceOption {
            label: label.to_string(),
            kind: Some(kind.to_string()),
            description: format!("{label}: {kind} — startable now"),
            match_text: kind.to_string(),
            relation: Relation::Alternative,
            group: Some(group.to_string()),
        }
    }

    /// The **decisions tier**: a free-form whole-file decision. It has a closed KIND list — a
    /// decision must still be able to name each option for the kind check (§7.3) — and **no closed
    /// situation list**. That pair is exactly what the requirement is about, and it is why kinds
    /// cannot be the field the rule reads (#695).
    fn decisions_choice() -> Choice {
        let mut choice = recovery_choice();
        choice.domain.id = "decisions".to_string();
        choice.domain.situations = Situations::FreeForm;
        choice
    }

    fn recovery_choice() -> Choice {
        Choice {
            domain: domain(
                "recovery",
                &["retry", "narrow", "change-approach", "stop"],
                Option::None,
            ),
            goal: ChoiceGoal {
                id: "goal".to_string(),
                summary: "the acceptance script passes".to_string(),
            },
            known: vec!["the last reply repeated itself".to_string()],
            options: vec![
                alternative("A", "retry", "recovery"),
                alternative("B", "change-approach", "recovery"),
                alternative("C", "stop", "recovery"),
            ],
            completing: Option::None,
            situation_key: Option::None,
        }
    }

    /// **M1, the whole point of this module.** One mechanism, two domains: the maze and a Jack
    /// recovery ladder differ ONLY in the values a producer fills in, and both validate against
    /// their own declared parameters. If this module ever grew an `if domain.id == ...`, one of
    /// these would have to be special-cased and this test would no longer be expressible.
    #[test]
    fn one_mechanism_serves_two_domains_that_differ_only_in_parameters() {
        let mut maze = Choice {
            domain: domain(
                "maze",
                &["unexplored", "one-way", "beacon", "goal"],
                Some("goal"),
            ),
            goal: ChoiceGoal {
                id: "exit".to_string(),
                summary: "reach the exit tile".to_string(),
            },
            known: Vec::new(),
            options: vec![
                alternative("A", "unexplored", "exits"),
                alternative("B", "goal", "exits"),
            ],
            completing: Some("B".to_string()),
            situation_key: Option::None,
        };
        maze.domain.bounds.choices = ChoiceBound::Unlimited;
        maze.domain.bounds.latency = LatencyBound::None;
        maze.domain.when_no_directive = WhenNoDirective::DecisionCall;
        maze.domain.adoptions_per_phase = Adoptions::Unlimited;
        maze.domain.end_of_phase_revert = false;

        assert_eq!(maze.validate(), Ok(()), "the maze's parameters validate");
        assert_eq!(recovery_choice().validate(), Ok(()), "Jack's validate too");
        // …and neither domain's kinds are legal in the other, with no branch anywhere.
        assert!(maze.domain.knows_kind("goal"));
        assert!(!maze.domain.knows_kind("retry"));
        assert!(recovery_choice().domain.knows_kind("retry"));
        assert!(!recovery_choice().domain.knows_kind("goal"));
    }

    /// A kind outside the domain's closed list is refused — the closed list is the domain's own
    /// data, not a global one.
    #[test]
    fn a_kind_outside_the_domains_closed_list_is_refused() {
        let mut choice = recovery_choice();
        choice.options[0].kind = Some("goal".to_string());
        assert_eq!(
            choice.validate(),
            Err(ChoiceError::KindNotInDomain {
                label: "A".to_string(),
                kind: "goal".to_string(),
                domain: "recovery".to_string(),
            })
        );
    }

    /// #641: an option carrying no kind is an explicit **skip**, not a silent pass and not a
    /// default. There is no domain membership to check, so validation must still succeed — and the
    /// choice must remain otherwise fully validated, which is the half that says "skip" rather than
    /// "accept anything". A bad label on the *unkinded* option still fails below, proving the skip
    /// does not short-circuit the loop.
    #[test]
    fn an_unkinded_option_is_skipped_by_the_kind_rule_and_nothing_else() {
        let mut choice = recovery_choice();
        choice.options[0].kind = Option::None;
        assert_eq!(
            choice.validate(),
            Ok(()),
            "the closed list cannot reject a kind the option does not carry"
        );
        // The skip is per OPTION: a kinded sibling of a bad kind still fails.
        choice.options[1].kind = Some("goal".to_string());
        assert_eq!(
            choice.validate(),
            Err(ChoiceError::KindNotInDomain {
                label: "B".to_string(),
                kind: "goal".to_string(),
                domain: "recovery".to_string(),
            }),
            "the unkinded A must not exempt B"
        );
        // And the other rules still run on the unkinded option: a group-less alternative is a bug
        // whatever its kind.
        let mut ungrouped = recovery_choice();
        ungrouped.options[0].kind = Option::None;
        ungrouped.options[0].group = Option::None;
        assert_eq!(
            ungrouped.validate(),
            Err(ChoiceError::AlternativeWithoutGroup("A".to_string())),
            "the skip covers the kind rule alone"
        );
    }

    /// Labels must run A–F in order: that one rule carries the range, uniqueness and the option
    /// order the per-option match rule depends on.
    #[test]
    fn labels_must_run_in_order_from_a() {
        let mut choice = recovery_choice();
        choice.options[1].label = "C".to_string();
        assert_eq!(
            choice.validate(),
            Err(ChoiceError::LabelOutOfOrder {
                index: 1,
                expected: "B".to_string(),
                found: "C".to_string(),
            })
        );
    }

    /// At most six options: there are six labels and no seventh.
    #[test]
    fn more_than_six_options_is_refused() {
        let mut choice = recovery_choice();
        while choice.options.len() < MAX_OPTIONS {
            let label = OPTION_LABELS[choice.options.len()].to_string();
            choice
                .options
                .push(alternative(&label, "retry", "recovery"));
        }
        assert_eq!(choice.validate(), Ok(()), "six is legal");
        choice.options.push(alternative("G", "retry", "recovery"));
        assert_eq!(choice.validate(), Err(ChoiceError::TooManyOptions(7)));
    }

    /// An alternative with no group has no siblings, and a group of one is not a choice (§2.3).
    #[test]
    fn an_alternative_needs_a_group_of_at_least_two() {
        let mut alone = recovery_choice();
        alone.options.truncate(1);
        assert_eq!(
            alone.validate(),
            Err(ChoiceError::GroupTooSmall("recovery".to_string()))
        );

        let mut ungrouped = recovery_choice();
        ungrouped.options[0].group = Option::None;
        assert_eq!(
            ungrouped.validate(),
            Err(ChoiceError::AlternativeWithoutGroup("A".to_string()))
        );
    }

    /// `completing` is a label on the table — code proved *that* option, so it must exist.
    #[test]
    fn completing_must_name_an_offered_option() {
        let mut choice = recovery_choice();
        choice.completing = Some("D".to_string());
        assert_eq!(
            choice.validate(),
            Err(ChoiceError::UnknownCompleting("D".to_string()))
        );
    }

    /// A domain with no kinds could never match a lesson, so it is refused rather than silently
    /// expensive: a pre-filter that can never pass is a producer bug.
    #[test]
    fn a_domain_with_no_kinds_is_refused() {
        let mut choice = recovery_choice();
        choice.domain.kinds.clear();
        assert_eq!(choice.validate(), Err(ChoiceError::EmptyDomainKindList));
    }

    /// An option whose kind code could not assign is **invisible**, not illegal: `None` is legal
    /// and is how §3.3's safe failure is expressed.
    #[test]
    fn an_unassigned_kind_is_legal_and_absent_from_matching() {
        let mut choice = recovery_choice();
        choice.options[0].kind = Option::None;
        assert_eq!(choice.validate(), Ok(()));
    }

    /// The two hand-back constructions are the same value, so an abstention and a
    /// `when_no_directive: TodaysPath` hand-back cannot drift apart.
    #[test]
    fn todays_path_is_nothing_removed_and_nothing_emitted() {
        let verdict = Verdict::todays_path();
        assert!(verdict.removed.is_empty());
        assert!(verdict.directives.is_empty());
        assert!(verdict.dropped.is_empty());
        assert_eq!(verdict.pick, Option::None);
        assert_eq!(verdict.source, Option::None);
        assert!(!verdict.abstained, "todays_path is not an abstention");
    }

    /// Every wire word round-trips, because the record is parsed back on replay.
    #[test]
    fn every_wire_word_round_trips() {
        for outcome in [
            Outcome::Completed,
            Outcome::OutOfBudget,
            Outcome::StalledOut,
            Outcome::StoppedUnproven,
            Outcome::Stuck,
        ] {
            assert_eq!(Outcome::parse(outcome.as_str()), Some(outcome));
        }
        for check in [
            DropCheck::UnknownLabel,
            DropCheck::KindMismatch,
            DropCheck::NoKindDeclared,
            DropCheck::OptionKindUnassigned,
            DropCheck::PreferredKindAbsent,
            DropCheck::NamesRemovedOption,
            DropCheck::SituationMismatch,
            DropCheck::SituationWithheld,
        ] {
            assert_eq!(DropCheck::parse(check.as_str()), Some(check));
        }
        for source in [
            PickSource::Code(CodePick::Completed),
            PickSource::Code(CodePick::LastRemaining),
            PickSource::Code(CodePick::OnlyOption),
            PickSource::Code(CodePick::Explore),
            PickSource::DecisionCall,
            PickSource::DomainDefault,
        ] {
            assert_eq!(PickSource::parse(&source.as_str()), Some(source));
        }
        for relation in [Relation::Part, Relation::Alternative] {
            assert_eq!(Relation::parse(relation.as_str()), Some(relation));
        }
        for verb in [DirectiveVerb::Prefer, DirectiveVerb::Avoid] {
            assert_eq!(DirectiveVerb::parse(verb.as_str()), Some(verb));
        }
        assert_eq!(Decides::DecisionCall.as_str(), "decision-call");
        assert_eq!(Decides::DomainDefault.as_str(), "domain-default");
        assert_eq!(WhenNoDirective::DecisionCall.as_str(), "decision-call");
        assert_eq!(WhenNoDirective::TodaysPath.as_str(), "todays-path");
    }

    /// **Gap 1: a forced step is a record, not an absence.** When exactly one option is on the
    /// table no decision call happens (§7.4.5), but §9.3 / A.10 still put the forced choice into
    /// the rewrite input ("only one option: <option> -> <result>"). So it must reach the journal
    /// with `seq` to be pointed at and zero calls to spend — and it must not be confused with
    /// "removals left one", which is a different history of the same final state.
    #[test]
    fn a_forced_single_option_step_is_recorded_with_no_calls() {
        let record = ChoiceRecord {
            seq: 0,
            ts: 1,
            domain: "recovery".to_string(),
            goal_id: "goal".to_string(),
            generation: Some(1),
            options: vec![RecordedOption {
                label: "A".to_string(),
                kind: Some("retry".to_string()),
                description: "A: retry".to_string(),
                match_text: "retry".to_string(),
            }],
            completing: Option::None,
            situation_key: String::new(),
            prefilter: Prefilter::default(),
            matched: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Some("A".to_string()),
            source: Some(PickSource::Code(CodePick::OnlyOption)),
            fell_back: false,
            decision_failed: false,
            abstained: false,
            abstain_reason: Option::None,
            calls: Calls::default(),
            prompt_tokens: 0,
            output_tokens: 0,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: Option::None,
        };
        assert_eq!(record.calls.total(), 0, "a forced step spends no calls");
        assert_eq!(
            record.source.map(PickSource::as_str).as_deref(),
            Some("code:only-option")
        );
        let parsed = ChoiceRecord::from_value(&record.to_value()).expect("round trip");
        assert_eq!(parsed, record);
        assert_eq!(
            parsed.seq, 0,
            "seq is what a later outcome record points at"
        );
    }

    /// The bounds round-trip too: `unlimited` is a word, a share is a number.
    #[test]
    fn the_choice_bound_round_trips() {
        for bound in [ChoiceBound::Unlimited, ChoiceBound::Share(1.0)] {
            assert_eq!(ChoiceBound::from_value(&bound.to_value()), Some(bound));
        }
        assert_eq!(ChoiceBound::from_value(&json!("nonsense")), Option::None);
    }

    /// A record survives the round trip through JSON, which is what makes it replayable rather
    /// than merely logged. Every §10.1 field is populated here so a field silently dropped from
    /// either direction fails.
    #[test]
    fn a_choice_record_round_trips_through_json() {
        let record = ChoiceRecord {
            seq: 7,
            ts: 1_700_000_000_123,
            domain: "recovery".to_string(),
            goal_id: "goal".to_string(),
            generation: Some(3),
            options: vec![
                RecordedOption {
                    label: "A".to_string(),
                    kind: Some("retry".to_string()),
                    description: "A: retry — after a repetition loop".to_string(),
                    match_text: "retry, after a repetition loop".to_string(),
                },
                RecordedOption {
                    label: "B".to_string(),
                    kind: Option::None,
                    description: "B: unknown".to_string(),
                    match_text: "unknown".to_string(),
                },
            ],
            completing: Option::None,
            situation_key: String::new(),
            prefilter: Prefilter {
                passed: true,
                survivors: 2,
            },
            matched: vec![MatchedLesson {
                lesson_id: "l1".to_string(),
                similarity: 0.812_5,
                stored_rank: 0,
            }],
            directives: vec![Directive {
                label: "B".to_string(),
                verb: DirectiveVerb::Prefer,
                reason: "the ladder ran out".to_string(),
                raw: "PREFER B — the ladder ran out".to_string(),
                lesson_id: "l1".to_string(),
            }],
            dropped: vec![DroppedDirective {
                directive: Directive {
                    label: "A".to_string(),
                    verb: DirectiveVerb::Avoid,
                    reason: "it already failed".to_string(),
                    raw: "AVOID A — it already failed".to_string(),
                    lesson_id: "l2".to_string(),
                },
                check: DropCheck::KindMismatch,
            }],
            removed: vec![Removal {
                label: "A".to_string(),
                lesson_id: "l3".to_string(),
            }],
            pick: Some("B".to_string()),
            source: Some(PickSource::DecisionCall),
            fell_back: true,
            decision_failed: false,
            abstained: false,
            abstain_reason: Option::None,
            calls: Calls {
                directive: 2,
                decision: 1,
            },
            prompt_tokens: 812,
            output_tokens: 47,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: Option::None,
        };
        let parsed = ChoiceRecord::from_value(&record.to_value()).expect("round trip");
        assert_eq!(parsed, record);
        assert_eq!(parsed.calls.total(), 3);
    }

    /// A record with nothing matched still round-trips: the zero-cost case must be recordable, and
    /// its empty lists must not be confused with a damaged line.
    #[test]
    fn a_choice_that_matched_nothing_round_trips() {
        let record = ChoiceRecord {
            seq: 0,
            ts: 1,
            domain: "stagnation".to_string(),
            goal_id: "goal".to_string(),
            generation: Option::None,
            options: Vec::new(),
            completing: Option::None,
            situation_key: String::new(),
            prefilter: Prefilter::default(),
            matched: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Option::None,
            source: Option::None,
            fell_back: false,
            decision_failed: false,
            abstained: true,
            abstain_reason: Some("overran the choice budget".to_string()),
            calls: Calls::default(),
            prompt_tokens: 0,
            output_tokens: 0,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: Option::None,
        };
        let parsed = ChoiceRecord::from_value(&record.to_value()).expect("round trip");
        assert_eq!(parsed, record);
    }

    /// An unknown `source` is a malformed record, not a silently absent one: a source the reader
    /// does not know means the writer said something this build cannot interpret.
    #[test]
    fn an_unknown_source_is_malformed() {
        let mut value = ChoiceRecord {
            seq: 0,
            ts: 1,
            domain: "recovery".to_string(),
            goal_id: "goal".to_string(),
            generation: Option::None,
            options: Vec::new(),
            completing: Option::None,
            situation_key: String::new(),
            prefilter: Prefilter::default(),
            matched: Vec::new(),
            directives: Vec::new(),
            dropped: Vec::new(),
            removed: Vec::new(),
            pick: Option::None,
            source: Option::None,
            fell_back: false,
            decision_failed: false,
            abstained: false,
            abstain_reason: Option::None,
            calls: Calls::default(),
            prompt_tokens: 0,
            output_tokens: 0,
            decision_ms_actual: None,
            decision_hit_ceiling: false,
            inert_reason: Option::None,
        }
        .to_value();
        if let Some(map) = value.as_object_mut() {
            map.insert("source".to_string(), json!("the-vibes"));
        }
        assert!(matches!(
            ChoiceRecord::from_value(&value),
            Err(GraphError::Malformed(_))
        ));
    }

    /// **#695's requirement, as a test.** Outcome ranking is reported and applied at a choice point
    /// ONLY when the domain declares no closed situation list. A domain with one — the recovery
    /// ladder and every other v1 alternative set — has ranking OFF for its consults, because
    /// stacking it on top of the situation rule measured worse (49 vs 64).
    ///
    /// The second half is what keeps this from passing vacuously: the decisions tier must be `true`
    /// while declaring the **same closed kind list** as recovery, so an implementation that read
    /// [`DomainSpec::kinds`] instead of the situation declaration would fail one of the two.
    #[test]
    fn outcome_ranking_is_on_only_where_there_is_no_closed_situation_list() {
        let recovery = recovery_choice();
        assert!(
            !recovery.domain.ranks_recall_outcomes(),
            "a domain WITH a closed situation list must not report outcomes: ranking measured \
             worse than the situation rule alone (49 vs 64)"
        );

        let decisions = decisions_choice();
        assert!(
            decisions.domain.ranks_recall_outcomes(),
            "the decisions tier has no closed situation list, so it is the choice point ranking is for"
        );

        // Not vacuous: the two domains have the SAME closed kinds, so a predicate that read `kinds`
        // rather than `situations` could not tell them apart.
        assert_eq!(
            recovery.domain.kinds, decisions.domain.kinds,
            "the pair differs only in the situation declaration"
        );
        assert_ne!(
            recovery.domain.situations, decisions.domain.situations,
            "the declaration is what separates them"
        );
        // And the id is never read: renaming the domain changes nothing.
        let mut renamed = decisions_choice();
        renamed.domain.id = "anything-at-all".to_string();
        assert!(
            renamed.domain.ranks_recall_outcomes(),
            "the predicate reads the declaration, never the domain id"
        );
    }
}
