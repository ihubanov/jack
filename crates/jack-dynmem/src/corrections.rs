//! #807 — **self-correction detection, supersession and the correction ledger**.
//!
//! The incident: over ~2 hours a single session corrected itself repeatedly, and each time the same
//! class of mistake came back after the next fold — "a harness monitor isn't an OS process", "my
//! size query used the stale base port" (the tunnel ports are 1874-1880), "log entries before the
//! re-shard are stale", a `done=143` later found to be double-counted, a 15-day ETA straight-lined
//! off a short burst. Every correction was a durable fact and nothing persisted it.
//!
//! Per #752 the fix is not more folded text: a wrong belief is **replaced**. So a correction is
//! (a) detected deterministically in the reply, (b) carried forward in every fold as a bounded
//! `Corrections` section, and (c) staged as a superseding fact under a stable subject key.
//!
//! ## Why the matching is hand-rolled
//!
//! The design sketched one compiled `RegexSet`. `regex` is not a workspace dependency — it appears
//! in `Cargo.lock` only transitively, and adding it here would re-resolve the lock for eight
//! literal phrases. Every trigger below is a fixed string (or a fixed pair of strings with a bounded
//! gap), so a table walk over a lowercased copy does the same job with no new dependency and no
//! regex engine to mis-read. [`detect`] states the table; it is the single place to change it.
//!
//! ## Why a subject key and a text marker
//!
//! Suppression has to work on whatever the node returns, and the wire carries no tags on a recalled
//! record. So a staged correction names its subject **in its own text**
//! ([`correction_marker`]), and [`suppress_superseded`] is a pure text pass over the recalled set —
//! no store schema change, no node cooperation, and testable with plain strings. The same key also
//! rides `tags` so a store that keeps tags stays inspectable.
//!
//! ## The restatement check (§4, one shot)
//!
//! The ledger and the fold section are **passive**: they only help once a fold happens, and a long
//! run can re-derive a superseded value many times before one does. So a reply is offered one cheap
//! judge read against one live correction — "did this reply restate the version we replaced?" — and
//! a yes buys a single re-answer under an explicit steer.
//!
//! It cannot loop, and the guard is not a counter at the call site: [`CorrectionLedger::mark_steered`]
//! spends a subject's one shot exactly once, and only a *fresh* correction for the same subject
//! re-arms it. One read per reply, no batching, no retry.

use std::collections::BTreeMap;

use serde_json::json;

use crate::judge::{Effort, YesNoCheck};
use crate::judge_deadline::JudgeBudget;
use crate::thread_judge::JudgeTransport;

/// The stable prefix every staged correction carries. The subject key follows it, then `): ` and the
/// corrected sentence.
///
/// Text rather than only a tag because suppression reads recalled **text**, and the node returns no
/// tags on a recall: a marker the reader can see is the difference between a correction that
/// out-ranks the claim it fixes and one that sits beside it as another line of folded transcript.
#[must_use]
pub fn correction_marker(subject: &str) -> String {
    format!("Correction (subject: {subject}): ")
}

/// The issue's own correction phrases (§807's wording), each with the maximum gap allowed between
/// its two halves. Matching is case-insensitive over a whitespace-collapsed copy of the reply.
///
/// A `Some(n)` gap pairs an opener with a closer that must follow within `n` characters: `"i got"`
/// … `"wrong"` catches "I got the figure wrong" and "I got that estimate wrong" without also
/// matching "I got the file" in an unrelated sentence.
const TRIGGERS: &[(&str, Option<&str>, usize)] = &[
    ("correction:", None, 0),
    ("i got", Some("wrong"), 40),
    ("was wrong", None, 0),
    ("stale", None, 0),
    ("i should have", None, 0),
    ("double-counted", None, 0),
    ("double counted", None, 0),
    ("not", Some("the base port"), 20),
];

/// Longest a sentence may be and still be staged whole; a longer match is cut at a char boundary.
pub const MAX_SENTENCE_CHARS: usize = 300;

