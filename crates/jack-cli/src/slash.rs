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
//! re-observed here — a *named* skill is passed through as the model-bound prompt. The one bundled
//! command whose expansion IS observed (`/orchestrate`, #177) expands here: the no-argument form
//! below, the with-arguments form in `orchestrate.rs` (`docs/spec/agents/bundled-commands.md`
//! §5.3 — the exploration steps run for real and the synthesis paragraph is a declared
//! non-coverage, since the successful synthesis text was never observed). Whether `//text`
//! reaches the model with one slash stripped (the escape's reading) or both is not pinned by the
//! capture — one is stripped, and that reading is stated, not presented as observed.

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
    /// `/orchestrate` with no arguments — the observed bundled-command expansion, model-bound.
    Orchestrate(String),
    /// `/orchestrate <args>` — the exploration block, built from the process cwd at dispatch.
    OrchestrateArgs(String),
}

/// The observed bare-`/` line (`docs/spec/core/observation-sweep-noninteractive.md` §1.3).
pub(crate) const USAGE: &str = "Commands are in the form `/command [args]`";

/// The bundled command this module can expand (#177).
pub(crate) const ORCHESTRATE: &str = "orchestrate";

/// The interactive built-in names (no leading `/`) — DERIVED from the one command registry in
/// `jack_tui::slash_menu::COMMANDS` (#512). The interception table can never name a command the
/// completion menu omits, or vice versa: there is no second list to drift. Kept in this ungated
/// module so the generated self-map can read it from a default build.
///
/// Non-interactive `-p` deliberately consults **skills only** (see [`classify`]); this is the
/// interactive surface's table, not the non-interactive one's.
pub(crate) fn interactive_builtins() -> impl Iterator<Item = &'static str> {
    jack_tui::slash_menu::names().map(|name| name.trim_start_matches('/'))
}

/// The interactive `/help` reply (#212, #507, #512), DERIVED from the same registry as the menu so
/// the advertised list and the offered list cannot disagree. It must tell the TRUTH: every name
/// here is intercepted by the interactive surface, and any other `/word` is refused by Jack rather
/// than sent to the model (`interactive.rs`).
///
/// #519: the memory queue was renamed `/review` → `/review-queue` because the old name silently
/// shadowed the bundled `review` skill. The one-line hint keeps the old name discoverable and says
/// where it now goes.
///
/// #530 adds the first **editing-key** clause: `Ctrl-U` had no binding, and the tester's reflex on
/// a long line cost a whole Backspace run each time. Only keys that really work are named — the
/// kill (`ctrl+u`), the word motions (`ctrl+left`/`ctrl+right`), and `Home`/`End`. The readline
/// partner `Ctrl-K` is deliberately absent: that chord stops the background agents (#371).
// gated: the reply is only spoken by the interactive (tui) surface; a default-feature build has
// no caller and `-D warnings` refuses a dead function. `test` keeps the registry check.
#[cfg(any(test, feature = "tui"))]
pub(crate) fn help_text() -> String {
    let names: Vec<&str> = jack_tui::slash_menu::names().collect();
    format!(
        "/help — implemented: {}, plus loaded skills. Any other /word is refused by Jack \
         (named unimplemented); it is never sent to the model. The memory review queue is \
         /review-queue (formerly /review); /review now runs the bundled review skill. \
         Editing keys: ctrl+u deletes from the cursor back to the start of the line, \
         ctrl+left/ctrl+right move by word, Home/End jump to the start or end of the input.",
        names.join(", ")
    )
}

/// `/orchestrate` with no arguments: the exact user-message block the observed CLI injects
/// (`docs/spec/agents/bundled-commands.md` §5.B; fixture
/// `conformance/fixtures/agents/177-bundled-command-behaviour.txt` §B). Every byte is observed —
/// no part is reconstructed from a source file.
pub(crate) const ORCHESTRATE_USAGE: &str = "\
<command-message>orchestrate</command-message>
<command-name>/orchestrate</command-name>
Usage: /orchestrate <your request>

Example: /orchestrate find all API endpoints and document their authentication methods";

