//! #658: the bounded corrective rounds a run gets after a tool call whose **arguments** did not
//! parse, and the shape of the feedback each round carries.
//!
//! The fault was observed on a fresh session, three times in a row: the model wrote a Rust test
//! containing inline JSON/SSE text, the quotes nested inside the tool-call arguments, and the turn
//! died with the footer "the model's reply was unusable (the model issued a tool call whose
//! arguments were malformed) and its retry was unusable too; the turn produced no answer". Nothing
//! told the model WHAT was wrong with the call, so a re-prompt reproduced the same call, and an
//! unattended lane simply stopped.
//!
//! This module owns the two things that make the recovery bounded and honest:
//!
//! * the **budget** ([`MalformedSettings::corrective_rounds`]) — how many times a run may hand a
//!   malformed-call report back to the model before it stops, and
//! * the **wording** ([`corrective_note`]) — what that report says, with a hard cap on its size so
//!   a huge malformed payload can never blow the context.
//!
//! The budget takes the same shape as [`crate::verify::VerificationSettings::max_refusals`]: a
//! plain `u32` in a settings struct carried by [`crate::AgentConfig`], defaulted by a named
//! constant, resolved once from the environment by the CLI, and read by the loop. Never zero in
//! effect — zero is lifted to one — so a misconfiguration cannot remove the one correction the
//! fault needs to be recoverable at all.

/// How many corrective rounds a run may take on malformed tool-call ARGUMENTS by default.
///
/// **Two**, which is one more than the single blind retry the #543 degenerate path grants: the
/// fault is mechanical (an unescaped quote, a split edit) rather than a model that will not answer,
/// and the observed failure was a model that made the SAME mistake twice. Two rounds let the first
/// report teach the shape and the second survive a near-miss, while a run that never complies still
/// ends on a named outcome instead of looping.
pub const DEFAULT_CORRECTIVE_ROUNDS: u32 = 2;

/// How many malformed calls one corrective note names. Bounded because the note goes into the
/// context: a reply that emitted twenty unparseable calls must cost the same as one with two.
pub const MAX_CALLS_NAMED: usize = 3;

/// The bounded hint appended to every corrective note.
///
/// It names the three shapes this fault actually takes, so the model has an instruction it can act
/// on rather than only a diagnosis. Fixed text, so its cost is a constant and not a function of the
/// malformed payload.
pub const CORRECTIVE_HINT: &str = "Arguments must be exactly one JSON object. To write a large \
     file, split the edit into several smaller ones instead of one huge argument. Do not nest \
     unescaped quotes: escape them (\\\") or switch the quoting style of the surrounding string.";

/// #658: the run's settings for malformed tool-call arguments. Plain data only, so it is cloned
/// into children unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MalformedSettings {
    /// How many corrective rounds a run may take before it ends on a named outcome.
    ///
    /// Never zero in effect: [`Self::from_get`] and the loop both lift zero to one, so every run is
    /// offered at least the single correction the fault needs to be recoverable.
    pub corrective_rounds: u32,
}

impl Default for MalformedSettings {
    fn default() -> Self {
        Self {
            corrective_rounds: DEFAULT_CORRECTIVE_ROUNDS,
        }
    }
}

impl MalformedSettings {
    /// Resolve from the environment: `JACK_MALFORMED_TOOL_CALL_ROUNDS`.
    ///
    /// Unset keeps [`DEFAULT_CORRECTIVE_ROUNDS`]; an unparsable value is ignored rather than reset
    /// to something surprising; zero is lifted to one.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without the process
    /// environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::default();
        if let Some(rounds) = get("JACK_MALFORMED_TOOL_CALL_ROUNDS") {
            settings.corrective_rounds = rounds
                .trim()
                .parse::<u32>()
                .map_or(settings.corrective_rounds, |budget| budget.max(1));
        }
        settings
    }

    /// The budget in effect, with zero lifted to one. The loop reads THIS, so the "a run is always
    /// offered one correction" rule lives in one place rather than at the call site.
    #[must_use]
    pub fn effective_rounds(self) -> u32 {
        self.corrective_rounds.max(1)
    }
}

/// Build the corrective feedback for one round: the per-call detail the assembler recorded, plus
/// the bounded hint.
///
/// `notes` are the already-rendered, already-bounded lines from
/// [`jack_provider::AssistantTurn::unparsed_tool_argument_notes`]; only the first
/// [`MAX_CALLS_NAMED`] are used and the remainder are counted, so the note's size is bounded by a
/// constant no matter how many calls the reply carried.
#[must_use]
pub fn corrective_note(notes: &[String]) -> String {
    let mut out = String::from(
        "[malformed-arguments] Your previous tool call could not be read and was NOT executed: ",
    );
    for note in notes.iter().take(MAX_CALLS_NAMED) {
        out.push_str("\n- ");
        out.push_str(note);
    }
    if notes.len() > MAX_CALLS_NAMED {
        out.push_str(&format!(
            "\n- …and {} more call(s) with the same fault",
            notes.len() - MAX_CALLS_NAMED
        ));
    }
    out.push('\n');
    out.push_str(CORRECTIVE_HINT);
    out.push_str(" Re-issue the call with valid JSON arguments.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The budget is a setting: unset keeps the shipped default, a value is parsed, a zero is
    /// lifted to one, and junk is ignored rather than reset.
    #[test]
    fn the_corrective_budget_is_parsed_like_its_sibling_knobs() {
        assert_eq!(
            MalformedSettings::from_get(|_| None),
            MalformedSettings::default(),
            "unset keeps the shipped default"
        );
        assert_eq!(
            MalformedSettings::from_get(
                |key| (key == "JACK_MALFORMED_TOOL_CALL_ROUNDS").then_some("3".to_string())
            )
            .corrective_rounds,
            3,
            "a set budget is parsed"
        );
        assert_eq!(
            MalformedSettings::from_get(
                |key| (key == "JACK_MALFORMED_TOOL_CALL_ROUNDS").then_some("0".to_string())
            )
            .effective_rounds(),
            1,
            "zero is lifted to one, so a run always gets one correction"
        );
        assert_eq!(
            MalformedSettings::from_get(
                |key| (key == "JACK_MALFORMED_TOOL_CALL_ROUNDS").then_some("lots".to_string())
            ),
            MalformedSettings::default(),
            "junk is ignored, not guessed at"
        );
    }

    /// The note names at most [`MAX_CALLS_NAMED`] calls and says how many more there were, so its
    /// size is bounded by a constant and not by the reply's length.
    #[test]
    fn the_corrective_note_is_bounded() {
        let notes: Vec<String> = (0..10)
            .map(|i| format!("call c{i} (read_file): arguments are not one JSON object — oops"))
            .collect();
        let note = corrective_note(&notes);
        assert!(note.contains("call c0"), "{note}");
        assert!(note.contains("call c2"), "{note}");
        assert!(!note.contains("call c3"), "the tail is summarised: {note}");
        assert!(note.contains("and 7 more call(s)"), "{note}");
        assert!(
            note.contains("one JSON object"),
            "the hint is present: {note}"
        );
        assert!(
            note.len() < 2_000,
            "the note is bounded regardless of how many calls failed: {} bytes",
            note.len()
        );
    }
}
