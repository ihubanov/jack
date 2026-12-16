//! Recall **outcome feedback** (#695): report `helped` / `hurt` / `unused` for a memory that was
//! recalled into an attempt. The verdict for each memory is chosen by [`attribute_in`] (or its
//! env-reading wrapper [`attribute`]), and this module is the only place in the tree that decides
//! it. HOW MUCH of the attempt that verdict covers — the whole attempt, or the single choice — is
//! [`CreditMode`], selected by [`OUTCOME_CREDIT_ENV`]; see "Two credit modes" below.
//!
//! Why this exists: SAGE ranks recall results by their recorded outcomes (`POST
//! /v1/memory/{memory_id}/outcome`, node v11.25.11+), and only when an operator opts in to
//! `SAGE_RECALL_OUTCOME_RANKING` does it *also* move a memory a few places within the page it
//! already returned. The reasoning agent's recovery decision measured 31/120 on DO/DON'T lessons
//! alone and 61/120 with ranking on — but only if Jack actually REPORTS. Without reports the
//! ranking has nothing to rank on, so the switch alone would move nothing.
//!
//! **This module holds policy, not I/O.** The HTTP call lives on the transport
//! ([`HttpSageTransport::report_memory_outcome`](crate::wire::HttpSageTransport::report_memory_outcome)),
//! because signing is the transport's job. Everything here is a pure function of a clock and a
//! memory id, so the server's limits are a unit test rather than a property of a live node.
//!
//! ## What the node actually enforces (v11.25.12 `api/rest/memory_outcome.go` + `internal/store/memory_outcome.go`)
//!
//! * **A 10 s minimum interval per memory per agent.** A report inside it is refused with `429` and
//!   `Retry-After: 10`. This is the ONLY hard refusal the node makes, so it is the only one Jack
//!   must predict locally.
//! * **No lifetime refusal cap.** `outcomePerAgentCap = 5` is an *aggregation* cap
//!   (`SUM(MIN(helped, 5))`, once per outcome kind), not a limit on what it will accept: a sixth
//!   report is stored, it simply cannot raise that kind's aggregate past 5. Jack therefore stops
//!   sending a kind at 5 because a further report **provably cannot change the ranking** — while
//!   still reporting a *different* kind, which has its own separate budget.
//!
//! Getting this wrong in the cautious direction would be a real defect: an absolute "5 per memory,
//! ever" cap here would suppress the `hurt` report that matters just because five `helped` ones
//! were sent first.
//!
//! ## Two credit modes (#695)
//!
//! A report is about **one memory and the attempt it was recalled into**, and there are two
//! defensible granularities for saying what that memory was worth:
//!
//! * [`CreditMode::Attempt`] — **the default.** A lesson whose directive was OBEYED is credited
//!   with what the attempt did: `helped` if the attempt progressed, `hurt` if it failed. A lesson
//!   recalled but not obeyed — no directive issued, or the checks refused it
//!   ([`DirectiveEffect::Silent`]) — is [`MemoryOutcome::Unused`].
//! * [`CreditMode::Choice`] — only the **decisive** lesson at the choice is credited; every other
//!   recalled lesson is [`MemoryOutcome::Unused`].
//!
//! **Attempt is the default because it MEASURED better.** On the recovery domain, attempt-level
//! credit scored higher than choice-level for **both** models tested: choice-level credit v2 came
//! out about **10 points worse**. The finer-grained rule sounds more principled and it loses, so
//! the measured winner ships as the behaviour and the finer rule stays reachable rather than
//! default.
//!
//! Choice mode is **demoted, not deleted**: the decisions-tier reporting (the free-form choice point
//! where ranking is ON) is built on it, so it must stay available and behave exactly as it does
//! today. Selecting it is [`OUTCOME_CREDIT_ENV`] (`JACK_SAGE_OUTCOME_CREDIT=choice`).
//!
//! ### What choice mode's rule is (the merged decisive-only rule, unchanged)
//!
//! The first version of this module got the granularity wrong: it reported an attempt-level verdict
//! for every recalled memory, so a failed attempt charged `hurt` to every lesson it had followed.
//! That measured as demoting **correct** lessons, because a lesson that was merely obeyed got billed
//! for an attempt that someone else's advice ruined. Choice mode is the answer to that, and it is:
//!
//! * `hurt` goes **only** to the lesson whose directive removed or picked the option the attempt
//!   actually took, when the attempt failed;
//! * `helped` goes **only** to the lesson whose directive **picked** that option — a followed
//!   `PREFER` naming the option a decision call chose — when the attempt progressed;
//! * **every** other recalled lesson is [`MemoryOutcome::Unused`] — never `hurt`.
//!
//! Its two directions are deliberately **asymmetric**: a removal is *blame-capable* but **not
//! credit-capable**. A removal can explain a failure — when code is left the last remaining option
//! (§7.4.4) the removals did determine the table — but a success on that survivor was not the
//! removal's doing, so it earns no credit.
//!
//! ### The AVOID guard: choice mode keeps it, attempt mode as specified does not — FLAGGED
//!
//! That asymmetry is the AVOID guard, and it exists because of a measurement: crediting honoured
//! `AVOID`s on successes let them collect `helped` they had never picked, the node's ranking then
//! promoted them, the lesson set degenerated into DON'Ts, and in the local recovery harness the
//! score collapsed from **58 to 14 of 120**.
//!
//! [`CreditMode::Attempt`] as specified does **not** carry that guard: an honoured `AVOID` is an
//! OBEYED act, so attempt mode credits it with the attempt's result exactly like any other obeyed
//! directive — `helped` included, when the attempt progresses.
//!
//! That is the literal rule, implemented as specified and deliberately not silently "fixed":
//! re-adding the guard would contradict the specification, and dropping the concern would hide the
//! 58→14 measurement. **Whether attempt mode should keep the guard is an open question**, and the
//! test `attempt_mode_credits_an_obeyed_avoid_on_success_as_specified` pins
//! the current literal behaviour so a future change to it is a visible, deliberate edit rather than
//! an accident.
//!
//! ### Where each mode's facts come from
//!
//! Choice mode derives its decisive lesson from what the harness already records at resolution time
//! — which lessons were matched, what each directive did, which option was taken and by which rule
//! — plus whether the attempt progressed, and from nothing else. Its **ambiguous** case blames
//! nobody rather than guessing.
//!
//! Attempt mode needs one fact only: what each recalled lesson's directive did, and whether the
//! attempt progressed. It never inspects the pick, because it makes no claim about which lesson
//! decided it.
//!
//! The attribution lives here even though the choice record lives in `jack-graph`: this crate does
//! not depend on `jack-graph` (the dependency runs `jack-core` → both), so the act is classified by
//! the caller and handed in as [`ObeyedLesson`]. What stays here is the part that was measured
//! wrong — what each act is WORTH — which is exactly the policy this module owns.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Jack's switch for the node's recall **outcome ranking** (#695), **default ON**.
///
/// An explicit falsy value is the opt-out; an unset, empty or unrecognised value stays on.
///
/// Defined HERE rather than in `jack-cli` because BOTH crates need it: `jack-cli` carries it to the
/// node at spawn, and this crate decides whether to send reports. One constant, imported by both,
/// so the switch a run reports can never be a different switch from the one the node was given.
pub const OUTCOME_RANKING_ENV: &str = "JACK_SAGE_OUTCOME_RANKING";