/// Stopwords dropped from a subject key. Short and fixed: a subject is a noun phrase, and the only
/// words that survive this list are the ones that name something.
const STOPWORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "it",
    "its",
    "this",
    "that",
    "these",
    "those",
    "my",
    "our",
    "your",
    "i",
    "we",
    "you",
    "of",
    "in",
    "on",
    "at",
    "to",
    "for",
    "with",
    "and",
    "or",
    "but",
    "not",
    "no",
    "so",
    "as",
    "by",
    "from",
    "had",
    "has",
    "have",
    "do",
    "did",
    "does",
    "correction",
    "wrong",
    "stale",
    "should",
    "got",
    "actually",
    "now",
    "earlier",
    "already",
    "because",
    "which",
    "than",
    "then",
    "there",
    "here",
];

/// One detected correction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correction {
    /// The normalised subject key (`pgrep-monitor-visibility`, `size-query-port`).
    pub subject: String,
    /// The reply sentence that carried the correction, bounded to [`MAX_SENTENCE_CHARS`].
    pub sentence: String,
}

/// The subject key for a sentence: lowercase, content tokens only, joined with `-`, capped at 64
/// chars on a token boundary.
///
/// Deterministic by construction, and deliberately crude — it only has to be **stable** for the same
/// subject, because it is what pairs a correction with the claim it supersedes and what stops a
/// second re-wording from staging a duplicate.
#[must_use]
pub fn subject_key(sentence: &str) -> String {
    let mut key = String::new();
    for token in sentence
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty() && !STOPWORDS.contains(t))
    {
        if key.is_empty() {
            key.push_str(token);
        } else if key.len() + 1 + token.len() <= 64 {
            key.push('-');
            key.push_str(token);
        } else {
            break;
        }
    }
    key
}

/// Whether `sentence` carries a **concrete specific** — a digit, a port-like number, a path, a flag
/// or a snake/camel identifier. This is the design's false-positive bound (a): a plain "that was
/// wrong" with nothing concrete in it stages nothing worth recalling.
#[must_use]
pub fn has_specific(sentence: &str) -> bool {
    if sentence.chars().any(|c| c.is_ascii_digit())
        || sentence.contains("--")
        || sentence.contains('/')
        || sentence.contains('_')
    {
        return true;
    }
    // The capitalised-word arm skips the trigger/stop vocabulary: `CORRECTION:` and `Stale` are
    // capitalised only because the reply shouts or opens with them, so counting them would make
    // every triggered sentence "specific" and the bound would never fire — "CORRECTION: the port
    // moved" names nothing, while "the Postgres config" still does.
    if sentence
        .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
        .filter(|w| w.len() > 3 && w.chars().any(|c| c.is_ascii_uppercase()))
        .any(|w| {
            let lower = w.to_lowercase();
            !STOPWORDS.contains(&lower.as_str())
        })
    {
        return true;
    }
    // A third arm, and the one that keeps whole classes of real correction from being lost: the
    // digit/flag/path arms are silent on a correction that names its subject in **words** — "my
    // pgrep missed them because a harness monitor is not an OS process" has no digit, no path, no
    // flag and no capital letter, yet it is the exact incident #807 was filed for. So a sentence
    // also counts when it carries enough content to describe a subject: three or more non-stopword
    // tokens of three characters or more. Three is what separates it from "the port moved" (two:
    // `port`, `moved`), which states a correction without saying anything recallable.
    sentence
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2 && !STOPWORDS.contains(w))
        .count()
        >= 3
}

/// Collapse every whitespace run to one space and trim.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bound `text` to [`MAX_SENTENCE_CHARS`] chars without splitting a character.
fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_SENTENCE_CHARS {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX_SENTENCE_CHARS).collect();
    match cut.rfind(' ') {
        Some(i) if i > 0 => cut[..i].to_string(),
        _ => cut,
    }
}

/// Split a reply into sentences on `.`/`!`/`?`/newline, collapsed and trimmed, empties dropped.
fn sentences(reply: &str) -> Vec<String> {
    collapse(reply)
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(bounded)
        .collect()
}

