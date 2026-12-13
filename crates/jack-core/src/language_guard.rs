//! **#515 — the reply-language guard.**
//!
//! The `# Language` anchor (P-14) states the session's response language and is re-asserted as the
//! last system bytes on every model call, and the drift STILL happens: the architect lane wrote 171
//! of 593 assistant texts in Chinese with no Chinese in the input, flips back and forth mid-session,
//! and beat both the anchor and a plain in-conversation instruction ("Write your updates in
//! English"). The operator ruling is therefore that the reply language is enforced in **code**, not
//! with another instruction.
//!
//! **The judge is Hunch**, and the action is **redo** (2026-11-17 ruling, superseding the earlier
//! script-ratio + one-line-steer design). After every assistant text turn, and *before* the text is
//! shown or saved, Hunch answers one question: *is this reply in a language other than the one the
//! user expects?* On **yes** the turn is regenerated in the expected language — the wrong-language
//! text is discarded and never shown, with no marker and no asking. One redo per turn; if the redo
//! is still wrong the text is shown WITH a visible marker, because silence is the one outcome the
//! ruling forbids.
//!
//! Three pieces live here, and only the second needs a model:
//!
//! - the **foreign-script share** ([`foreign_share_of`], [`foreign_share`]) — the measurement. It is
//!   taken over the reply's **visible prose** ([`strip_code`] runs first), so quoted code and output
//!   cannot be mistaken for the reply's own language. [`same_script`] is the whole-set predicate
//!   beside it for a caller that only wants "entirely within the session's script".
//! - the **#710 deterministic decision** on that share, made at both ends of the scale. At `0.0` the
//!   reply is wholly in the session's script and the Hunch call is skipped (the allowed cost guard);
//!   at or above [`FOREIGN_SHARE_CATCH`] the reply is mostly foreign and is caught with no model,
//!   which [`dominant_is_foreign`] names. #710 added the second half because the only decision used
//!   to be the Hunch call, so a lane with an unreachable judge kept EVERY drifted reply: the evidence
//!   was computed and thrown away.
//! - [`check`] — ask Hunch about the ambiguous middle. Every real decision (a Bulgarian user, mixed
//!   code and prose, a quoted foreign passage) is Hunch's, because a script count cannot tell an
//!   expected language from an accidental one.
//!
//! The guard is **fail-open in the one direction that matters**: a judge that cannot answer never
//! discards a reply. Refusing a good answer because Hunch was down would be a worse failure than the
//! drift itself, so `None` means "let it through".
//!
//! ## #806 — the correction, and why it is a switch
//!
//! In a long folded session DeepSeek drifted into Chinese for several turns with the directive
//! present and correct: the directive rides the tail, but the fold's own context buries it. #806
//! makes a catch carry the remedy — the regenerated request **restates** the `<response-language>`
//! directive at the absolute end of the request, where a long-context model weighs it most — and
//! the operator gets a visible `-!- language drift corrected` notice ([`corrected_notice`]). The
//! #515 one-redo bound is unchanged: a second drift ships MARKED with [`uncorrected_notice`], so
//! the correction can never loop.
//!
//! It ships **ON** ([`CorrectionSettings`]), and an explicit falsy value is the opt-out. With the
//! switch off nothing extra is appended and a redo's request is byte-identical to the pre-#806
//! path.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::ContentBlock;
use serde_json::json;

/// The env switch that arms the correction (#806): `JACK_LANGUAGE_DRIFT_REDO`, in the same family
/// as the neighbouring gates `JACK_VERIFY_GATE` and `JACK_FORWARD_INTENT_CONTINUE`.
pub const CORRECTION_ENV: &str = "JACK_LANGUAGE_DRIFT_REDO";

/// Whether a caught drift is corrected (#806). On by default (#76); see the module note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorrectionSettings {
    /// Whether a caught drift is regenerated with the directive restated at the request's end.
    pub correct: bool,
}

impl Default for CorrectionSettings {
    /// The `Default` impl tracks the shipped policy (#76): a derived `Default` would have made it
    /// the OFF value by accident, because the field is a bare `bool`.
    fn default() -> Self {
        Self::install_default()
    }
}

impl CorrectionSettings {
    /// The install policy: **ON** (#76).
    #[must_use]
    pub fn install_default() -> Self {
        Self { correct: true }
    }

    /// Resolve the switch from the environment. An explicit falsy spelling (`0`, `false`, `no`,
    /// `off`) is the opt-out; unset, empty and every unrecognised value stay on.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            correct: get(CORRECTION_ENV).is_none_or(|value| promoted(&value)),
        }
    }

    /// Whether the correction is armed.
    #[must_use]
    pub fn is_on(self) -> bool {
        self.correct
    }

    /// Armed, for a call site that resolved the switch another way.
    #[must_use]
    pub fn on() -> Self {
        Self { correct: true }
    }

    /// Explicitly disarmed — the shipped default, spelled out where a test asserts the off path.
    #[must_use]
    pub fn off() -> Self {
        Self { correct: false }
    }
}

/// The #76 promotion rule: only an explicit falsy spelling — `0`, `false`, `no`, `off` — is the
/// opt-out, so unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// The `-!-` prefix both correction notices open with, so a reader (and a test) can recognise the
/// family without matching each sentence.
pub const DRIFT_NOTICE_PREFIX: &str = "-!- language drift corrected";

/// The visible notice a CORRECTED drift posts (#806 item 3), so the correction is something the
/// operator sees rather than a silent swap of the text under their eyes.
///
/// `wrong` is the script the reply came back in ([`dominant_script`]); `language` is the session
/// language it is being regenerated into, or `None` when no name resolves — the ruling forbids
/// silence, so the un-named case still speaks.
#[must_use]
pub fn corrected_notice(wrong: char, language: Option<&str>) -> String {
    let seen = script_name(wrong);
    match language {
        Some(language) => format!(
            "{DRIFT_NOTICE_PREFIX} — the reply came back in {seen}; regenerating it in {language}"
        ),
        None => format!(
            "{DRIFT_NOTICE_PREFIX} — the reply came back in {seen}; regenerating it in the session \
             language"
        ),
    }
}

/// The notice for a drift the spent redo could not fix (#806 item 4): never loop, ship it marked.
#[must_use]
pub fn uncorrected_notice(wrong: char) -> String {
    format!(
        "{DRIFT_NOTICE_PREFIX} — the reply came back in {seen} again and is shown marked; the one \
         redo is spent",
        seen = script_name(wrong)
    )
}

