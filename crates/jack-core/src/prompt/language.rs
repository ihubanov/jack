//! **P-14 — `# Language`.**
//!
//! Present **only when a non-default response language is configured** (P-14). Jack's default is
//! English, and English is the model's own default, so a "default" (or unset) language renders
//! **nothing** — announcing "respond in English" would be a no-op line at best and a cache-churning
//! one at worst.
//!
//! The **heading `# Language` is load-bearing** (a model keys off it; `docs/HARNESS_AGENT_PROMPTS.md`
//! §2.12 pins it). The body is Jack's own prose carrying the same instruction; per the register's §1
//! ruling the earlier harness's reproduced string is not a copy source.
//!
//! **Dynamic** — the language is a per-session configuration fact, so the section lives below the
//! cache boundary.

use super::Facts;

/// Render the language section, or empty when the default language is in force.
#[must_use]
pub fn render(f: &Facts) -> String {
    let language = f.language.trim();
    if language.is_empty() {
        return String::new();
    }
    format!(
        "# Language\n\nRespond in {language}. Use {language} for explanations, comments, and \
         everything you say to the user. Keep technical terms and code identifiers in their \
         original form."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn absent_at_the_default_language() {
        assert_eq!(render(&Facts::default()), "");
        let blank = Facts {
            language: "   ".into(),
            ..Default::default()
        };
        assert_eq!(render(&blank), "");
    }

    #[test]
    fn present_and_names_the_language_when_configured() {
        let facts = Facts {
            language: "French".into(),
            ..Default::default()
        };
        let got = render(&facts);
        assert!(got.starts_with("# Language\n"), "heading is pinned: {got}");
        assert!(got.contains("Respond in French."));
        assert!(got.contains("technical terms and code identifiers"));
    }
}