/// Classify one non-interactive prompt against the **skill registry only**.
///
/// `skills` is the loaded skill names; pass an empty slice and `slash_commands = false` for
/// `--disable-slash-commands` (the flag empties the registry — §1.4). Built-in names are
/// deliberately NOT consulted: on `-p` every built-in is `Unknown skill` (§1.3). The single
/// exception is the bundled `/orchestrate`, which the observed CLI exposes as a **skill** (#177).
pub(crate) fn classify(input: &str, skills: &[String], slash_commands: bool) -> Dispatch {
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
    // #177: the bundled command occupies its name ahead of the discovered-skill table, the way
    // the observed CLI exposes it in its own `skills` array. With arguments it resolves to the
    // exploration block, whose steps are executed (not fabricated) at the dispatch site, which is
    // the only place that knows the process cwd.
    if slash_commands && name == ORCHESTRATE {
        let args = after[ORCHESTRATE.len()..].trim();
        if args.is_empty() {
            return Dispatch::Orchestrate(ORCHESTRATE_USAGE.to_string());
        }
        return Dispatch::OrchestrateArgs(args.to_string());
    }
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
        assert_eq!(
            classify("hello", &[], true),
            Dispatch::Message("hello".into())
        );
        assert_eq!(classify("", &[], true), Dispatch::Message(String::new()));
    }

    #[test]
    fn a_doubled_slash_is_literal_and_loses_the_escape_slash() {
        assert_eq!(
            classify("//zzz", &[], true),
            Dispatch::Message("/zzz".into())
        );
        assert_eq!(
            classify("  //two words", &skills(&["two"]), true),
            Dispatch::Message("  /two words".into())
        );
    }

    #[test]
    fn a_bare_slash_is_the_usage_line() {
        assert_eq!(classify("/", &[], true), Dispatch::Usage);
        assert_eq!(classify("   /  ", &[], true), Dispatch::Usage);
    }

    /// #507/#512: `/model` is an interactive built-in and `/help` names it. The menu, the dispatch
    /// table and the help text are three views of ONE registry (`jack_tui::slash_menu::COMMANDS`);
    /// a name in one and not the others is the fabrication T-51 closed (a suggestion that does
    /// nothing, or a command the user cannot discover).
    #[test]
    fn model_is_a_builtin_and_help_names_it() {
        assert!(interactive_builtins().any(|name| name == "model"));
        assert!(help_text().contains("/model"));
        // The non-interactive surface still resolves built-ins as skills only (#171 §1.3).
        assert_eq!(
            classify("/model", &[], true),
            Dispatch::Unknown("model".into())
        );
    }

    #[test]
    fn built_in_names_do_not_exist_on_the_noninteractive_surface() {
        for name in ["help", "model", "review-queue", "clear", "exit", "quit"] {
            let input = format!("/{name}");
            assert_eq!(classify(&input, &[], true), Dispatch::Unknown(name.into()));
        }
    }

    /// #519: the memory queue is `/review-queue`, NOT `/review`. The old name silently shadowed
    /// the bundled `review` skill (the interactive resolver consults built-ins before skills), so
    /// `/review` must resolve to the skill; the `/help` reply keeps a hint for the old name.
    #[test]
    fn the_memory_queue_is_review_queue_not_review() {
        assert!(interactive_builtins().any(|name| name == "review-queue"));
        assert!(!interactive_builtins().any(|name| name == "review"));
        assert!(help_text().contains("/review-queue"));
        assert!(help_text().contains("formerly /review"));
    }

    /// #530: `/help` names the editing keys that really work, so a reflex `Ctrl-U` on a long line
    /// is discoverable. Only wired keys are named — the kill, the word motions and `Home`/`End` —
    /// and the readline partner `Ctrl-K` is absent because that chord stops background agents
    /// (#371), which is exactly the kind of dead key the help must not advertise (#145/T-50).
    #[test]
    fn the_help_names_the_editing_keys_that_work() {
        let help = help_text();
        assert!(
            help.contains("ctrl+u"),
            "the kill-to-line-start key is unnamed: {help}"
        );
        assert!(help.contains("ctrl+left/ctrl+right"), "the word motions");
        assert!(help.contains("Home/End"));
        assert!(
            !help.contains("ctrl+k"),
            "`ctrl+k` stops background agents (#371); /help must not advertise it as a kill"
        );
    }

    /// #519: the registry-level guard. A built-in whose name equals a bundled skill's silently
    /// shadows that skill, because `interactive.rs` resolves `built-ins ∪ skills` with built-ins
    /// first. Keeping the two name sets disjoint is what makes every bundled skill reachable by
    /// the obvious `/name`.
    #[test]
    fn no_interactive_builtin_shadows_a_bundled_skill() {
        use std::collections::BTreeSet;

        let builtins: BTreeSet<&str> = interactive_builtins().collect();
        let bundled: BTreeSet<&str> = jack_skills::bundled_names().into_iter().collect();
        let collisions: Vec<&&str> = builtins.intersection(&bundled).collect();
        assert!(
            collisions.is_empty(),
            "an interactive built-in shadows a bundled skill of the same name: {collisions:?}"
        );
    }

    #[test]
    fn a_name_in_the_skill_registry_resolves() {
        assert_eq!(
            classify("/board", &skills(&["board"]), true),
            Dispatch::Skill
        );
        // Arguments do not change the lookup: only the first word is the name.
        assert_eq!(
            classify("/board now please", &skills(&["board"]), true),
            Dispatch::Skill
        );
    }

    #[test]
    fn an_emptied_registry_makes_every_name_unknown() {
        // `--disable-slash-commands` is modelled as an empty registry (§1.4).
        assert_eq!(
            classify("/board now", &[], false),
            Dispatch::Unknown("board".into())
        );
    }

    #[test]
    fn leading_whitespace_does_not_hide_a_command() {
        assert_eq!(
            classify("  /zzz", &[], true),
            Dispatch::Unknown("zzz".into())
        );
    }

    /// The expansion is pinned to the bytes the observed CLI injected, not to the constant under
    /// test (`docs/spec/agents/bundled-commands.md` §5.B; fixture §B).
    #[test]
    fn orchestrate_with_no_arguments_expands_to_the_observed_block() {
        let observed = "\
<command-message>orchestrate</command-message>
<command-name>/orchestrate</command-name>
Usage: /orchestrate <your request>

Example: /orchestrate find all API endpoints and document their authentication methods";
        assert_eq!(ORCHESTRATE_USAGE, observed);
        assert_eq!(
            classify("/orchestrate", &[], true),
            Dispatch::Orchestrate(observed.to_string())
        );
        // Trailing whitespace is not an argument.
        assert_eq!(
            classify("/orchestrate   ", &[], true),
            Dispatch::Orchestrate(observed.to_string())
        );
    }

    /// The bundled command is reachable without any *discovered* skill being present — it is a
    /// skill in the observed CLI's own registry, not a file on disk.
    #[test]
    fn orchestrate_needs_no_discovered_skill() {
        assert!(matches!(
            classify("/orchestrate", &[], true),
            Dispatch::Orchestrate(_)
        ));
    }

    /// `--disable-slash-commands` empties the registry, so the bundled command is unreachable too.
    #[test]
    fn orchestrate_is_unreachable_when_slash_commands_are_disabled() {
        assert_eq!(
            classify("/orchestrate", &[], false),
            Dispatch::Unknown(ORCHESTRATE.into())
        );
    }

    /// The with-arguments form resolves to the exploration block — never to the bare usage
    /// template, and never to `Unknown skill` (#177, slice 2).
    #[test]
    fn orchestrate_with_arguments_resolves_to_the_exploration_block() {
        assert_eq!(
            classify("/orchestrate list the files", &[], true),
            Dispatch::OrchestrateArgs("list the files".into())
        );
        // Surrounding whitespace is not part of the arguments; interior spacing is preserved.
        assert_eq!(
            classify("  /orchestrate   list   the files  ", &[], true),
            Dispatch::OrchestrateArgs("list   the files".into())
        );
        // `--disable-slash-commands` still empties the registry, with or without arguments.
        assert_eq!(
            classify("/orchestrate list the files", &[], false),
            Dispatch::Unknown(ORCHESTRATE.into())
        );
    }

    /// #512: the completion menu and the `/help` reply name the SAME set, and the interactive
    /// interception table agrees with both — all three derive from the one registry in
    /// `jack_tui::slash_menu`. The help half is PARSED from the prose the user actually sees (not
    /// read back from the registry), so a help string that stopped deriving from the registry
    /// would fail here; that is exactly the drift this test exists to catch.
    #[test]
    fn the_menu_and_help_name_the_same_commands() {
        use std::collections::BTreeSet;

        let menu: BTreeSet<String> = jack_tui::slash_menu::matches("/")
            .into_iter()
            .map(str::to_string)
            .collect();
        let help = help_text();
        let listed = help
            .split_once("implemented:")
            .and_then(|(_, rest)| rest.split_once(", plus loaded"))
            .map(|(names, _)| names)
            .expect("the /help reply names its implemented commands");
        let advertised: BTreeSet<String> = listed
            .split(',')
            .map(|name| name.trim().to_string())
            .collect();
        // Every surface that talks about commands must agree with the menu — the menu offered 4
        // while `/help` advertised 7 before #512.
        assert_eq!(menu, advertised, "the menu and /help disagree: {help}");
        let builtins: BTreeSet<String> = interactive_builtins()
            .map(|name| format!("/{name}"))
            .collect();
        assert_eq!(
            menu, builtins,
            "the menu and the interception table disagree"
        );
    }
}