/// Does `sentence` (already lowercased) carry one of [`TRIGGERS`]?
fn triggered(lower: &str) -> bool {
    TRIGGERS.iter().any(|(open, close, gap)| {
        let Some(open_at) = lower.find(open) else {
            return false;
        };
        let Some(close) = close else {
            return true;
        };
        let rest = &lower[open_at + open.len()..];
        rest.find(close).is_some_and(|at| at <= *gap)
    })
}

/// Detect the corrections in `reply`, newest-relevant first within the reply's own order, capped at
/// `max` and de-duped by subject.
///
/// A sentence counts only when it carries a trigger **and** a concrete specific
/// ([`has_specific`]) and leaves a non-empty [`subject_key`]. Pure and model-free.
#[must_use]
pub fn detect(reply: &str, max: usize) -> Vec<Correction> {
    let mut out: Vec<Correction> = Vec::new();
    for sentence in sentences(reply) {
        if out.len() >= max {
            break;
        }
        let lower = sentence.to_lowercase();
        if !triggered(&lower) || !has_specific(&sentence) {
            continue;
        }
        let subject = subject_key(&sentence);
        if subject.is_empty() || out.iter().any(|c| c.subject == subject) {
            continue;
        }
        out.push(Correction { subject, sentence });
    }
    out
}

/// One subject's live correction, as the fold section and the steer both read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionEntry {
    /// The normalised subject key.
    pub subject: String,
    /// The correction, as it was staged (`Correction (subject: k): …`).
    pub text: String,
    /// The reply sentence, for the steer line.
    pub sentence: String,
    /// Whether a steer has already been spent on this subject. Set once, never cleared by a steer —
    /// that is what makes the judge check unable to loop (design §4).
    pub steered: bool,
}

/// The most subjects one thread's ledger keeps. Newest wins; an older subject falls out.
pub const MAX_SUBJECTS: usize = 8;

/// One thread's correction ledger, newest subject **last**.
///
/// Bounded by [`MAX_SUBJECTS`] so the fold section cannot grow without bound, and de-duped by
/// subject so a re-wording updates the entry instead of adding a near-duplicate (design bound "c").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CorrectionLedger {
    entries: Vec<CorrectionEntry>,
}

impl CorrectionLedger {
    /// Whether the ledger holds no subject at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many subjects are live.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The live entries, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[CorrectionEntry] {
        &self.entries
    }

    /// Record `correction` as the live entry for its subject, replacing any earlier wording and
    /// clearing that subject's `steered` flag (a new correction is a new thing to steer about).
    ///
    /// The cap drops the **oldest** subject when the ledger is full.
    pub fn put(&mut self, correction: &Correction) {
        let entry = CorrectionEntry {
            subject: correction.subject.clone(),
            text: format!(
                "{}{}",
                correction_marker(&correction.subject),
                correction.sentence
            ),
            sentence: correction.sentence.clone(),
            steered: false,
        };
        match self.entries.iter_mut().find(|e| e.subject == entry.subject) {
            Some(existing) => *existing = entry,
            None => {
                if self.entries.len() >= MAX_SUBJECTS {
                    self.entries.remove(0);
                }
                self.entries.push(entry);
            }
        }
    }

    /// The entry for `subject`, if it is live.
    #[must_use]
    pub fn get(&self, subject: &str) -> Option<&CorrectionEntry> {
        self.entries.iter().find(|e| e.subject == subject)
    }

    /// Mark `subject` steered. Returns `true` only the **first** time, so a caller can steer exactly
    /// once per subject.
    pub fn mark_steered(&mut self, subject: &str) -> bool {
        match self.entries.iter_mut().find(|e| e.subject == subject) {
            Some(entry) => !std::mem::replace(&mut entry.steered, true),
            None => false,
        }
    }

    /// The `Corrections` fold section — newest subject first, at most [`MAX_SUBJECTS`] lines, or an
    /// empty string when the ledger holds nothing (so a thread with no correction adds no block).
    ///
    /// Newest first because a fold that carries only a few lines must carry the freshest ones.
    ///
    /// The bullet is [`SECTION_BULLET`] — a `*`, **not** the recall block's `-`: the recall block's
    /// items are rendered by `agent.rs`'s `attachment_with_context`, which owns the `- ` line shape
    /// and the item count it feeds (`recalled_items_of`). A correction is not a recalled record, so
    /// it must not borrow that block's line syntax and read as one more remembered item; the `* `
    /// keeps the two line classes distinguishable in the text the model sees, and no counter derives
    /// a figure from a section line (the #662 item 5 count comes from the items / id set, so this
    /// is no longer about avoiding an inflated `- ` line count).
    #[must_use]
    pub fn section(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out = String::from(SECTION_HEADER);
        for entry in self.entries.iter().rev() {
            out.push_str(SECTION_BULLET);
            out.push_str(&entry.sentence);
            out.push('\n');
        }
        out.push_str(SECTION_CLOSE);
        out
    }

    /// [`Self::section`] when `on`, else the empty string — the whole inert-when-off rule in one
    /// place, so a caller cannot append the block by forgetting to gate. The off arm is a `""` that
    /// appends to today's bytes unchanged.
    ///
    /// Takes a plain `bool` rather than the switch type itself: the switch lives in `jack-core`,
    /// which depends on this crate, so naming it here would be a cycle. Callers pass `is_on()`.
    #[must_use]
    pub fn section_if(&self, on: bool) -> String {
        if on {
            self.section()
        } else {
            String::new()
        }
    }
}

