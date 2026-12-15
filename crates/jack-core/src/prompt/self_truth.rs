//! **#332 phase 2 — Jack is the authority on Jack.**
//!
//! Asked about its own configuration, plugins, settings or hooks, a session answered from whatever
//! another command-line agent's behaviour it had seen: it described a settings key that is not read
//! here, and a plugin directory this tree does not use. The information existed — the generated
//! self-map and `--help` — and nothing told it to prefer them over recall.
//!
//! So this is the instruction to *look*, and the boundary that makes the answer checkable: the
//! self-map and `--help` are the only truth about Jack, and another CLI's behaviour is a guess
//! until confirmed against them.
//!
//! **Static** — the rule holds for every session and costs no per-session bytes. It sits beside
//! `roster_first`, which is the same shape of instruction about a different roster.
//!
//! Short on purpose, for the same reason: a rule read once and skimmed is not a rule.

/// The rule. Jack's own text — the issue states a behaviour, not copy.
pub const SPEC_SELF_TRUTH: &str = r##"# Jack is the authority on Jack

- **Answer from the map, not from recall.** For anything about Jack itself — its config, settings
  layers, plugins, hooks, tools, flags, commands or memory — consult the `self_map` tool and
  `--help` before answering. They are generated from this build; memory of another tool is not.
- **Never assume another CLI's behaviour transfers.** A config key, plugin directory, settings file
  or hook event you have seen elsewhere is a *guess* here until the self-map or `--help` confirms
  it. Say which you checked, and name the one you are guessing.
- **Prefer the specific row over the index.** The `self_map` index is a menu; fetch the section the
  question is about. A row copied from the map is quotable; a summary of it is not."##;

/// The section body. Static: always rendered, never conditional on a session fact.
#[must_use]
pub fn render() -> &'static str {
    SPEC_SELF_TRUTH
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both truth sources must be named, or the rule points at only half of what exists and a
    /// session that prefers the tool still guesses at flags.
    #[test]
    fn the_rule_names_both_sources_of_truth() {
        let body = render();
        assert!(body.contains("self_map"), "{body}");
        assert!(body.contains("--help"), "{body}");
    }

    /// The actual failure #332 reports: a sibling tool's behaviour treated as transferable.
    #[test]
    fn the_rule_forbids_transferring_another_cli() {
        let body = render();
        assert!(body.contains("another CLI"), "{body}");
        assert!(body.contains("guess"), "{body}");
    }

    /// It stays a rule rather than an essay, and carries exactly one heading.
    #[test]
    fn the_rule_stays_short_with_one_heading() {
        assert!(render().len() < 900, "the rule is {} bytes", render().len());
        let headings = render()
            .lines()
            .filter(|line| line.starts_with("# "))
            .count();
        assert_eq!(headings, 1, "one heading only");
    }
}
