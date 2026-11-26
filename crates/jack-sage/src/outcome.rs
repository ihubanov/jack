//! Recall **outcome feedback** (#695): report `helped` / `hurt` / `unused` for a memory that was
//! recalled into a choice, **about that choice** — not about the attempt as a whole. The verdict for
//! each memory is chosen once, by [`attribute`], and this module is the only place in the tree that
//! decides it.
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
//! ## Credit the CHOICE, not the attempt (#695)
//!
//! A report is about **one memory and the result of the choice it was recalled into**. The first
//! version of this module got the granularity wrong: it reported an attempt-level verdict for every
//! recalled memory, so a failed attempt charged `hurt` to every lesson it had followed. That was
//! measured to demote **correct** lessons, because a lesson that was merely obeyed got billed for an
//! attempt that someone else's advice ruined.
//!
//! The rule this module implements ([`attribute`]):
//!
//! * `hurt` goes **only** to the lesson whose directive removed or picked the option the attempt
//!   actually took, when the attempt failed;
//! * `helped` goes **only** to the lesson whose directive **picked** that option — a followed
//!   `PREFER` naming the option a decision call chose — when the attempt progressed;
//! * **every** other recalled lesson is [`MemoryOutcome::Unused`] — never `hurt`.
//!
//! The two directions are deliberately **asymmetric**: a removal is *blame-capable* but **not
//! credit-capable**. A removal can explain a failure — when code is left the last remaining option
//! (§7.4.4) the removals did determine the table — but a success on that survivor is not the
//! removal's doing, so it earns no credit. Getting this wrong let every honoured `AVOID` collect
//! `helped` on successes it never picked; the node's ranking then promoted the AVOIDs, the lesson
//! set degenerated into DON'Ts, and in the local recovery harness the score collapsed from 58 to 14
//! of 120. An honoured `AVOID` may therefore earn `hurt`, and **never** `helped`.
//!
//! A failed attempt may have obeyed two lessons; exactly the decisive one is blamed. The decisive
//! lesson is derived from what the harness already records at resolution time — which lessons were
//! matched, what each directive did, which option was taken and by which rule — plus whether the
//! attempt progressed, and from nothing else. See [`attribute`] for the precedence, and for the
//! **ambiguous** case, which blames nobody rather than guessing.
//!
//! The attribution lives here even though the choice record lives in `jack-graph`: this crate does
//! not depend on `jack-graph` (the dependency runs `jack-core` → both), so the act is classified by
//! the caller and handed in as [`ObeyedLesson`]. What stays here is the part that was measured
//! wrong — what each act is WORTH — which is exactly the policy this module owns.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Jack's switch for the node's recall **outcome ranking** (#695), **default OFF**.
///
/// Defined HERE rather than in `jack-cli` because BOTH crates need it: `jack-cli` carries it to the
/// node at spawn, and this crate decides whether to send reports. One constant, imported by both,
/// so the switch a run reports can never be a different switch from the one the node was given.
pub const OUTCOME_RANKING_ENV: &str = "JACK_SAGE_OUTCOME_RANKING";

/// The outcome-ranking switch as a pure function of an env value, split out so it is testable
/// without mutating the process environment.
///
/// The accepted spellings are deliberately the SAME SET the node accepts — `1`/`true`/`on`/`yes`,
/// any case, trimmed (`outcomeRankingEnabled` in the pinned source). An operator who reads the
/// node's own docs may write `SAGE_RECALL_OUTCOME_RANKING=on`, and a Jack switch that silently read
/// that as OFF would be the silent-misconfiguration shape this codebase rejects.
#[must_use]
pub fn outcome_ranking_enabled_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

/// Whether outcome feedback (and the ranking it feeds) is enabled in THIS process.
#[must_use]
pub fn outcome_ranking_enabled() -> bool {
    outcome_ranking_enabled_from(std::env::var(OUTCOME_RANKING_ENV).ok().as_deref())
}