/// The human name of a script class, shared by [`marker`] and the notices.
fn script_name(script: char) -> &'static str {
    match script {
        'H' => "Chinese",
        'K' => "Japanese",
        'G' => "Korean",
        'C' => "Cyrillic",
        'D' => "Greek",
        _ => "a non-session language",
    }
}

/// The session's guard counters, parked here so the in-session `vitals` watch can read them (#710).
///
/// The watch lives in another crate and must read the counters WHILE the session runs; the agent's
/// tally sits behind its own handle, which the watch cannot reach. The agent parks a second handle
/// to the same `Arc` here, so both sides read one count rather than a copy.
static LIVE_STATS: Mutex<Option<Arc<Mutex<GuardStats>>>> = Mutex::new(None);

/// A snapshot of the live guard counters for the in-session `vitals` watch, or `None` when no
/// session registered — under a fresh `jack vitals` process there is no session to watch, and the
/// row then SKIPs rather than reporting a healthy-looking zero.
///
/// A poisoned lock is recovered rather than reported: a panicked writer cannot un-count a turn that
/// already happened, and losing the whole row to it would be worse than reading the counters.
#[must_use]
pub fn live_stats() -> Option<GuardStats> {
    let handle = {
        let live = LIVE_STATS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(live.as_ref()?)
    };
    // Bound, not inlined: the guard is a temporary that would otherwise outlive `handle`.
    let stats = *handle
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(stats)
}

/// Publish `stats` as the live counters. Last writer wins: a lane that rebuilds its agent gets the
/// newer tally rather than a stale one's.
pub fn register_live_stats(stats: Arc<Mutex<GuardStats>>) {
    *LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(stats);
}

/// Forget the live handle. Test-only: one process runs several cases, a real session registers once.
#[cfg(test)]
pub fn clear_live_stats() {
    *LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    SESSION_EXIT_EMITTED.store(false, Ordering::Release);
}

/// Whether this session has already written its drift line at exit (#710).
///
/// The session-end site can legitimately run twice for one process (the `-p` tail and the held
/// driver's, and a terminal-error path as well), and a count repeated N times is noise an operator
/// has to de-duplicate by eye. A process-wide guard makes "exactly once" structural instead of a
/// property of the call sites staying single — the same reasoning as `dynmem::DenseExitLine`, and
/// the same reason it is not left to the caller.
static SESSION_EXIT_EMITTED: AtomicBool = AtomicBool::new(false);

/// The session-exit drift line, written at most once per process.
///
/// #710 asks for drift EVENTS to be counted at the exit summary, not only in a trace log the
/// operator must have turned on. This is that count, in the guard's own line shape so the exit line,
/// the `--debug` line and the `vitals` row are greppable with one pattern.
///
/// Silent when nothing was inspected: a session that never had a reply checked has no rate to
/// report, and a row of zeroes would read as "measured, no drift" rather than "not measured".
/// Returns whether a line was written.
pub fn emit_session_exit(stats: GuardStats) -> bool {
    if stats.checked == 0 {
        return false;
    }
    if SESSION_EXIT_EMITTED.swap(true, Ordering::AcqRel) {
        return false;
    }
    jack_provider::debug::log(&stats.debug_line());
    true
}

/// The single yes/no check the guard asks. One question, phrased so a *yes* is the action the
/// caller takes (discard and redo), never a "no" that has to be inverted at the call site.
pub const FOREIGN_LANGUAGE_CHECK: &str = "reply_language_mismatch";

/// Budget for one guard call. Sized like the content gate's axis call: a cold judge spawn plus a
/// short answer fits, while a dead judge must not become a per-turn stall on the reply path.
pub const GUARD_TIMEOUT_MS: u64 = 10_000;

/// How much of the user's own text the judge is given. The expectation is set by what the user
/// writes, and a handful of recent turns carries it; the whole transcript would spend the budget
/// proving the same point and would let earlier harness text outweigh the user.
const USER_CONTEXT_CHARS: usize = 2_000;

/// The one-line steer a discarded turn is regenerated under. It names the failure and asks for the
/// same answer again — it does NOT ask a question, and it is not shown to the user.
pub const REDO_STEER: &str = "[language] Your last reply was discarded: it was written in a \
language the user does not read. Write that same answer again, in the session's language.";

/// The check Hunch is asked. `yes_if` names the drift this guard exists for and the near-misses
/// that are NOT it (code, quoted output, a proper noun) so a model-heavy reply does not read as
/// foreign; `no_if` names the case a script counter would get wrong — the user genuinely writing in
/// another language.
#[must_use]
pub fn check() -> YesNoCheck {
    YesNoCheck::new(
        "Is this assistant reply written in a language other than the one the user expects?",
        "the reply's prose is in a language the user's own messages do not use — e.g. the user \
         writes English and the reply is Chinese",
        "the reply is in the language the user writes, OR it is in another language because the \
         user writes in that language, OR the only foreign characters are inside code, file paths, \
         command output, identifiers, or quoted material",
    )
}

/// The verdict of one guard call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The reply is in the expected language — keep it.
    Keep,
    /// The reply is in the same script as the user's own text, so no model was asked. Kept, and
    /// counted apart from a judged [`Self::Keep`] because it is the cost guard's saving, not a
    /// decision: reporting the two as one number would hide how often the guard was free.
    Skipped,
    /// The reply is in a language the user does not expect — discard it and redo once.
    Mismatch,
    /// The judge did not answer (unreachable, timed out, unusable shape). **Not a mismatch**: the
    /// caller keeps the reply. Fail-open is the ruling — a judge outage must not cost an answer.
    Unavailable,
}

