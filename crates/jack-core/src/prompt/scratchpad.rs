//! **P-17 — `# Scratchpad Directory`.**
//!
//! Present **only when a per-session scratchpad exists** — i.e. a scratchpad directory is enabled
//! and resolved for this session. The pinned heading is `# Scratchpad Directory` and the section
//! names the exact directory the model should use for temporary files in place of the system temp
//! directory (`docs/HARNESS_AGENT_PROMPTS.md` §2.12).
//!
//! **Dynamic** — the scratchpad path is session-specific (it is not shared between sessions), so it
//! lives below the cache boundary. Empty path → the section is absent.

use super::Facts;

/// Render the scratchpad section, or empty when there is no per-session scratchpad.
#[must_use]
pub fn render(f: &Facts) -> String {
    let dir = f.scratchpad.trim();
    if dir.is_empty() {
        return String::new();
    }
    format!(
        "# Scratchpad Directory\n\n\
         Use this session's scratchpad directory for temporary files instead of the system temp \
         directory:\n`{dir}`\n\n\
         Use it for intermediate results, throwaway scripts, and any file that would otherwise go \
         to the system temp directory. Only use the system temp directory if the user asks for it. \
         This directory is session-specific and isolated from the user's project."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Facts;

    #[test]
    fn absent_when_no_scratchpad_exists() {
        assert_eq!(render(&Facts::default()), "");
        let blank = Facts {
            scratchpad: "  ".into(),
            ..Default::default()
        };
        assert_eq!(render(&blank), "");
    }

    #[test]
    fn present_and_names_the_exact_directory_when_enabled() {
        let facts = Facts {
            scratchpad: "/home/u/.jack/scratchpad/abc".into(),
            ..Default::default()
        };
        let got = render(&facts);
        assert!(got.starts_with("# Scratchpad Directory\n"), "got: {got}");
        assert!(got.contains("`/home/u/.jack/scratchpad/abc`"));
        assert!(got.contains("instead of the system temp directory"));
    }
}
