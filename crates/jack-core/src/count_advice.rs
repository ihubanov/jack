//! #957 acting half: turn a bad count row into ONE line at the recovery seam.
//!
//! The counts have measured, in normal work, what the trial never measured: after some failures the
//! unchanged repeat fails again essentially always, and a changed call there does not. This module
//! reads those rows and says so — once, in front of the repeat, with the numbers.
//!
//! Everything here is code and arithmetic: no model, no similarity, no prose of a lesson. The switch
//! ([`ENV_REASONING_COUNTS_ACT`]) is OFF by default, so a run that sets nothing is unchanged; the
//! counting itself runs in both arms, which is what lets the A/B read both sides from the logs alone.
//!
//! ## The bar, and why every part of it exists
//!
//! Hundreds of `(key, kind)` pairs are compared, so at 1.96 some look bad by chance. A row acts only
//! when it is over **3 standard errors AND 10 points** against the rest of the SAME key, and only
//! where the better kind holds **20 taken in 5 sessions** — a hint nobody could have paid for is not
//! evidence. The floor of 6 taken in 2 tasks decides from when a row is counted and shown at all,
//! never from when it acts.
//!
//! Three exclusions hold on top of the bar:
//!
//! * a **catch-all key** (`unknown`/`other` in any part) is counted and shown but never acts;
//! * a **way round a guard** is counted and shown but never OFFERED as the better kind, at any
//!   numbers — it may be quicker and still goes round a safeguard;
//! * the advice is given only on an **exact key match**, and never for a kind the rest of the key
//!   already beats.

use crate::call_kind::Kind;
use crate::reasoning::CountRecord;

/// The switch's three values: the line is off, on, or drawn per turn.
///
/// `off` stays [`Default`], so a run that sets nothing is byte-for-byte the old run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CountsAct {
    /// The shipped arm: the counting runs, the line is not shown.
    #[default]
    Off,
    /// The line is always shown.
    On,
    /// The line is shown on a stable half of the turns ([`split_on`]).
    Split,
}

impl CountsAct {
    /// Whether this arm shows the line — `true` for `On` alone. `Split` is drawn per turn, so a
    /// caller that has no turn in hand gets `false` rather than a guess.
    #[must_use]
    pub fn always(self) -> bool {
        matches!(self, Self::On)
    }
}

/// The switch. Off and shipped that way: the note is an experiment until the A/B has run.
pub const ENV_REASONING_COUNTS_ACT: &str = "JACK_REASONING_COUNTS_ACT";

/// The switch's third value (#1021 review 4).
///
/// `on` and `off` set the arm for the whole PROCESS, so a comparison over them compares two lanes:
/// their models, their tasks, their days. `split` draws the arm per TURN instead, so one session is
/// its own control — the turns differ only by the draw.
pub const VALUE_SPLIT: &str = "split";

/// Whether `value` is the [`VALUE_SPLIT`] arm. Trimmed and case-insensitive, like [`truthy`].
#[must_use]
pub fn is_split(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(VALUE_SPLIT)
}

