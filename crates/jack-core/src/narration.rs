//! #596 **a narrated plan is not a finished task.** In a non-interactive `--print` run nothing
//! will ask the turn to continue: the process exits when the loop ends. So a turn that *announces*
//! the work it is about to do and emits no tool call ends the run having done none of it. Observed
//! on TB2 `circuit-fibsqrt` (DeepSeek Flash): Jack's final result was "I'll start by reading the
//! simulator and the example gates file.", and it stopped after four turns; Terminus 2 kept working
//! for 53 minutes on the same model and solved the task.
//!
//! ## Why a detector here
//!
//! `--print` has no reader, so the same sentence is a silent truncation of the task, and
//! [`decide`] is consulted unconditionally there. An interactive session has a reader, but #767
//! measured that the reader does not recover it reliably: the operator read "Next is the UAT fleet
//! health check, then the two fleet-lane tests." as *still working* and sat idle, with three
//! objectives still open. So the interactive path now asks a **narrower** question —
//! [`decide_interactive`] — behind three conditions the headless arm does not need (the user asked
//! nothing, the thread has open objectives, nothing is blocking), and answers it at most
//! [`INTERACTIVE_MAX_CONTINUATIONS`] times per **user turn**.
//!
//! The two arms stay SEPARATE rather than one widened `decide`: `--print` runs must not gain the
//! open-objective condition (a headless run has no tier on most deployments, so requiring open
//! objectives there would disarm #596's fix), and an interactive turn must not gain the headless
//! arm's unconditional answer to a bare "I'll…" with no objective behind it.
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
    // A plain forward pass with no `DoubleEndedIterator` bound: the char-array pattern is a
    // `Pattern` impl, and the only thing needed here is the last non-empty fragment.
    for fragment in text.split(['.', '!', '?', '\n']) {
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

/// Words that mark a reply as making a claim about the **world** — work done, files touched,
/// commands run, a result observed — rather than about the conversation itself.
///
/// Deliberately stems rather than a grammar: the marker's job is only to VETO the conversational
/// reading, so a false positive costs nothing but the old behaviour.
const WORLD_CLAIM_WORDS: &[&str] = &[
    "done",
    "fixed",
    "add",
    "added",
    "change",
    "changed",
    "update",
    "updated",
    "remove",
    "removed",
    "delete",
    "deleted",
    "wrote",
    "write",
    "created",
    "ran",
    "run",
    "installed",
    "passes",
    "passed",
    "fails",
    "failed",
    "tests",
    "test",
    "build",
    "commit",
    "committed",
    "merged",
    "deployed",
    "serves",
    "running",
    "verified",
    "checked",
];

/// How many words an acknowledgement may have before it stops reading as one.
///
/// A conversational turn is a sentence or two ("ok", "sure, happy to help", "hello!"). Anything
/// longer has usually got something in it worth checking, so the length is a second veto that
/// costs nothing: a claim the word list misses still trips this.
const CONVERSATIONAL_MAX_WORDS: usize = 12;

/// **#800: is this reply conversational**, i.e. one that makes no claim about the world?
///
/// The verify gate refuses a turn whose reply asserts something and cites no call. A plain "ok"
/// asserts nothing a tool could have shown, so blocking it — and paying a model call to be told to
/// show a command that was never run — is the over-blocking #787 measured. This predicate is the
/// gate's question, kept here beside the other reply-shape detectors.
///
/// Every test errs toward **not** conversational, so the gate keeps its old behaviour on any doubt:
///
/// - empty text is conversational (there is nothing to check), but a stated completion
///   ([`states_completion`]) or an announcement ([`announces_future_work`]) is not;
/// - any of a backtick, a path separator or a digit is a claim marker ("`cargo test` passes",
///   "see src/lib.rs:12", "3 of 4 green");
/// - more than [`CONVERSATIONAL_MAX_WORDS`] words is not conversational;
/// - any [`WORLD_CLAIM_WORDS`] token, matched as a whole word, is not conversational.
///
/// It can only ever SKIP the gate, never refuse: a reply it wrongly calls conversational simply
/// gets today's pass-without-verify rather than a steer.
#[must_use]
pub fn is_conversational_reply(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim();
    if trimmed.is_empty() {
        return true;
    }
    if states_completion(trimmed) || announces_future_work(trimmed) {
        return false;
    }
    if trimmed.contains('`') || trimmed.contains('/') || trimmed.contains('\\') {
        return false;
    }
    if trimmed.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    if trimmed.split_whitespace().count() > CONVERSATIONAL_MAX_WORDS {
        return false;
    }
    let claims = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| WORLD_CLAIM_WORDS.contains(&word));
    !claims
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

/// How many forward-intent re-prompts one **user turn** may be answered with.
///
/// Two, matching [`MAX_CONTINUATIONS`]: the observed shape ("announce the plan, then stop") is
/// recovered by the first, and a model that only ever narrates still ends on the third narrated
/// turn instead of spinning. This budget is the USER TURN's, not the run's: it is a run local, and
/// an interactive run *is* one user turn — the driver appends the prompt and calls the loop for it
/// — so a fresh prompt starts a fresh budget while the headless `narration_continues` keeps its own.
pub const INTERACTIVE_MAX_CONTINUATIONS: u32 = 2;

/// The re-prompt handed to an interactive model whose turn announced a next step and stopped.
///
/// #767's wording, kept exactly: it names the fault and gives the model the two honest exits — do
/// the work, or ask the user.
pub const FORWARD_INTENT_CONTINUE: &str = "You announced the next step but stopped; do it now or \
     ask the user explicitly.";

/// Second-person / interrogative shapes that make a reply a **question to the user** rather than a
/// plan the model owes.
///
/// The structural test is the trailing `?`, but a model writing prose often ends "Want me to also
/// do X." with a full stop, so the last sentence is scanned for these openers too. Every entry is
/// addressed *at* the reader — "should I", "want me to", "shall I" — so a self-action ("I should
/// run the tests") is not a question.
const QUESTION_PHRASES: &[&str] = &[
    "want me to",
    "would you like",
    "do you want",
    "should i",
    "shall i",
    "may i",
    "can i",
    "which would you",
    "any preference",
    "your call",
    "let me know",
    "confirm",
];

/// Whether the reply **asks the user something** in its last sentence.
///
/// A question wins over a trailing look-ahead: "I've read both files. Want me to also run the
/// suite?" ends the turn correctly — the user is the next actor.
#[must_use]
pub fn asks_the_user(text: &str) -> bool {
    // The closing `?` is the reliable structural signal and is tested on the whole text, because
    // [`last_sentence`] splits *on* the `?` and would strip it.
    if text.trim_end().ends_with('?') {
        return true;
    }
    let tail = last_sentence(text).to_ascii_lowercase();
    !tail.is_empty() && QUESTION_PHRASES.iter().any(|phrase| tail.contains(phrase))
}

/// Decide whether an **interactive** turn that would otherwise end must be re-prompted (#767).
///
/// Narrower than [`decide`] in both directions that matter to a session with a reader:
///
/// - **A question ends the turn.** The user is the next actor, so re-prompting would race the
///   operator's own reply.
/// - **No open objective ends the turn.** "Next I'll…" with an empty thread is a status line about
///   a task nobody is tracking; there is nothing the continuation could be owed to.
///
/// Everything else is [`decide`]'s own rule, unchanged: the completion veto still holds (a stated
/// completion is a finished task even when its last clause looks ahead), and the narration scan is
/// still the **tail** only.
#[must_use]
pub fn decide_interactive(text: &str, open_objectives: bool) -> Decision {
    if !open_objectives || asks_the_user(text) {
        return Decision::End;
    }
    decide(text)
}

/// The switch that arms [`decide_interactive`], following the house shape of the neighbouring
/// gates (`JACK_VERIFY_GATE`): **default ON** — this is a fix, not an experiment — with any falsy
/// spelling of `JACK_FORWARD_INTENT_CONTINUE` as the operator's off switch.
///
/// A run switches it off and the interactive arm is not reached at all, so a session that turns it
/// off is byte-identical to the one before #767.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NarrationSettings {
    /// Whether an interactive forward-intent turn is re-prompted.
    pub forward_intent: bool,
}

