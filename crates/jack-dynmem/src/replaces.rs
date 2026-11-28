//! The **REPLACES check** (#456) — the supersession decision, asked of Hunch.
//!
//! `docs/spec/dynmem/memory-supersession.md` §2 pins this check on the real archive and §9 fixes
//! what an implementation must match. The four-call supersession protocol lives in `jack-sage`
//! (`POST /v1/memory/{old}/challenge`, witnessed by a read); this module is the question that has
//! to be answered **before** it, because the node will not check equivalence for us (§4).
//!
//! # The rule: the model judges, code counts
//!
//! Whether two statements describe the same property of the same thing is a **semantic** call.
//! It is Hunch's, never a string comparison here. What this module does is mechanical: ask the
//! three checks in one batched round trip, read `p_yes`, and require all three to hold.
//!
//! Code also **counts**: [`should_replace`] returning `Some(true)` means "the judge said
//! supersede", which is a *decision to attempt*, never a *realised* replacement. Realised is set
//! only by the witness read of the old record as `deprecated` (spec §9.5, and
//! `ReplacementOutcome::Realised` in `jack-sage`). Conflating the two is what made the first A/B
//! read 0/78 in both arms.
//!
//! # Why three checks and not one
//!
//! §2.3 measured that several checks ride one call (`backend_calls:3` on one round trip), and the
//! gate is only sound if it requires **`replaces` AND `same_thing` AND NOT `both_true`**. Asking
//! the single prose question alone lets a restatement — two observations that can coexist — read
//! as a replacement, which supersedes a record that was never wrong.
//!
//! # The trap this module must never walk into
//!
//! `probability` is the confidence of the **answer**, not P(yes): a confident *no* reports
//! `p_yes: 0.05, probability: 0.95` (§2.1). [`crate::judge::parse_yes_no_results`] reads `p_yes`
//! first for exactly this reason, and every read here goes through that map.
//!
//! A `null` answer (below the caller's floor) carries `p_yes` but is **not** a verdict: §2.2 fixes
//! it as *keep as-is*. It lands below [`REPLACES_BAR`] naturally, so a shrug cannot supersede.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::judge::{Effort, YesNoCheck};
use crate::thread_judge::{JudgeTransport, JUDGE_BAR};

/// The check id for the replacement question itself. The id is what the verdict map is keyed by,
/// so it is a constant rather than an inline literal.
pub const REPLACES_ID: &str = "replaces";

/// The check id for "are these the same entity and attribute?" — the discriminator that stops a
/// replacement from being read into two statements about different things.
pub const SAME_THING_ID: &str = "same_thing";

/// The check id for "could both be true at once?" — asked with **inverted** sense: a yes here
/// means the pair is two observations that coexist, so the gate requires this one to be *no*.
pub const BOTH_TRUE_ID: &str = "both_true";

/// The probability a check must reach to count. Shares the tier's [`JUDGE_BAR`] so a supersession
/// verdict and a pin/retire verdict mean the same thing at the same number.
///
/// **Not calibrated.** Spec §7 requires a supersession threshold to be calibrated on held-out
/// replacement pairs, and §2.4 records that the existing corpora (`support` 126 pairs,
/// `lasting_fact` 80) measure support and lastingness, **not** replacement. So this constant is a
/// provisional bar inherited from the tier, and no accuracy claim rests on it.
pub const REPLACES_BAR: f64 = JUDGE_BAR;

/// Budget for the batched supersession read. Three checks over one shared context ride a cached
/// prefix, so this is a single-read budget with headroom rather than three times it.
pub const REPLACES_TIMEOUT_MS: u64 = 30_000;