/// The arm drawn for one `(session, turn)` pair: `true` is the ON arm.
///
/// A STABLE hash, hand written as FNV-1a rather than taken from `std`, because the draw has to
/// survive a rebuild: `DefaultHasher`'s algorithm is not promised across Rust versions, and an arm
/// that changes under an unchanged log cannot be read back. FNV-1a is a fixed, published function.
///
/// The low bit is the coin. The session is hashed first so two lanes with the same turn numbers do
/// not draw in step, then the turn, so the turns of one session do not: each is a fresh byte run and
/// the avalanche of the byte-at-a-time loop reaches the bit that is read.
#[must_use]
pub fn split_on(session: &str, turn: u64) -> bool {
    const FNV_OFFSET: u64 = 0x0000_0000_cbf2_9ce4;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    // The turn is folded in through its decimal spelling rather than its bytes, so the hash does not
    // depend on the platform's byte order.
    let mut hash = FNV_OFFSET;
    for byte in session.bytes().chain(*b"/").chain(turn.to_string().bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    // A FINALISER, and it is not decoration: FNV-1a's low bit is only the XOR parity of the input
    // bytes, because the prime is odd and multiplying by an odd number preserves bit 0. Session and
    // turn hold the same digits in the invented pairs, so the parity cancelled and every one of a
    // thousand pairs drew the same way. These are the murmur3 avalanche steps, which spread the whole
    // hash into the low bit.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0x0000_0000_ff51_afd7);
    hash ^= hash >> 29;
    hash & 1 == 1
}

/// How many standard errors over the rest of the key a row must be. One-sided, not 1.96: the count
/// asks "is this worse", never "is it different".
pub const BAR_STANDARD_ERRORS: f64 = 3.0;

/// And how many points, so a huge `taken` cannot act on a difference nobody would notice.
pub const BAR_POINTS: f64 = 10.0;

/// The better kind's own floor — the GO's "20 taken in 5 sessions".
pub const BETTER_TAKEN: u64 = 20;
/// Sessions, not calls: five sessions is five separate tasks' worth of the same lesson.
pub const BETTER_SESSIONS: usize = 5;

/// The floor from which a row is COUNTED at all (spec §1.2, unchanged). It does not act on its own.
pub const ACT_TAKEN: u64 = 6;
/// And the breadth floor beside it: one long task must not make a row act.
pub const ACT_TASKS: usize = 2;

/// One line, ready to hand the model, and the kinds it stands between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice {
    /// What is handed over: the sentence with the numbers in it.
    pub line: String,
    /// The kind the line recommends, kept so the next call's outcome can be logged against it.
    pub better: Kind,
    /// The kind about to be repeated — the row the line is about.
    pub repeated: Kind,
}

/// One kind's share of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    /// The kind this share is for.
    pub kind: Kind,
    /// How often the kind was taken in this key.
    pub taken: u64,
    /// Of `taken`, how often the next call still failed.
    pub blocked: u64,
    /// The distinct sessions behind it — what makes a rate worth anything.
    pub sessions: usize,
    /// The distinct tasks, the same breadth rule one level down.
    pub tasks: usize,
}

impl Share {
    fn rate(&self) -> f64 {
        if self.taken == 0 {
            0.0
        } else {
            self.blocked as f64 / self.taken as f64
        }
    }
}

/// The plain shares of one key, one entry per kind, counting only the rows taken THROUGH a guard
/// (never round one) — a detour is never the thing recommended, so it may not set the bar either.
fn shares_for(rows: &[CountRecord], key: &str) -> Vec<Share> {
    let mut out: Vec<Share> = Vec::new();
    for row in rows
        .iter()
        .filter(|row| row.key == key && !row.around_guard)
    {
        let Some(kind) = Kind::parse(&row.kind) else {
            continue;
        };
        match out.iter_mut().find(|share| share.kind == kind) {
            Some(share) => {
                share.taken += row.taken;
                share.blocked += row.blocked;
                share.sessions = share.sessions.max(row.sessions.len());
                share.tasks = share.tasks.max(row.tasks.len());
            }
            None => out.push(Share {
                kind,
                taken: row.taken,
                blocked: row.blocked,
                sessions: row.sessions.len(),
                tasks: row.tasks.len(),
            }),
        }
    }
    out
}

/// One kind's share of one key, or a zero share when the kind is absent.
fn share_of(shares: &[Share], kind: Kind) -> Share {
    shares
        .iter()
        .find(|share| share.kind == kind)
        .copied()
        .unwrap_or(Share {
            kind,
            taken: 0,
            blocked: 0,
            sessions: 0,
            tasks: 0,
        })
}