impl Default for NarrationSettings {
    fn default() -> Self {
        Self::install_default()
    }
}

impl NarrationSettings {
    /// The install policy: ON.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            forward_intent: true,
        }
    }

    /// Resolve the switch from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get("JACK_FORWARD_INTENT_CONTINUE") {
            settings.forward_intent = truthy(&value);
        }
        settings
    }
}

/// Is `value` truthy? Unset never reaches here; any falsy spelling is the off switch.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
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

    // ---------------------------------------------------------------------------------------
    // #767 — the interactive arm. Every case here is the DECISION TABLE the issue names, so the
    // conditions are pinned where they are cheap rather than only end-to-end.
    // ---------------------------------------------------------------------------------------

    #[test]
    fn the_767_witness_is_forward_intent() {
        // The exact sentence the operator read as "still working".
        assert_eq!(
            decide_interactive(
                "Next is the UAT fleet health check, then the two fleet-lane tests.",
                true
            ),
            Decision::Continue
        );
    }

    #[test]
    fn a_trailing_question_ends_the_turn() {
        // The structural signal: the reply ends in `?`. The user is the next actor.
        for text in [
            "I have read both files. Should I run the suite?",
            "Want me to also update the changelog?",
        ] {
            assert_eq!(decide_interactive(text, true), Decision::End, "{text}");
        }
        // Prose that asks without the `?`.
        assert_eq!(
            decide_interactive(
                "Next is the health check. Let me know if you would like it.",
                true
            ),
            Decision::End
        );
    }

    #[test]
    fn no_open_objective_ends_the_turn() {
        // Nothing is tracking the announced step, so there is nothing to be owed.
        assert_eq!(
            decide_interactive("Next is the UAT fleet health check.", false),
            Decision::End
        );
    }

    #[test]
    fn the_completion_veto_survives_the_interactive_arm() {
        // A finished task whose last clause looks ahead still ends, exactly as in [`decide`].
        assert_eq!(
            decide_interactive("The task is complete. I'll summarize what changed.", true),
            Decision::End
        );
    }

    #[test]
    fn the_question_tests_do_not_fire_on_a_self_action() {
        // "I should run the tests" is the model's own step, not a question to the user.
        assert!(!asks_the_user(
            "I've read the config. I should run the tests."
        ));
        assert!(asks_the_user(
            "I've read the config. Should I run the tests?"
        ));
        assert!(asks_the_user("That is done. Want me to also tag it."));
    }

    #[test]
    fn the_switch_defaults_on_and_a_falsy_spelling_switches_it_off() {
        assert!(NarrationSettings::from_get(|_| None).forward_intent);
        for off in ["0", "false", "off", "no", "disabled", ""] {
            assert!(
                !NarrationSettings::from_get(|_| Some(off.to_string())).forward_intent,
                "{off:?} must switch the arm off"
            );
        }
        assert!(NarrationSettings::from_get(|_| Some("1".to_string())).forward_intent);
    }

    // --- #800: the conversational classification the verify gate skips on ---------------------

    #[test]
    fn the_repro_acknowledgement_is_conversational() {
        // The observed repro: `hi, just reply ok` / `ok`. This is the turn that cost two model calls.
        for text in [
            "ok",
            "Ok.",
            "sure",
            "Hello!",
            "Hi there",
            "ok, happy to help",
            "Understood — ask away",
            "You're welcome",
        ] {
            assert!(
                is_conversational_reply(text),
                "a bare acknowledgement is conversational: {text:?}"
            );
        }
    }

    #[test]
    fn an_empty_reply_is_conversational_and_so_is_whitespace() {
        // Nothing was said, so nothing can be checked.
        assert!(is_conversational_reply(""));
        assert!(is_conversational_reply("   \n "));
    }

    #[test]
    fn a_claim_about_work_is_not_conversational() {
        // The other direction, and the one that must not regress: each of these says something about
        // the world that a tool could have shown.
        for text in [
            "I fixed the bug and the tests pass",
            "Done.",
            "Updated the config and restarted the service",
            "The parser is fixed now",
            "Removed the stale lock file",
        ] {
            assert!(
                !is_conversational_reply(text),
                "a work claim must still be verified: {text:?}"
            );
        }
    }

    #[test]
    fn a_claim_marker_is_not_conversational_even_when_short() {
        // Backtick, path separator and digit are markers on their own, so a short reply carrying one
        // is not read as chat.
        for text in [
            "run `cargo test`",
            "see src/lib.rs",
            "3 of 4 green",
            "port 8080",
        ] {
            assert!(
                !is_conversational_reply(text),
                "a claim marker vetoes the conversational reading: {text:?}"
            );
        }
    }

    #[test]
    fn a_long_reply_is_not_conversational() {
        // Twelve words is the cap; a long answer usually has something in it. No marker word here at
        // all, so only the length can decide it.
        let long = "this is an entirely ordinary sentence that goes on for a while indeed";
        assert!(long.split_whitespace().count() > CONVERSATIONAL_MAX_WORDS);
        assert!(!is_conversational_reply(long));
    }

    #[test]
    fn an_announcement_or_completion_vetoes_the_conversational_reading() {
        // Both already have their own meaning to the loop; the gate must not skip them.
        assert!(!is_conversational_reply("I'll run the tests"));
        assert!(!is_conversational_reply("The task is complete"));
    }

    #[test]
    fn a_claim_word_is_matched_as_a_whole_word_only() {
        // "okay" contains "ok"? It does not matter for `ok`. This guards the split: a stem must match
        // as a token, so a word merely containing it does not trip the list.
        assert!(is_conversational_reply("cool"));
        assert!(!is_conversational_reply("fixed"));
    }
}
