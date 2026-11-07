//! The `/model` picker (#507) — the interactive surface for switching the session's model.
//!
//! The list is **passed in**, never owned here: jack-cli resolves it from the gateway's own
//! `/v1/models` answer (falling back to the models the settings layers configure), so this module
//! cannot invent a model a session does not serve. The picker renders the current model, the
//! choices, and a cursor; it returns a **row**, and applying the switch is the driver's job.
//!
//! The shape follows the `/rewind` picker (#232): a modal overlay the key reader drives (Up/Down
//! move, Enter confirms, Esc cancels), not a free-text prompt.

use crate::ModelChoice;

/// The `/model` picker's presentation state: what is active, and what can be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPicker {
    /// The model the session is using right now.
    pub current: String,
    /// The selectable models, in the order the source listed them.
    pub choices: Vec<String>,
}

impl ModelPicker {
    /// Build a picker for `current` over `choices`.
    #[must_use]
    pub fn new(current: impl Into<String>, choices: Vec<String>) -> Self {
        Self {
            current: current.into(),
            choices,
        }
    }

    /// The overlay's rows, with the **1-based** `selected` row carrying the `❯` cursor.
    ///
    /// The current model is marked separately from the cursor: opening the picker does not claim
    /// the cursor sits on it, and a session whose gateways list does not include its configured
    /// model still shows what it is using.
    #[must_use]
    pub fn lines_with_cursor(&self, selected: usize) -> Vec<String> {
        let mut lines = vec![format!("model: {}", self.current), String::new()];
        for (index, choice) in self.choices.iter().enumerate() {
            let cursor = if index + 1 == selected {
                "\u{276f}"
            } else {
                " "
            };
            let active = if choice == &self.current {
                " (current)"
            } else {
                ""
            };
            lines.push(format!("{cursor} {choice}{active}"));
        }
        lines.push(String::new());
        lines.push(
            "\u{2191}\u{2193} to navigate \u{b7} Enter to confirm \u{b7} Esc to cancel".into(),
        );
        lines
    }

    /// Resolve a **1-based** selection to the driver's choice. An out-of-range row is a cancel —
    /// selecting nothing must never switch the model.
    #[must_use]
    pub fn resolve(&self, selected: usize) -> ModelChoice {
        if selected >= 1 && selected <= self.choices.len() {
            ModelChoice::Chosen {
                index: selected - 1,
            }
        } else {
            ModelChoice::Cancel
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> ModelPicker {
        ModelPicker::new(
            "model-a",
            vec!["model-a".into(), "model-b".into(), "model-c".into()],
        )
    }

    /// Acceptance 1: the picker lists selectable models and names the current one — it is not a
    /// free-text prompt, and the current model is visible before any choice is made.
    #[test]
    fn the_picker_lists_the_current_model_and_every_choice() {
        let lines = picker().lines_with_cursor(1);
        let text = lines.join("\n");
        assert!(
            text.contains("model: model-a"),
            "current model missing: {text}"
        );
        for choice in ["model-a", "model-b", "model-c"] {
            assert!(text.contains(choice), "choice {choice} missing: {text}");
        }
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with('\u{276f}') && l.contains("model-a")),
            "the cursor must sit on a row (selection 1): {text}"
        );
        assert!(
            text.contains("(current)"),
            "the current model is marked: {text}"
        );
        // Exactly one cursor, and it MOVES with the selection — not pinned to row 1.
        let moved = picker().lines_with_cursor(2).join("\n");
        assert_eq!(moved.matches('\u{276f}').count(), 1, "{moved}");
        assert!(
            moved
                .lines()
                .any(|l| l.starts_with('\u{276f}') && l.contains("model-b")),
            "the cursor follows the selection: {moved}"
        );
    }

    /// A row maps to the 0-based index the driver applies; an out-of-range row cancels rather than
    /// silently picking the last model.
    #[test]
    fn a_row_resolves_to_its_index_and_nothing_out_of_range_switches() {
        let p = picker();
        assert_eq!(p.resolve(1), ModelChoice::Chosen { index: 0 });
        assert_eq!(p.resolve(3), ModelChoice::Chosen { index: 2 });
        assert_eq!(p.resolve(0), ModelChoice::Cancel);
        assert_eq!(p.resolve(4), ModelChoice::Cancel);
    }
}