/// Jack's switch for the **granularity** of a recalled memory's outcome credit (#695), **default
/// `attempt`**.
///
/// Values are `attempt` | `choice`. Anything else — unset, empty, whitespace, or a typo — falls back
/// to `attempt`, which is also the mode the measurement chose, so a misconfiguration can only ever
/// land on the shipped default rather than on the mode that scored worse.
///
/// Defined here for the same reason as [`OUTCOME_RANKING_ENV`]: `jack-cli` reads it to decide what
/// to report, and this crate owns the parser both halves agree on.
pub const OUTCOME_CREDIT_ENV: &str = "JACK_SAGE_OUTCOME_CREDIT";

/// The outcome-ranking switch as a pure function of an env value, split out so it is testable
/// without mutating the process environment.
///
/// The default is ON: an explicit falsy spelling (`0`/`false`/`no`/`off`, any case, trimmed) is the
/// opt-out, and an unset, empty or unrecognised value stays on.
///
/// The accepted affirmative spellings are deliberately the SAME SET the node accepts —
/// `1`/`true`/`on`/`yes`, any case, trimmed (`outcomeRankingEnabled` in the pinned source). An
/// operator who reads the node's own docs may write `SAGE_RECALL_OUTCOME_RANKING=on`, and a Jack
/// switch that silently read that as OFF would be the silent-misconfiguration shape this codebase
/// rejects.
#[must_use]
pub fn outcome_ranking_enabled_from(raw: Option<&str>) -> bool {
    // #824: default ON, so an explicit falsy spelling is the opt-out. An unset, empty or
    // unrecognised value stays on.
    !raw.map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Whether outcome feedback (and the ranking it feeds) is enabled in THIS process.
#[must_use]
pub fn outcome_ranking_enabled() -> bool {
    outcome_ranking_enabled_from(std::env::var(OUTCOME_RANKING_ENV).ok().as_deref())
}

/// How much of the attempt a lesson's verdict covers (#695).
///
/// See the module docs, "Two credit modes", for the measurement that made [`Self::Attempt`] the
/// default, for what [`Self::Choice`] is still needed by, and for the AVOID-guard question that is
/// flagged there rather than resolved here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CreditMode {
    /// **The default.** Every lesson whose directive was OBEYED is credited with the attempt's
    /// result: `helped` if the attempt progressed, `hurt` if it failed. A lesson recalled but not
    /// obeyed is [`MemoryOutcome::Unused`].
    ///
    /// Measured about **10 points better** than [`Self::Choice`] on the local recovery harness, for
    /// both models — which is why it, and not the finer rule, ships as the behaviour.
    #[default]
    Attempt,
    /// The merged decisive-only rule: only the DECISIVE lesson at the choice is credited, and every
    /// other recalled lesson is [`MemoryOutcome::Unused`]. Carries the AVOID guard — a removal is
    /// blame-capable but never credit-capable.
    ///
    /// Not the default (it measured worse), but kept because the decisions-tier reporting is built
    /// on it.
    Choice,
}

impl CreditMode {
    /// The spelling an operator writes (`attempt` | `choice`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attempt => "attempt",
            Self::Choice => "choice",
        }
    }
}

/// The credit switch as a pure function of an env value, split out so it is testable without
/// mutating the process environment.
///
/// Only the exact word `choice` selects choice mode, case-insensitively and trimmed. **Everything
/// else is [`CreditMode::Attempt`]** — unset, empty, whitespace, `attempt` itself, and any typo.
/// That is deliberate: the default is the measured-better mode, so the failure direction of a
/// misconfiguration is the safe one, and no input can panic.
#[must_use]
pub fn credit_mode_from(raw: Option<&str>) -> CreditMode {
    match raw {
        Some(value) if value.trim().eq_ignore_ascii_case("choice") => CreditMode::Choice,
        _ => CreditMode::Attempt,
    }
}

/// Which credit mode this process is configured for — [`CreditMode::Attempt`] unless
/// [`OUTCOME_CREDIT_ENV`] says `choice`.
#[must_use]
pub fn credit_mode() -> CreditMode {
    credit_mode_from(std::env::var(OUTCOME_CREDIT_ENV).ok().as_deref())
}

/// The node's minimum interval between two reports for the same memory by the same agent
/// (`outcomeMinInterval`). A report inside it is a `429`, so Jack never sends one.
pub const MIN_REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// The node's per-agent aggregation cap, **per outcome kind** (`outcomePerAgentCap`).
///
/// Reaching it locally means a further report of the SAME kind cannot change the aggregate, so it
/// is not sent. It is not a reason to stop reporting another kind for the same memory.
pub const PER_AGENT_OUTCOME_CAP: u32 = 5;

/// What Jack learned about one recalled memory, for **the attempt it was recalled into** (#695).
///
/// The node's own vocabulary. `Unused` is a real signal, not an absence: a memory that was recalled
/// and demonstrably did not take part in the attempt is what teaches the ranking to stop surfacing
/// it.
///
/// Which lessons receive [`Self::Helped`] / [`Self::Hurt`] depends on the [`CreditMode`]; the docs
/// on each variant say how the two modes differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryOutcome {
    /// The attempt went on to progress, and this memory was obeyed in it.
    ///
    /// In [`CreditMode::Attempt`] that is every OBEYED lesson — a directive that stood, preferred or
    /// removed. In [`CreditMode::Choice`] deliberately narrower: only the lesson whose directive
    /// **picked** the option taken — a followed `PREFER` the decision call chose. A removal is
    /// blame-capable but NOT credit-capable there, because a success on the removals' survivor was
    /// not the removal's doing; crediting it made the lesson set degenerate into DON'Ts (#695).
    Helped,
    /// The attempt failed, and this memory was obeyed in it.
    ///
    /// In [`CreditMode::Attempt`] that is every OBEYED lesson. In [`CreditMode::Choice`] only ever
    /// the DECISIVE directive (§7.4: it removed from, or picked, the option taken) — a lesson that
    /// was merely obeyed is [`Self::Unused`] there.
    Hurt,
    /// The memory was recalled but was not obeyed: it issued no directive, or the checks refused it
    /// ([`DirectiveEffect::Silent`]). [`Self::Unused`] in **both** credit modes, for the same
    /// reason — recalling a lesson is not obeying it.
    Unused,
}

impl MemoryOutcome {
    /// The wire spelling the node accepts (`helped` | `hurt` | `unused`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Helped => "helped",
            Self::Hurt => "hurt",
            Self::Unused => "unused",
        }
    }
}

/// One admitted report: the memory it is about and the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The recalled memory's id.
    pub memory_id: String,
    /// What Jack observed.
    pub outcome: MemoryOutcome,
}

