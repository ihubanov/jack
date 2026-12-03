//! **#744 — the roster-first rule.**
//!
//! The skill catalog (`## Skills`) and the agent-type reminder are both in context from the first
//! turn, and on a measured run neither was consulted: a session asked to set up a VPN improvised
//! the procedure from scratch, then handed a write job — creating a peer over SSH — to the
//! **read-only** `Explore` agent, which spent 54 tool calls discovering it could not write.
//!
//! Nothing was missing from context. What was missing was an instruction to *look* — so this is
//! that instruction, and deliberately nothing more. It is a static section: the rule holds for
//! every session, and it costs no per-session bytes.
//!
//! It is short on purpose. A long essay about catalogue hygiene is read once and then skimmed; a
//! handful of bullets that name the two surfaces, the order (check before improvising) and the
//! tie-break (a project skill beats an ad-hoc command) is the measurable change #744 asks for.

/// The rule. Jack's own text — the issue states a behaviour, not copy.
pub const SPEC_ROSTER_FIRST: &str = r##"# Use the roster first

- **Check the roster before improvising.** Before writing a procedure from scratch, scan the
  `## Skills` catalog and the agent types listed for this session. If one fits the task, load the
  skill or spawn that agent first.
- **Prefer a project skill over ad-hoc commands.** A skill that already encodes the procedure wins
  over re-deriving it, and wins over delegating the same work to a generalist.
- **Match the agent to the work.** A read-only agent (`Explore`, `Plan`) cannot edit, write or
  commit; hand it a question, and hand a change to an agent that can make one.
- **Search a truncated catalogue.** When the skill or agent list says more exist than it shows,
  search them with `find_skills` / `find_agents` <query> and load the hit from there. The listed
  names are only what fit the budget, so an empty match on them is not an answer."##;

/// The section body. Static: always rendered, never conditional on a session fact.
pub fn render() -> &'static str {
    SPEC_ROSTER_FIRST
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule names both surfaces it is about, so it cannot be read as advice about one of them.
    #[test]
    fn the_rule_names_both_surfaces() {
        let body = render();
        assert!(body.contains("## Skills"), "{body}");
        assert!(body.contains("agent types"), "{body}");
    }

    /// The tie-break the issue asks for, in the issue's own terms.
    #[test]
    fn the_rule_prefers_a_project_skill_over_improvisation() {
        assert!(render().contains("project skill"), "{}", render());
    }

    /// #762 item 4: the rule must send the model to the search tools when a catalogue is truncated
    /// — the cap is worthless if the instruction still says the listed names are the whole set.
    #[test]
    fn the_rule_names_both_search_tools() {
        let body = render();
        assert!(body.contains("find_skills"), "{body}");
        assert!(body.contains("find_agents"), "{body}");
        assert!(body.contains("more exist than it shows"), "{body}");
    }

    /// The read-only distinction, because that is the half the incident actually broke on.
    #[test]
    fn the_rule_separates_read_only_agents_from_writing_ones() {
        let body = render();
        assert!(body.contains("Explore"), "{body}");
        assert!(body.contains("cannot edit, write or"), "{body}");
    }

    /// A measurable change, not an essay: the whole rule stays well inside the budget that keeps it
    /// read rather than skimmed. The bound is prose length, not a byte count anyone must maintain.
    #[test]
    fn the_rule_stays_short() {
        assert!(render().len() < 900, "the rule is {} bytes", render().len());
        // One heading line: counted by line, because `## Skills` also contains the substring `# `.
        let headings = render()
            .lines()
            .filter(|line| line.starts_with("# "))
            .count();
        assert_eq!(headings, 1, "one heading only");
    }
}