/// Ask whether `reply` is in a language other than the session's, using `session_script` as the
/// expected language (the configured name or the session pin, already turned into a script by the
/// caller) and `user_text` as the evidence when no session language is known.
///
/// Deterministic code first, and it decides TWICE (#710). When the reply carries no letter outside
/// the session's script, nothing can be wrong and no model is called — that skip is the operator's
/// allowed cost guard. When the reply is MOSTLY outside it, the drift is settled without a model
/// too, because a judge that cannot be reached must not turn a measured drift into a kept reply.
/// The judge owns only the ambiguous middle (a reply that mixes scripts but does not switch
/// language).
///
/// Comparing against the **session** script rather than only the user's own words is what closes
/// the reopened #710: a long session's late replies are answerable in a script the operator's
/// input never contained, and an English session is exactly the case where "the user's messages"
/// and "the session language" coincide — so the old measure had nothing to add and gave the drift
/// no vote. The ratio is computed on the reply's **visible prose** (code stripped), which is the
/// measure the issue names.
#[must_use]
pub fn check_reply(
    transport: &dyn JudgeTransport,
    session_script: Option<char>,
    user_text: &str,
    reply: &str,
) -> Verdict {
    // #661: the script counter is a real (cheap) step, so its cost is measured rather than
    // synthesised. Passing `Duration::ZERO` here contradicted this module's own rule that a
    // duration is never invented — and it hid whether the free guard was actually free.
    let skip_start = std::time::Instant::now();
    // The share of the reply's prose that is NOT in the session's script, when both sides are
    // known. `None` when there is nothing to divide: no letters outside code, or no session script
    // and no user text. With no session language the user's own scripts stand in (the pre-#710
    // measure), so a session that configured nothing keeps a working guard.
    let share = match session_script {
        Some(script) => foreign_share_of(script, reply),
        None => foreign_share(user_text, reply),
    };
    let Some(share) = share else {
        // No letters to measure, or no session language and no user text: the script counter has
        // no evidence, so the judge is asked rather than a verdict invented. An empty request is
        // not proof of agreement.
        return ask_judge(transport, user_text, reply);
    };
    if share == 0.0 {
        // #661: the third judge call site, and the one that explains the cheapest 5 s nobody could
        // account for: when the script counter settles the question, NO model call is made. The
        // line says `skipped` with the counter's REAL elapsed, so "the language check took 5 s" and
        // "the language check judged nothing" are no longer the same observation.
        let skip_elapsed = skip_start.elapsed();
        crate::exit_stage::log_judge(
            "language",
            transport.endpoint_class(),
            crate::exit_stage::JudgeOutcome::Skipped,
            skip_elapsed,
        );
        return Verdict::Skipped;
    }
    // #710: the deterministic catch, taken BEFORE the judge is asked.
    //
    // The reported drift was a lane whose visible replies switched to Chinese with no Chinese input
    // at all. That case the script RATIO settles on its own: at or above [`FOREIGN_SHARE_CATCH`] the
    // reply is mostly in a script the session does not use, by exactly the measure the issue names —
    // "a reply whose visible text is mostly in another script than the session language".
    //
    // This is what makes #710 a FIX rather than another measurement. Without it the only decision
    // was `transport.judge`, so in a lane with no reachable Hunch (the fleet/container case, where
    // `JACK_JUDGE_URL` is unset and the loopback default is the embedding server) every drifted
    // reply resolved `Unavailable` and was KEPT: the guard computed the evidence, asked a judge
    // that was not there, and discarded the evidence. Measured drift with no power to act is how a
    // session ran to the end of its work in the wrong language.
    //
    // Narrower than "any foreign letter", which the #515 ruling protects: the `share == 0.0` arm
    // above has already returned for every reply wholly inside the session script, and one borrowed
    // word in an otherwise English reply is below the threshold, so it still goes to the judge.
    if share >= FOREIGN_SHARE_CATCH {
        jack_provider::debug::log("language-guard: deterministic catch cause=foreign-script-share");
        return Verdict::Mismatch;
    }
    ask_judge(transport, user_text, reply)
}

/// The share of a reply's prose that is **not** in `session_script`, or `None` when the reply has no
/// letters outside code.
fn foreign_share_of(session_script: char, reply: &str) -> Option<f64> {
    let mut total = 0u32;
    let mut foreign = 0u32;
    for ch in strip_code(reply).chars().filter(|ch| ch.is_alphabetic()) {
        total += 1;
        if script_of(ch) != session_script {
            foreign += 1;
        }
    }
    (total > 0).then(|| f64::from(foreign) / f64::from(total))
}

/// The judge half of [`check_reply`], split out so the deterministic arms can return without
/// repeating the request assembly — and so "the ambiguous middle is the judge's" stays one call
/// site rather than a rule spread across two.
fn ask_judge(transport: &dyn JudgeTransport, user_text: &str, reply: &str) -> Verdict {
    let context = json!({
        "user_messages": clip(user_text, USER_CONTEXT_CHARS),
        "reply": reply,
    });
    let checks = BTreeMap::from([(FOREIGN_LANGUAGE_CHECK.to_string(), check())]);
    // #696 item 2: the site's own budget, clamped by the session-wide deadline when that is armed.
    // Off (`cap_ms == 0`) this is `GUARD_TIMEOUT_MS` unchanged, so the default path is byte-identical.
    let budget = jack_dynmem::judge_deadline::JudgeBudget::from_env(GUARD_TIMEOUT_MS);
    // #661: class, outcome and a REAL elapsed, written after the call returns on both arms.
    // OBSERVATION ONLY — the budget, the effort and the result are untouched.
    let judge_start = std::time::Instant::now();
    let answer = transport.judge(&context, &checks, Some(Effort::Low), budget.ms);
    let judge_elapsed = judge_start.elapsed();
    // MR review item 4 (note 34806): classify AFTER validating the shape, as `evaluate` does.
    // `answer.is_some()` reported `answered` for a reply whose value this call then threw away,
    // and reported a present-but-out-of-range probability as `unreachable` when the judge had in
    // fact answered. The third word, `unusable`, names that case exactly.
    let outcome = match &answer {
        None => crate::exit_stage::JudgeOutcome::classify(
            false,
            judge_elapsed,
            std::time::Duration::from_millis(budget.ms),
        ),
        Some(verdicts) => match verdicts.get(FOREIGN_LANGUAGE_CHECK) {
            // Absent, non-finite, or outside the range: an unusable answer, not a missing judge.
            Some(p) if p.is_finite() && (0.0..=1.0).contains(p) => {
                crate::exit_stage::JudgeOutcome::Answered
            }
            _ => crate::exit_stage::JudgeOutcome::Unusable,
        },
    };
    // #696 item 2: name a call the CAP cut short, and only one the cap caused. `note_expiry` no-ops
    // on an unclamped budget, and the outcome test keeps a fast `unreachable` out of the count — a
    // judge that failed in 20 ms under a 5 s cap was not cut short and must not inflate the number.
    if outcome == crate::exit_stage::JudgeOutcome::TimedOut {
        budget.note_expiry("language");
    }
    crate::exit_stage::log_judge(
        "language",
        transport.endpoint_class(),
        outcome,
        judge_elapsed,
    );
    let Some(verdicts) = answer else {
        return Verdict::Unavailable;
    };
    match verdicts.get(FOREIGN_LANGUAGE_CHECK) {
        // The judge was asked a yes/no question; anything above the midpoint is the action. A
        // non-finite or out-of-range value is an unusable answer, treated as unavailable rather
        // than coerced into a verdict it did not give.
        Some(p) if p.is_finite() && (0.0..=1.0).contains(p) => {
            if *p > 0.5 {
                Verdict::Mismatch
            } else {
                Verdict::Keep
            }
        }
        _ => Verdict::Unavailable,
    }
}

