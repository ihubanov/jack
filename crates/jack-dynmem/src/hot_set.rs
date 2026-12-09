//! #699 stage 2 — the **memory hot set**: a turn-scoped, re-scored slice of what recall already
//! returned, so a *different* cue inside one turn need not pay the slow distinct search again.
//!
//! # What this is, and what it is not
//!
//! Stage 1 (the prefetch) is admissible only for the **same** cue the producer worked on, so it
//! cannot change what the model is told. The hot set is the first stage that **can**: it answers a
//! cue the set was not built for, by re-scoring what recall already bought against the new ask.
//! Stage 2's value is therefore what memory *adds*, not latency (stage 1's own read-out found no
//! speed gain), and it ships behind its own switch — `JACK_MEMORY_HOTSET`, default off.
//!
//! It is **not** a second cache of the transcript store. It holds exactly what recall already
//! returned for an earlier cue in this turn: nothing is fetched here, no embedding is computed here,
//! and the node is never called.
//!
//! # Why it REPLACES rather than appends
//!
//! The memo path cues each item once per turn against the `injected` set in `append_memory_blocks`,
//! cleared at the turn boundary by `reset_mid_turn`. An item the turn has already cued is
//! **suppressed** there. A hot set that merely appended its picks to the memo's history would
//! therefore be filtered to nothing the moment the turn had already said those items. So the hot
//! set's answer is a **replacement for the memo's contents**, and the admission point injects it
//! even for ids the turn has already cued. "It says a different thing about a different cue" is not
//! "it repeats itself".
//!
//! # Freshness: invalidate on a write, do not expire into correctness
//!
//! A TTL is a staleness **bound**, not a freshness mechanism: it cannot see a write, it can only
//! bound how long a write stays invisible. The mechanism is [`crate::write_epoch`] — every write
//! surface this process can see bumps it, and a moved epoch drops the set. The TTL sits underneath
//! as a backstop.
//!
//! What the epoch cannot see is stated rather than papered over: another *lane's* write in a
//! different process, and the node's own auto-voter committing a held row, are invisible here.
//! Seeing those needs a node-side store revision, which this repo cannot ship.
//!
//! # Fail-closed
//!
//! Every doubt resolves to *do not serve the warm set, take the sync path*. A stale hot set that
//! hides a just-written memory is a wrong answer no pass read-out can see, while a cold recall
//! costs one search. There is deliberately no "keep the warm set when something is unclear" arm.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::virtualize::RecalledItem;

/// How long a filled hot set may be served before it is **stale** — the backstop under the write
/// epoch, not the primary mechanism (see the module doc).
///
/// A turn is many requests over the life of one ask, and recall items do not change in seconds
/// unless someone writes. 90 s is longer than a single slow search plus its tool round and shorter
/// than a user pause that would end the turn anyway; it is a bound on *invisible* staleness.
pub const HOT_SET_TTL_MS: u64 = 90_000;

/// The most items a hot set will ever inject. Matches the memo's own cap, so replacing the memo can
/// never make a request *larger* than the set it replaces.
pub const HOT_SET_CAP: usize = 8;

/// The fraction of the **live cue's** tokens an entry must cover to be admitted.
///
/// Coverage-of-the-cue, not similarity of the whole texts: the question is "does this memory address
/// what is being asked now", and a long memory item should not be penalised for being long. 0.3 is
/// one distinctive term in a three-term ask — deliberately permissive, because the set only ever
/// holds items recall already judged relevant, and the cost of a miss is one search.
pub const HOT_COVERAGE_FLOOR: f64 = 0.3;

/// Tokens that carry no subject: excluded before scoring so "the / is / and" cannot make two
/// unrelated asks look related.
const STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "is", "it", "that", "this", "for", "on",
    "with", "as", "be", "are", "was", "were", "i", "you", "we", "my", "your", "our", "what",
    "which", "how", "do", "does", "did", "can", "should", "would", "there", "then", "than", "so",
    "if", "but", "not", "from", "by", "at", "have", "has", "had", "me", "them", "they", "he",
    "she", "his", "her", "its",
];