/// What this session has already spent on one memory: when it last reported, and how many of each
/// kind it has sent.
#[derive(Debug, Clone, Copy, Default)]
struct Spent {
    last: Option<Instant>,
    helped: u32,
    hurt: u32,
    unused: u32,
}

impl Spent {
    fn count_of(&self, outcome: MemoryOutcome) -> u32 {
        match outcome {
            MemoryOutcome::Helped => self.helped,
            MemoryOutcome::Hurt => self.hurt,
            MemoryOutcome::Unused => self.unused,
        }
    }

    fn bump(&mut self, outcome: MemoryOutcome) {
        match outcome {
            MemoryOutcome::Helped => self.helped += 1,
            MemoryOutcome::Hurt => self.hurt += 1,
            MemoryOutcome::Unused => self.unused += 1,
        }
    }
}

/// The report budget for one session, mirroring the node's real behaviour.
///
/// Two independent rules, in the node's own terms:
///   1. the 10 s interval (a hard `429` at the node) — predicted here so a normal session never
///      spends a round-trip on a refusal it could have known about;
///   2. the per-kind aggregation cap — reaching it means a further report of that kind provably
///      cannot move the ranking, so it is skipped. Other kinds for the same memory are unaffected.
#[derive(Debug, Default)]
pub struct OutcomeLedger {
    spent: HashMap<String, Spent>,
}

impl OutcomeLedger {
    /// A fresh ledger (a new session starts with every memory unspent).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Would a report for `memory_id` of `outcome` kind at `now` be admitted?
    #[must_use]
    pub fn admits(&self, memory_id: &str, outcome: MemoryOutcome, now: Instant) -> bool {
        let Some(spent) = self.spent.get(memory_id) else {
            return true;
        };
        // A kind already at the aggregation cap cannot change the ranking: skip it, but do not let
        // it block a DIFFERENT kind for the same memory.
        if spent.count_of(outcome) >= PER_AGENT_OUTCOME_CAP {
            return false;
        }
        match spent.last {
            // `checked_duration_since` covers the clock going backwards (a faked or non-monotonic
            // clock in a test): a negative gap is NOT "10 s have passed", so it refuses rather than
            // admitting a report the node would 429.
            Some(last) => now
                .checked_duration_since(last)
                .is_some_and(|gap| gap >= MIN_REPORT_INTERVAL),
            None => true,
        }
    }

    /// Admit a report if the limits allow it, recording the spend. `None` means "not sent".
    ///
    /// The spend is recorded only on admission, so a refused report never consumes budget.
    pub fn admit(
        &mut self,
        memory_id: &str,
        outcome: MemoryOutcome,
        now: Instant,
    ) -> Option<Report> {
        if !self.admits(memory_id, outcome, now) {
            return None;
        }
        let entry = self.spent.entry(memory_id.to_string()).or_default();
        entry.bump(outcome);
        entry.last = Some(now);
        Some(Report {
            memory_id: memory_id.to_string(),
            outcome,
        })
    }

    /// How many reports of `outcome` kind this session has admitted for `memory_id`.
    #[must_use]
    pub fn sent_for(&self, memory_id: &str, outcome: MemoryOutcome) -> u32 {
        self.spent
            .get(memory_id)
            .map_or(0, |spent| spent.count_of(outcome))
    }
}

/// What one recalled lesson's directive DID at the choice, in the terms the harness records.
///
/// Every variant is derivable from the choice record the agent already journals (§10.1):
/// `Removed` from `removed`, `Preferred`/`Stood` from `directives`, and `Silent` from a `matched`
/// lesson present in neither. Classifying is the CALLER's job because this crate does not depend on
/// the graph crate; this module only decides what each act is WORTH, which is the part that was
/// measured wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectiveEffect {
    /// The lesson's checked `AVOID` **removed** an option from the table (§4, §7.4.2).
    ///
    /// An OBEYED act, so [`CreditMode::Attempt`] credits it with the attempt's result like any
    /// other directive. Under [`CreditMode::Choice`] it is blame-capable but never credit-capable.
    Removed,
    /// The lesson's checked `PREFER` stood and named some option (§7.4.1). Whether it named the
    /// option the attempt actually took is decided in choice mode against the pick — a `PREFER` for
    /// an option nobody took did not lead anywhere. (That test is choice mode's; attempt mode
    /// credits a `PREFER` for being obeyed, not for winning.)
    Preferred,
    /// A directive stood but changed nothing on the path taken — a `PREFER` for an option that was
    /// not taken, or an `AVOID` that was spared (a PART is ranked later, never removed; the last
    /// option is never removed, §4/§7.4.2).
    ///
    /// Still an OBEYED act — the checks honoured it — so [`CreditMode::Attempt`] credits it. Choice
    /// mode ignores it, because it did not decide the pick.
    Stood,
    /// No directive was issued, or the check refused it, with its check (§7.3). Recalled, and
    /// nothing more — this is the case the attempt-level model used to blame for free, and the one
    /// case that is [`MemoryOutcome::Unused`] in BOTH credit modes.
    Silent,
}

impl DirectiveEffect {
    /// Whether the lesson's directive was OBEYED — issued and honoured by the checks.
    ///
    /// "Not obeyed" is exactly `Silent`, which is how [`CreditMode::Attempt`] draws its `unused`
    /// line: a lesson whose directive neither stood nor removed anything (no directive, or one the
    /// checks refused) did not take part in the attempt and cannot be credited with it. A `Stood`
    /// directive WAS obeyed even though it changed nothing on the path taken.
    #[must_use]
    fn obeyed(self) -> bool {
        !matches!(self, Self::Silent)
    }
}

/// One recalled lesson and what its directive did at the choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObeyedLesson {
    /// The recalled memory's id — the id the report is filed against.
    pub memory_id: String,
    /// What its directive did.
    pub effect: DirectiveEffect,
    /// The option label the directive **named** (the `prefer`ed or `avoid`ed option), or `None`
    /// when it issued no directive. Only a `Preferred` naming the option actually taken can be the
    /// cause of that choice.
    pub names: Option<String>,
}

/// Who picked the option the attempt took, mirroring the choice record's `source` (§7.4).
///
/// This is the fact that decides whether ANY lesson can be credited with the choice. `jack-graph`
/// owns `PickSource` and this crate does not depend on it, so the states are mirrored here — and
/// the mirror earns its keep: collapsing them to a single "was it the last survivor?" bool would
/// lose the code-proved completion, where code took the option after its own proof and no directive
/// decided anything.
///
/// Only [`CreditMode::Choice`] reads this. [`CreditMode::Attempt`] makes no claim about which
/// lesson decided the pick, so it never consults it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickedBy {
    /// The short decision call chose among the survivors (§9.2). The one case where a `PREFER` can
    /// be the cause of the pick.
    DecisionCall,
    /// Code took the option because it proved the acceptance surface (§7.4.1, A.1). Code decided,
    /// not a lesson: crediting a `PREFER` here would bill a directive for code's own proof.
    CodeCompleted,
    /// Code took the only option left after removals (§7.4.4, A.5). The removals shaped the table
    /// and the survivor is precisely the option none of them touched, so the REMOVAL path — not a
    /// `PREFER` — is what led here.
    CodeLastRemaining,
    /// The domain's declared fallback decided, for a domain that arms no decision call. No lesson
    /// caused it.
    DomainDefault,
}