/// Whether `about_to` is over the bar for `key`, and if so what beats it.
///
/// `None` is the whole of the "no loosening" rule: an unreached bar, a catch-all key, a row with no
/// better alternative and a key with no row at all all fall through to the shipped silence.
#[must_use]
pub fn advice(rows: &[CountRecord], key: &str, about_to: Kind) -> Option<Advice> {
    if crate::situation_key::catch_all(key) {
        return None;
    }
    let shares = shares_for(rows, key);
    let bad = share_of(&shares, about_to);
    if bad.taken < ACT_TAKEN || bad.tasks < ACT_TASKS {
        return None;
    }
    // **#1018 review (1)**: `stop` is out of the rest of the key. A stop has no next call, so its
    // `blocked` is always 0 and its rate always 0 — left in, one stop row at 500 taken drags the
    // rest's rate to nothing and nothing ever clears the bar again. Out, the rest is the kinds that
    // actually have a next call, which is what a repeat is being compared with.
    let rest_taken: u64 = shares
        .iter()
        .filter(|share| share.kind != about_to && share.kind != Kind::Stop)
        .map(|share| share.taken)
        .sum();
    let rest_blocked: u64 = shares
        .iter()
        .filter(|share| share.kind != about_to && share.kind != Kind::Stop)
        .map(|share| share.blocked)
        .sum();
    if rest_taken == 0 {
        return None;
    }
    let rate = bad.rate();
    let rest_rate = rest_blocked as f64 / rest_taken as f64;
    // Only a remainder that failed LESS is an answer to a kind that failed too often.
    if rest_rate >= rate {
        return None;
    }
    let se = (rate * (1.0 - rate) / bad.taken as f64
        + rest_rate * (1.0 - rest_rate) / rest_taken as f64)
        .sqrt();
    if se <= 0.0 {
        return None;
    }
    if (rate - rest_rate) / se < BAR_STANDARD_ERRORS || (rate - rest_rate) * 100.0 < BAR_POINTS {
        return None;
    }
    // The best OTHER kind that is itself worth paying for: lowest failure share, and only if it
    // clears its own floor. A bypass never wins here, because it is not in this list.
    //
    // **#1018 review (1)**: `stop` never wins either. Its rate is always 0, so as soon as it had 20
    // taken in 5 sessions `min_by` would pick it every time and the line would read "giving up the
    // step failed 0 of 24" beside a repeat that failed 30 of 30 — true, and useless, because a stop
    // is not a call anyone makes: it is the absence of one. The line is about what to DO instead, so
    // it offers only kinds that have a next call. The stop row keeps its own count untouched.
    let better = shares
        .iter()
        .filter(|share| {
            share.kind != about_to
                && share.kind != Kind::Stop
                && share.taken >= BETTER_TAKEN
                && share.sessions >= BETTER_SESSIONS
                && share.rate() < rate
        })
        .min_by(|left, right| left.rate().total_cmp(&right.rate()))?;
    Some(Advice {
        line: line(key, about_to, bad, better),
        better: better.kind,
        repeated: about_to,
    })
}

/// **#1018 review (4)** — the advice, at most ONCE per situation and turn.
///
/// [`advice`] on its own would fire on every failure of a key: a long turn with twenty failed
/// searches would carry the same sentence twenty times, and repeated failures of one situation add
/// nothing to it. `advised` is the turn's own record of situations already spoken for — the caller
/// keeps it for one turn, so a new turn starts clear.
///
/// A key is recorded only when it actually produced a line, so a situation below the bar is retried
/// on its next failure and can still be advised once it climbs over it.
#[must_use]
pub fn advise_once(
    rows: &[CountRecord],
    key: &str,
    repeated: Kind,
    advised: &mut std::collections::HashSet<String>,
) -> Option<Advice> {
    if advised.contains(key) {
        return None;
    }
    let found = advice(rows, key, repeated)?;
    advised.insert(key.to_string());
    Some(found)
}

/// The MEASUREMENT on its own, with both numbers in it — the first line.
///
/// No "you are about to repeat": it says what was measured, and nothing else. The situation is named
/// from the key so the reader knows which case it is about, and the two rates stand side by side
/// with their counts, so the claim can be checked against the table.
#[must_use]
pub fn line(key: &str, repeated: Kind, bad: Share, better: &Share) -> String {
    format!(
        "After {}, {} failed {} of {} times here; {} failed {} of {}.",
        situation(key),
        kind_words(repeated),
        bad.blocked,
        bad.taken,
        kind_words(better.kind),
        better.blocked,
        better.taken
    )
}

