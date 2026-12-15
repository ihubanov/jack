//! #805: **evidence tags** — before the final report goes out, code extracts its numeric claims
//! (sizes, counts, percentages, ETAs) and marks the ones this run did **not** measure, plus ONE
//! steer naming a quantity the report states two incompatible ways. Behind `JACK_EVIDENCE_TAG`,
//! DEFAULT ON; an explicit falsy value is the opt-out.
//!
//! ## The failure this exists for
//!
//! #805's review of the x-downloads session: one final report stated the same quantity three ways
//! — "240 GB on disk", `` `du -hs` 224G ``, "371 GB logical" — without reconciling any of them,
//! shipped a completion count it had itself said was double-counted, and carried an unverified
//! table under one blanket "unverified" footer. Two distinct defects in one paragraph. The footer
//! is the weaker one: it disclaims the prose *as a whole*, so a reader cannot tell which figure in
//! it was read off a tool and which was remembered. The unreconciled quantity is the dangerous one:
//! three numbers for one thing means at most one of them can be right, and the reader is handed
//! the choice.
//!
//! ## Model judges, code counts
//!
//! The extraction and the measurement are **code**, because they are counting. The one thing a
//! regex cannot decide — whether two numbers about the same quantity genuinely contradict or are
//! two different things that happen to share a unit — is asked of the judge, and only after the
//! code has already narrowed it to one candidate pair. The steer is whatever the judge says, and a
//! `no` costs nothing but the call.
//!
//! ## This run only
//!
//! A claim is `measured` when its number, with a comparable unit, appears in a tool result **of
//! this run** — nothing from recall, from the system prompt, or from an earlier turn. A number
//! remembered from a brief is exactly the kind that is wrong by the time it is reported. The one
//! exception is a plain **derivation** code can do confidently: a total of, or a difference
//! between, two measured values of the same unit. A derivation is marked measured because it is
//! one; anything the code cannot decide is **carried**, and carried numbers are marked.
//!
//! Every uncertainty resolves to `measured`, which is the cheap direction: a carried number left
//! unmarked is a small over-claim, while a measured number marked `~` teaches the reader to
//! distrust a figure that was read off a tool.
//!
//! ## Bounds
//!
//! - **Headless only**: an interactive reader is in the conversation and can ask "where did 240 GB
//!   come from"; `#596`'s construction says behaviour there must not move.
//! - **A run that called no tool** has nothing to be measured against, so every number in it would
//!   be carried and the marking would say nothing. That arm is skipped, as is a hand-off turn
//!   (`#577`), which makes no claim about the task.
//! - **One judge call, one steer, per run** — the same latch the `#592` gate uses. A model that
//!   ignores the steer still ends the run with its own numbers.
//! - Unarmed, the loop reaches its accept return byte-identically: there is no setting to read and
//!   no reply to rewrite.

/// The one switch. Polarity follows the #824 promotion convention: the merged default is ON, and an
/// explicit falsy spelling (`0`, `false`, `no`, `off`) is the opt-out.
pub const EVIDENCE_TAG_ENV: &str = "JACK_EVIDENCE_TAG";

/// The marker written in front of a carried number. One character, on purpose: it has to be
/// visible in a wall of prose without displacing the figure the reader is trying to check.
pub const CARRIED_MARK: char = '~';

/// Two claims nearer than this proportionally are the same figure said twice (rounding, a unit
/// conversion), not a contradiction.
const SAME_FIGURE: f64 = 0.02;

/// The probability at which the judge's answer counts as "these contradict". A coin-flip bar: the
/// steer is cheap, it is bounded to one per run, and a report the code can see two figures for is
/// worth one question either way.
pub const CONTRADICT_AT_OR_ABOVE: f64 = 0.5;

/// The judge's budget. Small — the question is one line and the answer is one word, and a judge
/// that misses it must not hold the report up.
pub const CONTRADICTION_TIMEOUT_MS: u64 = 10_000;