/// The facts the harness holds when a choice resolves, and nothing more.
///
/// Every field is something the producer already has: `lessons` and `pick` come straight off the
/// choice record the agent journals (§10.1), `picked_by` is that record's own `source`, and
/// `progressed` is whether the attempt did better after this choice than before it. Nothing here is
/// invented for the attribution to consume.
///
/// [`CreditMode::Attempt`] reads `lessons` and `progressed`; the other three fields exist for
/// [`CreditMode::Choice`], which is the mode that makes a claim about the pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceResolution {
    /// Every lesson the matcher recalled for this choice (the record's `matched`), with what its
    /// directive did. Recalled-but-silent lessons belong here with [`DirectiveEffect::Silent`]:
    /// they were recalled, so they must be reported — and they must be reported `unused`.
    pub lessons: Vec<ObeyedLesson>,
    /// The option the attempt actually took, or `None` when nothing was taken (an abstention, or a
    /// choice that failed before acting). Read only by [`CreditMode::Choice`].
    pub pick: Option<String>,
    /// Who picked it — the one fact that decides whether a lesson can be the cause of the choice.
    /// Read only by [`CreditMode::Choice`].
    pub picked_by: PickedBy,
    /// Whether the attempt made progress after this choice — the fact both credit modes key on.
    /// `true` earns `helped`; `false` earns `hurt`.
    pub progressed: bool,
}

/// Which way a verdict points, and therefore which acts of a lesson can carry it (#695).
///
/// This asymmetry belongs to [`CreditMode::Choice`] alone, and is the whole point of the type:
///
/// * [`Self::Credit`] — a success can only be credited to the lesson that **picked** the option a
///   decision call chose. A removal is not credit-capable: it shaped the table, but the survivor is
///   precisely the option no removal touched, so it did not pick anything.
/// * [`Self::Blame`] — a failure may be blamed on the picker OR on a removal when code is left the
///   last remaining option, because there the removals really did determine the table.
///
/// Collapsing the two (one "who was decisive" query for both directions) is exactly the defect this
/// crate was measured for: an honoured `AVOID` whose removal merely left code the last remaining
/// option collected `helped` on a success it never picked.
///
/// [`CreditMode::Attempt`] does not consult this type at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// The attempt progressed: only a `PREFER` that picked the option can be credited.
    Credit,
    /// The attempt failed: a picker or a deciding removal can be blamed.
    Blame,
}

/// Who determined the option taken, given the acts the harness recorded, **for `direction`**.
///
/// Used by [`CreditMode::Choice`] only.
///
/// Returns `None` when nobody can be shown to have caused the pick, and that is deliberate rather
/// than a gap:
///
/// * **Code decided** ([`PickedBy::CodeCompleted`], [`PickedBy::DomainDefault`]) — no directive
///   chose the path, so no lesson is credited for good or ill.
/// * **A removal under [`Direction::Credit`]** — a removal never picked the option, so a success is
///   not its doing. Ask for blame and the same removal can be the answer (see [`Direction`]).
/// * **Two lessons claim the same pick** — the cause is not attributable to one directive. Two
///   removals can each drop a different sibling and leave one survivor, so no single directive
///   "removed ... the option that led to the failure". Blaming either is a guess, and a guess is
///   exactly the defect this requirement exists to remove. Ambiguity is therefore `unused` for
///   everyone, which cannot demote a correct lesson.
fn decisive_lesson(resolution: &ChoiceResolution, direction: Direction) -> Option<&ObeyedLesson> {
    let pick = resolution.pick.as_deref()?;
    // Only a failed choice may rest on a removal: code took the removals' survivor (§7.4.4), so
    // the removals determined the table. A success has no such cause — a removal never picked.
    let removal_explains =
        direction == Direction::Blame && resolution.picked_by == PickedBy::CodeLastRemaining;
    let mut winners = resolution
        .lessons
        .iter()
        .filter(|lesson| match lesson.effect {
            DirectiveEffect::Removed => removal_explains,
            // A decision call chose on the merits, so the cause is the lesson that argued FOR the
            // option taken — never one that argued for another. The one credit-capable act.
            DirectiveEffect::Preferred => {
                resolution.picked_by == PickedBy::DecisionCall
                    && lesson.names.as_deref() == Some(pick)
            }
            DirectiveEffect::Stood | DirectiveEffect::Silent => false,
        });
    let winner = winners.next()?;
    // A second lesson with the same claim on the pick: the cause is not attributable to one
    // directive, so nobody is blamed.
    if winners.next().is_some() {
        return None;
    }
    Some(winner)
}

/// One verdict per recalled memory, under `mode` (#695).
///
/// Pure in both the mode and the resolution, so every unit test states the mode it means instead of
/// depending on (or mutating) the process environment. [`attribute`] is the thin env-reading
/// wrapper production calls.
///
/// * [`CreditMode::Attempt`] (the default) — `helped` / `hurt` for every OBEYED lesson according to
///   whether the attempt progressed, `unused` for every recalled lesson that was not obeyed. See
///   `attribute_attempt`.
/// * [`CreditMode::Choice`] — only the decisive lesson is credited, everyone else `unused`. See
///   `attribute_choice`.
///
/// The result is a [`Report`] per recalled memory, in the resolution's order and with one entry per
/// memory. It is not filtered by the [`OutcomeLedger`]: that is what `admit` is for, and keeping the
/// verdict separate from the budget is what lets both halves be tested on their own.
#[must_use]
pub fn attribute_in(mode: CreditMode, resolution: &ChoiceResolution) -> Vec<Report> {
    match mode {
        CreditMode::Attempt => attribute_attempt(resolution),
        CreditMode::Choice => attribute_choice(resolution),
    }
}

/// One verdict per recalled memory under the [`CreditMode`] **this process is configured for**.
///
/// A thin wrapper over [`attribute_in`] reading [`OUTCOME_CREDIT_ENV`]; all the policy lives in
/// [`attribute_in`], so no test has to touch the environment.
#[must_use]
pub fn attribute(resolution: &ChoiceResolution) -> Vec<Report> {
    attribute_in(credit_mode(), resolution)
}

