//! **P-18 — `# Function Result Clearing`.**
//!
//! Present **only when tool-result clearing is on**. The pinned heading is
//! `# Function Result Clearing`, and the section names **how many results are always kept** — the
//! number is the load-bearing part, because it tells the model how far back it can still rely on a
//! raw tool result before it must have written the important part down
//! (`docs/HARNESS_AGENT_PROMPTS.md` §2.12).
//!
//! It pairs with the closing summarize-tool-results reminder (P-19): this section is what makes
//! clearing **safe** rather than lossy. The reminder, though, is **always** present (§2.12 names it
//! "always", not conditional) — turning clearing off drops **this** section only; the reminder
//! remains.
//!
//! **Dynamic** — the clearing policy is a per-session configuration fact.

use super::Facts;

/// Render the function-result-clearing section, or empty when clearing is off.
#[must_use]
pub fn render(f: &Facts) -> String {
    let Some(kept) = f.clearing_kept else {
        return String::new();
    };
    format!(
        "# Function Result Clearing\n\n\
         Older tool results are cleared from context automatically to free up space; the {kept} \
         most recent results are always kept. Write down anything you still need from a tool \
         result while you have it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn absent_when_clearing_is_off() {
        assert_eq!(render(&Facts::default()), "");
    }

    #[test]
    fn present_and_names_how_many_are_kept_when_on() {
        let facts = Facts {
            clearing_kept: Some(5),
            ..Default::default()
        };
        let got = render(&facts);
        assert!(
            got.starts_with("# Function Result Clearing\n"),
            "got: {got}"
        );
        assert!(got.contains("the 5 most recent results are always kept"));
    }
}