/// The judge check id. One check, so the transport's reply map has one key.
pub const CONTRADICTION_CHECK: &str = "evidence_contradiction";

/// The kinds this check will mark even when measured, and will never mark when they are.
pub const WEAK_KINDS: &[Kind] = &[Kind::Duration, Kind::Count];

/// Whether this session tags the final report's numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EvidenceTagSetting {
    /// Nothing is extracted, no reply is rewritten, no line changes. The opt-out.
    Off,
    /// The tagging runs. Unset, empty and every unrecognised value land here. **This is the default.**
    #[default]
    On,
}

impl EvidenceTagSetting {
    /// Whether the tag runs at all.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, EvidenceTagSetting::On)
    }

    /// The setting's own polarity rule, over any `JACK_EVIDENCE_TAG` value.
    ///
    /// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit
    /// falsy spelling — `0`, `false`, `no`, `off`, case-insensitive and trimmed — is the opt-out.
    /// Pure, so the rule is unit-testable without mutating — or racing on — the process
    /// environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        let off = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"));
        if off {
            EvidenceTagSetting::Off
        } else {
            EvidenceTagSetting::On
        }
    }

    /// Resolve the setting from the process environment (see [`EVIDENCE_TAG_ENV`]).
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_value(std::env::var(EVIDENCE_TAG_ENV).ok().as_deref())
    }
}

/// The run-scoped latches. Both start `false` and only ever move to `true`, so the mechanism can
/// never loop and the judge is asked at most once.
#[derive(Debug, Default)]
pub struct EvidenceTagRun {
    /// The judge has already been asked about a pair this run.
    pub asked: bool,
    /// The steer has already been sent this run.
    pub steered: bool,
}

impl EvidenceTagRun {
    /// Ask the judge about `a` against `b`, once. Returns whether it said they contradict.
    ///
    /// Sets [`asked`](Self::asked) whether or not the answer arrives, so a judge that is unreachable
    /// (or armed but silent) cannot be asked a second time. The caller sets
    /// [`steered`](Self::steered) only on a `yes`.
    ///
    /// The transport `block_on`s its own runtime, which would panic inside this session's async
    /// runtime, so the call runs on a dedicated OS thread and is joined — the same shape
    /// [`crate::agent`]'s report-back gate uses. A panicked thread is "no verdict", never a block.
    #[must_use]
    pub fn ask(
        &mut self,
        a: &Claim,
        b: &Claim,
        judge: Option<&dyn jack_dynmem::JudgeTransport>,
        reply: &str,
    ) -> bool {
        let Some(judge) = judge else {
            return false;
        };
        if self.asked {
            return false;
        }
        self.asked = true;
        let context = contradiction_context(a, b, reply);
        let checks = contradiction_check();
        std::thread::scope(|scope| {
            scope
                .spawn(|| judge.judge(&context, &checks, None, CONTRADICTION_TIMEOUT_MS))
                .join()
                .ok()
                .flatten()
        })
        .and_then(|scores| scores.get(CONTRADICTION_CHECK).copied())
        .is_some_and(|probability| probability >= CONTRADICT_AT_OR_ABOVE)
    }
}

/// The kind of number, and the unit it was stated in.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A size, canonicalised to **bytes**.
    Size,
    /// A percentage, canonicalised to the number itself.
    Percent,
    /// A duration, canonicalised to **milliseconds**.
    Duration,
    /// A tally of a named thing, canonicalised to the number itself.
    Count,
}

/// One extracted figure: where it is, what it says, and what it is about.
#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    /// Byte offset of the number in the reply.
    pub start: usize,
    /// Byte offset just past the unit.
    pub end: usize,
    /// The figure as written, unit included — what the steer quotes back.
    pub raw: String,
    /// The canonical value (see [`Kind`]).
    pub value: f64,
    /// The kind this figure is.
    pub kind: Kind,
    /// The unit key: figures can only ever be compared within one key.
    pub unit: String,
    /// The word or two before the figure that say what it is about, lowercased.
    pub subject: String,
    /// Whether a tool result of this run backs it.
    pub measured: bool,
}

