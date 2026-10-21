//! Slash-command dispatch (#171, S9) — the non-interactive half.
//!
//! **Observed contract** (`docs/spec/core/slash-dispatch.md` §1.3, §3; fixture
//! `conformance/fixtures/core/171-slash-dispatch-noninteractive.json`):
//!
//! * On the `-p` surface there are **no built-ins** — `/name` is a **skill lookup only**. An
//!   unresolved name ends the turn with `Unknown skill: <name>`, exit 0, `num_turns: 1`,
//!   `duration_api_ms: 0`, and **no model request**.
//! * A bare `/` prints ``Commands are in the form `/command [args]` `` (exit 0).
//! * A **doubled** leading slash is the escape for a literal leading slash: `//text` is
//!   model-bound, not a command lookup (§1.2, §3.3).
//! * `--disable-slash-commands` empties the **skill registry**, so a name that would otherwise
//!   resolve becomes `Unknown skill: <name>` (§1.4). Jack's built-ins are disabled too, by design
//!   (spec §3.5) — that half is declared non-coverage against the observed CLI, not parity.
//!
//! The interactive surface resolves a **superset** (built-ins ∪ skills, §1.1/§3.1). Its built-in
//! table lives next to the loop that can act on it (`interactive.rs`); this module supplies the
//! shared *classification* so the two surfaces cannot disagree about what a leading slash means.
//!
//! **Non-coverage:** skill expansion into a `<command-message>` block is #177's contract, not
//! re-observed here; a resolved skill is therefore passed through as the model-bound prompt.
//! Whether `//text` reaches the model with one slash stripped (the escape's reading) or both is not
//! pinned by the capture — one is stripped, and that reading is stated, not presented as observed.

/// What a submitted `-p` prompt means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dispatch {
    /// Model-bound text. Equal to the input, except a doubled leading slash, whose first slash is
    /// the escape and is removed.
    Message(String),
    /// A bare `/` — the usage line, no model request.
    Usage,
    /// `/name` resolved to no skill — `Unknown skill: <name>`, no model request.
    Unknown(String),
    /// `/name` resolved to a skill. The prompt is passed through: its expansion is #177.
    Skill,
}

/// The observed bare-`/` line (`docs/spec/core/observation-sweep-noninteractive.md` §1.3).
pub(crate) const USAGE: &str = "Commands are in the form `/command [args]`";

/// Classify one non-interactive prompt against the **skill registry only**.
///
/// `skills` is the loaded skill names; pass an empty slice for `--disable-slash-commands` (the flag
/// empties the registry — §1.4). Built-in names are deliberately NOT consulted: on `-p` every
/// built-in is `Unknown skill` (§1.3).
pub(crate) fn classify(input: &str, skills: &[String]) -> Dispatch {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') {
        return Dispatch::Message(input.to_string());
    }
    // §3.3: `//text` escapes a literal leading slash and is model-bound, never a lookup.
    if let Some(literal) = trimmed.strip_prefix("//") {
        let head = &input[..input.len() - trimmed.len()];
        return Dispatch::Message(format!("{head}/{literal}"));
    }
    let after = &trimmed[1..];
    if after.trim().is_empty() {
        return Dispatch::Usage;
    }
    let name = after.split_whitespace().next().unwrap_or("");
    if skills.iter().any(|s| s.as_str() == name) {
        Dispatch::Skill
    } else {
        Dispatch::Unknown(name.to_string())
    }
}

/// Print a locally-answered non-interactive result (`type: result`, `subtype: success`).
///
/// The field set is the one the fixture pins (`171-slash-dispatch-noninteractive.json`): `usage`
/// and provider-specific fields are omitted. `stream-json` is not separately observed; it gets the
/// same terminal result record, which is the closest observed shape and is declared non-coverage.
pub(crate) fn emit(answer: &str, format: &str) {
    if format == "json" || format == "stream-json" {
        let record = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "num_turns": 1,
            "duration_api_ms": 0,
            "result": answer,
        });
        println!("{record}");
    } else {
        println!("{answer}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skills(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_plain_prompt_is_model_bound_unchanged() {
        assert_eq!(classify("hello", &[]), Dispatch::Message("hello".into()));
        assert_eq!(classify("", &[]), Dispatch::Message(String::new()));
    }

    #[test]
    fn a_doubled_slash_is_literal_and_loses_the_escape_slash() {
        assert_eq!(classify("//zzz", &[]), Dispatch::Message("/zzz".into()));
        assert_eq!(
            classify("  //two words", &skills(&["two"])),
            Dispatch::Message("  /two words".into())
        );
    }

    #[test]
    fn a_bare_slash_is_the_usage_line() {
        assert_eq!(classify("/", &[]), Dispatch::Usage);
        assert_eq!(classify("   /  ", &[]), Dispatch::Usage);
    }

    #[test]
    fn built_in_names_do_not_exist_on_the_noninteractive_surface() {
        for name in ["help", "model", "clear", "exit", "quit"] {
            let input = format!("/{name}");
            assert_eq!(classify(&input, &[]), Dispatch::Unknown(name.into()));
        }
    }

    #[test]
    fn a_name_in_the_skill_registry_resolves() {
        assert_eq!(classify("/board", &skills(&["board"])), Dispatch::Skill);
        // Arguments do not change the lookup: only the first word is the name.
        assert_eq!(
            classify("/board now please", &skills(&["board"])),
            Dispatch::Skill
        );
    }

    #[test]
    fn an_emptied_registry_makes_every_name_unknown() {
        // `--disable-slash-commands` is modelled as an empty registry (§1.4).
        assert_eq!(
            classify("/board now", &[]),
            Dispatch::Unknown("board".into())
        );
    }

    #[test]
    fn leading_whitespace_does_not_hide_a_command() {
        assert_eq!(classify("  /zzz", &[]), Dispatch::Unknown("zzz".into()));
    }
}