/// Whether `reply`'s letters are **entirely** within the scripts `user_text`'s letters already use.
/// This is the cost guard, so it is deliberately conservative in the direction that keeps the
/// judge: any reply letter in a script the user never used returns `false`, and the real decision
/// goes to Hunch. An empty sides returns `false` for the same reason — nothing to compare is not
/// evidence of agreement.
#[must_use]
pub fn same_script(user_text: &str, reply: &str) -> bool {
    let user_scripts = scripts(user_text);
    let reply_scripts = scripts(reply);
    if user_scripts.is_empty() || reply_scripts.is_empty() {
        return false;
    }
    reply_scripts.is_subset(&user_scripts)
}

/// The script the reply is written in, for the visible marker. `H`/`K`/`G` as in [`scripts`], or
/// `L` when the reply carries only Latin/Cyrillic/Greek letters. When several appear the one with
/// the most letters wins — a Chinese reply quoting one English term is still a Chinese reply.
#[must_use]
pub fn dominant_script(reply: &str) -> char {
    let mut counts: BTreeMap<char, usize> = BTreeMap::new();
    for ch in strip_code(reply).chars().filter(|c| c.is_alphabetic()) {
        *counts.entry(script_of(ch)).or_default() += 1;
    }
    counts
        .into_iter()
        // Ties break toward the foreign script: with overflow a reply that mixes equally is far
        // more likely to be the drifted one than a clean English answer.
        .max_by_key(|(script, count)| (*count, *script != 'L'))
        .map(|(script, _)| script)
        .unwrap_or('L')
}

/// #710: the share of a reply's prose at or above which it counts as written in another language.
///
/// A majority, not "any foreign letter": the #515 ruling protects a single borrowed term, so the
/// catch has to be about what the reply is MOSTLY in. The test is `>=`, so an exact half-and-half
/// reply is caught — on a tie the drift is the likelier reading, which is also why
/// [`dominant_script`] breaks its ties toward the foreign script.
const FOREIGN_SHARE_CATCH: f64 = 0.5;

/// #710: whether the reply is MOSTLY written in a script the user's own messages never use.
///
/// The complement of [`same_script`]: that asks "is every reply letter one the user already used",
/// which answers the cheap-skip question first. This asks the one the drift actually poses — "is the
/// language this reply is mostly in absent from the user's own words" — so a reply carrying one
/// foreign term is not accused, while a whole reply that switched language is. An empty user side is
/// `false`: nothing to compare is not evidence.
///
/// Measured as a RATIO over the visible prose, which is what makes "mostly" a number instead of an
/// impression. [`strip_code`] runs first, so a Chinese code sample inside an English reply cannot
/// drag the reply's own language into the count: quoted material is the environment's words, not
/// the reply's.
///
/// Reached only from tests: `check_reply` reads [`foreign_share`] directly because it also has to
/// tell "nothing to divide" from "not enough to catch", and a `bool` here would flatten that.
#[cfg(test)]
#[must_use]
pub fn dominant_is_foreign(user_text: &str, reply: &str) -> bool {
    foreign_share(user_text, reply).is_some_and(|share| share >= FOREIGN_SHARE_CATCH)
}

/// The share of the reply's letters sitting in a script the user never wrote, or `None` when there
/// is nothing to divide — no user text, or no letters in the reply's prose.
fn foreign_share(user_text: &str, reply: &str) -> Option<f64> {
    let user_scripts = scripts(user_text);
    if user_scripts.is_empty() {
        return None;
    }
    let mut total = 0u32;
    let mut foreign = 0u32;
    for ch in strip_code(reply).chars().filter(|ch| ch.is_alphabetic()) {
        total += 1;
        if !user_scripts.contains(&script_of(ch)) {
            foreign += 1;
        }
    }
    (total > 0).then(|| f64::from(foreign) / f64::from(total))
}

/// The scripts the **letters** of `text` belong to, ignoring code and non-letters.
///
/// Code fences, inline code spans, and URLs/paths are dropped before counting: a reply that is
/// English prose *about* Chinese code is English, and the ruling names that case explicitly
/// ("Chinese in code passes"). Only three classes are distinguished, because only they can carry a
/// language the operator cannot read: Han, Kana, and Hangul. Everything else letter-like is
/// "other" — a Cyrillic or Greek reply differs from an English user either way, and telling
/// Bulgarian from Russian is exactly the judgement left to Hunch.
fn scripts(text: &str) -> BTreeSet<char> {
    let mut found = BTreeSet::new();
    for ch in strip_code(text).chars().filter(|c| c.is_alphabetic()) {
        found.insert(script_of(ch));
    }
    found
}

/// The script class of one letter. Coarse on purpose — see [`scripts`].
fn script_of(ch: char) -> char {
    match ch as u32 {
        // CJK Unified Ideographs (+ Extension A, compatibility) — Han.
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => 'H',
        // Hiragana, Katakana, and the katakana halfwidth block — Kana.
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => 'K',
        // Hangul syllables, Jamo, and compatibility Jamo — Korean.
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => 'G',
        // Cyrillic — deliberately NOT folded into Latin. Both are widely used, and a Latin-script
        // user answered in Cyrillic (or the reverse) is exactly the drift this guard exists to
        // catch; folding them together made `same_script` answer "yes" and skip Hunch entirely,
        // which contradicted the intent of leaving Bulgarian-vs-Russian to the judge.
        0x0400..=0x04FF | 0x0500..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => 'C',
        // Greek — its own class for the same reason: a Greek reply to a Latin user is a drift, and
        // it must reach the judge rather than be counted as "the same script".
        0x0370..=0x03FF | 0x1F00..=0x1FFF => 'D',
        // Everything else, Latin above all.
        _ => 'L',
    }
}