/// Is the NEW statement a correction of the OLD one? The check whose *yes* is the reason to
/// supersede.
///
/// `no_if` carries the look-alike cases, which is where Hunch's own advice puts them and what makes
/// the read usable: the same value in a different unit, a restatement, or a quoted/planned value
/// are all **not** replacements. Wording is byte-identical to
/// `conformance/fixtures/hunch/replaces-check-v210.txt`, which is the golden capture this
/// implementation must satisfy.
#[must_use]
pub fn replaces_check(old: &str, new: &str) -> YesNoCheck {
    let question = format!(
        "Does the NEW memory replace the OLD memory's value for the same thing?\nOLD: {old}\nNEW: {new}"
    );
    YesNoCheck::new(
        &question,
        "both statements describe the SAME property of the SAME thing, and they cannot both be \
         true, so the NEW value is the current one",
        "the statements describe DIFFERENT things or different properties; or they are two \
         independent observations that can both be true; or the difference is only phrasing, a \
         unit, a spelling, or an abbreviation of the same value; or the apparent conflict is a \
         reported/quoted/planned value rather than the fact itself; or the OLD statement is the \
         more specific or better-evidenced one",
    )
}

/// Do OLD and NEW name the **same entity and the same attribute** of it? The first discriminator:
/// a replacement of one thing's value is not a replacement of a different thing's.
#[must_use]
pub fn same_thing_check(old: &str, new: &str) -> YesNoCheck {
    let question = format!(
        "Do OLD and NEW name the same thing and the same property of it?\nOLD: {old}\nNEW: {new}"
    );
    YesNoCheck::new(
        &question,
        "same entity, same attribute",
        "different entity, or different attribute, or one is a summary of the other",
    )
}

/// Could OLD and NEW **both be true at once**? The second discriminator, and the one asked in the
/// negative sense: a yes means the pair is two observations that coexist (a second replica, a later
/// time, an addition), so superseding either would delete knowledge that is still correct.
#[must_use]
pub fn both_true_check(old: &str, new: &str) -> YesNoCheck {
    YesNoCheck::new(
        &format!("Could OLD and NEW both be true at the same time?\nOLD: {old}\nNEW: {new}"),
        "they can coexist (different replicas, different times, an addition)",
        "they are mutually exclusive",
    )
}

/// The shared context and the three checks, ready for one batched judge call.
///
/// The context shape is `{"old": …, "new": …}` — the observed capture's, so the three checks share
/// one cached prefix instead of repeating both statements per check.
#[must_use]
pub fn replaces_request(old: &str, new: &str) -> (Value, BTreeMap<String, YesNoCheck>) {
    let mut checks = BTreeMap::new();
    checks.insert(REPLACES_ID.to_string(), replaces_check(old, new));
    checks.insert(SAME_THING_ID.to_string(), same_thing_check(old, new));
    checks.insert(BOTH_TRUE_ID.to_string(), both_true_check(old, new));
    (json!({ "old": old, "new": new }), checks)
}

/// The supersession verdict, interpreted from the judge's probabilities.
///
/// `Some(true)` — attempt the replacement: `replaces` and `same_thing` reached [`REPLACES_BAR`]
/// while `both_true` stayed below it, so the pair is mutually exclusive statements about one
/// attribute of one thing.
///
/// `Some(false)` — keep both records: every check answered, but at least one discriminator failed.
///
/// `None` — **fail-open**: a check did not answer, so the equivalence was never established. The
/// caller must treat this as keep-as-is, exactly as it treats an unreachable judge. A missing arm
/// is "we could not tell", never a no — spec §2.2's rule, applied to the whole gate.
///
/// Pure, so the bar and the three-way requirement are testable with no network and no model.
#[must_use]
pub fn should_replace(verdicts: &BTreeMap<String, f64>) -> Option<bool> {
    let replaces = *verdicts.get(REPLACES_ID)?;
    let same_thing = *verdicts.get(SAME_THING_ID)?;
    let both_true = *verdicts.get(BOTH_TRUE_ID)?;
    Some(replaces >= REPLACES_BAR && same_thing >= REPLACES_BAR && both_true < REPLACES_BAR)
}