impl Claim {
    /// Whether this claim is written with the carried marker.
    ///
    /// A measured claim is normally left `~`-free — the mark exists to separate a figure read off a
    /// tool from one remembered, and a derivation is neither. The exception is the two kinds whose
    /// extraction is weakest ([`WEAK_KINDS`]): a bare duration or a bare tally is the shape most
    /// likely to match a tool by coincidence, so those are marked even when measured. That is the
    /// conservative direction — the read-out can still tell them apart (`measured=` is counted on
    /// its own), and the *steer* only ever quotes a genuinely conflicting pair, one of which was
    /// counted and so disagreed with its own tool.
    #[must_use]
    pub fn markable(&self) -> bool {
        !self.measured || WEAK_KINDS.contains(&self.kind)
    }

    /// The quantity key two claims must share to be compared at all: the unit, plus — for a
    /// count, where the noun *is* the thing — the noun.
    #[must_use]
    pub fn unit_key(&self) -> String {
        match self.kind {
            Kind::Count => format!("count:{}", self.unit),
            _ => self.unit.clone(),
        }
    }

    /// Whether these two claims are about the same quantity and disagree about it.
    ///
    /// Sizes, percentages and durations pair on the unit alone: "240 GB on disk" and "224G" name
    /// their subject in incomparable ways (`disk` against a command line), and the unit is already
    /// the narrow part of that. Counts pair on the noun as well, because one report can tally
    /// several different things in the same unit and "5 files / 3 directories" is not a conflict.
    /// A figure said twice with rounding between is not a conflict either ([`SAME_FIGURE`]).
    #[must_use]
    pub fn contradicts(&self, other: &Self) -> bool {
        if self.unit_key() != other.unit_key() || self.raw.trim() == other.raw.trim() {
            return false;
        }
        let (big, small) = if self.value >= other.value {
            (self.value, other.value)
        } else {
            (other.value, self.value)
        };
        !(big <= 0.0 || (big - small) / big <= SAME_FIGURE)
    }
}

/// The unit tables. Closed lists throughout: a unit the table does not carry is not extracted, and
/// an unextracted figure costs nothing (it is neither marked nor compared).
const SIZE_UNITS: &[(&str, f64)] = &[
    ("b", 1.0),
    ("byte", 1.0),
    ("bytes", 1.0),
    ("kb", 1e3),
    ("kib", 1024.0),
    ("kilobyte", 1e3),
    ("kilobytes", 1e3),
    ("mb", 1e6),
    ("mib", 1048576.0),
    ("megabyte", 1e6),
    ("megabytes", 1e6),
    ("gb", 1e9),
    ("gib", 1073741824.0),
    ("gigabyte", 1e9),
    ("gigabytes", 1e9),
    ("tb", 1e12),
    ("tib", 1099511627776.0),
    ("terabyte", 1e12),
    ("terabytes", 1e12),
];

/// Single letters are a size when they are written **against** the number (`224G`), the shape a
/// download report uses. Spaced single letters are ambiguous — `5 m` is five minutes — so they are
/// left to the duration table.
const SIZE_LETTERS: &[(&str, f64)] = &[("k", 1e3), ("m", 1e6), ("g", 1e9), ("t", 1e12)];

const DURATION_UNITS: &[(&str, f64)] = &[
    ("ms", 1.0),
    ("millisecond", 1.0),
    ("milliseconds", 1.0),
    ("s", 1e3),
    ("sec", 1e3),
    ("secs", 1e3),
    ("second", 1e3),
    ("seconds", 1e3),
    ("m", 60_000.0),
    ("min", 60_000.0),
    ("mins", 60_000.0),
    ("minute", 60_000.0),
    ("minutes", 60_000.0),
    ("h", 3_600_000.0),
    ("hr", 3_600_000.0),
    ("hrs", 3_600_000.0),
    ("hour", 3_600_000.0),
    ("hours", 3_600_000.0),
];

