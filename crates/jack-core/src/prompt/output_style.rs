//! **P-15 — `# Output Style: <name>`.**
//!
//! Present **only when an output style is active** — i.e. a style other than the implicit default is
//! resolved for the session. The heading is `# Output Style: <name>` and the style's **own prompt**
//! body follows it (`docs/HARNESS_AGENT_PROMPTS.md` §2.12). The heading is pinned and load-bearing.
//!
//! The spec also couples P-15 to P-04: an active style rewrites the **intro section's** first
//! sentence. Jack's registry has no intro section yet (P-04 is `ABSENT`), so that coupling is
//! **not** implemented here and is recorded as non-coverage rather than faked.
//!
//! **Dynamic** — the active style is a per-session configuration fact.

use super::Facts;

/// Render the output-style section, or empty when no non-default style is active.
#[must_use]
pub fn render(f: &Facts) -> String {
    let name = f.output_style.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("default") {
        return String::new();
    }
    let body = f.output_style_prompt.trim();
    if body.is_empty() {
        return format!("# Output Style: {name}");
    }
    format!("# Output Style: {name}\n\n{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn absent_for_the_default_or_unset_style() {
        assert_eq!(render(&Facts::default()), "");
        let default = Facts {
            output_style: "default".into(),
            ..Default::default()
        };
        assert_eq!(render(&default), "");
    }

    #[test]
    fn present_with_the_heading_and_the_styles_own_prompt() {
        let facts = Facts {
            output_style: "Explanatory".into(),
            output_style_prompt: "Explain what the code does as you go.".into(),
            ..Default::default()
        };
        let got = render(&facts);
        assert!(
            got.starts_with("# Output Style: Explanatory\n\n"),
            "got: {got}"
        );
        assert!(got.contains("Explain what the code does as you go."));
    }

    #[test]
    fn heading_alone_when_the_style_has_no_prompt_body() {
        let facts = Facts {
            output_style: "Terse".into(),
            ..Default::default()
        };
        assert_eq!(render(&facts), "# Output Style: Terse");
    }
}