/// The node's minimum interval between two reports for the same memory by the same agent
/// (`outcomeMinInterval`). A report inside it is a `429`, so Jack never sends one.
pub const MIN_REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// The node's per-agent aggregation cap, **per outcome kind** (`outcomePerAgentCap`).
///
/// Reaching it locally means a further report of the SAME kind cannot change the aggregate, so it
/// is not sent. It is not a reason to stop reporting another kind for the same memory.
pub const PER_AGENT_OUTCOME_CAP: u32 = 5;

/// What Jack learned about one recalled memory, **for the choice it was recalled into** — not for
/// the attempt as a whole (#695).
///
/// The node's own vocabulary. `Unused` is a real signal, not an absence: a memory that was recalled
/// and demonstrably did not decide the path taken is what teaches the ranking to stop surfacing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryOutcome {
    /// This memory's directive **picked** the option taken — a followed `PREFER` the decision call
    /// chose — and that choice led on to progress.
    ///
    /// Deliberately narrower than [`Self::Hurt`]: a removal is blame-capable but NOT credit-capable.
    /// A success on the removals' survivor was not the removal's doing, so an honoured `AVOID` never
    /// earns `helped`; crediting it made the lesson set degenerate into DON'Ts (#695).
    Helped,
    /// This memory's directive decided the option taken, and that choice led to the failure.
    ///
    /// Only ever the DECISIVE directive (§7.4: it removed from, or picked, the option taken). A
    /// lesson that was merely obeyed is [`Self::Unused`] — blaming it is what demoted correct
    /// lessons and is the defect this rule removes.
    Hurt,
    /// The memory was recalled but did not decide the path taken: it was obeyed without being
    /// decisive, it stood without changing the table, or its directive was refused.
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
    Removed,
    /// The lesson's checked `PREFER` stood and named some option (§7.4.1). Whether it named the
    /// option the attempt actually took is decided in [`attribute`], against the pick — a `PREFER`
    /// for an option nobody took did not lead anywhere.
    Preferred,
    /// A directive stood but changed nothing on the path taken — a `PREFER` for an option that was
    /// not taken, or an `AVOID` that was spared (a PART is ranked later, never removed; the last
    /// option is never removed, §4/§7.4.2).
    Stood,
    /// No directive was issued, or the check refused it, with its check (§7.3). Recalled, and
    /// nothing more — this is the case the attempt-level model used to blame for free.
    Silent,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceResolution {
    /// Every lesson the matcher recalled for this choice (the record's `matched`), with what its
    /// directive did. Recalled-but-silent lessons belong here with [`DirectiveEffect::Silent`]:
    /// they were recalled, so they must be reported — and they must be reported `unused`.
    pub lessons: Vec<ObeyedLesson>,
    /// The option the attempt actually took, or `None` when nothing was taken (an abstention, or a
    /// choice that failed before acting). `None` makes every lesson `unused`, because nothing was
    /// caused.
    pub pick: Option<String>,
    /// Who picked it — the one fact that decides whether a lesson can be the cause of the choice.
    pub picked_by: PickedBy,
    /// Whether the attempt made progress after this choice. `true` earns `helped` — but only for a
    /// lesson that PICKED the option; `false` earns `hurt`, which a deciding removal may also take.
    pub progressed: bool,
}

/// Which way a verdict points, and therefore which acts of a lesson can carry it (#695).
///
/// The two directions are NOT symmetric, and that asymmetry is the whole point of this type:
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// The attempt progressed: only a `PREFER` that picked the option can be credited.
    Credit,
    /// The attempt failed: a picker or a deciding removal can be blamed.
    Blame,
}

/// Who determined the option taken, given the acts the harness recorded, **for `direction`**.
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

