//! **P-19 — the closing summarize-tool-results reminder.**
//!
//! The **always-on** tail of the lead prompt: it sits **near the end** of the assembled prompt
//! ([`super::registry`]) and tells the model to write down what it still needs from a tool result
//! *while it has it*, because the raw result may be cleared later
//! (`docs/HARNESS_AGENT_PROMPTS.md` §2.12, where the row is marked **always**, not conditional).
//!
//! It is the sentence that makes tool-result clearing **safe** rather than lossy: it is what pairs
//! with P-18 `# Function Result Clearing`, but it is **not** gated on that feature — §2.12 names it
//! "always", so a session with clearing off still carries the reminder.
//!
//! **Dynamic** — it renders below the cache boundary, after the conditional tail sections. Its text
//! is fixed, so it renders identically every session; it is `Dynamic` only by **position** (a
//! `Static` section ordered after a dynamic one is refused by [`super::assemble_with`]).

use super::Facts;

/// §2.12's summarize-tool-results reminder, verbatim. The document nests it under a bullet, so its
/// fence is indented two columns; the indentation is markdown list-nesting, not prompt text, and is
/// stripped here. Pinned to the fence (de-indented) by `the_reminder_matches_its_spec_fence`.
const SPEC_SUMMARIZE_REMINDER: &str = "When working with tool results, write down any important information you might need later in your\nresponse, as the original tool result may be cleared later.";

/// Render the closing summarize-tool-results reminder. **Always** present — it reads no fact.
#[must_use]
pub fn render(_: &Facts) -> String {
    SPEC_SUMMARIZE_REMINDER.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_present_regardless_of_session_facts() {
        let got = render(&Facts::default());
        assert_eq!(got, SPEC_SUMMARIZE_REMINDER);
        assert!(
            got.contains("write down any important information you might need later"),
            "got: {got}"
        );
        // …and identical for a populated session: the reminder is not session-specific.
        let facts = Facts {
            cwd: "/elsewhere".into(),
            is_git: true,
            ..Default::default()
        };
        assert_eq!(render(&facts), got);
    }

    /// The constant IS its fence, byte-for-byte after stripping the document's markdown list-nesting
    /// indent — a paraphrase (or an edit to the Rust string instead of the document) is a failure,
    /// not a silent drift.
    #[test]
    fn the_reminder_matches_its_spec_fence() {
        let doc = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/HARNESS_AGENT_PROMPTS.md"
        ));
        // Anchor on the §2.12 bullet (unique), not the bare phrase — the §1 layout also names it.
        let anchor = "- **summarize-tool-results reminder**";
        let start = doc.find(anchor).expect("reminder anchor not found");
        let mut lines = doc[start..].lines();
        for line in lines.by_ref() {
            if line.trim() == "```" {
                break;
            }
        }
        let body: Vec<String> = lines
            .take_while(|l| l.trim() != "```")
            .map(|l| l.strip_prefix("  ").unwrap_or(l).to_string())
            .collect();
        assert!(!body.is_empty(), "empty fence for the reminder");
        assert_eq!(
            SPEC_SUMMARIZE_REMINDER,
            body.join("\n"),
            "the summarize-tool-results reminder is not §2.12's fence verbatim"
        );
    }
}