/// The arm as a word. One spelling, used by both lines of the pair, so the A/B's reader and the log
/// agree and neither line has to be told which run wrote it.
fn arm_word(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// **#957 shadow arm**: the advice line, written in BOTH arms.
///
/// With the switch on this is the situation the model is handed. With it off the SAME call reaches
/// the same decision off the same table and states it here instead, so the two arms count the same
/// situations by the same code and only the hand-over differs — which is what makes the A/B measure
/// the sentence rather than the counting.
#[must_use]
pub fn advised_line(on: bool, key: &str, repeated: Kind, better: Kind) -> String {
    format!(
        "counts-act: advised arm={} key={} repeated={} better={}",
        arm_word(on),
        key,
        repeated.as_str(),
        better.as_str(),
    )
}

/// **#957 acting half (4)**: the debug line that lets the A/B be read from the logs ALONE.
///
/// Written for the one call the line was handed to. `took` is the kind that call actually was, and it
/// is printed in full: the advice is "not again unchanged", so `followed` asks whether the call
/// differed from the repeated kind AT ALL — a narrow is as good as a change-approach, and only
/// repeating the same call is a `no`. `took` is beside it so the exact response can be read back
/// rather than inferred. `None` (a call fitting no kind) is `unknown`, never a silent `no`, because a
/// call the classifier could not place is not evidence against the line.
///
/// `on` is the arm, as on every other line of the pair: both arms write this line, and a reader must
/// be able to tell them apart without knowing which run wrote the file. `key` is repeated here so a
/// reader pairs the two lines by the SITUATION rather than by their order in a file that two
/// interleaved runs may be writing.
#[must_use]
pub fn outcome_line(
    on: bool,
    key: &str,
    repeated: Kind,
    better: Kind,
    took: Option<Kind>,
    failed_again: bool,
) -> String {
    format!(
        "counts-act-outcome arm={} key={} repeated={} better={} took={} followed={} failed_again={}",
        arm_word(on),
        key,
        repeated.as_str(),
        better.as_str(),
        took.map_or("unknown", Kind::as_str),
        match took {
            None => "unknown",
            Some(kind) if kind == repeated => "no",
            Some(_) => "yes",
        },
        if failed_again { "yes" } else { "no" },
    )
}

/// The situation in plain words, from the key's own closed parts — never the encoded key.
#[must_use]
pub fn situation(key: &str) -> String {
    let Some((tool, class, family)) = crate::situation_key::key_parts(key) else {
        return "this situation".to_string();
    };
    let actor = match (tool, family) {
        ("bash", "search") => "a search".to_string(),
        ("bash", "unknown" | "other") => "a shell call".to_string(),
        (tool, _) => format!("{} {}", article(plain_tool(tool)), plain_tool(tool)),
    };
    format!("{actor} {}", plain_class(class))
}

fn article(word: &str) -> &'static str {
    if word.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}

/// The tool in a person's words.
fn plain_tool(tool: &str) -> &str {
    match tool {
        "grep" => "search",
        "glob" => "file search",
        "bash-output" => "shell output read",
        "mcp/server" => "server",
        other => other,
    }
}

/// The failure in a person's words. A class not listed stays its own word rather than "unknown".
fn plain_class(class: &str) -> String {
    match class {
        "file-not-read" => "whose file had not been read".to_string(),
        "file-stale" => "whose file had gone stale".to_string(),
        "file-not-found" => "whose file did not exist".to_string(),
        "file-out-of-scope" => "outside the allowed scope".to_string(),
        "edit-no-match" => "whose text did not match".to_string(),
        "nonzero-exit" => "that exited nonzero".to_string(),
        "invalid-call" => "with an invalid call".to_string(),
        "no-match" => "that found no match".to_string(),
        "timeout" => "that timed out".to_string(),
        "empty" => "that came back empty".to_string(),
        other => format!("that failed ({other})"),
    }
}

/// What a kind is called in a sentence.
#[must_use]
pub fn kind_words(kind: Kind) -> &'static str {
    match kind {
        Kind::Retry => "the same call unchanged",
        Kind::Narrow => "a narrowed call",
        Kind::ChangeApproach => "a changed approach",
        Kind::Stop => "giving up the step",
    }
}

/// One table row, so the reader and the CLI agree on what "bad" means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadRow {
    /// The situation, plain.
    pub situation: String,
    /// The kind that keeps failing there.
    pub repeated: Kind,
    /// How often it was tried there, and how often that failed again.
    pub taken: u64,
    /// Of `taken`, the ones that failed again.
    pub blocked: u64,
    /// The distinct sessions behind it.
    pub sessions: usize,
    /// The better kind and its own numbers, when one clears the bar.
    pub better: Option<Share>,
    /// The encoded key, for a reader who wants to grep it.
    pub key: String,
}