/// Credit the **choice**, not the attempt (#695): one verdict per recalled memory.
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
///
/// The result is a [`Report`] per recalled memory, in the resolution's order and with one entry per
/// memory. It is not filtered by the [`OutcomeLedger`]: that is what `admit` is for, and keeping the
/// verdict separate from the budget is what lets both halves be tested on their own.
#[must_use]
pub fn attribute(resolution: &ChoiceResolution) -> Vec<Report> {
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
    fn the_switch_is_default_off_and_reads_the_house_spellings() {
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("false"),
            Some("no"),
        ] {
            assert!(
                !outcome_ranking_enabled_from(off),
                "{off:?} must not enable the arm"
            );
        }
        for on in ["1", "true", "TRUE", "yes", "on", " ON ", "Yes"] {
            assert!(
                outcome_ranking_enabled_from(Some(on)),
                "{on:?} must enable the arm"
            );
        }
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

    // --- #695: the attribution credits the CHOICE, not the attempt ------------------------------

    /// A lesson recalled at the choice: its id, what its directive did, and the option it named.
    fn obeyed(id: &str, effect: DirectiveEffect, names: Option<&str>) -> ObeyedLesson {
        ObeyedLesson {
            memory_id: id.to_string(),
            effect,
            names: names.map(Into::into),
        }
    }

    /// The verdict `attribute` gave one memory, or a failure naming the memory so a missing entry
    /// can never read as "correctly unused".
    fn verdict(reports: &[Report], id: &str) -> MemoryOutcome {
        reports
            .iter()
            .find(|r| r.memory_id == id)
            .unwrap_or_else(|| panic!("no report for {id}: every recalled memory must be reported"))
            .outcome
    }

    /// **The requirement's test (#695).** A failed attempt obeyed TWO lessons; only the decisive one
    /// is blamed, and the other is `unused`.
    ///
    /// The shape that was measured wrong: `l-decisive` said PREFER B and B is what the attempt did,
    /// so it led to the failure; `l-other` said PREFER C, which was not taken. Under the old
    /// attempt-level model BOTH got `hurt`, which demoted a lesson that had done nothing wrong.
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
        let reports = attribute(&resolution);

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
        let reports = attribute(&resolution);
        assert_eq!(verdict(&reports, "l-decisive"), MemoryOutcome::Helped);
        assert_eq!(verdict(&reports, "l-other"), MemoryOutcome::Unused);
    }

    /// **The defect this requirement fixes (#695).** An honoured `AVOID` removed X, a `PREFER`
    /// picked Y, and Y worked. Only the `PREFER` PICKED, so only the `PREFER` is `helped`; the
    /// `AVOID` is `unused`.
    ///
    /// The shape that was measured wrong: the removal left code the last remaining option, so the
    /// removal was "decisive", and `progressed` then credited it `helped` for a success it never
    /// picked. AVOIDs collected `helped` that way until they dominated the lesson set — on
    /// in the local recovery harness the score fell from 58/120 to 14/120.
    ///
    /// The assertions are deliberately discriminating: the `AVOID` is `unused` AND `assert_ne!` to
    /// `helped`, so an implementation that merely stops blaming cannot pass vacuously; and the
    /// `PREFER` must be `helped`, not merely "not hurt".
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
        let reports = attribute(&resolution);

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
    /// wrong: an honoured `AVOID` removed a sibling, code was left the last remaining option, and the
    /// attempt then PROGRESSED. The old `decisive_lesson` treated the removal as decisive here and
    /// `attribute` handed it `helped` — a success the removal did not pick. AVOIDs accumulated
    /// `helped` that way, the ranking promoted them, and in the local recovery harness the score fell
    /// from 58/120 to 14/120.
    ///
    /// The assertion is the minimal one that dies on the old code: on a SUCCESS, a removal is
    /// `unused`, never `helped`. Flip `progressed` to `false` and the same removal IS blamed — see
    /// `a_removal_decides_the_choice_when_code_took_the_last_remaining_option`, which must keep
    /// passing. That pair is the whole asymmetry: blame-capable, not credit-capable.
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
        let reports = attribute(&resolution);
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
        let reports = attribute(&resolution);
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
            verdict(&attribute(&resolution), "l-elsewhere"),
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
        let reports = attribute(&resolution);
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
        let reports = attribute(&resolution);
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
        let reports = attribute(&resolution);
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
            verdict(&attribute(&resolution), "l-decisive"),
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
        let reports = attribute(&resolution);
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
            verdict(&attribute(&resolution), "l-remover"),
            MemoryOutcome::Unused
        );
    }
}