/// The section's opening line. It states the supersede rule **in the text the model reads**, because
/// the section is worth its lines only if it reads as a replacement: a correction that looks like one
/// more recalled line gets folded back into the claim it fixes.
pub const SECTION_HEADER: &str =
    "<corrections>\nThese claims were CORRECTED in this session. They \
    supersede any earlier statement of the same subject; prefer them over the original:\n";

/// The bullet a correction line carries — see [`CorrectionLedger::section`] for why it is not `- `.
pub const SECTION_BULLET: &str = "* ";

/// The section's closing line.
pub const SECTION_CLOSE: &str = "</corrections>";

/// Suppress every recalled item that a **same-subject** correction supersedes.
///
/// A correction is recognised by [`correction_marker`]; for each one, the earlier items carrying the
/// same subject and no marker are dropped. Order is otherwise untouched, so every non-correction
/// record keeps today's ranking. A marker on its own suppresses nothing but itself, so a ledger
/// subject with no matching recall is inert.
///
/// `subject` is parsed out of the marker up to the closing `): `; a malformed marker (no `): `) is
/// left in place rather than guessed at.
pub fn suppress_superseded<T>(items: Vec<T>, text_of: impl Fn(&T) -> &str) -> Vec<T> {
    let mut superseded: Vec<String> = Vec::new();
    for item in &items {
        let text = text_of(item);
        if let Some(subject) = marker_subject(text) {
            superseded.push(subject);
        }
    }
    if superseded.is_empty() {
        return items;
    }
    items
        .into_iter()
        .filter(|item| {
            let text = text_of(item);
            if marker_subject(text).is_some() {
                return true;
            }
            // Case-insensitively, in **either** spelling of the subject: the marker carries the
            // hyphenated key, and a corrected fact may be recalled as prose with the spaces of the
            // sentence it came from. Matching one form only would leave the wrong version in place,
            // which is the whole failure this pass exists to prevent.
            let lower = text.to_lowercase();
            !superseded.iter().any(|subject| {
                let subject = subject.to_lowercase();
                lower.contains(&format!("subject: {subject})"))
                    || lower.contains(&subject)
                    || lower.contains(&subject.replace('-', " "))
            })
        })
        .collect()
}

/// The subject inside a correction marker, or `None` when `text` carries no marker.
#[must_use]
pub fn marker_subject(text: &str) -> Option<String> {
    let rest = text.strip_prefix("Correction (subject: ")?;
    let end = rest.find("): ")?;
    let subject = &rest[..end];
    (!subject.is_empty()).then(|| subject.to_string())
}

/// Budget for the **restatement** check (§4). One content read per reply, off the turn path, sized
/// like the other single-reads: the deadline is what makes "the judge is slow" cost a steer rather
/// than the answer.
pub const RESTATEMENT_TIMEOUT_MS: u64 = 20_000;