/// The subject tokens of one text: lowercased word runs, minus stopwords and single characters.
fn subject_tokens(text: &str) -> BTreeSet<String> {
    crate::hybrid::tokenize(text)
        .into_iter()
        .filter(|t| t.chars().count() > 1)
        .filter(|t| !STOPWORDS.contains(&t.as_str()))
        .collect()
}

/// How much of `cue` the `text` covers, in `[0, 1]`.
///
/// `|cue ∩ text| / |cue|` — a long memory item that addresses the whole ask scores 1.0; an item
/// that mentions one of the ask's four terms scores 0.25. A cue with no subject tokens scores 0.0,
/// which can only ever be a miss: "match everything when the ask is empty" is exactly the permissive
/// shape that hides staleness.
#[must_use]
pub fn cue_coverage(cue: &BTreeSet<String>, text: &BTreeSet<String>) -> f64 {
    if cue.is_empty() {
        return 0.0;
    }
    cue.intersection(text).count() as f64 / cue.len() as f64
}

/// Why a hot set did **not** answer. Every variant is a reason the caller falls back to the
/// synchronous recall, and every one is printed in the witness: a miss collapsed to a bare "no
/// items" is the reading that hid the #690 defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotMiss {
    /// Nothing was ever filled — no recall has run this turn.
    Empty,
    /// Filled for a different turn: a hot set never crosses a turn boundary.
    OtherTurn,
    /// Older than [`HOT_SET_TTL_MS`] — the backstop fired.
    Stale,
    /// A write landed since the set was filled.
    Written,
    /// The set is admissible but nothing in it addresses the new cue.
    NoMatch,
}

impl HotMiss {
    /// The stable spelling used by the witness line and the tests.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::OtherTurn => "other-turn",
            Self::Stale => "stale",
            Self::Written => "written",
            Self::NoMatch => "no-match",
        }
    }
}

/// What one hot-set read produced — the admission contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotAdmit {
    /// These items **replace** the memo's contents for this request. They are injected even for ids
    /// the turn has already cued; see the module doc.
    Hit {
        /// The re-scored items, best coverage first, at most [`HOT_SET_CAP`].
        items: Vec<RecalledItem>,
    },
    /// Take the synchronous path. The reason is part of the contract, not decoration.
    Miss(HotMiss),
}

impl HotAdmit {
    /// The items when this was a hit, otherwise empty.
    #[must_use]
    pub fn items(&self) -> &[RecalledItem] {
        match self {
            Self::Hit { items } => items,
            Self::Miss(_) => &[],
        }
    }

    /// `hit` or the miss reason — the `result=` field of the witness.
    #[must_use]
    pub fn result(&self) -> &'static str {
        match self {
            Self::Hit { .. } => "hit",
            Self::Miss(why) => why.as_str(),
        }
    }
}

/// A turn-scoped, re-scored set of memories recall already returned, plus the two facts that say
/// whether it may still be served: the write epoch it was filled at, and when.
#[derive(Debug, Clone)]
pub struct HotSet {
    /// What recall returned, unrendered and in recall's own order.
    entries: Vec<RecalledItem>,
    /// The write epoch observed **when the set was filled**. A different epoch than this one means
    /// somebody wrote, and the set is dropped.
    epoch: u64,
    /// When it was filled — the TTL's base.
    filled_at: Instant,
    /// The turn it belongs to. A hot set never crosses a turn boundary.
    turn: u64,
}

impl HotSet {
    /// Fill a set from what recall just returned, stamped with the turn, the clock and the write
    /// epoch observed at the same moment.
    #[must_use]
    pub fn fill(items: Vec<RecalledItem>, epoch: u64, turn: u64, now: Instant) -> Self {
        Self {
            entries: items,
            epoch,
            filled_at: now,
            turn,
        }
    }

    /// The turn this set was filled for.
    #[must_use]
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// How many items the set holds (before re-scoring).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the set holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the backstop TTL has expired at `now`.
    #[must_use]
    pub fn is_stale(&self, now: Instant, ttl: Duration) -> bool {
        now.saturating_duration_since(self.filled_at) > ttl
    }

