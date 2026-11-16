//! #596 **a narrated plan is not a finished task.** In a non-interactive `--print` run nothing
//! will ask the turn to continue: the process exits when the loop ends. So a turn that *announces*
//! the work it is about to do and emits no tool call ends the run having done none of it. Observed
//! on TB2 `circuit-fibsqrt` (DeepSeek Flash): Jack's final result was "I'll start by reading the
//! simulator and the example gates file.", and it stopped after four turns; Terminus 2 kept working
//! for 53 minutes on the same model and solved the task.
//!
//! ## Why a detector here, and only in headless
//!
//! The interactive TUI already recovers: the user reads the sentence, sees the turn end, and types
//! "go on". `--print` has no such reader, so the same sentence is a silent truncation of the task.
//! The interactive path is therefore untouched by construction — [`decide`] is only consulted when
//! the run is headless.
//!
//! This is deliberately a **deterministic, judge-free** detector over the turn's own final
//! sentence, in the house style of [`crate::promised_resume`]: the phrasing the loop must not
//! misread is named at the seam where the turn actually ends, with no second model call and no
//! dependence on a gate that may be switched off.
//!
//! ## The rule
//!
//! Two different scans, for two different reasons:
//!
//! - **Completion is judged over the whole reply.** A stated completion is a veto on continuing, so
//!   "the task is complete; I'll summarise what changed" ends the run even though its last sentence
//!   looks ahead. [`COMPLETION_PHRASES`] is limited to **task-level** completion, because "the file
//!   read is complete" is progress, not a finished task.
//! - **Narration is judged from the last sentence.** "I've finished reading the file. Now let me run
//!   the tests." is real work followed by an announcement of the next step: it must continue, and a
//!   whole-reply scan for a progress word would wrongly end the run there.

/// How many narrated turns the loop will answer before it gives up and ends the run.
///
/// Two is enough to recover the observed shape (narrate, then act) without letting a model that
/// only ever narrates burn the run: the third narrated turn ends it.
pub const MAX_CONTINUATIONS: u32 = 2;

/// The continuation handed to the model when a narrated turn is recovered. It names what went
/// wrong and what to do instead, and it never claims the work happened.
pub const NARRATION_CONTINUE: &str = "[no-tool-turn] Your last reply announced an action and then \
     ended the turn without making any tool call, so nothing was done. Carry the work out now: \
     emit the tool call, or state plainly that the task is complete.";

/// First-person phrasings that announce an action the speaker is about to take.
///
/// Every entry is a *self*-action, so a description of the user's or a teammate's next step is not
/// matched. Chosen for the shapes an agent actually emits, not an exhaustive grammar.
const FUTURE_WORK_PHRASES: &[&str] = &[
    "i'll",
    "i will",
    "i'm going to",
    "i am going to",
    "i'm about to",
    "i am about to",
    "let me",
    "let's",
    "next,",
    "next i",
    "now i'll",
    "now let",
    "i need to",
    "i should",
    "i'm starting",
    "i am starting",
    "begin by",
    "start by",
    "start with",
    "plan to",
];

/// Phrases that state the **task** is finished. Deliberately not "finished" or "complete" on their
/// own: "the file read is complete, next I'll parse it" is progress with work still to do, and
/// ending the run there is the very truncation this module exists to stop.
const COMPLETION_PHRASES: &[&str] = &[
    "task is complete",
    "task complete",
    "task_complete",
    "task is done",
    "task is finished",
    "work is complete",
    "work is done",
    "all done",
    "no further action",
    "nothing left to do",
    "that's everything",
];

/// What a headless run does with a tool-free turn's final text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The turn states completion, or says nothing that reads as a plan: end the run.
    End,
    /// The turn announced work it did not do: continue the loop.
    Continue,
}

/// The last non-empty sentence of a reply.
///
/// Splitting is intentionally crude — terminal punctuation and newlines — because the input is a
/// model's prose, not a grammar, and the only question asked of the result is whether it announces
/// a future action. The slice borrows from `text`.
fn last_sentence(text: &str) -> &str {
    let mut last = "";
    // A plain forward pass with no `DoubleEndedIterator` bound: the split pattern is a closure, and
    // the only thing needed here is the last non-empty fragment.
    for fragment in text.split(|c: char| matches!(c, '.' | '!' | '?' | '\n')) {
        let trimmed = fragment.trim();
        if !trimmed.is_empty() {
            last = trimmed;
        }
    }
    last
}

/// Whether the reply's **last sentence** announces an action the turn did not take.
#[must_use]
pub fn announces_future_work(text: &str) -> bool {
    let tail = last_sentence(text).to_ascii_lowercase();
    !tail.is_empty()
        && FUTURE_WORK_PHRASES
            .iter()
            .any(|phrase| tail.contains(phrase))
}

/// Whether the reply states the **task** is finished.
///
/// This scans the **whole** reply, unlike [`announces_future_work`]: a stated completion is a veto
/// on continuing, so "the task is complete; I'll summarise what changed" ends the run even though
/// its last sentence looks ahead. Narration, by contrast, is read from the tail only — see
/// [`decide`].
#[must_use]
pub fn states_completion(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    COMPLETION_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// Decide what a headless run does with this tool-free turn's text.
///
/// A completion statement wins over a trailing look-ahead, because "the task is complete; I'll
/// summarise what changed" is a finished task with a summary of it, not work still owed.
#[must_use]
pub fn decide(text: &str) -> Decision {
    if states_completion(text) {
        Decision::End
    } else if announces_future_work(text) {
        Decision::Continue
    } else {
        Decision::End
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_observed_tb2_sentence_is_narration() {
        // The exact final text from `circuit-fibsqrt` that ended the run after four turns.
        let text = "I'll start by reading the simulator and the example gates file.";
        assert_eq!(decide(text), Decision::Continue);
    }

    #[test]
    fn a_completion_statement_ends_the_run() {
        for text in [
            "The task is complete.",
            "All done — the tests pass.",
            "Task complete.",
            "Nothing left to do.",
        ] {
            assert_eq!(decide(text), Decision::End, "must end on: {text}");
        }
    }

    #[test]
    fn a_plain_answer_with_no_plan_ends_the_run() {
        // No announcement and no completion word: an ordinary final answer must not be retried.
        assert_eq!(decide("The answer is 42."), Decision::End);
        assert_eq!(decide(""), Decision::End);
    }

    #[test]
    fn the_last_sentence_decides_not_the_whole_reply() {
        // Real work happened, the next step is announced, the task is not done: continue. A
        // whole-reply scan for a progress word would wrongly end the run here.
        let text = "The file read is complete. Now let me run the tests.";
        assert_eq!(decide(text), Decision::Continue);
    }

    #[test]
    fn completion_wins_over_a_trailing_look_ahead() {
        // A finished task whose last clause looks ahead still ends.
        let text = "The task is complete. I'll summarize what changed.";
        assert_eq!(decide(text), Decision::End);
    }

    #[test]
    fn a_user_directive_is_not_mistaken_for_the_agents_plan() {
        // Second person is the user's step, not a self-action.
        assert_eq!(
            decide("You will need to run the tests yourself."),
            Decision::End
        );
    }
}