/// Attempt-level credit, the DEFAULT (#695): credit every lesson the attempt OBEYED.
///
/// Implemented literally as specified, with no carve-out of its own:
///
/// * **The attempt progressed** — every obeyed lesson is `helped`.
/// * **The attempt failed** — every obeyed lesson is `hurt`.
/// * **The lesson was recalled but not obeyed** ([`DirectiveEffect::Silent`]) — `unused`.
///
/// "Obeyed" is `DirectiveEffect::obeyed`: a directive that stood, preferred or removed. This does
/// NOT consult the pick or how it was made, so it makes no claim about which lesson decided
/// anything — that is choice mode's claim. A consequence to be aware of, deliberately not hidden: an
/// honoured `AVOID` earns `helped` on a progressing attempt (see the module docs' flagged open
/// question).
fn attribute_attempt(resolution: &ChoiceResolution) -> Vec<Report> {
    let verdict_for_obeyed = if resolution.progressed {
        MemoryOutcome::Helped
    } else {
        MemoryOutcome::Hurt
    };
    resolution
        .lessons
        .iter()
        .map(|lesson| Report {
            memory_id: lesson.memory_id.clone(),
            outcome: if lesson.effect.obeyed() {
                verdict_for_obeyed
            } else {
                MemoryOutcome::Unused
            },
        })
        .collect()
}

