//! #381 **a promised follow-up must be real.** A turn that ends by telling the user it will pick
//! the work up again once some outside event lands — a CI pipeline going green, another session
//! finishing, a merge arriving — has promised something no part of the system will wake it to do.
//! The next turn starts only when the user types.
//!
//! The operating-discipline overlay already states the rule (`crates/jack-core/src/prompt.rs`,
//! `SPEC_OPERATING_DISCIPLINE`, "Stop, or keep watching"), and that is a *statement of intent*. A
//! model that ignores an instruction is not corrected by the instruction being present, so this
//! module is the enforcement half: a deterministic, judge-free detector over the turn's own final
//! text, so the same phrasing that the prompt forbids can be named at the seam where the turn
//! actually ends.
//!
//! ## Why a detector and not a block
//!
//! A turn whose final text promises a resume is still a *legitimate* ending — the operator asked a
//! question, the answer is honest about the wait, and refusing the turn would be worse than the
//! promise. What is not legitimate is the promise passing **unremarked**, so the caller can report
//! it the way the rest of this crate reports defects: a named notice on the turn's error stream,
//! never a silent success and never a rewritten answer.
//!
//! The `QUIT` ordering (a turn may end because the user quit: "I'll stop here, resume it yourself")
//! is honest by construction. The difference between that and a false promise is whether the turn
//! names who resumes, which [`PromisedResume`] reports rather than guesses: `named_handoff` is set
//! when the sentence also names a party, and the caller decides whether to surface it.

/// A detected promise that work continues after this turn ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromisedResume {
    /// The exact sentence (trimmed, single-line) that carried the promise.
    pub sentence: String,
    /// Whether an outside event is what the turn claimed to be waiting for. A resume phrased
    /// without an event ("I'll continue in a moment") is the same defect and keeps this `false`.
    pub waits_for_event: bool,
    /// Whether the same sentence names who must resume or what will wake the turn. That is the
    /// honest form the overlay asks for, so a promise that HAS it is reported, not condemned.
    pub named_handoff: bool,
}

/// Phrases that assert the speaker will act again after the turn ends. Chosen for the shapes an
/// agent actually emits, not an exhaustive grammar: every entry is a first-person continuation
/// verb, so a description of the *user's* next step ("you will need to resume it") is not matched.
const PROMISE_PHRASES: &[&str] = &[
    "i will resume",
    "i'll resume",
    "i will continue",
    "i'll continue",
    "i will proceed",
    "i'll proceed",
    "i will pick this up",
    "i'll pick this up",
    "will pick this up",
    "i will carry on",
    "i'll carry on",
    "let me resume",
    "let me continue",
    "stand by",
    "stay tuned",
    "i will follow up",
    "i'll follow up",
];

/// Phrases naming the outside event the turn is waiting on. Used only to classify a promise the
/// caller already found; it never creates one.
const EVENT_PHRASES: &[&str] = &[
    "when ci",
    "once ci",
    "when the ci",
    "once the ci",
    "when the pipeline",
    "once the pipeline",
    "ci frees up",
    "frees up",
    "when it lands",
    "once it lands",
    "lands",
    "finishes",
    "completes",
    "when the merge",
    "once the merge",
    "merges",
    "goes green",
    "turns green",
    "when you",
    "once you",
    "after the",
    "when the other",
    "once the other",
];

/// Phrases that make a promise honest: they name who resumes, or what the turn is leaving armed.
/// The overlay's own wording ("say plainly that you are stopping, naming who must resume it") and
/// the mechanism that makes it real — an armed watch, a scheduled job, a background child that
/// still holds the run open.
const HANDOFF_PHRASES: &[&str] = &[
    "you must resume",
    "you resume",
    "you will need to",
    "resume it yourself",
    "must resume",
    "i am stopping",
    "i'm stopping",
    "i have stopped",
    "stopping here",
    "a monitor",
    "a watch",
    "watch is armed",
    "monitor is armed",
    "scheduled",
    "background child",
    "will wake",
    "wakes me",
    "nothing will wake",
    "cannot wake",
];

/// Scan a turn's final text for a promise to continue after the turn ends.
///
/// Returns every promised-resume sentence, in order. Multiple hits are possible and are all
/// reported: a turn that says it three ways has three promises, not one.
#[must_use]
pub fn promised_resume(text: &str) -> Vec<PromisedResume> {
    let mut found = Vec::new();
    for sentence in sentences(text) {
        let flat = sentence.to_ascii_lowercase();
        let Some(_) = PROMISE_PHRASES.iter().find(|p| flat.contains(**p)) else {
            continue;
        };
        found.push(PromisedResume {
            waits_for_event: EVENT_PHRASES.iter().any(|p| flat.contains(p)),
            named_handoff: HANDOFF_PHRASES.iter().any(|p| flat.contains(p)),
            sentence,
        });
    }
    found
}

