//! **#391 — the memory-tier operating discipline** (harness spec §2, the appended half).
//!
//! The base tier ([`super::SPEC_OPERATING_DISCIPLINE`]) is always on. These behaviours are appended
//! **only** when the session runs with the memory tier on ([`super::Facts::memory_tier`]); this is
//! the P-14..P-18 conditional pattern — an empty render when off, a plain addition when on.

use super::Facts;

/// The memory-tier overlay. Jack's own text; the spec states behaviour, not copy.
pub const SPEC_MEMORY_DISCIPLINE: &str = r##"# Memory-tier discipline

- **Large data via scripts, never through context.** When data is larger than a few lines — a log, a
directory listing, a table, a corpus — write a script that reads it and prints only what you need.
Never pull the whole thing into the conversation to look at it.
- **Delegation and long-horizon planning.** For work that spans more than a few steps, plan before
you act and track the plan as you go. Delegate self-contained work to a sub-agent whose prompt
stands on its own, and verify the report it returns against ground truth before you rely on it.
- **Memory discipline.** Stage a durable fact with `remember_fact` the moment a decision lands or a
finding verifies — the decision, its rationale, and the constraint it protects, not a transcript.
One fact per call; do not store what the repository already records, and recall before you assume.
- **Vision and video via a describer.** Images and video reach you through a describer, not directly.
Ask it for what you need in words; never infer image content from a filename or from what you expect
to be there."##;

/// The section body, or empty when the tier is off (the assembler drops empty bodies).
pub fn render(facts: &Facts) -> String {
    if facts.memory_tier {
        SPEC_MEMORY_DISCIPLINE.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts::default()
    }

    #[test]
    fn absent_when_the_memory_tier_is_off() {
        assert!(render(&facts()).is_empty());
    }

    #[test]
    fn appended_when_the_memory_tier_is_on() {
        let f = Facts {
            memory_tier: true,
            ..Facts::default()
        };
        let got = render(&f);
        for expected in [
            "# Memory-tier discipline",
            "Large data via scripts",
            "long-horizon",
            "Memory discipline",
            "remember_fact",
            "the moment a decision lands",
            "finding verifies",
            "One fact per call",
            "describer",
        ] {
            assert!(got.contains(expected), "missing `{expected}`:\n{got}");
        }
    }
}