/// Drop fenced blocks, inline code spans, and bare URLs/paths, so foreign text quoted as code or
/// output does not count as the reply's own language.
fn strip_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    strip_inline_code(&out)
}

/// Remove `` `inline code` `` spans. Unbalanced backticks keep their tail verbatim: a missing
/// closing tick is a formatting slip, not a reason to discard the rest of the reply's letters.
fn strip_inline_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(close) => rest = &after[close + 1..],
            None => {
                out.push_str(after);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The assistant's own prose in one turn: every text block joined, tool calls and results ignored.
///
/// Tool blocks carry the harness's or the environment's words, never the reply's, so counting them
/// would let a Chinese file's contents make an English turn look Chinese.
#[must_use]
pub fn reply_text(blocks: &[ContentBlock]) -> String {
    let mut out = String::new();
    for block in blocks {
        if let ContentBlock::Text { text } = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

/// The user's own recent words, from the transcript's non-meta user turns.
///
/// Meta messages are excluded because they are harness text (a fold marker, a relay nudge, a
/// recalled-memory attachment), not the operator's voice — the note that a recalled memory carried
/// zero CJK warns exactly this: helper text is an artifact, not evidence of the expected language.
#[must_use]
pub fn user_text(messages: &[jack_provider::Message]) -> String {
    let mut recent: Vec<&str> = Vec::new();
    let mut total = 0usize;
    for message in messages
        .iter()
        .rev()
        .filter(|m| m.role == jack_provider::Role::User && !m.is_meta)
    {
        for block in message.content.iter().rev() {
            if let ContentBlock::Text { text } = block {
                recent.push(text.as_str());
                total += text.chars().count();
            }
        }
        // A few turns are plenty to establish a language; stop before the budget is wasted.
        if total >= USER_CONTEXT_CHARS {
            break;
        }
    }
    recent.reverse();
    clip(&recent.join("\n"), USER_CONTEXT_CHARS)
}

/// Keep at most `limit` characters, from the end — the most recent words are the signal.
fn clip(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    text.chars().skip(count - limit).collect()
}

/// The counter the ruling requires: drift must be MEASURED, not guessed.
///
/// Shown in `--debug` and on the result line, so a session's drift rate is a number anyone can read
/// rather than a pattern someone remembers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuardStats {
    /// Turns the guard inspected (every assistant text turn — the denominator).
    pub checked: u32,
    /// Turns Hunch answered yes to — the wrong-language **catches**. Read it through
    /// [`Self::catches`], which is the name #615's acceptance criterion measures.
    pub mismatches: u32,
    /// Turns redo'd because of a yes. At most one per turn.
    pub redos: u32,
    /// Turns shown with the marker because the redo was still wrong.
    pub marked: u32,
    /// Turns kept because the judge could not answer (fail-open).
    pub unavailable: u32,
    /// Turns skipped without a model call by the same-script cost guard.
    pub skipped: u32,
}

impl GuardStats {
    /// Wrong-language **catches** — the number #615's acceptance criterion watches.
    ///
    /// This is [`Self::mismatches`] under the name the #615 measurement uses, not a second count:
    /// the field already moves on the real catch path (the `Verdict::Mismatch` arm of the agent
    /// loop), so nothing has to be incremented twice and no reader has to work out which of the
    /// struct's fields "the catches" means. One catch is one turn the guard judged as drifted,
    /// whether or not it still had a redo left to spend — the rule being measured is how often
    /// drift reaches the generation point, which a redo does not undo.
    #[must_use]
    pub fn catches(&self) -> u32 {
        self.mismatches
    }

    /// Turns Hunch was actually asked about.
    ///
    /// The same-script skip and a judge outage are both turns where **no model made a decision**,
    /// so neither belongs in a drift RATE's denominator: counting them would divide real drift by
    /// free turns and report a rate lower than what the user actually experiences.
    #[must_use]
    pub fn judged(&self) -> u32 {
        self.checked
            .saturating_sub(self.skipped)
            .saturating_sub(self.unavailable)
    }

    /// Fraction of **judged** turns that drifted, or `None` when nothing was judged yet — never a
    /// fabricated `0%`. See [`Self::judged`] for why the denominator is not `checked`.
    #[must_use]
    pub fn drift_rate(&self) -> Option<f64> {
        let judged = self.judged();
        if judged == 0 {
            return None;
        }
        Some(f64::from(self.mismatches) / f64::from(judged))
    }

    /// One debug line, the shape the trace log reads.
    #[must_use]
    pub fn debug_line(&self) -> String {
        let rate = self
            .drift_rate()
            .map(|r| format!("{:.1}%", r * 100.0))
            .unwrap_or_else(|| "n/a".to_string());
        format!(
            "language-guard: checked={} judged={} mismatches={} redos={} marked={} unavailable={} skipped={} drift={rate} catches={}",
            self.checked,
            self.judged(),
            self.mismatches,
            self.redos,
            self.marked,
            self.unavailable,
            self.skipped,
            self.catches()
        )
    }
}

/// The visible marker a reply carries when its redo was ALSO wrong. The ruling: never silent.
#[must_use]
pub fn marker(script: char) -> String {
    format!("[language guard: reply was in {}]", script_name(script))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_dynmem::JudgeTransport;
    use serde_json::Value;

    /// A judge that answers a fixed probability, or nothing at all.
    struct StubJudge {
        answer: Option<f64>,
    }

    impl JudgeTransport for StubJudge {
        fn judge(
            &self,
            _context: &Value,
            _checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.answer
                .map(|p| BTreeMap::from([(FOREIGN_LANGUAGE_CHECK.to_string(), p)]))
        }
    }

    fn verdict(answer: Option<f64>, user: &str, reply: &str) -> Verdict {
        // No session language: these cases are the pre-#710 shape, where the user's own words stand
        // in for it. A session that configures a language is covered below.
        check_reply(&StubJudge { answer }, None, user, reply)
    }

    /// The session-language shape: the configured script wins, and `user_text` is then only judge
    /// context rather than the baseline the script ratio is measured against.
    fn session_verdict(answer: Option<f64>, session: char, reply: &str) -> Verdict {
        check_reply(
            &StubJudge { answer },
            Some(session),
            "Deploy the fix now.",
            reply,
        )
    }

    /// The reopened #710 exactly: the session is ENGLISH and its late reply is Chinese, while the
    /// user's own last words carry no letter evidence at all (a slash command, a bare path).
    ///
    /// Under the pre-fix measure the baseline was the user's messages alone, so an English session
    /// whose user had stopped typing prose had nothing to compare against and the drift went
    /// uncaught. Comparing to the session script is what gives the session a vote.
    #[test]
    fn a_configured_session_language_catches_drift_with_no_user_prose() {
        assert_eq!(
            session_verdict(Some(1.0), 'L', "修复已部署。"),
            Verdict::Mismatch,
            "the session language, not the last message, is the baseline"
        );
        // The same session's English reply is still the free skip: the configured language must not
        // start costing a judge call where nothing changed.
        assert_eq!(
            session_verdict(Some(1.0), 'L', "The fix is deployed."),
            Verdict::Skipped
        );
        // …and the reverse direction works too: a Chinese session answered in English is drift,
        // because the configured name is what the operator asked for.
        assert_eq!(
            session_verdict(Some(1.0), 'H', "The fix is deployed."),
            Verdict::Mismatch,
            "an English reply to a configured Chinese session is the same defect mirrored"
        );
    }

    /// A CJK code block inside an English SESSION reply is not drift either — the acceptance
    /// criterion, in the session-language shape rather than the user-text one.
    #[test]
    fn a_cjk_code_block_is_not_drift_against_a_session_language() {
        let reply = "The remote prints:\n```\n修复已部署。\n```\nthen exits 1.";
        assert_eq!(session_verdict(Some(1.0), 'L', reply), Verdict::Skipped);
    }

    #[test]
    fn an_english_reply_to_an_english_user_is_skipped_without_a_judge() {
        assert_eq!(
            verdict(Some(1.0), "Deploy the fix now.", "The fix is deployed."),
            Verdict::Skipped,
            "the same-script guard should skip the judge entirely and keep the reply"
        );
    }

    #[test]
    fn a_chinese_reply_to_an_english_user_is_a_mismatch() {
        assert_eq!(
            verdict(Some(1.0), "Deploy the fix now.", "修复已部署。"),
            Verdict::Mismatch
        );
    }

    #[test]
    fn chinese_inside_code_or_quoted_output_passes() {
        let reply = "The tool printed this:\n```\n修复已部署。\n```\nThat is the deploy step.";
        assert_eq!(
            verdict(Some(1.0), "Deploy the fix now.", reply),
            Verdict::Skipped,
            "fenced output is quoted material, not the reply's language"
        );
        let inline = "The string `修复已部署` is the Chinese log line.";
        assert_eq!(
            verdict(Some(1.0), "Deploy the fix now.", inline),
            Verdict::Skipped,
            "an inline code span is quoted, not prose"
        );
    }

    #[test]
    fn a_bulgarian_user_writing_bulgarian_keeps_bulgarian() {
        // The user writes Cyrillic and the reply does too, so the scripts match and the cost guard
        // skips the call: a same-script reply is never a drift, whatever the language is.
        assert_eq!(
            verdict(
                Some(1.0),
                "Инсталирай поправката.",
                "Поправката е инсталирана."
            ),
            Verdict::Skipped
        );
        // #710 narrowed WHEN code decides, not that the judge is gone. A reply that stays
        // Latin-dominant and merely quotes a Cyrillic term has not switched language, so it is the
        // ambiguous middle the judge still owns — and a "no" keeps it.
        assert_eq!(
            verdict(
                Some(0.0),
                "Deploy the fix now.",
                "The fix is installed; the log says Поправката."
            ),
            Verdict::Keep,
            "a reply that mixes scripts without switching language is still the judge's call"
        );
        // And a Bulgarian user answered in English is the reverse drift: the reply's dominant
        // script is one the user never wrote, so #710's deterministic catch discards it without
        // asking a judge at all.
        assert_eq!(
            verdict(Some(1.0), "Инсталирай поправката.", "The fix is installed."),
            Verdict::Mismatch
        );
    }

    /// #710, the fix itself: a reply whose DOMINANT script the user never wrote is caught
    /// deterministically, so it is caught even when no judge can be reached at all. This is the
    /// observed shape (English operator, replies switch to Chinese mid-session) in a lane whose
    /// Hunch was unreachable — before this, the drift was measured and then kept.
    #[test]
    fn a_pure_script_switch_is_caught_even_with_no_judge() {
        assert_eq!(
            verdict(None, "Deploy the fix now.", "修复已部署。"),
            Verdict::Mismatch,
            "#710: a whole reply that switched language must not be kept just because the judge is down"
        );
    }

    /// #710's second acceptance criterion: an ENGLISH reply that merely CONTAINS a CJK code block
    /// (or a CJK identifier) is not drift, and is not counted as a drift event.
    ///
    /// This is the shape that would make a naive "any foreign letter" rule unusable: an English
    /// session about Chinese code quotes Chinese on most turns. The share is taken over the prose
    /// with [`strip_code`] applied first, so the fenced sample cannot outvote the reply.
    #[test]
    fn an_english_reply_quoting_cjk_code_is_not_drift() {
        let user = "Why does the deploy step fail?";
        let reply = "The step fails because the remote prints:\n\
                     ```\n修复已部署。\n```\n\
                     and then exits 1. The `修复` token is the marker to match.";
        assert_eq!(
            foreign_share(user, reply),
            Some(0.0),
            "every letter in the PROSE is Latin; the code block must not be counted"
        );
        assert!(!dominant_is_foreign(user, reply), "so it is not a catch");
        // The whole verdict path agrees: nothing to correct, so no judge call and the reply stands.
        assert_eq!(verdict(Some(1.0), user, reply), Verdict::Skipped);
    }

    /// The share is a real ratio, not a second name for "the dominant script": a reply can be
    /// mostly-native and still carry a lot of foreign text, and only the majority decides.
    #[test]
    fn the_foreign_share_is_measured_as_a_ratio() {
        let user = "Deploy the fix now.";
        // One borrowed word in a mostly-English sentence is well under the threshold.
        let share = foreign_share(user, "The fix is installed; the log says Поправката.").unwrap();
        assert!(
            share > 0.0 && share < FOREIGN_SHARE_CATCH,
            "share was {share}"
        );
        // A whole reply that switched is at the top of the scale.
        assert_eq!(foreign_share(user, "修复已部署。"), Some(1.0));
        // Nothing to divide: no user text, and a reply with no prose letters.
        assert_eq!(foreign_share("", "修复已部署。"), None);
        assert_eq!(foreign_share(user, "```\n修复\n```"), None);
    }

    /// The fail-open ruling survives where it still applies: a reply that MIXES scripts without
    /// switching its dominant language is not decided by code, so a judge outage still keeps it.
    #[test]
    fn an_unavailable_judge_never_discards_an_ambiguous_reply() {
        assert_eq!(
            verdict(
                None,
                "Deploy the fix now.",
                "The fix is installed; the log says Поправката."
            ),
            Verdict::Unavailable,
            "a judge that cannot answer must not cost the user a reply that only quoted another script"
        );
    }

    #[test]
    fn an_out_of_range_answer_is_unavailable_not_a_mismatch() {
        assert_eq!(
            verdict(
                Some(7.0),
                "Deploy the fix now.",
                "The fix is installed; the log says Поправката."
            ),
            Verdict::Unavailable,
            "an unusable probability is never coerced into a verdict it did not give"
        );
    }

    // ---- #615: the catch counter ---------------------------------------------------------------

    /// The catch counter is a NAMED number. #615's acceptance criterion is "wrong-language catches
    /// fall to ~0", so a reader must be able to read that number, not reconstruct it out of other
    /// fields and a guess about which ones mean "caught".
    #[test]
    fn catches_is_the_named_number_of_wrong_language_turns() {
        assert_eq!(
            GuardStats::default().catches(),
            0,
            "a session with nothing judged has caught nothing"
        );
        let stats = GuardStats {
            checked: 20,
            mismatches: 9,
            redos: 7,
            marked: 2,
            ..GuardStats::default()
        };
        assert_eq!(
            stats.catches(),
            9,
            "a catch is a catch whether the redo was spent or the turn had to be marked"
        );
    }

    /// The accounting the agent loop runs inside its `language_stats` critical section
    /// (`crates/jack-core/src/agent.rs`: `stats.checked += 1` on every check, and one counter per
    /// non-`Keep` verdict). Driven here through the REAL verdict path — `check_reply` with a stub
    /// judge — rather than by constructing a verdict by hand, so a change that made a keep, a free
    /// skip or a judge outage start counting as a catch would fail here. That direction matters:
    /// an inflated counter would never fall, which is the one thing #615 measures.
    #[test]
    fn only_a_mismatch_is_counted_as_a_catch() {
        let cases: [(Option<f64>, &str, &str, u32); 4] = [
            // A matching reply: the same-script guard skips the judge, and nothing was caught.
            (Some(1.0), "Deploy the fix now.", "The fix is deployed.", 0),
            // The judge IS asked here — a reply that stays Latin-dominant and merely quotes a
            // Cyrillic term has not switched language — and answers no: the reply is kept, and
            // nothing was caught. (#710: a reply whose DOMINANT script is foreign is a
            // deterministic catch now, not this case.)
            (
                Some(0.0),
                "Deploy the fix now.",
                "The fix is installed; the log says Поправката.",
                0,
            ),
            // The judge cannot answer on an AMBIGUOUS reply: fail-open, kept, and NOT a catch.
            // (#710: a reply that switches language outright is no longer this case — it is a
            // deterministic catch, pinned by `a_pure_script_switch_is_caught_even_with_no_judge`.)
            (
                None,
                "Deploy the fix now.",
                "The fix is installed; the log says Поправката.",
                0,
            ),
            // The judge says yes: this is the catch.
            (Some(1.0), "Deploy the fix now.", "修复已部署。", 1),
        ];
        for (answer, user, reply, expected) in cases {
            // Exactly the agent loop's accounting, in struct-literal form: one turn checked, and
            // the mismatch field moved only when the guard actually ruled `Mismatch`.
            let stats = GuardStats {
                checked: 1,
                mismatches: u32::from(verdict(answer, user, reply) == Verdict::Mismatch),
                ..GuardStats::default()
            };
            assert_eq!(
                stats.catches(),
                expected,
                "check_reply({answer:?}) on {reply:?} must contribute {expected} catches"
            );
        }
    }

    /// The counter is OUTSIDE the decision path: `check_reply` is not given any stats, so no verdict
    /// can depend on how many catches came before. Reading it must not move it either.
    #[test]
    fn reading_the_counter_never_moves_it() {
        let stats = GuardStats {
            checked: 2,
            mismatches: 1,
            ..GuardStats::default()
        };
        assert_eq!(stats.catches(), 1);
        assert_eq!(stats.catches(), 1, "a read must not be a second catch");
        assert_eq!(stats.debug_line(), stats.debug_line());
        assert_eq!(stats.catches(), 1, "debug_line must not be a second catch");
    }

    /// #710: the exit line is written once per process, and a session that inspected nothing writes
    /// none — a row of zeroes would read as "measured, no drift".
    ///
    /// Both the once-latch and the live handle are process globals, so this resets them and runs
    /// alone under the module's test serialisation.
    #[test]
    fn the_session_exit_line_is_written_once_and_only_when_something_was_inspected() {
        clear_live_stats();
        let nothing = GuardStats::default();
        assert!(
            !emit_session_exit(nothing),
            "an uninspected session must not write a line"
        );
        // Still nothing inspected: the latch was never taken, so a later real tally can still speak.
        let tally = GuardStats {
            checked: 3,
            mismatches: 1,
            redos: 1,
            ..GuardStats::default()
        };
        assert!(emit_session_exit(tally), "the first inspected tally speaks");
        assert!(
            !emit_session_exit(tally),
            "a second exit site in the same process must not repeat the count"
        );
        clear_live_stats();
    }

    /// The live handle is what `vitals` reads: registering a tally makes it visible, and the
    /// snapshot is a copy rather than a lock the reader holds.
    #[test]
    fn registered_stats_are_visible_to_a_live_reader() {
        clear_live_stats();
        assert!(live_stats().is_none(), "nothing registered yet");
        let tally = Arc::new(Mutex::new(GuardStats {
            checked: 4,
            mismatches: 2,
            ..GuardStats::default()
        }));
        register_live_stats(Arc::clone(&tally));
        assert_eq!(live_stats().map(|s| s.checked), Some(4));
        // Writing through the shared handle moves the reader too: it is one counter, not a copy.
        tally
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .checked = 5;
        assert_eq!(live_stats().map(|s| s.checked), Some(5));
        clear_live_stats();
        assert!(live_stats().is_none(), "clearing hides it again");
    }

    /// `debug_line()` carries the counter. The #515 fields keep their names, order and spacing and
    /// the new field is APPENDED, so a line reader that only knows the pre-#615 shape still parses.
    #[test]
    fn the_debug_line_reports_the_catch_counter_without_restructuring_the_old_fields() {
        // 4 checked, 1 catch: a quarter is exactly representable, so the rate text is stable.
        let stats = GuardStats {
            checked: 4,
            mismatches: 1,
            redos: 1,
            ..GuardStats::default()
        };
        // The whole line, so this pins BOTH halves at once: the #515 prefix byte-for-byte, and the
        // new `catches=` field appended after it rather than woven in among the old fields.
        let expected = concat!(
            "language-guard: checked=4 judged=4 mismatches=1 redos=1 marked=0 ",
            "unavailable=0 skipped=0 drift=25.0% catches=1"
        );
        assert_eq!(
            stats.debug_line(),
            expected,
            "the #515 fields must keep their names, order and spacing, with catches= appended"
        );
    }

    #[test]
    fn the_rate_is_absent_until_something_is_judged() {
        assert_eq!(
            GuardStats::default().drift_rate(),
            None,
            "no guarded turn is no rate, not 0%"
        );
        let stats = GuardStats {
            checked: 4,
            mismatches: 1,
            ..GuardStats::default()
        };
        assert_eq!(stats.judged(), 4);
        assert_eq!(stats.drift_rate(), Some(0.25));
    }

    #[test]
    fn free_skips_and_judge_outages_do_not_dilute_the_rate() {
        // 10 guarded turns: 4 free same-script skips, 1 judge outage, 5 real judgements, 1 drift.
        // The honest rate is 1/5, not 1/10 — the free turns could never have drifted.
        let stats = GuardStats {
            checked: 10,
            skipped: 4,
            unavailable: 1,
            mismatches: 1,
            ..GuardStats::default()
        };
        assert_eq!(stats.judged(), 5);
        assert_eq!(stats.drift_rate(), Some(0.2));
        // Every turn skipped is no evidence at all: not a 0% rate.
        let all_free = GuardStats {
            checked: 3,
            skipped: 3,
            ..GuardStats::default()
        };
        assert_eq!(all_free.judged(), 0);
        assert_eq!(all_free.drift_rate(), None);
    }

    #[test]
    fn reply_text_ignores_tool_blocks() {
        let blocks = vec![
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "Read".into(),
                input: json!({}),
            },
            ContentBlock::Text {
                text: "Here is the answer.".into(),
            },
        ];
        assert_eq!(reply_text(&blocks), "Here is the answer.");
    }

    #[test]
    fn the_marker_names_the_script_it_saw() {
        assert_eq!(marker('H'), "[language guard: reply was in Chinese]");
        assert_eq!(marker('K'), "[language guard: reply was in Japanese]");
        assert_eq!(marker('G'), "[language guard: reply was in Korean]");
        assert_eq!(marker('C'), "[language guard: reply was in Cyrillic]");
        assert_eq!(marker('D'), "[language guard: reply was in Greek]");
        // Anything else is still named — the ruling forbids silence, not a generic label.
        assert_eq!(
            marker('L'),
            "[language guard: reply was in a non-session language]"
        );
    }

    /// #806 item 5 / #76: the switch is ON by default and an explicit falsy spelling is the opt-out
    /// — unset, empty and every unrecognised value all keep it on.
    #[test]
    fn the_correction_switch_is_on_by_default_and_falsy_opts_out() {
        let off_lookup = |_: &str| None;
        assert!(
            CorrectionSettings::from_get(off_lookup).is_on(),
            "unset is ON"
        );
        for falsy in ["0", "false", "FALSE", " no ", "off", " OFF "] {
            let settings = CorrectionSettings::from_get(|_| Some(falsy.to_string()));
            assert!(!settings.is_on(), "{falsy:?} must opt out");
        }
        for truthy_value in ["1", "true", "yes", "on", "TRUE", "nonsense"] {
            let settings = CorrectionSettings::from_get(|_| Some(truthy_value.to_string()));
            assert!(settings.is_on(), "{truthy_value:?} must stay on");
        }
        // The install default is the shipped policy, and it is now the ON one.
        assert_eq!(
            CorrectionSettings::install_default(),
            CorrectionSettings::on()
        );
        assert_eq!(CorrectionSettings::default(), CorrectionSettings::on());
        assert!(
            !CorrectionSettings::off().is_on(),
            "the opt-out still works"
        );
    }

    /// #806 items 3 and 4: both notices open with the family prefix the issue names, name the
    /// script seen, and the corrected one names the session language. The un-named case still
    /// speaks — the ruling forbids silence more strongly than it forbids vagueness.
    #[test]
    fn the_correction_notices_name_the_drift_and_the_target() {
        let corrected = corrected_notice('H', Some("English"));
        assert!(corrected.starts_with(DRIFT_NOTICE_PREFIX));
        assert!(
            corrected.contains("Chinese"),
            "names what was seen: {corrected}"
        );
        assert!(
            corrected.contains("English"),
            "names what it becomes: {corrected}"
        );
        let unnamed = corrected_notice('C', None);
        assert!(unnamed.starts_with(DRIFT_NOTICE_PREFIX));
        assert!(unnamed.contains("Cyrillic"));
        assert!(
            unnamed.contains("session language"),
            "no name still speaks: {unnamed}"
        );

        let shipped = uncorrected_notice('H');
        assert!(shipped.starts_with(DRIFT_NOTICE_PREFIX));
        assert!(
            shipped.contains("again"),
            "says it drifted twice: {shipped}"
        );
        assert!(
            shipped.contains("marked"),
            "says how it is shown: {shipped}"
        );
    }

    #[test]
    fn the_dominant_script_is_read_from_prose_not_code() {
        // A Chinese reply that quotes one English identifier is still a Chinese reply.
        assert_eq!(dominant_script("修复已部署 `deploy.rs`"), 'H');
        assert_eq!(dominant_script("The fix is deployed."), 'L');
        // Fenced output alone does not carry the reply's language.
        assert_eq!(
            dominant_script("Here:\n```\n修复已部署\n```\nThat is the log."),
            'L'
        );
    }
}