/// The nouns a bare number can count. Closed on purpose: "3 more" and "2 faster" are not tallies
/// anybody checks, and a count the code cannot name a unit for cannot be compared to anything.
const COUNT_NOUNS: &[&str] = &[
    "file",
    "files",
    "item",
    "items",
    "line",
    "lines",
    "row",
    "rows",
    "record",
    "records",
    "entry",
    "entries",
    "call",
    "calls",
    "task",
    "tasks",
    "test",
    "tests",
    "turn",
    "turns",
    "directory",
    "directories",
    "package",
    "packages",
    "commit",
    "commits",
    "warning",
    "warnings",
    "error",
    "errors",
    "worker",
    "workers",
    "job",
    "jobs",
    "archive",
    "archives",
];

/// The words that carry no subject of their own: skipping them is what lets "240 GB **on disk**"
/// name `disk` rather than `on`.
const SUBJECT_STOPWORDS: &[&str] = &[
    "the", "a", "an", "of", "on", "in", "to", "at", "for", "is", "was", "are", "were", "and",
    "with", "by", "from", "about", "than", "then", "total", "only", "just", "all", "over", "under",
];

/// Extract the figures from `text` and classify each against this run's `results`.
///
/// Pure: no clock, no lock, no environment. `results` are the run's tool results, which is the
/// only evidence a claim may be measured against.
#[must_use]
pub fn classify(text: &str, results: &[String]) -> Vec<Claim> {
    let measured = results.iter().flat_map(|r| figures(r)).collect::<Vec<_>>();
    let mut claims = figures(text);
    for claim in &mut claims {
        claim.measured = backed(claim, &measured);
    }
    claims
}

/// The one conflicting pair in `claims`, if there is one: the first in reading order whose partner
/// also exists. Only the first — one question, one steer.
#[must_use]
pub fn first_contradiction(claims: &[Claim]) -> Option<(&Claim, &Claim)> {
    for (i, claim) in claims.iter().enumerate() {
        for other in &claims[i + 1..] {
            if claim.contradicts(other) {
                return Some((claim, other));
            }
        }
    }
    None
}