/// Every key whose rows are over the bar, worst first — the table behind `jack lessons --bad`.
///
/// The qualifier the stingy [`advice`] adds — "am I about to do this kind" — is dropped here on
/// purpose: the reader wants the whole catalogue of bad rows, and the kind is named in the row.
#[must_use]
pub fn bad_rows(rows: &[CountRecord]) -> Vec<BadRow> {
    let mut keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    let mut out: Vec<(f64, BadRow)> = Vec::new();
    for key in keys {
        if crate::situation_key::catch_all(key) {
            continue;
        }
        let shares = shares_for(rows, key);
        for share in &shares {
            let Some(found) = advice(rows, key, share.kind) else {
                continue;
            };
            let better = share_of(&shares, found.better);
            out.push((
                share.rate() - better.rate(),
                BadRow {
                    situation: situation(key),
                    repeated: share.kind,
                    taken: share.taken,
                    blocked: share.blocked,
                    sessions: share.sessions,
                    better: Some(better),
                    key: key.to_string(),
                },
            ));
        }
    }
    out.sort_by(|left, right| right.0.total_cmp(&left.0));
    out.into_iter().map(|(_, row)| row).collect()
}

/// The whole table as a person reads it: plain words, best first, and what would act.
#[must_use]
pub fn render(rows: &[CountRecord]) -> String {
    let bad = bad_rows(rows);
    if bad.is_empty() {
        return "No situation is over the bar yet.".to_string();
    }
    let mut out = String::new();
    for (position, row) in bad.iter().enumerate() {
        out.push_str(&format!(
            "{}. After {}\n   {} failed {} of {} times, in {} sessions.\n",
            position + 1,
            row.situation,
            kind_words(row.repeated),
            row.blocked,
            row.taken,
            row.sessions
        ));
        match row.better {
            Some(better) => out.push_str(&format!(
                "   instead: {} — {} of {} failed, in {} sessions.  [{}]\n",
                kind_words(better.kind),
                better.blocked,
                better.taken,
                better.sessions,
                row.key
            )),
            None => out.push_str("   instead: nothing clears the bar yet.\n"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasoning::COUNT_FROM_LOGS;

    fn row(key: &str, kind: Kind, taken: u64, blocked: u64, sessions: usize) -> CountRecord {
        CountRecord {
            key: key.to_string(),
            kind: kind.as_str().to_string(),
            around_guard: false,
            taken,
            blocked,
            tasks: (0..sessions.max(ACT_TASKS))
                .map(|n| format!("task-{n}"))
                .collect(),
            sessions: (0..sessions).map(|n| format!("session-{n}")).collect(),
            newest: 1,
            from: COUNT_FROM_LOGS.to_string(),
        }
    }

    const NOT_READ: &str = "edit/file-not-read/unknown";
    const SEARCH: &str = "bash/nonzero-exit/search";

    /// The shipped arm: a near-total repeat against a healthy alternative acts, and the line carries
    /// both counts.
    #[test]
    fn a_repeat_over_the_bar_acts_with_both_numbers() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
            row(NOT_READ, Kind::Narrow, 70, 60, 25),
        ];
        let found = advice(&rows, NOT_READ, Kind::Retry).expect("acts");
        assert_eq!(found.better, Kind::ChangeApproach);
        assert_eq!(
            found.line,
            "After an edit whose file had not been read, the same call unchanged failed 30 of 30 \
             times here; a changed approach failed 105 of 4786."
        );
        // The second line is gone (#1018 review 2): the call is already decided by the time it is
        // seen, and the text would stand before the tool_result in the same message.
    }

    /// **#1018 review (1)**: a `stop` row never wins the "instead", and is out of the rest.
    ///
    /// A stop's rate is always 0 (it has no next call, so nothing can be `blocked`), so once it has
    /// 20 taken in 5 sessions `min_by` takes it and the line reads "giving up the step failed 0 of
    /// 500" beside a repeat that failed 30 of 30 — true, and useless.
    #[test]
    fn a_big_stop_row_never_becomes_the_better_kind() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::Stop, 500, 0, 40),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
        ];
        let found = advice(&rows, NOT_READ, Kind::Retry).expect("acts");
        assert_eq!(
            found.better,
            Kind::ChangeApproach,
            "the stop row is bigger and has a perfect rate, and is still not the answer"
        );
        assert_eq!(
            found.line,
            "After an edit whose file had not been read, the same call unchanged failed 30 of 30 \
             times here; a changed approach failed 105 of 4786.",
            "the stop row's 500 taken is not in the rest either, so it cannot dilute the rate"
        );
    }

    /// **#1018 review (4)**: the same situation is ADVised once for the turn, not once per failure.
    ///
    /// A turn with twenty failed searches otherwise carries the identical sentence twenty times.
    /// Only a key that actually produced a line is recorded, so a situation still below the bar is
    /// asked again on its next failure and can be advised once it climbs over it.
    #[test]
    fn a_situation_is_advised_once_per_turn() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
        ];
        let mut advised = std::collections::HashSet::new();
        assert!(
            advise_once(&rows, NOT_READ, Kind::Retry, &mut advised).is_some(),
            "the first failure of the situation speaks"
        );
        assert_eq!(
            advise_once(&rows, NOT_READ, Kind::Retry, &mut advised),
            None,
            "the twentieth failure of the same situation says nothing more"
        );
        // A different situation still gets its own line in the same turn.
        let other = [
            row(SEARCH, Kind::Retry, 37, 37, 7),
            row(SEARCH, Kind::ChangeApproach, 1280, 76, 64),
        ];
        assert!(advise_once(&other, SEARCH, Kind::Retry, &mut advised).is_some());
        // A situation that yields NO line is not recorded, so its next failure is asked again.
        let mut fresh = std::collections::HashSet::new();
        let thin = [
            row(NOT_READ, Kind::Retry, 3, 3, 2),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
        ];
        assert_eq!(advise_once(&thin, NOT_READ, Kind::Retry, &mut fresh), None);
        assert!(
            !fresh.contains(NOT_READ),
            "below the bar, the key stays open for its next failure"
        );
    }

    /// A stop row with NOTHING else to compare against still fails to act — there is no call to
    /// offer — rather than offering the stop back to itself.
    #[test]
    fn a_stop_only_key_offers_nothing() {
        let rows = [
            row(NOT_READ, Kind::Retry, 40, 40, 20),
            row(NOT_READ, Kind::Stop, 500, 0, 40),
        ];
        assert_eq!(advice(&rows, NOT_READ, Kind::Retry), None);
    }

    /// The second row of the measured table, through the family part of the key.
    #[test]
    fn a_search_that_exited_nonzero_is_named_as_one() {
        let rows = [
            row(SEARCH, Kind::Retry, 37, 37, 7),
            row(SEARCH, Kind::ChangeApproach, 1280, 76, 64),
            row(SEARCH, Kind::Narrow, 8340, 571, 64),
        ];
        let found = advice(&rows, SEARCH, Kind::Retry).expect("acts");
        assert_eq!(
            found.line,
            "After a search that exited nonzero, the same call unchanged failed 37 of 37 times here; \
             a changed approach failed 76 of 1280."
        );
    }

    /// The switch is off in every run that does not set it.
    #[test]
    fn the_switch_is_off_by_default() {
        let off = crate::reasoning::ReasoningSettings::from_get(|_| None);
        assert_eq!(off.counts_act, CountsAct::Off);
        let on = crate::reasoning::ReasoningSettings::from_get(|key| {
            (key == ENV_REASONING_COUNTS_ACT).then(|| "1".to_string())
        });
        assert_eq!(on.counts_act, CountsAct::On);
    }

    /// #1021 review 4: `split` is a THIRD value and not a truthy spelling — `truthy` reads it as
    /// off, because it is neither `1` nor `true`.
    #[test]
    fn split_is_its_own_value() {
        for spelling in ["split", "SPLIT", " split "] {
            let settings = crate::reasoning::ReasoningSettings::from_get(|key| {
                (key == ENV_REASONING_COUNTS_ACT).then(|| (*spelling).to_string())
            });
            assert_eq!(
                settings.counts_act,
                CountsAct::Split,
                "`{spelling}` must parse as the split arm, not fall through to off"
            );
        }
        // The two documented spellings still mean what they meant, and `split` has no answer
        // without a turn in hand, so it is not `always`.
        assert!(!CountsAct::Off.always());
        assert!(CountsAct::On.always());
        assert!(!CountsAct::Split.always());
    }

    /// ROW 1 of review 4: the same session and turn give the same arm, every time.
    #[test]
    fn a_split_draw_is_stable_for_one_session_and_turn() {
        for turn in 0..50 {
            let first = split_on("6ab12217-0b63-4795-8c86-af40794cd82a", turn);
            for _ in 0..5 {
                assert_eq!(
                    split_on("6ab12217-0b63-4795-8c86-af40794cd82a", turn),
                    first,
                    "turn {turn} drew {first} once and something else after"
                );
            }
        }
    }

    /// ROW 2 of review 4: over invented pairs the draw is FAIR — 45 to 55 percent on.
    #[test]
    fn a_split_draw_is_about_half_on() {
        let mut on = 0u32;
        let total = 1000u32;
        for pair in 0..total {
            if split_on(&format!("session-{pair}"), u64::from(pair)) {
                on += 1;
            }
        }
        assert!(
            (45..=55).contains(&(on * 100 / total)),
            "{on} of {total} pairs drawn on: outside 45 to 55 percent"
        );
    }

    /// The other half of row 2, and the point of the arm: one SESSION does not draw the same way
    /// every turn — otherwise the split would be a per-process switch with extra steps.
    #[test]
    fn one_session_draws_both_ways_across_its_turns() {
        let drawn: Vec<bool> = (0..40).map(|turn| split_on("one-session", turn)).collect();
        assert!(drawn.iter().any(|on| *on), "never on: {drawn:?}");
        assert!(drawn.iter().any(|on| !*on), "never off: {drawn:?}");
    }

    #[test]
    fn a_kind_with_no_row_at_all_says_nothing() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
        ];
        assert!(advice(&rows, NOT_READ, Kind::Stop).is_none());
    }

    /// A kind the rest of the key fails MORE than is not a bad kind, at any numbers.
    #[test]
    fn a_kind_better_than_the_rest_says_nothing() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
            row(NOT_READ, Kind::Narrow, 70, 60, 25),
        ];
        assert!(advice(&rows, NOT_READ, Kind::ChangeApproach).is_none());
    }

    #[test]
    fn a_key_that_is_not_there_acts_on_nothing() {
        let rows = [row(NOT_READ, Kind::Retry, 30, 30, 15)];
        assert!(advice(&rows, "read/nonzero-exit/path", Kind::Retry).is_none());
    }

    /// A catch-all key is counted and shown, and never acts.
    #[test]
    fn a_catch_all_key_never_acts() {
        let key = "agent/unknown/unknown";
        let rows = [
            row(key, Kind::Retry, 400, 380, 40),
            row(key, Kind::ChangeApproach, 3000, 30, 60),
        ];
        assert!(advice(&rows, key, Kind::Retry).is_none());
        assert!(bad_rows(&rows).is_empty(), "the reader leaves it out too");
    }

    /// A way round a guard is never the offered kind and never sets the bar.
    #[test]
    fn a_way_round_a_guard_is_never_offered() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
            // The shell route looks better than anything and must still lose.
            CountRecord {
                around_guard: true,
                ..row(NOT_READ, Kind::ChangeApproach, 900, 1, 60)
            },
        ];
        assert_eq!(
            advice(&rows, NOT_READ, Kind::Retry).map(|found| found.better),
            Some(Kind::ChangeApproach)
        );
        let shares = shares_for(&rows, NOT_READ);
        assert_eq!(
            shares.len(),
            2,
            "one share per kind, the marked row dropped"
        );
        assert!(
            !shares.iter().any(|share| share.taken == 900),
            "the marked row is not counted into the plain share"
        );
    }

    /// Every part of the bar holds on its own: ten points without three errors stays silent, and
    /// three errors with ten points is the control that acts.
    #[test]
    fn both_halves_of_the_bar_are_needed() {
        let thin = [
            row(NOT_READ, Kind::Retry, 100_000, 9_000, 50),
            row(NOT_READ, Kind::ChangeApproach, 100_000, 8_000, 50),
        ];
        assert!(
            advice(&thin, NOT_READ, Kind::Retry).is_none(),
            "one point, however many calls, is not worth a line"
        );
        let wide = [
            row(NOT_READ, Kind::Retry, 100_000, 20_000, 50),
            row(NOT_READ, Kind::ChangeApproach, 100_000, 8_000, 50),
        ];
        assert!(advice(&wide, NOT_READ, Kind::Retry).is_some());
    }

    /// A better kind nobody paid for is no better kind.
    #[test]
    fn the_better_kind_needs_its_own_floor() {
        let few = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 19, 0, 9),
        ];
        assert!(advice(&few, NOT_READ, Kind::Retry).is_none(), "19 taken");
        let narrow = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 900, 1, 4),
        ];
        assert!(
            advice(&narrow, NOT_READ, Kind::Retry).is_none(),
            "4 sessions"
        );
    }

    /// A row below the counting floor is shown nowhere and acts on nothing.
    #[test]
    fn a_row_below_the_floor_is_silent() {
        let rows = [
            row(NOT_READ, Kind::Retry, 5, 5, 5),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
        ];
        assert!(advice(&rows, NOT_READ, Kind::Retry).is_none());
    }

    /// **#957 acting half (4)**: the outcome line, so the A/B is readable from the logs alone.
    ///
    /// `took` is always printed, so the exact response can be read back rather than inferred. The
    /// classifier returns `None` for a call fitting no kind, and that is `unknown`, never a silent
    /// `no` — an unplaceable call is not evidence against the line. `followed` asks only whether the
    /// call differed from the repeated kind at all (#1018 review 3): the advice is "not again
    /// unchanged", so a narrowed call is as good as a changed approach.
    #[test]
    fn the_outcome_line_names_both_facts_for_the_next_call() {
        assert_eq!(
            outcome_line(
                true,
                NOT_READ,
                Kind::Retry,
                Kind::ChangeApproach,
                Some(Kind::ChangeApproach),
                false
            ),
            "counts-act-outcome arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach took=change-approach followed=yes failed_again=no"
        );
        assert_eq!(
            outcome_line(
                true,
                NOT_READ,
                Kind::Retry,
                Kind::ChangeApproach,
                Some(Kind::ChangeApproach),
                true
            ),
            "counts-act-outcome arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach took=change-approach followed=yes failed_again=yes"
        );
        assert_eq!(
            outcome_line(
                true,
                NOT_READ,
                Kind::Retry,
                Kind::ChangeApproach,
                Some(Kind::Retry),
                true
            ),
            "counts-act-outcome arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach took=retry followed=no failed_again=yes"
        );
        // **#1018 review (3)**: a narrow is NOT the kind the advice named, and still counts as
        // followed — it is not the repeated call, which is all the sentence asks for.
        assert_eq!(
            outcome_line(
                true,
                NOT_READ,
                Kind::Retry,
                Kind::ChangeApproach,
                Some(Kind::Narrow),
                false
            ),
            "counts-act-outcome arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach took=narrow followed=yes failed_again=no"
        );
        assert_eq!(
            outcome_line(
                true,
                NOT_READ,
                Kind::Retry,
                Kind::ChangeApproach,
                None,
                false
            ),
            "counts-act-outcome arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach took=unknown followed=unknown failed_again=no"
        );
    }

    /// **#957 shadow arm**: the OFF arm writes the same line, and says so — the two arms are told
    /// apart by `arm=` ALONE, so a reader never has to know which run wrote the file, and the pair
    /// of lines agrees even when the switch is flipped between them.
    #[test]
    fn the_off_arm_writes_the_same_lines_with_its_own_arm() {
        assert_eq!(
            advised_line(false, NOT_READ, Kind::Retry, Kind::ChangeApproach),
            "counts-act: advised arm=off key=edit/file-not-read/unknown repeated=retry \
             better=change-approach"
        );
        assert_eq!(
            advised_line(true, NOT_READ, Kind::Retry, Kind::ChangeApproach),
            "counts-act: advised arm=on key=edit/file-not-read/unknown repeated=retry \
             better=change-approach"
        );
        // The outcome line carries the same arm word, so the pair cannot disagree.
        assert!(outcome_line(
            false,
            NOT_READ,
            Kind::Retry,
            Kind::ChangeApproach,
            None,
            false
        )
        .contains("arm=off"));
    }

    #[test]
    fn the_reader_puts_the_worst_first_and_says_what_would_act() {
        let rows = [
            row(NOT_READ, Kind::Retry, 30, 30, 15),
            row(NOT_READ, Kind::ChangeApproach, 4786, 105, 64),
            row(SEARCH, Kind::Retry, 10, 8, 6),
            row(SEARCH, Kind::ChangeApproach, 2000, 40, 44),
        ];
        let table = render(&rows);
        let edit_at = table.find("an edit").expect("the edit row is shown");
        let search_at = table.find("a search").expect("the search row is shown");
        assert!(edit_at < search_at, "the worse row (30 of 30) comes first");
        assert!(table.contains("instead: a changed approach"));
        assert!(table.contains(&format!("[{NOT_READ}]")));
        assert!(
            !table.contains("You are about to repeat"),
            "plain words, not a steer"
        );
    }

    #[test]
    fn an_empty_table_says_so() {
        assert_eq!(render(&[]), "No situation is over the bar yet.");
    }
}