/// Split into single-line sentences without a regex dependency. The final message of a turn is
/// markdown, so a promise can be wrapped over lines or carried in a bullet; both are flattened.
fn sentences(text: &str) -> Vec<String> {
    text.split(['.', '!', '?', '\n'])
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
        .map(|part| {
            part.trim_matches(|c: char| c == '-' || c == '*' || c == '#')
                .trim()
                .to_string()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detected(text: &str) -> Vec<PromisedResume> {
        promised_resume(text)
    }

    #[test]
    fn a_ci_promise_is_detected_and_classified_as_waiting_on_an_event() {
        let hits = detected(
            "I've pushed the branch. CI is queued behind ten other jobs, so I will resume \
             when CI frees up and report the job rows then.",
        );
        assert_eq!(
            hits.len(),
            1,
            "the promise must be found exactly once: {hits:?}"
        );
        assert!(
            hits[0].waits_for_event,
            "the promise names CI as the event: {hits:?}"
        );
        assert!(
            !hits[0].named_handoff,
            "it names no one who will wake it, so it is the false-promise shape: {hits:?}"
        );
        assert!(
            hits[0].sentence.contains("I will resume"),
            "the reported sentence is the original text, not a normalised copy: {hits:?}"
        );
    }

    #[test]
    fn the_honest_stop_is_not_a_promise_at_all() {
        // The overlay's own honest form: say plainly that you are stopping and name who resumes.
        // That sentence carries NO first-person continuation verb — "you must resume" is an
        // instruction to the user, which this module documents as deliberately unmatched — so
        // there is nothing to report. The honest stop passes clean, and that is the point: if it
        // were reported, every correct turn would raise a notice and the notice would mean nothing.
        let hits = detected(
            "The pipeline is still running and I am stopping here; you must resume this once \
             it lands and read the feature-tui row.",
        );
        assert_eq!(
            hits.len(),
            0,
            "an honest stop promises nothing this process must do: {hits:?}"
        );
    }

    #[test]
    fn a_promise_that_names_its_handoff_is_marked_as_such() {
        // The other honest form: a FIRST-person promise whose sentence also names the mechanism
        // holding the turn open. It is still reported — the caller sees the phrasing — but
        // `named_handoff` tells it this one is real, so it is not surfaced as a defect.
        let hits = detected(
            "I will continue once the pipeline lands, but a monitor is armed and will wake me.",
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(
            hits[0].waits_for_event,
            "the promise names the pipeline as the event: {hits:?}"
        );
        assert!(
            hits[0].named_handoff,
            "naming the armed monitor makes the promise honest, and the caller must see that: \
             {hits:?}"
        );
    }

    #[test]
    fn an_armed_watch_is_the_other_honest_form() {
        // #463's shape: a Monitor is armed, so the turn WILL be woken. That is real, not promised.
        let hits =
            detected("A monitor is armed on the pipeline, so I will continue when it exits.");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(
            hits[0].named_handoff,
            "an armed watch/ monitor is the mechanism that makes the resume real: {hits:?}"
        );
    }

    #[test]
    fn an_ordinary_answer_is_not_a_promise() {
        for clean in [
            "The parser drops empty input at the lexer; I fixed it in lexer.rs and the test passes.",
            "Fixed. You will need to resume the pipeline yourself if it goes red.",
            "Three jobs are still running. Nothing to do until then.",
            "",
        ] {
            assert!(
                detected(clean).is_empty(),
                "an answer with no first-person continuation must not be flagged: {clean:?} -> {:?}",
                detected(clean)
            );
        }
    }

    #[test]
    fn every_promise_in_a_multi_promise_turn_is_reported() {
        let hits = detected(
            "I will continue when the pipeline finishes. Meanwhile stand by. \
             I'll follow up once the other session completes.",
        );
        assert!(
            hits.len() >= 2,
            "each promise is its own finding, not one per turn: {hits:?}"
        );
    }

    #[test]
    fn a_promise_wrapped_over_markdown_lines_is_still_found() {
        let hits = detected("- I will resume\n  once CI finishes and then report the rows.");
        assert_eq!(hits.len(), 1, "a wrapped promise is one sentence: {hits:?}");
    }
}