/// Credit the **choice**, not the attempt (#695) — [`CreditMode::Choice`], behaviour unchanged from
/// the merged rule.
///
/// The rule, in the order it is applied:
///
/// 1. **No option was taken** — nothing was caused, so every lesson is `unused`.
/// 2. **The attempt progressed** — `helped` goes to the lesson that **picked** the option taken: a
///    followed `PREFER` naming it, under [`PickedBy::DecisionCall`]. A removal is never credited,
///    even when it narrowed the table to that option: it did not pick it.
/// 3. **The attempt failed** — `hurt` goes to the decisive lesson, which may be either the picking
///    `PREFER` or a removal that left code the last remaining option
///    ([`PickedBy::CodeLastRemaining`]). A removal is blame-capable, unlike in step 2: there the
///    removals really did determine the table.
/// 4. **Every other recalled lesson is `unused`** — never `hurt`, never given credit for a choice
///    it did not pick. A lesson that was merely obeyed, or that stood without changing anything,
///    did not cause the outcome.
fn attribute_choice(resolution: &ChoiceResolution) -> Vec<Report> {
    // Ask for the kind of cause the outcome can actually support: a success needs a real PICK (a
    // removal can never earn `helped`), a failure may equally rest on a deciding removal.
    let (direction, verdict_for_decisive) = if resolution.progressed {
        (Direction::Credit, MemoryOutcome::Helped)
    } else {
        (Direction::Blame, MemoryOutcome::Hurt)
    };
    // `decisive_lesson` already answers `None` when no option was taken, so a choice that caused
    // nothing needs no special case here: every lesson falls through to `unused`.
    let decisive = decisive_lesson(resolution, direction);
    resolution
        .lessons
        .iter()
        .map(|lesson| Report {
            memory_id: lesson.memory_id.clone(),
            outcome: if decisive.is_some_and(|d| d.memory_id == lesson.memory_id) {
                verdict_for_decisive
            } else {
                MemoryOutcome::Unused
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_defaults_on_and_reads_the_house_spellings() {
        // #824: the default is ON, and only an explicit falsy spelling turns it off — so an unset,
        // empty, whitespace or unrecognised value stays on.
        for on in [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some("yes"),
            Some("on"),
            Some(" ON "),
            Some("Yes"),
            Some("unrecognised"),
        ] {
            assert!(
                outcome_ranking_enabled_from(on),
                "{on:?} must keep the arm on"
            );
        }
        for off in [
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some("OFF"),
        ] {
            assert!(
                !outcome_ranking_enabled_from(off),
                "{off:?} must opt the arm out"
            );
        }
    }

    /// The credit switch: **default `attempt`** for every value that is not the word `choice`, and
    /// `choice` only for that word, case-insensitively and trimmed (#695).
    ///
    /// The table is the assertion: an unset, empty, whitespace, `attempt`, or unrecognised value all
    /// select attempt mode — so a typo can only ever land on the measured-better mode and can never
    /// panic or arm `choice` by accident.
    #[test]
    fn the_credit_switch_defaults_to_attempt_and_selects_choice_by_name() {
        for attempt in [
            None,
            Some(""),
            Some("   "),
            Some("attempt"),
            Some("ATTEMPT"),
            Some(" attempt "),
            // Unrecognised values must fall back to the DEFAULT: not panic, and not arm `choice`.
            Some("choise"),
            Some("decision"),
            Some("choicey"),
            Some("0"),
            Some("1"),
            Some("true"),
        ] {
            assert_eq!(
                credit_mode_from(attempt),
                CreditMode::Attempt,
                "{attempt:?} must select attempt mode"
            );
        }
        for choice in ["choice", "CHOICE", "Choice", "  choice  ", "\tchoice\n"] {
            assert_eq!(
                credit_mode_from(Some(choice)),
                CreditMode::Choice,
                "{choice:?} must select choice mode"
            );
        }
        assert_eq!(
            CreditMode::default(),
            CreditMode::Attempt,
            "the type's own default must agree with the switch's"
        );
    }

    #[test]
    fn the_credit_mode_spellings_are_the_ones_an_operator_writes() {
        assert_eq!(CreditMode::Attempt.as_str(), "attempt");
        assert_eq!(CreditMode::Choice.as_str(), "choice");
    }

    #[test]
    fn the_outcome_spellings_are_the_nodes_own_vocabulary() {
        assert_eq!(MemoryOutcome::Helped.as_str(), "helped");
        assert_eq!(MemoryOutcome::Hurt.as_str(), "hurt");
        assert_eq!(MemoryOutcome::Unused.as_str(), "unused");
    }

    #[test]
    fn the_interval_limit_refuses_a_second_report_inside_ten_seconds() {
        let t0 = Instant::now();
        let mut ledger = OutcomeLedger::new();
        assert!(
            ledger.admit("m1", MemoryOutcome::Helped, t0).is_some(),
            "the first report is always admitted"
        );
        // 9.999 s later: inside the interval, so the node would answer 429.
        assert!(
            ledger
                .admit(
                    "m1",
                    MemoryOutcome::Helped,
                    t0 + Duration::from_millis(9_999)
                )
                .is_none(),
            "a report inside the 10 s interval must not be sent"
        );
        // Exactly 10 s: admitted.
        assert!(
            ledger
                .admit("m1", MemoryOutcome::Hurt, t0 + MIN_REPORT_INTERVAL)
                .is_some(),
            "at the interval boundary the report is admitted"
        );
        assert_eq!(ledger.sent_for("m1", MemoryOutcome::Helped), 1);
        assert_eq!(ledger.sent_for("m1", MemoryOutcome::Hurt), 1);
    }

    /// The cap is PER OUTCOME KIND, exactly as `SUM(MIN(helped, 5))` is. This is the assertion that
    /// would have caught an absolute "5 per memory, ever" cap silently suppressing a `hurt` report.
    #[test]
    fn the_cap_is_per_outcome_kind_not_per_memory() {
        let t0 = Instant::now();
        let mut ledger = OutcomeLedger::new();
        for i in 0..PER_AGENT_OUTCOME_CAP {
            let at = t0 + MIN_REPORT_INTERVAL * i;
            assert!(
                ledger.admit("m1", MemoryOutcome::Helped, at).is_some(),
                "helped report {i} is inside the cap"
            );
        }
        assert_eq!(
            ledger.sent_for("m1", MemoryOutcome::Helped),
            PER_AGENT_OUTCOME_CAP
        );
        // Past every interval, a sixth HELPED is refused: it cannot raise the aggregate past 5.
        let after = t0 + MIN_REPORT_INTERVAL * (PER_AGENT_OUTCOME_CAP + 1);
        assert!(
            ledger.admit("m1", MemoryOutcome::Helped, after).is_none(),
            "a kind at the aggregation cap cannot change the ranking and is not sent"
        );
        // ...but HURT has its own budget and MUST still be reportable for the same memory.
        assert!(
            ledger.admit("m1", MemoryOutcome::Hurt, after).is_some(),
            "a different outcome kind has its own per-agent budget"
        );
    }

    #[test]
    fn each_memory_carries_its_own_budget() {
        let t0 = Instant::now();
        let mut ledger = OutcomeLedger::new();
        ledger.admit("m1", MemoryOutcome::Helped, t0).unwrap();
        assert!(
            ledger.admit("m2", MemoryOutcome::Helped, t0).is_some(),
            "the limits are per memory, exactly as the node keys them (memory_id, agent_id)"
        );
    }

    #[test]
    fn a_refused_report_never_consumes_budget() {
        let t0 = Instant::now();
        let mut ledger = OutcomeLedger::new();
        ledger.admit("m1", MemoryOutcome::Helped, t0).unwrap();
        // Refused inside the interval...
        assert!(ledger
            .admit("m1", MemoryOutcome::Helped, t0 + Duration::from_secs(1))
            .is_none());
        // ...must not have spent anything: the count is still 1, so four remain.
        assert_eq!(ledger.sent_for("m1", MemoryOutcome::Helped), 1);
        for i in 0..(PER_AGENT_OUTCOME_CAP - 1) {
            let at = t0 + MIN_REPORT_INTERVAL * (i + 1);
            assert!(
                ledger.admit("m1", MemoryOutcome::Helped, at).is_some(),
                "the budget was not eaten by the refused attempt"
            );
        }
        assert_eq!(
            ledger.sent_for("m1", MemoryOutcome::Helped),
            PER_AGENT_OUTCOME_CAP
        );
    }

    // --- #695: attribution, in BOTH credit modes -------------------------------------------------

    /// A lesson recalled at the choice: its id, what its directive did, and the option it named.
    fn obeyed(id: &str, effect: DirectiveEffect, names: Option<&str>) -> ObeyedLesson {
        ObeyedLesson {
            memory_id: id.to_string(),
            effect,
            names: names.map(Into::into),
        }
    }

    /// The verdict the reports gave one memory, or a failure naming the memory so a missing entry
    /// can never read as "correctly unused".
    fn verdict(reports: &[Report], id: &str) -> MemoryOutcome {
        reports
            .iter()
            .find(|r| r.memory_id == id)
            .unwrap_or_else(|| panic!("no report for {id}: every recalled memory must be reported"))
            .outcome
    }

    /// The reports for `resolution` under **choice** mode: the merged decisive-only rule.
    ///
    /// Every choice-mode test goes through here rather than [`attribute`], so none of them can
    /// depend on — or be perturbed by — the process environment.
    fn choice_mode(resolution: &ChoiceResolution) -> Vec<Report> {
        attribute_in(CreditMode::Choice, resolution)
    }

    /// The reports for `resolution` under **attempt** mode, the default.
    ///
    /// Same reason as `choice_mode`: the mode is stated in every test, never read from the
    /// environment.
    fn attempt_mode(resolution: &ChoiceResolution) -> Vec<Report> {
        attribute_in(CreditMode::Attempt, resolution)
    }

    // --- attempt mode: the default ---------------------------------------------------------------

    /// **The default's rule, on success.** Two OBEYED lessons and one recalled-but-refused lesson:
    /// both obeyed lessons are `helped`, and the refused one is `unused`.
    ///
    /// This is what distinguishes attempt from choice, and each assertion can fail: a "credits
    /// nobody" implementation fails the two `helped` assertions, and a "credits everybody" one fails
    /// the `unused` one (which names the silent lesson by id).
    #[test]
    fn attempt_mode_credits_every_obeyed_lesson_when_the_attempt_progressed() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-preferred", DirectiveEffect::Preferred, Some("B")),
                obeyed("l-removed", DirectiveEffect::Removed, Some("C")),
                obeyed("l-refused", DirectiveEffect::Silent, None),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: true,
        };
        let reports = attempt_mode(&resolution);

        assert_eq!(reports.len(), 3, "every recalled memory is reported");
        // Both OBEYED lessons are credited — not just the one that picked the option.
        assert_eq!(
            verdict(&reports, "l-preferred"),
            MemoryOutcome::Helped,
            "an obeyed PREFER is credited on a progressing attempt"
        );
        assert_eq!(
            verdict(&reports, "l-removed"),
            MemoryOutcome::Helped,
            "an obeyed AVOID is credited too: attempt mode has no credit-capability guard"
        );
        // The lesson with no directive was recalled but not obeyed: unused, never credited.
        assert_eq!(
            verdict(&reports, "l-refused"),
            MemoryOutcome::Unused,
            "a refused (or absent) directive was not obeyed, so it earns no credit"
        );
        assert_ne!(
            verdict(&reports, "l-refused"),
            MemoryOutcome::Helped,
            "recalling a lesson is not obeying it — 'credits everybody' must fail here"
        );
    }

    /// The mirror on failure: the same shape with `progressed: false` blames every obeyed lesson and
    /// still leaves the refused one `unused`.
    #[test]
    fn attempt_mode_blames_every_obeyed_lesson_when_the_attempt_failed() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-preferred", DirectiveEffect::Preferred, Some("B")),
                obeyed("l-stood", DirectiveEffect::Stood, Some("D")),
                obeyed("l-refused", DirectiveEffect::Silent, None),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        let reports = attempt_mode(&resolution);

        assert_eq!(
            verdict(&reports, "l-preferred"),
            MemoryOutcome::Hurt,
            "an obeyed PREFER is blamed for a failed attempt"
        );
        // A directive that STOOD without changing anything was still obeyed, so attempt mode may
        // blame it — unlike choice mode, which ignores it entirely.
        assert_eq!(
            verdict(&reports, "l-stood"),
            MemoryOutcome::Hurt,
            "a standing directive was obeyed, so a failure is its blame in attempt mode"
        );
        assert_eq!(
            verdict(&reports, "l-refused"),
            MemoryOutcome::Unused,
            "a refused directive was never obeyed, so a failure is not its blame"
        );
        assert_ne!(
            verdict(&reports, "l-refused"),
            MemoryOutcome::Hurt,
            "a lesson that was merely recalled must not take blame"
        );
    }

    /// **The AVOID-guard question, pinned as the specified literal behaviour.**
    ///
    /// In attempt mode an honoured `AVOID` (a removal) is an obeyed act, so a progressing attempt
    /// credits it `helped`. That is exactly what choice mode forbids, because crediting honoured
    /// AVOIDs on successes once let them dominate the lesson set and collapsed the local recovery
    /// score from 58/120 to 14/120 (see the module docs).
    ///
    /// This test exists so the consequence is visible and cannot be changed quietly in either
    /// direction: if attempt mode must keep the guard, this test flips to
    /// `Unused` — a one-line, deliberate edit rather than an accident.
    #[test]
    fn attempt_mode_credits_an_obeyed_avoid_on_success_as_specified() {
        let resolution = ChoiceResolution {
            lessons: vec![obeyed("l-avoid", DirectiveEffect::Removed, Some("X"))],
            pick: Some("Y".into()),
            picked_by: PickedBy::CodeLastRemaining,
            progressed: true,
        };
        assert_eq!(
            verdict(&attempt_mode(&resolution), "l-avoid"),
            MemoryOutcome::Helped,
            "attempt mode as specified credits an obeyed AVOID on success — the open guard question"
        );
    }

    /// Attempt mode never consults the pick: a choice that took no option still credits what was
    /// obeyed, because the ATTEMPT progressed or failed regardless of how this one choice resolved.
    ///
    /// This is a real behavioural difference from choice mode, which makes such a choice blame
    /// nobody (see `a_choice_that_took_no_option_blames_nobody`).
    #[test]
    fn attempt_mode_does_not_depend_on_the_pick() {
        let resolution = ChoiceResolution {
            lessons: vec![obeyed("l-preferred", DirectiveEffect::Preferred, Some("B"))],
            pick: None,
            picked_by: PickedBy::DecisionCall,
            progressed: true,
        };
        assert_eq!(
            verdict(&attempt_mode(&resolution), "l-preferred"),
            MemoryOutcome::Helped,
            "attempt mode makes no claim about the pick, so an abstention does not void the credit"
        );
    }

    // --- choice mode: the merged decisive-only rule, unchanged ------------------------------------

    /// **The requirement's test (#695).** A failed attempt obeyed TWO lessons; only the decisive one
    /// is blamed, and the other is `unused`.
    ///
    /// The shape that was measured wrong: `l-decisive` said PREFER B and B is what the attempt did,
    /// so it led to the failure; `l-other` said PREFER C, which was not taken. Under an
    /// attempt-level rule BOTH get `hurt` — which is what attempt mode does, and why choice mode is
    /// kept as a separate, selectable rule.
    ///
    /// The second half is the assertion that keeps this from passing vacuously: the decisive lesson
    /// must NOT also appear as `unused` (a "blame nobody" implementation would pass the first half
    /// alone), and the non-decisive one must NOT be `hurt`.
    #[test]
    fn a_failed_attempt_hurts_only_the_lesson_that_chose_the_path_and_leaves_the_rest_unused() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-decisive", DirectiveEffect::Preferred, Some("B")),
                obeyed("l-other", DirectiveEffect::Preferred, Some("C")),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        let reports = choice_mode(&resolution);

        assert_eq!(
            reports.len(),
            2,
            "every recalled memory is reported, decided or not"
        );
        // The decisive lesson takes the blame...
        assert_eq!(
            verdict(&reports, "l-decisive"),
            MemoryOutcome::Hurt,
            "the lesson whose PREFER led to the failed path is the one credited `hurt`"
        );
        // ...and is not ALSO reported unused.
        assert_ne!(
            verdict(&reports, "l-decisive"),
            MemoryOutcome::Unused,
            "the decisive lesson must not fall through to `unused`"
        );
        // The lesson that was merely obeyed is not blamed for someone else's advice.
        assert_eq!(
            verdict(&reports, "l-other"),
            MemoryOutcome::Unused,
            "a recalled lesson that did not choose the path is `unused`, never `hurt`"
        );
        assert_ne!(
            verdict(&reports, "l-other"),
            MemoryOutcome::Hurt,
            "obeying a lesson is not the same as being led by it"
        );
    }

    /// The other half of the rule: an attempt that PROGRESSED credits the decisive lesson `helped`,
    /// and still leaves every other recalled lesson `unused` rather than sharing the credit.
    #[test]
    fn progress_credits_only_the_lesson_that_chose_the_path() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-decisive", DirectiveEffect::Preferred, Some("B")),
                obeyed("l-other", DirectiveEffect::Preferred, Some("C")),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: true,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(verdict(&reports, "l-decisive"), MemoryOutcome::Helped);
        assert_eq!(verdict(&reports, "l-other"), MemoryOutcome::Unused);
    }

    /// **The defect this rule fixes (#695).** An honoured `AVOID` removed X, a `PREFER` picked Y,
    /// and Y worked. Only the `PREFER` PICKED, so only the `PREFER` is `helped`; the `AVOID` is
    /// `unused`.
    ///
    /// The shape that was measured wrong: the removal left code the last remaining option, so the
    /// removal was "decisive", and `progressed` then credited it `helped` for a success it never
    /// picked. AVOIDs collected `helped` that way until they dominated the lesson set — in the local
    /// recovery harness the score fell from 58/120 to 14/120.
    ///
    /// The assertions are deliberately discriminating: the `AVOID` is `unused` AND `assert_ne!` to
    /// `helped`, so an implementation that merely stops blaming cannot pass vacuously; and the
    /// `PREFER` must be `helped`, not merely "not hurt".
    ///
    /// Note this is the exact opposite of
    /// `attempt_mode_credits_an_obeyed_avoid_on_success_as_specified`: the guard lives in choice
    /// mode only, and that pair is the open question recorded in the module docs.
    #[test]
    fn a_success_credits_only_the_prefer_that_picked_and_never_the_avoid_that_removed() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-avoid", DirectiveEffect::Removed, Some("X")),
                obeyed("l-prefer", DirectiveEffect::Preferred, Some("Y")),
            ],
            pick: Some("Y".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: true,
        };
        let reports = choice_mode(&resolution);

        // The PREFER picked Y and Y worked: it alone is credited.
        assert_eq!(
            verdict(&reports, "l-prefer"),
            MemoryOutcome::Helped,
            "the PREFER that picked the option that worked is the one credited `helped`"
        );
        assert_ne!(
            verdict(&reports, "l-prefer"),
            MemoryOutcome::Hurt,
            "a success must never be reported as `hurt` for the lesson that picked it"
        );
        // The AVOID only removed a sibling: a removal is NOT credit-capable.
        assert_eq!(
            verdict(&reports, "l-avoid"),
            MemoryOutcome::Unused,
            "an honoured AVOID did not pick the option, so a success is not its credit"
        );
        assert_ne!(
            verdict(&reports, "l-avoid"),
            MemoryOutcome::Helped,
            "a removal shaped the table but never picked: it must never earn `helped`"
        );
    }

    /// **The regression guard for the measured defect (#695).** This is the shape the old code got
    /// wrong: an honoured `AVOID` removed a sibling, code was left the last remaining option, and
    /// the attempt then PROGRESSED. The old `decisive_lesson` treated the removal as decisive here
    /// and handed it `helped` — a success the removal did not pick. AVOIDs accumulated `helped` that
    /// way, the ranking promoted them, and in the local recovery harness the score fell from 58/120
    /// to 14/120.
    ///
    /// The assertion is the minimal one that dies on the old code: on a SUCCESS, a removal is
    /// `unused`, never `helped`. Flip `progressed` to `false` and the same removal IS blamed — see
    /// `a_removal_decides_the_choice_when_code_took_the_last_remaining_option`, which must keep
    /// passing. That pair is the whole asymmetry of choice mode: blame-capable, not credit-capable.
    #[test]
    fn a_success_never_credits_the_removal_that_left_code_the_last_remaining_option() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-avoid", DirectiveEffect::Removed, Some("X")),
                obeyed("l-silent", DirectiveEffect::Silent, None),
            ],
            pick: Some("Y".into()),
            picked_by: PickedBy::CodeLastRemaining,
            progressed: true,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(
            verdict(&reports, "l-avoid"),
            MemoryOutcome::Unused,
            "the removal did not pick the option that worked, so it earns no credit"
        );
        assert_ne!(
            verdict(&reports, "l-avoid"),
            MemoryOutcome::Helped,
            "a removal is blame-capable but never credit-capable — this is the measured defect"
        );
        assert_eq!(verdict(&reports, "l-silent"), MemoryOutcome::Unused);
    }

    /// The mirror on failure: the same shape with `progressed: false` blames the `PREFER` that
    /// picked Y, and leaves the `AVOID` `unused` — it did not pick Y, so it did not cause this
    /// failure either. (A removal CAN be blamed, but only when it decided the pick itself; see
    /// `a_removal_decides_the_choice_when_code_took_the_last_remaining_option`.)
    #[test]
    fn a_failure_blames_the_prefer_that_picked_and_not_the_avoid_that_removed() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-avoid", DirectiveEffect::Removed, Some("X")),
                obeyed("l-prefer", DirectiveEffect::Preferred, Some("Y")),
            ],
            pick: Some("Y".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(
            verdict(&reports, "l-prefer"),
            MemoryOutcome::Hurt,
            "the PREFER that picked the failing option takes the blame"
        );
        assert_eq!(
            verdict(&reports, "l-avoid"),
            MemoryOutcome::Unused,
            "the AVOID did not pick Y, so it did not lead to this failure"
        );
    }

    /// A `PREFER` that named an option the attempt did NOT take led nowhere: it can be neither
    /// blamed nor credited, so its lesson is `unused` even on a failed attempt.
    #[test]
    fn a_prefer_for_an_option_nobody_took_is_never_hurt() {
        let resolution = ChoiceResolution {
            lessons: vec![obeyed("l-elsewhere", DirectiveEffect::Preferred, Some("C"))],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        assert_eq!(
            verdict(&choice_mode(&resolution), "l-elsewhere"),
            MemoryOutcome::Unused,
            "a directive for an untaken option did not cause the failure"
        );
    }

    /// The removal path: when code takes the LAST REMAINING option (§7.4.4) the pick is explained by
    /// a removal, so the removing lesson is the decisive one — a failure is its blame.
    #[test]
    fn a_removal_decides_the_choice_when_code_took_the_last_remaining_option() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-remover", DirectiveEffect::Removed, Some("A")),
                obeyed("l-silent", DirectiveEffect::Silent, None),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::CodeLastRemaining,
            progressed: false,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(verdict(&reports, "l-remover"), MemoryOutcome::Hurt);
        assert_eq!(verdict(&reports, "l-silent"), MemoryOutcome::Unused);
    }

    /// A removal that did NOT produce the last remainder is not proof of the cause: a decision call
    /// chose among several survivors, so the blame belongs to the directive that argued for the
    /// pick — not to every lesson that narrowed the table.
    #[test]
    fn a_removal_does_not_take_the_blame_when_a_decision_call_chose_among_survivors() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-remover", DirectiveEffect::Removed, Some("A")),
                obeyed("l-silent", DirectiveEffect::Silent, None),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(
            verdict(&reports, "l-remover"),
            MemoryOutcome::Unused,
            "removing a sibling the attempt did not take is not what chose the path"
        );
    }

    /// Two lessons remove different siblings and code is left with one survivor: no single directive
    /// decided the path, so the attribution is ambiguous and **nobody** is blamed. Guessing one
    /// would reproduce the very defect this rule removes.
    #[test]
    fn an_ambiguous_removal_blames_nobody_rather_than_guessing() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-a", DirectiveEffect::Removed, Some("A")),
                obeyed("l-b", DirectiveEffect::Removed, Some("C")),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::CodeLastRemaining,
            progressed: false,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(verdict(&reports, "l-a"), MemoryOutcome::Unused);
        assert_eq!(verdict(&reports, "l-b"), MemoryOutcome::Unused);
    }

    /// Nothing was taken, so nothing was caused: every recalled memory is `unused` and no lesson is
    /// billed for a choice that was never acted on (an abstention, or a failed run before the pick).
    #[test]
    fn a_choice_that_took_no_option_blames_nobody() {
        let resolution = ChoiceResolution {
            lessons: vec![obeyed("l-decisive", DirectiveEffect::Preferred, Some("B"))],
            pick: None,
            picked_by: PickedBy::DecisionCall,
            progressed: false,
        };
        assert_eq!(
            verdict(&choice_mode(&resolution), "l-decisive"),
            MemoryOutcome::Unused
        );
    }

    /// The distinction the old `pick_from_last_remaining` bool could not express. Code took the
    /// option because it PROVED the acceptance surface (§7.4.1) — not because a `PREFER` argued for
    /// it. The `PREFER` names the option that was taken, yet it did not cause the pick, so a failure
    /// is not its blame. Conflating this with the removal path would bill a directive for code's own
    /// proof.
    #[test]
    fn a_code_proved_completion_credits_no_lesson_even_when_a_prefer_named_that_option() {
        let resolution = ChoiceResolution {
            lessons: vec![
                obeyed("l-named-it", DirectiveEffect::Preferred, Some("B")),
                obeyed("l-silent", DirectiveEffect::Silent, None),
            ],
            pick: Some("B".into()),
            picked_by: PickedBy::CodeCompleted,
            progressed: false,
        };
        let reports = choice_mode(&resolution);
        assert_eq!(
            verdict(&reports, "l-named-it"),
            MemoryOutcome::Unused,
            "code proved the completion; the PREFER did not decide it"
        );
        assert_eq!(verdict(&reports, "l-silent"), MemoryOutcome::Unused);
    }

    /// A domain that arms no decision call falls back to its declared default: no lesson chose the
    /// path, so no lesson is blamed. The removal cannot be credited either, because code never took
    /// the removals' survivor.
    #[test]
    fn a_domain_default_pick_credits_no_lesson() {
        let resolution = ChoiceResolution {
            lessons: vec![obeyed("l-remover", DirectiveEffect::Removed, Some("A"))],
            pick: Some("B".into()),
            picked_by: PickedBy::DomainDefault,
            progressed: false,
        };
        assert_eq!(
            verdict(&choice_mode(&resolution), "l-remover"),
            MemoryOutcome::Unused
        );
    }
}