/// `text` with every markable figure tagged ([`CARRIED_MARK`]) and every other left as written. A
/// figure already carrying the mark keeps exactly one.
#[must_use]
pub fn mark(text: &str, claims: &[Claim]) -> String {
    let mut out = String::with_capacity(text.len() + claims.len());
    let mut at = 0;
    for claim in claims.iter().filter(|claim| claim.markable()) {
        if claim.start < at || claim.start > text.len() {
            continue;
        }
        out.push_str(&text[at..claim.start]);
        if !text[..claim.start].ends_with(CARRIED_MARK) {
            out.push(CARRIED_MARK);
        }
        out.push_str(&text[claim.start..claim.end]);
        at = claim.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The one sentence the model is handed when two of its figures disagree.
#[must_use]
pub fn steer_message(a: &Claim, b: &Claim) -> String {
    format!(
        "This report states one quantity two ways: \"{}\" and \"{}\". At most one of them can be \
         right. Reconcile them before ending the turn — say which figure is the real one and where \
         it came from, or state plainly which is an estimate — and keep one number for that \
         quantity, not two.",
        a.raw.trim(),
        b.raw.trim()
    )
}

/// The one line the run writes, so an A/B can tell an arm that never extracted from one that
/// extracted and found everything measured.
#[must_use]
pub fn tag_line(claims: &[Claim], steered: bool) -> String {
    format!(
        "evidence-tag: claims={} measured={} carried={} action={}",
        claims.len(),
        claims.iter().filter(|claim| claim.measured).count(),
        claims.iter().filter(|claim| !claim.measured).count(),
        if steered { "steer" } else { "mark" }
    )
}

/// The judge's one question, as the check map a transport takes.
#[must_use]
pub fn contradiction_check() -> std::collections::BTreeMap<String, jack_dynmem::YesNoCheck> {
    std::collections::BTreeMap::from([(
        CONTRADICTION_CHECK.to_string(),
        jack_dynmem::YesNoCheck::new(
            "Do these two figures, taken from one report, state the same quantity and disagree \
             about it?",
            "both figures are about the same thing (two ways of measuring or counting it) and \
             differ by more than rounding or a unit conversion allows",
            "they are two DIFFERENT things that happen to share a unit (a downloaded size and a \
             size on disk, a file count and a directory count), or the difference is only \
             rounding",
        ),
    )])
}

/// The judge's context: the pair, plus the reply around them for the subject.
#[must_use]
pub fn contradiction_context(a: &Claim, b: &Claim, reply: &str) -> serde_json::Value {
    serde_json::json!({
        "first": a.raw.trim(),
        "first_subject": a.subject,
        "second": b.raw.trim(),
        "second_subject": b.subject,
        "reply": reply.chars().take(4000).collect::<String>(),
    })
}

/// Whether a claim is backed by the run's own figures: the same canonical value under the same
/// unit key, or plainly derivable from two of them.
fn backed(claim: &Claim, measured: &[Claim]) -> bool {
    let key = claim.unit_key();
    let same = measured
        .iter()
        .filter(|other| other.unit_key() == key)
        .map(|other| other.value)
        .collect::<Vec<_>>();
    // Stated outright, allowing for float error and for a report rounding what a tool gave it.
    if same.iter().any(|value| {
        (value - claim.value).abs() <= claim.value.abs() * SAME_FIGURE || value == &claim.value
    }) {
        return true;
    }
    // Derived: a total of, or a difference between, two measured values. Only pairs, and only for
    // the kinds where that arithmetic is the plain reading — a sum of sizes, a count of counts.
    if !matches!(claim.kind, Kind::Size | Kind::Count) {
        return false;
    }
    for (i, one) in same.iter().enumerate() {
        for two in &same[i + 1..] {
            if (one + two - claim.value).abs() <= claim.value.abs() * SAME_FIGURE + 0.5
                || (one - two - claim.value).abs() <= claim.value.abs() * SAME_FIGURE + 0.5
                || (two - one - claim.value).abs() <= claim.value.abs() * SAME_FIGURE + 0.5
            {
                return true;
            }
        }
    }
    false
}

/// Every figure in `text`, in reading order. Mechanical and narrow: a number only becomes a claim
/// when a unit the tables carry follows it.
fn figures(text: &str) -> Vec<Claim> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut claims: Vec<Claim> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].1.is_ascii_digit() || (i > 0 && is_word_char(chars[i - 1].1)) {
            i += 1;
            continue;
        }
        let start = chars[i].0;
        // The number itself: digits, and at most one decimal point between digits.
        let mut j = i;
        let mut value = String::new();
        let mut dots = 0;
        while j < chars.len() {
            let c = chars[j].1;
            if c.is_ascii_digit() {
                value.push(c);
                j += 1;
            } else if c == '.'
                && dots == 0
                && j + 1 < chars.len()
                && chars[j + 1].1.is_ascii_digit()
            {
                dots += 1;
                value.push(c);
                j += 1;
            } else {
                break;
            }
        }
        // The unit, glued (`224G`) or after one run of spaces (`240 GB`).
        let mut k = j;
        while k < chars.len() && chars[k].1 == ' ' {
            k += 1;
        }
        // Byte offsets throughout: `k` indexes `chars`, so it may never meet `text[..]` directly.
        let spaced = k > j;
        let word_start = chars.get(k).map_or(text.len(), |c| c.0);
        while k < chars.len() && (is_word_char(chars[k].1) || chars[k].1 == '%') {
            k += 1;
        }
        let word_end = chars.get(k).map_or(text.len(), |c| c.0);
        let word = text[word_start..word_end].to_ascii_lowercase();
        let Some((kind, unit, factor)) = unit_of(&word, spaced) else {
            i = j;
            continue;
        };
        let end = chars.get(k).map_or(text.len(), |c| c.0);
        claims.push(Claim {
            start,
            end,
            raw: text[start..end].to_string(),
            value: value.parse::<f64>().unwrap_or(0.0) * factor,
            kind,
            unit,
            subject: subject_before(text, start),
            measured: false,
        });
        i = k;
    }
    claims
}