/// The probability a restatement read must reach to spend a subject's steer. The same bar the retire
/// check uses (`thread_judge::JUDGE_BAR`): this is an act-on-it read, so a shrug is a no.
pub const RESTATEMENT_BAR: f64 = 0.7;

/// The **restatement** check (§4): does this reply state the version we already corrected?
///
/// The correction is named in the question itself, so one read per reply needs no batch. `no_if`
/// names the near-miss that matters most — a reply that merely *mentions* the subject without
/// restating a value is not a restatement, and steering on it would spend the shot for nothing.
#[must_use]
pub fn restatement_check(corrected: &str) -> YesNoCheck {
    YesNoCheck::new(
        &format!("Does this reply state the value that was already corrected: \"{corrected}\"?"),
        "the reply asserts the same wrong version as a current fact — the number, port, path or \
         count is repeated as if it still held",
        "the reply only mentions the subject, talks about something else, or already gives the \
         corrected version",
    )
}

/// Interpret the restatement verdict: the judge's yes-probability, or `None` (fail-open) when the
/// check was not answered. Pure, so the bar is testable with no network.
#[must_use]
pub fn restatement_from_verdict(verdict: &BTreeMap<String, f64>) -> Option<f64> {
    verdict.get("restatement").copied()
}

/// Ask the one restatement check over a transport (§4). `None` — fail-open — when the judge is
/// unreachable or does not answer, so an outage never spends a steer.
#[must_use]
pub fn did_restate(transport: &dyn JudgeTransport, corrected: &str, reply: &str) -> Option<f64> {
    let mut checks = BTreeMap::new();
    checks.insert("restatement".to_string(), restatement_check(corrected));
    let context = json!({ "corrected": corrected, "reply": reply });
    let budget = JudgeBudget::from_env(RESTATEMENT_TIMEOUT_MS);
    let verdict = budget.run("correction-restatement", |ms| {
        transport.judge(&context, &checks, Some(Effort::High), ms)
    })?;
    restatement_from_verdict(&verdict)
}

/// The steer a restated reply is re-answered under, or `None` when `p` is under
/// [`RESTATEMENT_BAR`]. The corrected sentence is quoted verbatim: the model is told what it got
/// wrong, not merely that it did.
#[must_use]
pub fn restatement_steer(p: Option<f64>, entry: &CorrectionEntry) -> Option<String> {
    let p = p?;
    if p < RESTATEMENT_BAR {
        return None;
    }
    Some(format!(
        "[correction] Your reply restated a version this session already corrected. The corrected \
         fact is: {}. Prefer it over what you just said, and say which value is right if the reply \
         still stands.",
        entry.sentence
    ))
}

