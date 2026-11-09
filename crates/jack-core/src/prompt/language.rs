//! **P-14 — `# Language`.**
//!
//! **Always present**, including at the default. The anchor is one short line naming the session's
//! response language — the configured language, or **English** at the default — so the language is
//! **stated, not assumed**. A model's own language prior is not guaranteed to match the harness's
//! default, and an unanchored session can drift into that prior (#515).
//!
//! The **heading `# Language` is load-bearing** (a model keys off it; `docs/HARNESS_AGENT_PROMPTS.md`
//! §2.12 pins it). The body is Jack's own prose carrying the same instruction; per the register's §1
//! ruling the earlier harness's reproduced string is not a copy source.
//!
//! **Dynamic** — the language is a per-session configuration fact, so the section lives below the
//! cache boundary.

use super::Facts;

/// The response language named when no non-default language is configured.
const DEFAULT_LANGUAGE: &str = "English";

/// Render the always-on, one-line language anchor (#515).
#[must_use]
pub fn render(f: &Facts) -> String {
    let configured = f.language.trim();
    let language = if configured.is_empty() {
        DEFAULT_LANGUAGE
    } else {
        configured
    };
    format!("# Language\n\nRespond in {language}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn the_anchor_is_always_present_and_names_english_at_the_default() {
        assert_eq!(
            render(&Facts::default()),
            "# Language\n\nRespond in English."
        );
        let blank = Facts {
            language: "   ".into(),
            ..Default::default()
        };
        assert_eq!(render(&blank), "# Language\n\nRespond in English.");
    }

    #[test]
    fn the_anchor_names_a_configured_language() {
        let facts = Facts {
            language: "French".into(),
            ..Default::default()
        };
        let got = render(&facts);
        assert_eq!(
            got, "# Language\n\nRespond in French.",
            "the anchor names the configured language: {got}"
        );
        assert!(got.starts_with("# Language\n"), "heading is pinned: {got}");
    }
}