    /// Ask the set to answer `cue`.
    ///
    /// The checks run cheapest-first and every failure is a **miss**, never a partial answer:
    /// emptiness, turn, TTL, the write epoch, and only then the re-score.
    #[must_use]
    pub fn admit(
        &self,
        cue: &str,
        epoch_now: u64,
        turn: u64,
        now: Instant,
        ttl: Duration,
    ) -> HotAdmit {
        if self.entries.is_empty() {
            return HotAdmit::Miss(HotMiss::Empty);
        }
        if self.turn != turn {
            return HotAdmit::Miss(HotMiss::OtherTurn);
        }
        if self.is_stale(now, ttl) {
            return HotAdmit::Miss(HotMiss::Stale);
        }
        // Fail-closed in the only direction available: a write any surface can see drops the set.
        if self.epoch != epoch_now {
            return HotAdmit::Miss(HotMiss::Written);
        }
        let items = self.rescore(cue);
        if items.is_empty() {
            return HotAdmit::Miss(HotMiss::NoMatch);
        }
        HotAdmit::Hit { items }
    }

    /// Re-score the held items against `cue` and return those worth injecting **now**.
    ///
    /// This is the replacement set, not an addition to anything: the caller injects exactly what
    /// comes back. Best coverage first, stable on ties (recall's order is itself a ranking and must
    /// not be shuffled by an equal score), truncated to [`HOT_SET_CAP`].
    #[must_use]
    pub fn rescore(&self, cue: &str) -> Vec<RecalledItem> {
        let cue_tokens = subject_tokens(cue);
        let mut scored: Vec<(usize, f64, &RecalledItem)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                (
                    idx,
                    cue_coverage(&cue_tokens, &subject_tokens(&item.text)),
                    item,
                )
            })
            .filter(|(_, score, _)| *score >= HOT_COVERAGE_FLOOR)
            .collect();
        // Sort by score descending; ties keep recall's order (`idx` ascending).
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        scored
            .into_iter()
            .take(HOT_SET_CAP)
            .map(|(_, _, item)| item.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtualize::RecallSource;

    fn item(id: &str, text: &str) -> RecalledItem {
        RecalledItem {
            id: id.to_string(),
            text: text.to_string(),
            source: RecallSource::Transcript,
            is_prompt: false,
            provenance: crate::virtualize::RecallProvenance::default(),
            links: Vec::new(),
        }
    }

    /// The base set: two items, one about the deploy pipeline, one about the review queue.
    fn filled(turn: u64, now: Instant) -> HotSet {
        HotSet::fill(
            vec![
                item(
                    "recall:deploy",
                    "the deploy pipeline waits on the release gate",
                ),
                item("recall:queue", "the review queue holds proposed memories"),
            ],
            0,
            turn,
            now,
        )
    }

    fn ttl() -> Duration {
        Duration::from_millis(HOT_SET_TTL_MS)
    }

    /// **Reuse.** A *different* cue that the set already covers is answered from the set — this is
    /// the whole saving, and it is the case the design says must come from not re-running the search.
    #[test]
    fn a_different_cue_the_set_already_covers_is_answered_without_recall() {
        let now = Instant::now();
        let set = filled(1, now);
        let admit = set.admit("why is the deploy pipeline blocked?", 0, 1, now, ttl());
        assert_eq!(admit.result(), "hit");
        let items = admit.items();
        assert_eq!(items.len(), 1, "only the deploy item addresses the ask");
        assert_eq!(items[0].id, "recall:deploy");
    }

    /// **Replacement, not append.** The hit is exactly the re-scored subset — the unrelated item is
    /// not carried along, and nothing is merged into a previous history.
    #[test]
    fn a_hit_is_a_replacement_set_not_a_running_appendix() {
        let now = Instant::now();
        let set = filled(1, now);
        let hit = set.admit("review queue status", 0, 1, now, ttl());
        assert_eq!(hit.result(), "hit");
        assert_eq!(
            hit.items()
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["recall:queue"],
            "the injectable set is what the new cue re-scored to, and only that"
        );
    }

    /// **Invalidate on write.** A write any surface can see moves the epoch and drops the set.
    #[test]
    fn a_visible_write_invalidates_the_set() {
        let now = Instant::now();
        let set = filled(1, now);
        let admit = set.admit("deploy pipeline", 1, 1, now, ttl());
        assert_eq!(
            admit.result(),
            "written",
            "a write since the fill must never be hidden behind a warm set"
        );
        assert!(admit.items().is_empty());
    }

    /// **TTL backstop.** Within the bound it may be served; past it, never — even with no write.
    #[test]
    fn the_ttl_backstop_expires_the_set() {
        let now = Instant::now();
        let set = filled(1, now);
        assert_eq!(
            set.admit("deploy pipeline", 0, 1, now, ttl()).result(),
            "hit"
        );

        let past = now + ttl() + Duration::from_millis(1);
        assert_eq!(
            set.admit("deploy pipeline", 0, 1, past, ttl()).result(),
            "stale"
        );
    }

    /// A set never crosses a turn boundary.
    #[test]
    fn a_set_does_not_cross_a_turn_boundary() {
        let now = Instant::now();
        let set = filled(1, now);
        let admit = set.admit("deploy pipeline", 0, 2, now, ttl());
        assert_eq!(admit.result(), "other-turn");
    }

    /// An empty set does not pretend to have an answer, and reports that reason distinctly.
    #[test]
    fn an_empty_set_reports_empty_rather_than_no_match() {
        let now = Instant::now();
        let set = HotSet::fill(Vec::new(), 0, 1, now);
        assert!(set.is_empty());
        assert_eq!(
            set.admit("deploy pipeline", 0, 1, now, ttl()).result(),
            "empty"
        );
    }

    /// A cue the set cannot address is a clean miss — the caller then runs the real search.
    #[test]
    fn an_uncovered_cue_is_a_no_match() {
        let now = Instant::now();
        let set = filled(1, now);
        let admit = set.admit("how many kelvin is the plasma torch", 0, 1, now, ttl());
        assert_eq!(admit.result(), "no-match");
    }

    /// Stopwords alone must not make two unrelated asks look related — otherwise every cue would
    /// score against every item and the set would answer everything.
    #[test]
    fn stopwords_alone_do_not_make_a_match() {
        let now = Instant::now();
        let set = HotSet::fill(
            vec![item("recall:noise", "the is a and of to in it that this")],
            0,
            1,
            now,
        );
        let admit = set.admit("the is a and of to in it", 0, 1, now, ttl());
        assert_eq!(
            admit.result(),
            "no-match",
            "a cue with no subject tokens must never match by fiat"
        );
    }

    /// Re-scoring ranks by coverage and stops at the cap, so replacing the memo can never make the
    /// request larger than the recall it replaced.
    #[test]
    fn rescoring_ranks_by_coverage_and_stops_at_the_cap() {
        let now = Instant::now();
        let mut items: Vec<RecalledItem> = (0..20)
            .map(|i| item(&format!("recall:{i}"), "deploy pipeline release gate"))
            .collect();
        items.push(item("recall:best", "deploy pipeline release gate blocked"));
        let set = HotSet::fill(items, 0, 1, now);
        let scored = set.rescore("why is the deploy pipeline release gate blocked");
        assert_eq!(
            scored.len(),
            HOT_SET_CAP,
            "the cap bounds the injectable set"
        );
        assert_eq!(
            scored[0].id, "recall:best",
            "the highest-coverage item leads, because it covers the extra token too"
        );
    }

    /// Ties keep recall's own order: a ranking is information and an equal score must not shuffle it.
    #[test]
    fn equal_scores_keep_recalls_own_order() {
        let now = Instant::now();
        let set = HotSet::fill(
            vec![
                item("recall:first", "deploy pipeline"),
                item("recall:second", "deploy pipeline"),
            ],
            0,
            1,
            now,
        );
        let scored = set.rescore("deploy pipeline");
        assert_eq!(
            scored.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["recall:first", "recall:second"]
        );
    }

    /// Coverage is of the cue, so a long item is not penalised for length.
    #[test]
    fn coverage_is_of_the_cue_not_of_the_item() {
        let cue = subject_tokens("deploy pipeline");
        let short = subject_tokens("deploy pipeline");
        let long = subject_tokens(&format!("deploy pipeline {}", "filler ".repeat(200)));
        assert_eq!(cue_coverage(&cue, &short), 1.0);
        assert_eq!(
            cue_coverage(&cue, &long),
            1.0,
            "a long item that covers the ask still covers it"
        );
        assert_eq!(cue_coverage(&cue, &subject_tokens("deploy")), 0.5);
    }
}