/// The kind, unit key and canonicalising factor for a unit word, or `None` when it is not a unit.
///
/// `spaced` is what keeps a bare single letter honest: a size letter only counts when it is
/// written against the number (`224G`), so `5 m` stays five minutes rather than five megabytes.
fn unit_of(word: &str, spaced: bool) -> Option<(Kind, String, f64)> {
    if word == "%" {
        return Some((Kind::Percent, "%".to_string(), 1.0));
    }
    if word.is_empty() {
        return None;
    }
    if !spaced {
        if let Some((_, factor)) = SIZE_LETTERS.iter().find(|(unit, _)| *unit == word) {
            return Some((Kind::Size, "byte".to_string(), *factor));
        }
    }
    if let Some((_, factor)) = SIZE_UNITS.iter().find(|(unit, _)| *unit == word) {
        return Some((Kind::Size, "byte".to_string(), *factor));
    }
    if let Some((_, factor)) = DURATION_UNITS.iter().find(|(unit, _)| *unit == word) {
        return Some((Kind::Duration, "ms".to_string(), *factor));
    }
    if spaced && COUNT_NOUNS.contains(&word) {
        let noun = word.strip_suffix('s').unwrap_or(word).to_string();
        return Some((Kind::Count, noun, 1.0));
    }
    None
}

/// The word or two before `start` that say what the figure is about, lowercased and cleaned. Stops
/// at a unit, a stopword or the start of the sentence.
fn subject_before(text: &str, start: usize) -> String {
    let head = &text[..start];
    let mut words: Vec<String> = Vec::new();
    for raw in head.split_whitespace().rev() {
        let word = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_ascii_lowercase();
        if word.is_empty() || word.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let is_unit = unit_of(&word, true).is_some();
        if is_unit || SUBJECT_STOPWORDS.contains(&word.as_str()) {
            if words.len() >= 2 {
                break;
            }
            continue;
        }
        words.push(word);
        if words.len() >= 2 {
            break;
        }
    }
    words.reverse();
    words.join(" ")
}