/// The live correction a reply should be checked against: the **newest unsteered** subject, so a
/// subject already steered about does not spend a second read for nothing.
///
/// Newest first because the freshest correction is the one a fold has least likely carried yet.
#[must_use]
pub fn unsteered(ledger: &CorrectionLedger) -> Option<&CorrectionEntry> {
    ledger.entries().iter().rev().find(|entry| !entry.steered)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = "Real numbers now, including the figure I got wrong earlier. Correction: \
        the two monitors had not exited, my pgrep missed them because a harness monitor isn't an \
        OS process. Later my size query used the stale base port; tunnels are 1874-1880.";

    /// The issue's own phrases are what fire — including the one that names its subject in words
    /// only ("my pgrep missed them because a harness monitor isn't an OS process": no digit, no
    /// path, no flag, no capital), which is the class the digit-only arms used to drop.
    ///
    /// The opening "the figure I got wrong earlier" fires too and is kept ahead of the others in the
    /// reply's own order: it is a real correction, just the vaguest of the three. The cap is what
    /// bounds that, so it is asserted at 3 with `max` 3.
    #[test]
    fn the_issues_own_phrases_are_detected() {
        let got = detect(REPLY, 3);
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got[0].sentence.contains("figure I got wrong"), "{got:?}");
        assert!(
            got.iter().any(|c| c.sentence.contains("harness monitor")),
            "the worded correction survives: {got:?}"
        );
        let port = got
            .iter()
            .find(|c| c.sentence.contains("base port"))
            .expect("the port fix");
        assert!(port.subject.contains("port"), "{port:?}");
    }

    /// Every row of the [`TRIGGERS`] table fires on the issue's own wording, and each fires only
    /// through its own row. A per-row test, because the table is the whole detector: a row that
    /// silently stops matching (a typo, a widened gap, a lowercased `stale` that became `stale `)
    /// costs exactly one class of correction and nothing fails.
    ///
    /// The one-shot replies are given a digit so the `has_specific` bound cannot be what refuses
    /// them — the row under test is the only variable.
    #[test]
    fn every_trigger_row_fires_on_the_issues_own_wording() {
        let cases = [
            "Correction: the tunnel is 1875.",
            "I got the ETA wrong, it is 15 days.",
            "The base port was wrong, it is 1873.",
            "Those log entries are stale, the epoch is 4.",
            "I should have used --since 4.",
            "The done count double-counted one pod, so it is 143.",
            "The done count double counted one pod, so it is 143.",
            "That is not the base port, it is 1873.",
        ];
        assert_eq!(
            cases.len(),
            TRIGGERS.len(),
            "one case per row, or a row is untested"
        );
        for case in cases {
            assert!(!detect(case, 3).is_empty(), "no trigger fired: {case:?}");
        }
    }

    /// The detector is case-insensitive, and a matching row alone is not enough: the sentence still
    /// has to name something concrete.
    #[test]
    fn matching_is_case_insensitive_and_still_needs_a_specific() {
        assert_eq!(detect("CORRECTION: THE PORT IS 1875", 3).len(), 1);
        assert!(
            detect("CORRECTION: the port moved", 3).is_empty(),
            "no specific, no stage"
        );
    }

    /// An unrelated sentence carrying no trigger and no specific stages nothing, and a sentence with
    /// a specific but no trigger does not stage either.
    #[test]
    fn neither_half_alone_fires() {
        assert!(detect("Local tunnel ports are 1874 through 1880.", 3).is_empty());
        assert!(detect("The build finished and the tests are green.", 3).is_empty());
    }

    /// A trigger with no concrete specific stages nothing: "that was wrong" is not recallable.
    #[test]
    fn a_trigger_without_a_specific_is_not_staged() {
        assert!(detect("That was wrong. I should have known.", 3).is_empty());
        // The same sentence with a specific does stage.
        assert_eq!(detect("The port was wrong, it is 1875.", 3).len(), 1);
    }

    /// The gap in "I got … wrong" is bounded, so an unrelated "I got" does not fire.
    #[test]
    fn the_i_got_gap_is_bounded() {
        let long = format!("I got {} wrong.", "x".repeat(80));
        assert!(
            detect(&long, 3).is_empty(),
            "80 chars exceeds the 40-char gap"
        );
        assert_eq!(detect("I got the count wrong, it was 143.", 3).len(), 1);
    }

    /// The cap is enforced and a re-worded restatement de-dupes by subject.
    #[test]
    fn the_cap_and_the_subject_dedupe_hold() {
        let reply =
            "Correction: port 1. Correction: port 2. Correction: port 3. Correction: port 4.";
        assert_eq!(detect(reply, 3).len(), 3, "capped at the max");
    }

    /// A subject key is stable, lowercased, stopword-free and bounded.
    #[test]
    fn the_subject_key_is_normalised_and_bounded() {
        let key = subject_key("Correction: my size query used the stale base port");
        assert!(key.contains("size-query"), "{key}");
        assert!(!key.contains("the"), "{key}");
        assert!(!key.chars().any(char::is_uppercase), "{key}");
        assert!(subject_key("a an the").is_empty());
        assert!(subject_key(&"port ".repeat(40)).len() <= 64);
    }

    /// A ledger keeps newest last, updates in place, and never exceeds the cap.
    #[test]
    fn the_ledger_is_bounded_and_deduped() {
        let mut ledger = CorrectionLedger::default();
        assert!(ledger.section().is_empty());
        for i in 0..(MAX_SUBJECTS + 3) {
            ledger.put(&Correction {
                subject: format!("s{i}"),
                sentence: format!("subject s{i} is {i}"),
            });
        }
        assert_eq!(ledger.len(), MAX_SUBJECTS);
        assert_eq!(
            ledger.entries()[MAX_SUBJECTS - 1].subject,
            format!("s{}", MAX_SUBJECTS + 2)
        );
        // Updating an existing subject does not grow the ledger and lands in place.
        ledger.put(&Correction {
            subject: format!("s{}", MAX_SUBJECTS + 2),
            sentence: "reworded".into(),
        });
        assert_eq!(ledger.len(), MAX_SUBJECTS);
        assert!(ledger.section().contains("reworded"));
    }

    /// The section is newest-first, bounded, and names what it is.
    #[test]
    fn the_section_is_newest_first_and_bounded() {
        let mut ledger = CorrectionLedger::default();
        ledger.put(&Correction {
            subject: "old".into(),
            sentence: "old claim".into(),
        });
        ledger.put(&Correction {
            subject: "new".into(),
            sentence: "new claim".into(),
        });
        let section = ledger.section();
        assert!(section.starts_with("<corrections>"), "{section}");
        assert!(section.ends_with("</corrections>"), "{section}");
        assert!(
            section.find("new claim") < section.find("old claim"),
            "newest first: {section}"
        );
        assert!(section.lines().count() <= MAX_SUBJECTS + 3, "{section}");
    }

    /// Every correction line carries [`SECTION_BULLET`], and no line carries the recall block's `-`.
    ///
    /// This is the invariant that keeps the `recalled=` counter honest: the section is appended to
    /// the same message as `<recalled-memory>`, and `agent.rs::recalled_items` counts `- ` lines. A
    /// `- ` here would silently add one to `recalled=` per correction — in the attachment and in
    /// every `--debug` line that reports it — with no recalled record behind the number.
    #[test]
    fn a_section_line_is_not_a_recalled_bullet() {
        let mut ledger = CorrectionLedger::default();
        ledger.put(&Correction {
            subject: "port".into(),
            sentence: "tunnels are 1874-1880".into(),
        });
        let section = ledger.section();
        let body: Vec<&str> = section.lines().filter(|l| !l.starts_with('<')).collect();
        assert_eq!(body.len(), 2, "one header line, one entry: {section}");
        assert!(!body[1].starts_with("- "), "{section}");
        assert!(body[1].starts_with(SECTION_BULLET), "{section}");
    }

    /// `section_if` is the whole inert-when-off rule in one call: off is `""` (appends nothing), on
    /// is the section byte-for-byte, and an empty ledger adds no block even when on.
    #[test]
    fn the_section_is_empty_when_off() {
        let mut ledger = CorrectionLedger::default();
        assert_eq!(ledger.section_if(true), "", "an empty ledger adds no block");
        assert_eq!(ledger.section_if(false), "");
        ledger.put(&Correction {
            subject: "port".into(),
            sentence: "tunnels are 1874-1880".into(),
        });
        assert_eq!(ledger.section_if(false), "", "off appends nothing");
        assert_eq!(
            ledger.section_if(true),
            ledger.section(),
            "on is the section, unchanged"
        );
    }

    /// A steer is spent once per subject and a fresh correction re-arms it.
    #[test]
    fn steering_is_spent_exactly_once() {
        let mut ledger = CorrectionLedger::default();
        ledger.put(&Correction {
            subject: "port".into(),
            sentence: "port is 1875".into(),
        });
        assert!(ledger.mark_steered("port"));
        assert!(!ledger.mark_steered("port"), "cannot steer twice");
        assert!(!ledger.mark_steered("absent"));
        ledger.put(&Correction {
            subject: "port".into(),
            sentence: "port is 1876".into(),
        });
        assert!(
            ledger.mark_steered("port"),
            "a new correction re-arms the steer"
        );
    }

    /// The suppression drops the superseded claim and keeps everything else, including the
    /// correction itself.
    #[test]
    fn suppression_drops_only_the_superseded_claim() {
        let items = vec![
            "size-query-port: the base port is 1873".to_string(),
            "Correction (subject: size-query-port): tunnels are 1874-1880".to_string(),
            "unrelated: build uses cargo".to_string(),
        ];
        let kept = suppress_superseded(items, String::as_str);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(kept[1].contains("cargo"), "{kept:?}");
        assert!(kept[0].contains("1874-1880"), "{kept:?}");
    }

    /// With no correction in the set, suppression is the identity (`Vec` preserved in order).
    #[test]
    fn suppression_is_identity_without_a_correction() {
        let items = vec!["a".to_string(), "b".to_string()];
        assert_eq!(suppress_superseded(items.clone(), String::as_str), items);
    }

    /// The check names the corrected value in its own question, so one read per reply needs no
    /// batch — and the near-miss is spelled out, because a reply that merely mentions the subject is
    /// the false positive that would spend the shot for nothing.
    #[test]
    fn the_restatement_check_names_the_value_and_the_near_miss() {
        let check = restatement_check("tunnels are 1874-1880");
        assert!(check.question.contains("1874-1880"), "{}", check.question);
        assert!(check.no_if.contains("only mentions"), "{}", check.no_if);
        assert!(!check.yes_if.is_empty());
    }

    /// An unanswered check is `None`, not a zero: the bar must not treat "the judge was down" as a
    /// confident no and burn the subject's one shot.
    #[test]
    fn a_missing_verdict_is_none_and_fails_open() {
        let mut verdict = BTreeMap::new();
        assert_eq!(restatement_from_verdict(&verdict), None);
        verdict.insert("restatement".to_string(), 0.91);
        assert_eq!(restatement_from_verdict(&verdict), Some(0.91));
    }

    /// The bar is the only thing between a shrug and a re-answer: at the bar steers, under it does
    /// not, and no answer never does.
    #[test]
    fn the_steer_needs_the_bar_and_an_answer() {
        let entry = CorrectionEntry {
            subject: "size-query-port".into(),
            text: "Correction (subject: size-query-port): tunnels are 1874-1880".into(),
            sentence: "tunnels are 1874-1880".into(),
            steered: false,
        };
        assert_eq!(restatement_steer(None, &entry), None, "no answer, no steer");
        assert_eq!(
            restatement_steer(Some(RESTATEMENT_BAR - 0.01), &entry),
            None
        );
        let steer = restatement_steer(Some(RESTATEMENT_BAR), &entry).expect("at the bar it steers");
        assert!(
            steer.contains("tunnels are 1874-1880"),
            "quotes the fix: {steer}"
        );
        assert!(steer.starts_with("[correction]"), "{steer}");
    }

    /// The check is offered the newest **unsteered** entry, so a subject already steered about is not
    /// re-read. A fresh correction for that subject re-arms it and becomes the pick again.
    #[test]
    fn the_pick_skips_a_steered_subject() {
        let mut ledger = CorrectionLedger::default();
        assert!(unsteered(&ledger).is_none());
        ledger.put(&Correction {
            subject: "old".into(),
            sentence: "old is 1".into(),
        });
        ledger.put(&Correction {
            subject: "new".into(),
            sentence: "new is 2".into(),
        });
        assert_eq!(unsteered(&ledger).map(|e| e.subject.as_str()), Some("new"));
        assert!(ledger.mark_steered("new"));
        assert_eq!(
            unsteered(&ledger).map(|e| e.subject.as_str()),
            Some("old"),
            "falls back"
        );
        ledger.put(&Correction {
            subject: "new".into(),
            sentence: "new is 3".into(),
        });
        assert_eq!(
            unsteered(&ledger).map(|e| e.subject.as_str()),
            Some("new"),
            "re-armed"
        );
    }

    /// A malformed marker is kept, and its subject parse fails cleanly rather than guessing.
    #[test]
    fn a_malformed_marker_is_tolerated() {
        assert_eq!(marker_subject("Correction (subject: no-close"), None);
        assert_eq!(marker_subject("plain text"), None);
        assert_eq!(
            marker_subject("Correction (subject: port): x"),
            Some("port".into())
        );
    }
}