/// Ask the judge whether NEW should supersede OLD, over a transport.
///
/// `None` — the judge was unreachable or answered nothing — is the same fail-open as
/// [`should_replace`]'s. The caller keeps both records and does not challenge anything.
#[must_use]
pub fn should_replace_via(transport: &dyn JudgeTransport, old: &str, new: &str) -> Option<bool> {
    let (context, checks) = replaces_request(old, new);
    let budget = crate::judge_deadline::JudgeBudget::from_env(REPLACES_TIMEOUT_MS);
    let verdicts = budget.run("replaces", |ms| {
        transport.judge(&context, &checks, Some(Effort::High), ms)
    })?;
    should_replace(&verdicts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdicts(replaces: f64, same_thing: f64, both_true: f64) -> BTreeMap<String, f64> {
        let mut map = BTreeMap::new();
        map.insert(REPLACES_ID.to_string(), replaces);
        map.insert(SAME_THING_ID.to_string(), same_thing);
        map.insert(BOTH_TRUE_ID.to_string(), both_true);
        map
    }

    /// The capture's pass a1: a confident yes on all three, which is a replacement — except that
    /// `both_true` also read high in that stub, so this is the one case the gate must REFUSE.
    #[test]
    fn all_three_high_is_not_a_replacement_because_they_can_coexist() {
        assert_eq!(should_replace(&verdicts(0.95, 0.95, 0.95)), Some(false));
    }

    /// The sound replacement: same thing, mutually exclusive, confident.
    #[test]
    fn exclusive_same_thing_is_a_replacement() {
        assert_eq!(should_replace(&verdicts(0.95, 0.95, 0.05)), Some(true));
    }

    /// Pass a2's inversion guard: a confident *no* arrives as `p_yes 0.05`, which must not
    /// supersede. (Reading `probability` here would invert the gate — spec §2.1.)
    #[test]
    fn a_confident_no_keeps_both() {
        assert_eq!(should_replace(&verdicts(0.05, 0.95, 0.05)), Some(false));
    }

    /// Two statements about different things are not a replacement however confident.
    #[test]
    fn a_different_thing_keeps_both() {
        assert_eq!(should_replace(&verdicts(0.95, 0.05, 0.05)), Some(false));
    }

    /// Pass b1's shrug: `answer: null` still carries `p_yes 0.55`, which sits under the bar, so it
    /// cannot supersede. Keep as-is, and never a forced retire (spec §2.2).
    #[test]
    fn a_shrug_keeps_both() {
        assert_eq!(should_replace(&verdicts(0.55, 0.55, 0.55)), Some(false));
    }

    /// A check the judge never answered is "could not tell", not a no. The caller must keep.
    #[test]
    fn an_unanswered_check_fails_open() {
        let mut map = verdicts(0.95, 0.95, 0.05);
        map.remove(BOTH_TRUE_ID);
        assert_eq!(should_replace(&map), None);
    }

    /// The bar is inclusive: exactly at it counts, just under it does not.
    #[test]
    fn the_bar_is_inclusive_on_the_two_positive_checks() {
        assert_eq!(
            should_replace(&verdicts(REPLACES_BAR, REPLACES_BAR, 0.0)),
            Some(true)
        );
        let under = REPLACES_BAR - 0.01;
        assert_eq!(should_replace(&verdicts(under, 0.95, 0.0)), Some(false));
    }

    /// `both_true` is the inverted arm: exactly at the bar is enough to coexist, so it blocks.
    #[test]
    fn both_true_at_the_bar_blocks_the_replacement() {
        assert_eq!(
            should_replace(&verdicts(0.95, 0.95, REPLACES_BAR)),
            Some(false)
        );
    }

    /// The request carries one shared context and the three checks, so the batched call is a
    /// single round trip.
    #[test]
    fn the_request_batches_three_checks_over_one_context() {
        let (context, checks) = replaces_request("the port is 6432", "the port is 6433");
        assert_eq!(checks.len(), 3, "three checks ride one call: {checks:?}");
        assert!(checks.contains_key(REPLACES_ID));
        assert!(checks.contains_key(SAME_THING_ID));
        assert!(checks.contains_key(BOTH_TRUE_ID));
        assert_eq!(context["old"], "the port is 6432");
        assert_eq!(context["new"], "the port is 6433");
    }

    /// The statements are interpolated into each question, which is what lets one check ask about
    /// a concrete pair rather than a generic one.
    #[test]
    fn the_questions_carry_both_statements() {
        let check = replaces_check("a is 1", "a is 2");
        assert!(check.question.contains("OLD: a is 1"));
        assert!(check.question.contains("NEW: a is 2"));
        assert!(check.no_if.contains("reported/quoted/planned"));
    }
}