/// Alphanumeric, plus the characters that glue a unit to its number in prose.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '`')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_a_typo_are_on_and_an_explicit_falsy_is_off() {
        for value in [
            None,
            Some(""),
            Some("  "),
            Some("of"),
            Some("2"),
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some(" yes "),
            Some("on"),
            Some("On"),
        ] {
            assert_eq!(
                EvidenceTagSetting::from_value(value),
                EvidenceTagSetting::On,
                "{value:?} must be On"
            );
        }
        for value in ["0", "false", "no", "off", "FALSE", " Off "] {
            assert_eq!(
                EvidenceTagSetting::from_value(Some(value)),
                EvidenceTagSetting::Off,
                "{value:?} must be Off"
            );
        }
        assert_eq!(
            EvidenceTagSetting::default(),
            EvidenceTagSetting::On,
            "the shipped default is ON"
        );
    }

    #[test]
    fn a_number_a_tool_reported_is_measured_and_one_it_did_not_is_carried() {
        let reply = "The archive is 240 GB on disk and 371 GB logical.";
        let results = vec!["total 240 GB written".to_string()];
        let claims = classify(reply, &results);
        let measured: Vec<&str> = claims
            .iter()
            .filter(|claim| claim.measured)
            .map(|claim| claim.raw.as_str())
            .collect();
        let carried: Vec<&str> = claims
            .iter()
            .filter(|claim| !claim.measured)
            .map(|claim| claim.raw.as_str())
            .collect();
        assert_eq!(measured, vec!["240 GB"]);
        assert_eq!(carried, vec!["371 GB"]);
        assert_eq!(
            mark(reply, &claims),
            "The archive is 240 GB on disk and ~371 GB logical."
        );
    }

    #[test]
    fn a_derived_total_is_measured_and_a_unit_of_unknown_kind_is_not() {
        // 116 + 124 is 240, which no single tool line states.
        let results = vec!["part 116 GB".to_string(), "part 124 GB".to_string()];
        let claims = classify("the total is 240 GB", &results);
        assert!(claims[0].measured, "a plain sum of two measured sizes");

        // A figure remembered from the brief is nobody's tool result.
        let claims = classify("we have 240 per axis", &[]);
        assert!(claims.is_empty(), "`per` is not a unit the tables carry");
    }

    #[test]
    fn two_figures_for_one_quantity_contradict_and_rounding_does_not() {
        let claims = classify("240 GB on disk against 224 GB", &[]);
        let (a, b) = first_contradiction(&claims).expect("240 against 224 contradicts");
        assert_eq!((a.raw.as_str(), b.raw.as_str()), ("240 GB", "224 GB"));

        let claims = classify("240 GB on disk against 240.4 GB", &[]);
        assert!(
            first_contradiction(&claims).is_none(),
            "a rounding difference is the same figure"
        );
    }

    #[test]
    fn counts_only_contradict_on_the_same_noun() {
        let claims = classify("5 files and 3 directories", &[]);
        assert!(first_contradiction(&claims).is_none());
        let claims = classify("5 files counted twice and 3 files", &[]);
        assert!(first_contradiction(&claims).is_some());
    }

    /// `§`, an em dash and Cyrillic are all multibyte, so each shifts the char index away from the
    /// byte offset. Before the fix the slice at `word_start` began mid-character (or too far right)
    /// and the panic was `byte index N is not a char boundary`, i.e. exit 101 on a plain answer.
    #[test]
    fn a_multibyte_char_before_a_figure_does_not_panic_and_tags_as_ascii() {
        for prefix in ["§ ", "— ", "обемът е ", "🚀 "] {
            for figure in ["224G", "240 GB", "5%"] {
                let reply = format!("{prefix}{figure} on disk");
                let claims = classify(&reply, &[]);
                assert_eq!(
                    claims.len(),
                    1,
                    "{reply:?} must still find exactly the one figure"
                );
                assert_eq!(
                    claims[0].raw, figure,
                    "{reply:?} must tag the same bytes as the ASCII case"
                );
            }
        }
    }

    /// The same mix reached through `mark`, which slices the answer at the claim's offsets: an
    /// answer is re-emitted with the marks around it, so a boundary panic there loses the reply.
    #[test]
    fn a_multibyte_answer_is_remarked_at_the_same_place_as_ascii() {
        let reply = "обемът е 240 GB on disk";
        let claims = classify(reply, &[]);
        assert_eq!(
            mark(reply, &claims),
            "обемът е ~240 GB on disk",
            "the mark lands before the figure and the multibyte prefix is restored intact"
        );

        // And with a second figure the marks land on both, past the multibyte prefix.
        let reply = "— 240 GB against 224G";
        let claims = classify(reply, &[]);
        assert!(
            first_contradiction(&claims).is_some(),
            "the pair still contradicts behind an em dash"
        );
        assert_eq!(mark(reply, &claims), "— ~240 GB against ~224G");
    }

    /// A multibyte char immediately ADJACENT to the digits, and one at the very end of the answer,
    /// are the two ends where the char index and the byte offset differ most.
    #[test]
    fn a_multibyte_char_against_the_figure_and_at_the_end_are_both_safe() {
        for reply in ["240 GB—", "240 GB обем", "§224G", "240 GB, обемът е 5%"] {
            let claims = classify(reply, &[]);
            assert!(!claims.is_empty(), "{reply:?} must still find its figures");
            let marked = mark(reply, &claims);
            assert!(
                marked.contains(CARRIED_MARK),
                "{reply:?} must carry the mark"
            );
            assert_eq!(
                marked.replace(CARRIED_MARK, ""),
                reply,
                "{reply:?} must come back intact around the mark"
            );
        }
    }
}
