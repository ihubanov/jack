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

/// The substitution token a plugin command body may carry (#535).
pub(crate) const ARGUMENTS_TOKEN: &str = "$ARGUMENTS";

/// Resolve `input` against the loaded `--plugin-dir` commands (#535).
///
/// Shared by **both** surfaces so they cannot disagree about the name form, and consulted BEFORE
/// the built-in and skill tables: the observed CLI gives a plugin command precedence over a skill
/// of the same namespaced name in the same plugin (E9), and a bare name never resolves a plugin
/// command at all (E2 `Unknown skill: probe-cmd`, P8) — the namespaced spelling is the only one
/// that can match, which is why the tables stay disjoint without a precedence rule.
///
/// `enabled` is false for `--disable-slash-commands`: the flag empties the registry (§1.4), and a
/// plugin command is part of the registry.
///
/// Returns the **model-bound block** directly: a plugin command has no interactive action of its
/// own — unlike `/quit` or `/model` it does not act, it *expands*, and the turn runs on the text.
/// Both surfaces therefore do the same thing with the result (make it the prompt), which is what
/// keeps them from drifting.
pub(crate) fn resolve_plugin_command(
    input: &str,
    defs: &[crate::plugin_cmd::PluginCommandDef],
    enabled: bool,
) -> Option<String> {
    if !enabled || defs.is_empty() {
        return None;
    }
    let after = input.trim_start().strip_prefix('/')?;
    // A doubled slash is the literal escape and is handled by the caller before this runs.
    if after.starts_with('/') {
        return None;
    }
    // Trim BEFORE taking the name: `/ claim` is a legal spelling, and if the name were taken from
    // the untrimmed text its byte length would not be the offset the arguments start at (`after`
    // would begin with a space), slicing the args mid-token.
    let rest = after.trim_start();
    let name = rest.split_whitespace().next().unwrap_or("");
    if name.is_empty() {
        return None;
    }
    let def = defs.iter().find(|def| def.name == name)?;
    // `name` is now a prefix of `rest`, so its byte length is the offset the arguments start at.
    let args = rest[name.len()..].trim();
    Some(expand_plugin_command(def, args))
}

/// Expand one plugin command into the model-bound turn text (#535).
///
/// Observed contract (`docs/spec/plugins/plugin-command-dispatch.md` §2.2-§2.4, E1/E3/E4/E5):
///
/// * A `<command-message>`/`<command-name>` header carrying the **namespaced** name.
/// * `<command-args>` is present **iff** arguments were typed (E5 omits the line entirely).
/// * A blank line, then the body with **every** `$ARGUMENTS` replaced by the whole argument string
///   (E1, E3). With no arguments the token becomes the empty string (E5's `arg1=[]`).
/// * A body with **no** token is emitted unchanged, and — only when arguments were typed — the
///   line `ARGUMENTS: <args>` is appended after a blank line (E4). The no-token, no-args case is
///   not covered by the capture; emitting nothing extra is the reading that follows from E4's
///   "arguments were typed" trigger, and is stated here as the unobserved half.
pub(crate) fn expand_plugin_command(
    def: &crate::plugin_cmd::PluginCommandDef,
    args: &str,
) -> String {
    let name = &def.name;
    let mut block =
        format!("<command-message>{name}</command-message>\n<command-name>/{name}</command-name>");
    if !args.is_empty() {
        block.push_str(&format!("\n<command-args>{args}</command-args>"));
    }
    block.push_str("\n\n");
    if def.body.contains(ARGUMENTS_TOKEN) {
        block.push_str(&def.body.replace(ARGUMENTS_TOKEN, args));
    } else {
        block.push_str(&def.body);
        if !args.is_empty() {
            block.push_str(&format!("\n\nARGUMENTS: {args}"));
        }
    }
    block
}

/// The observed bare-`/` line (`docs/spec/core/observation-sweep-noninteractive.md` §1.3).
pub(crate) const USAGE: &str = "Commands are in the form `/command [args]`";

/// The bundled command this module can expand (#177).
pub(crate) const ORCHESTRATE: &str = "orchestrate";

/// Parse `/takeover [args]` into the SAME `TakeoverArgs` the `jack takeover` subcommand takes
/// (#587).
///
/// **Why a parser and not an expansion.** `/takeover detect` has to print what
/// `jack takeover detect` prints. An expansion into a model turn would put a model between the two,
/// so the acceptance clause would rest on model behaviour — and the importer's `println!`s would
/// paint over the screen if it were called naively instead. Parsing the operator's words back into
/// the clap type lets the TUI run the real importer with its streams captured
/// ([`crate::takeover::capture`]), so the two surfaces are the same code and the parity claim is a
/// unit test rather than a hope.
///
/// **Why clap and not a hand-rolled match.** The verbs, their flags, `--project-only`'s conflict
/// with `--global-only`, and the `session <uuid|latest|list|info>` positional-as-verb shape are all
/// already encoded in `takeover::TakeoverArgs` by clap derives. Re-deriving them here would be a
/// second grammar that could accept something the CLI refuses, or the reverse. `Clap::try_parse_from`
/// runs the same derive, so `/takeover` accepts exactly what the CLI accepts.
///
/// A bare `/takeover` does NOT reach this function: the interactive arm answers it with
/// [`TAKEOVER_HELP`] (#736). Meaning `detect` made the least-informed invocation the most
/// expensive one to read — a full session listing, thousands of rows.
///
/// # Errors
///
/// The rendered clap error, for the caller to show the operator: an unknown verb, a malformed
/// `session` invocation, or `--project-only --global-only` together.
// gated: the in-session `/takeover` arm is the only non-test caller, the same split as `help_text`
// two functions down — a default-feature build has no TUI and `-D warnings` refuses a dead fn.
#[cfg(any(test, feature = "tui"))]
pub(crate) fn parse_takeover(args: &str) -> Result<crate::takeover::TakeoverArgs, String> {
    use clap::Parser;
    // #736: NO bare-`/takeover` convenience here. The interactive arm answers an empty word list
    // with `TAKEOVER_HELP`, so anything reaching this parser has named a verb — the full listing
    // can never start from a keystroke the operator did not mean as one.
    // `[program, verb, …]` — see `PROGRAM_NAME`: `TakeoverInvocation` already IS the `takeover`
    // level, so the operator's first word must land in the subcommand slot, not be prefixed.
    let mut argv: Vec<String> = vec![PROGRAM_NAME.to_string()];
    argv.extend(args.split_whitespace().map(str::to_string));
    crate::takeover::TakeoverInvocation::try_parse_from(argv)
        .map(crate::takeover::TakeoverInvocation::into_args)
        .map_err(|err| err.render().to_string())
}

/// The program name handed to clap when `/takeover`'s words are parsed; only ever used in an error
/// message, so it names the command the operator actually typed. Gated with the function that
/// reads it, so an ungated `const` does not read as dead in a default build.
///
/// It occupies clap's program slot ONLY. The operator's first word is the VERB (`detect`,
/// `config`, `session`), which is `TakeoverCommand`'s subcommand name — so the argv this function
/// builds is `[<program>, <verb>, …]`, with no `takeover` word in the middle: `TakeoverInvocation`
/// is already the `takeover` level, and repeating it would ask clap for a subcommand called
/// `takeover`, which does not exist.
#[cfg(any(test, feature = "tui"))]
const PROGRAM_NAME: &str = "/takeover";

/// The short help a bare `/takeover` prints in-session (#736).
///
/// **Why a const and not a `detect` run.** The operator's least-informed keystroke used to cost
/// the most: `/takeover` with no words meant `detect`, which lists every session in the source
/// install — thousands of rows on a real machine, overwhelmingly an observer plugin's transcripts.
/// The spec calls recon the always-first *command* (§3.2) and the CLI keeps that rule; the
/// in-session spelling differs because the operator is already inside a session and wants to know
/// what the verb does, not what an upstream install holds. It stays a static string, so it is
/// printed instantly and cannot grow into the dump it replaced.
#[cfg(any(test, feature = "tui"))]
pub(crate) const TAKEOVER_HELP: &str = "\
/takeover — import agents, skills, config and sessions from an upstream CLI install
  /takeover detect                 what the source install holds, and its sessions (read-only)
  /takeover config [--dry-run]     copy agents, skills, commands and hooks into Jack
  /takeover session                pick a recorded session to copy (then Enter imports it)
  /takeover session <id|latest>    copy that session
  /takeover plugins [--dry-run]    list and install the source install's plugins (#741)
  /takeover merge [--dry-run]      port the source's NEWER edits onto the adopted copy (#793)
Every verb takes --root DIR for an install that is not in the default place.";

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

/// The notice `/plugin-builder` prints as it hands the turn to the agent (#301) — it says what is
/// happening, because the line the user typed is replaced by the one the builder receives.
///
/// #736: it names the two plugin ROOTS and the pin, so the one thing the operator reads before the
/// builder starts is that this is a new root of its own, not the project's single auto-loaded slot.
///
/// Feature-gated like `help_usage` below: the only caller is `interactive`, which is `#[cfg(feature
/// = "tui")]`, so building without the feature made this dead code that clippy (-D warnings, all
/// targets) rejected.
#[cfg(feature = "tui")]
pub(crate) const PLUGIN_BUILDER_NOTICE: &str = "handing this to the plugin-builder agent — the new plugin gets its own root (<cwd>/plugins/<name>/ for a project plugin, ~/.jack/plugin-src/<name>/ for a user plugin), never <cwd>/.jack/plugin/, and is pinned by scope with `jack plugin install <root> --scope project|user`";

/// The prompt `/plugin-builder [ask]` submits (#301).
///
/// `/plugin-builder` is an AGENT door, not a handler: the row exists so the ask is discovered and
/// the line below is what the turn runs. It names the agent type explicitly and carries the ask
/// verbatim, so the same sentence a user would have typed to the builder survives the rewrite. Left
/// bare it still works — the builder's own first step is its interview, and that is the prompt.
///
/// #736: it also carries the one-root-per-plugin rule into the turn, so the model does not have to
/// remember it from the system prompt alone — each plugin gets its OWN root
/// (`<cwd>/plugins/<name>/` for a project plugin, `~/.jack/plugin-src/<name>/` for a user plugin),
/// never `<cwd>/.jack/plugin/`, and is pinned by scope with `jack plugin install <root> --scope
/// project|user`.
///
/// Feature-gated with the notice above, for the same reason: its only caller is `interactive`.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn plugin_builder_prompt(ask: &str) -> String {
    let rule = "Give the new plugin its own root (<cwd>/plugins/<name>/ for a project plugin, \
                ~/.jack/plugin-src/<name>/ for a user plugin) — never <cwd>/.jack/plugin/ — and pin \
                it by scope with `jack plugin install <root> --scope project|user`.";
    let ask = ask.trim();
    if ask.is_empty() {
        format!("Use the plugin-builder agent to build me a Jack plugin. Start with the interview. {rule}")
    } else {
        format!("Use the plugin-builder agent to build me a Jack plugin: {ask}. {rule}")
    }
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
pub(crate) fn help_text(plugin_commands: &[String]) -> String {
    // #866: an alias is advertised as `irc-name (plain)`, on one line, IRC name FIRST — the
    // rename is the point, so it goes first and the name it renames stays discoverable beside it.
    // The registry is ordered alias-then-target, so the pair renders in that order too.
    //
    // #253: a command that takes arguments advertises its USAGE, not the bare name, so `/help`
    // alone says how to type it — the same string the menu's highlighted row shows. An ALIAS keeps
    // the #866 name pair instead: it shares its target's handler and therefore its target's usage,
    // which the target already printed one entry along.
    let names: Vec<String> = jack_tui::slash_menu::COMMANDS
        .iter()
        .map(|command| {
            let name = command.name;
            match jack_tui::slash_menu::canonical(name) {
                Some(target) if target != name => format!("{name} ({target})"),
                _ => match command.usage {
                    Some(usage) => usage.to_string(),
                    None => name.to_string(),
                },
            }
        })
        .collect();
    // #535: the session's `--plugin-dir` commands, appended to the SAME list the menu renders
    // (both come from `plugin_cmd::plugin_commands`), so `/help` and the menu advertise one set.
    // The observed CLI's own `/help` `custom-commands` tab was never observed (spec §4.4), so this
    // is the #512 single-registry rule applied to plugin commands — a Jack design consequence,
    // declared as such, not claimed as reference parity.
    let mut all: Vec<String> = names;
    all.extend(plugin_commands.iter().cloned());
    format!(
        "/help — implemented: {}, plus loaded skills. Any other /word is refused by Jack \
         (named unimplemented); it is never sent to the model. The memory review queue is \
         /review-queue (formerly /review); /review now runs the bundled review skill. \
         Editing keys: ctrl+u deletes from the cursor back to the start of the line, \
         ctrl+w (or alt+bsp) deletes the word before the cursor, \
         ctrl+left/ctrl+right move by word, Home/End jump to the start or end of the input.",
        all.join(", ")
    )
}

/// The `/help <command>` reply for one named command (#253), or `None` for a name the registry
/// does not carry so a bare `/help` can still fall back to the whole list.
///
/// The usage and description come from the ONE registry, so what this prints and what the menu
/// shows on the highlighted row are the same strings.
///
/// Feature-gated, not `test`-gated: the only caller is `interactive`, which is `#[cfg(feature =
/// "tui")]`, so building the tests without the feature made this dead code that clippy (-D
/// warnings, all targets) rejected.
#[cfg(feature = "tui")]
pub(crate) fn help_usage(name: &str) -> Option<String> {
    jack_tui::slash_menu::usage_line(name)
}

/// The command names a `/help` reply advertises, parsed from the prose the user actually sees
/// (never read back from the registry, so a help string that stopped deriving from the registry
/// fails the tests that use this).
///
/// #866: an alias advertises as `irc-name (plain)` on one line, so one entry names TWO commands.
/// Both are returned — the menu must offer both, and a pair that the help printed without the menu
/// offering it is exactly the drift the callers guard against.
#[cfg(test)]
pub(crate) fn advertised_commands(help: &str) -> std::collections::BTreeSet<String> {
    help.split_once("implemented:")
        .and_then(|(_, rest)| rest.split_once(", plus loaded"))
        .map(|(names, _)| names)
        .expect("the /help reply names its implemented commands")
        .split(',')
        .flat_map(|entry| {
            let entry = entry.trim();
            match entry.split_once('(') {
                // `irc (plain)`: both, with the closing paren trimmed off the plain name.
                Some((alias, plain)) => vec![
                    alias.trim().to_string(),
                    plain.trim_end_matches(')').trim().to_string(),
                ],
                // A plain entry. #253: a command that takes arguments advertises its usage, so the
                // entry is `/name <args>` and only the FIRST token is the name.
                None => vec![entry
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string()],
            }
        })
        .filter(|name| !name.is_empty())
        .collect()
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
        assert!(help_text(&[]).contains("/model"));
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
        assert!(help_text(&[]).contains("/review-queue"));
        assert!(help_text(&[]).contains("formerly /review"));
    }

    /// #530: `/help` names the editing keys that really work, so a reflex `Ctrl-U` on a long line
    /// is discoverable. Only wired keys are named — the kill, the word motions and `Home`/`End` —
    /// and the readline partner `Ctrl-K` is absent because that chord stops background agents
    /// (#371), which is exactly the kind of dead key the help must not advertise (#145/T-50).
    #[test]
    fn the_help_names_the_editing_keys_that_work() {
        let help = help_text(&[]);
        assert!(
            help.contains("ctrl+u"),
            "the kill-to-line-start key is unnamed: {help}"
        );
        assert!(help.contains("ctrl+left/ctrl+right"), "the word motions");
        // #771: the word kill, both chords — it is wired, so the help must name it.
        assert!(
            help.contains("ctrl+w") && help.contains("alt+bsp"),
            "the word kill and its alternate chord are unnamed: {help}"
        );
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
        let help = help_text(&[]);
        let advertised = advertised_commands(&help);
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

    // ---- #535: `--plugin-dir` command dispatch ------------------------------------------------

    fn def(name: &str, body: &str) -> crate::plugin_cmd::PluginCommandDef {
        crate::plugin_cmd::PluginCommandDef {
            name: name.to_string(),
            body: body.to_string(),
            description: String::new(),
            argument_hint: String::new(),
        }
    }

    /// The namespaced spelling is the ONLY one that resolves (spec §1, E1/E2/P8), and the
    /// arguments are the whole remainder of the line — not just its first word.
    #[test]
    fn only_the_namespaced_spelling_resolves_a_plugin_command() {
        let defs = vec![def("probe:cmd", "BODY $ARGUMENTS")];
        // Namespaced, with arguments including SPACES — the whole tail is one argument string.
        let block = resolve_plugin_command("/probe:cmd ALPHA BETA", &defs, true)
            .expect("the namespaced spelling must resolve");
        assert!(
            block.contains("<command-args>ALPHA BETA</command-args>"),
            "{block}"
        );
        assert!(block.contains("BODY ALPHA BETA"), "{block}");
        // A BARE name never reaches a plugin command: it stays a built-in/skill lookup, which is
        // what keeps the tables disjoint with no precedence rule (spec §4).
        assert!(resolve_plugin_command("/cmd ALPHA", &defs, true).is_none());
        // An unknown namespaced name is likewise unresolved, so the caller refuses as before.
        assert!(resolve_plugin_command("/probe:nope", &defs, true).is_none());
        // The doubled slash is the literal escape and must never resolve.
        assert!(resolve_plugin_command("//probe:cmd", &defs, true).is_none());
        // `--disable-slash-commands` empties the registry (§1.4), plugin commands included.
        assert!(resolve_plugin_command("/probe:cmd", &defs, false).is_none());
        // No plugin roots loaded at all → nothing to resolve, never a panic.
        assert!(resolve_plugin_command("/probe:cmd", &[], true).is_none());
        // Whitespace after the slash is still the same command, and the ARGUMENTS must be taken
        // from after the NAME — not from an offset computed against the untrimmed text, which
        // would slice into the token itself (`/ probe:cmd 123` → args "e:cmd 123" pre-fix).
        let spaced = resolve_plugin_command("/ probe:cmd 123", &defs, true)
            .expect("a space after the slash must not defeat resolution");
        assert!(
            spaced.contains("<command-args>123</command-args>"),
            "{spaced}"
        );
        assert!(spaced.contains("BODY 123"), "{spaced}");
    }

    /// The exact turn block (spec §2): header, `<command-args>` iff args were typed, blank line,
    /// body with EVERY `$ARGUMENTS` replaced.
    #[test]
    fn the_turn_block_matches_the_observed_shape() {
        let with_args =
            expand_plugin_command(&def("probe:cmd", "A $ARGUMENTS and $ARGUMENTS"), "X");
        assert_eq!(
            with_args,
            "<command-message>probe:cmd</command-message>\n\
             <command-name>/probe:cmd</command-name>\n\
             <command-args>X</command-args>\n\
             \n\
             A X and X",
            "every occurrence is replaced, not just the first"
        );
        // No arguments: the token becomes empty AND `<command-args>` is omitted entirely.
        let no_args = expand_plugin_command(&def("probe:cmd", "A [$ARGUMENTS]"), "");
        assert_eq!(
            no_args,
            "<command-message>probe:cmd</command-message>\n\
             <command-name>/probe:cmd</command-name>\n\
             \n\
             A []",
        );
        assert!(
            !no_args.contains("<command-args>"),
            "`<command-args>` must be absent when nothing was typed (E5): {no_args}"
        );
    }

    /// A body WITHOUT the token is emitted unchanged, and the arguments are appended after a blank
    /// line — only when arguments were actually typed (spec §2, E4).
    #[test]
    fn a_body_without_the_token_gets_the_arguments_appended() {
        let with_args = expand_plugin_command(&def("probe:cmd", "DO THE THING"), "123");
        assert!(
            with_args.ends_with("DO THE THING\n\nARGUMENTS: 123"),
            "the arguments must be appended after the body: {with_args}"
        );
        // With no arguments there is nothing to append, and no dangling `ARGUMENTS:` line.
        let no_args = expand_plugin_command(&def("probe:cmd", "DO THE THING"), "");
        assert!(no_args.ends_with("DO THE THING"), "{no_args}");
        assert!(!no_args.contains("ARGUMENTS:"), "{no_args}");
    }

    /// Done-when 2 (#512): the menu and `/help` advertise the SAME set, and it is exactly the set
    /// the dispatcher accepts. Adding a plugin command to one without the other fails here.
    #[test]
    fn the_menu_help_and_dispatcher_advertise_one_plugin_set() {
        use std::collections::BTreeSet;

        let defs = vec![def("jack-dev:claim", "c"), def("jack-dev:next", "n")];
        let names: Vec<String> = defs.iter().map(|d| format!("/{}", d.name)).collect();

        // The menu, merged exactly as the TUI merges it.
        let menu: BTreeSet<String> = jack_tui::slash_menu::matches_with("/", &names)
            .into_iter()
            .collect();
        for name in &names {
            assert!(menu.contains(name), "the menu omits {name}: {menu:?}");
        }

        // `/help` lists them in the same `implemented:` clause the existing test parses.
        let help = help_text(&names);
        let listed = help
            .split_once("implemented:")
            .and_then(|(_, rest)| rest.split_once(", plus loaded"))
            .map(|(names, _)| names)
            .expect("the /help reply names its implemented commands");
        let advertised: BTreeSet<String> = listed
            .split(',')
            .map(|name| name.trim().to_string())
            .collect();
        assert!(
            names.iter().all(|n| advertised.contains(n)),
            "`/help` must advertise every plugin command: {help}"
        );

        // And the dispatcher accepts precisely the names the menu offers.
        for name in &names {
            assert!(
                resolve_plugin_command(name, &defs, true).is_some(),
                "the menu offers {name} but the dispatcher rejects it"
            );
        }
    }

    /// #398: `/restart` is on the ONE registry, so the menu, `/help` and the interception table
    /// all offer it without a second list (the #512 rule). It takes NO arguments and is NOT an
    /// alias: the approval is a human keypress at the dialog, so there is nothing an argument
    /// string could ask for and no second name to reach it by.
    #[test]
    fn restart_is_in_the_single_command_registry_and_takes_no_arguments() {
        assert!(
            jack_tui::slash_menu::names().any(|name| name == "/restart"),
            "the registry must carry /restart"
        );
        assert!(
            interactive_builtins().any(|name| name == "restart"),
            "the interception table derives from the registry and must see /restart"
        );
        // The menu offers it and `/help` names it — both derived from the one registry.
        assert!(jack_tui::slash_menu::matches("/").contains(&"/restart"));
        assert!(help_text(&[]).contains("/restart"));
        // No arguments: the row carries no `usage`, and its description says what it does.
        let row = jack_tui::slash_menu::entry("/restart").expect("/restart must be a registry row");
        assert!(
            row.usage.is_none(),
            "/restart advertises a usage it does not parse"
        );
        assert!(
            row.alias_of.is_none(),
            "/restart must be a plain command, not an alias"
        );
        assert!(!row.description.trim().is_empty());
    }

    /// #587 acceptance: `/takeover` is on the ONE registry, so the menu, `/help` and the
    /// interception table all offer it without a second list (the #512 rule).
    #[test]
    fn takeover_is_in_the_single_command_registry() {
        assert!(
            jack_tui::slash_menu::names().any(|name| name == "/takeover"),
            "the registry must carry /takeover"
        );
        assert!(
            interactive_builtins().any(|name| name == "takeover"),
            "the interception table derives from the registry and must see /takeover"
        );
    }

    /// `/takeover` parses into the SAME clap type the CLI subcommand takes, so the verbs and flags
    /// are the CLI's own grammar rather than a second one (#587).
    #[test]
    fn takeover_parses_into_the_cli_args() {
        use crate::takeover::{TakeoverArgs, TakeoverCommand};

        let parsed = parse_takeover("detect --root /tmp/copy").expect("a valid detect invocation");
        match parsed {
            TakeoverArgs {
                command: TakeoverCommand::Detect(detect),
            } => assert_eq!(
                detect.root.as_deref(),
                Some(std::path::Path::new("/tmp/copy"))
            ),
            other => panic!("expected the detect verb, got {other:?}"),
        }

        // The session verb keeps its positional, including a bare `latest`.
        let parsed = parse_takeover("session latest").expect("a valid session invocation");
        match parsed {
            TakeoverArgs {
                command: TakeoverCommand::Session(session),
            } => {
                assert_eq!(session.verb.as_deref(), Some("latest"));
                assert_eq!(session.uuid, None);
            }
            other => panic!("expected the session verb, got {other:?}"),
        }
    }

    /// A usage error is REPORTED, not silently accepted: the grammar that refuses it is the CLI's,
    /// so `/takeover` cannot accept a word `jack takeover` rejects. Clap renders the reason, which
    /// is what the arm shows the operator.
    #[test]
    fn takeover_refuses_what_the_cli_refuses() {
        let err = parse_takeover("nonsense").expect_err("an unknown verb must be refused");
        assert!(!err.is_empty(), "the clap rendering must carry a reason");

        // `--project-only` and `--global-only` are in clap's `conflicts_with`; the slash surface
        // therefore refuses the pair for the same reason the CLI does, with no rule of its own.
        parse_takeover("config --project-only --global-only")
            .expect_err("the conflicting scope flags must be refused");
    }

    /// #736/#757: `/takeover help` prints SHORT HELP (the bare word opens the picker instead, per
    /// #757 item 2). The text itself is still what #736 pinned: it names all three verbs and the
    /// next step, and it is short enough to be read at a glance.
    #[test]
    fn the_takeover_help_names_every_verb_and_stays_short() {
        // The same test the operator applies: in one screenful? A terminal is at least 24 rows,
        // and this must leave room for the prompt and the status line.
        let lines = TAKEOVER_HELP.lines().count();
        assert!(
            lines <= 12,
            "the bare-command help must stay short; got {lines} lines"
        );
        // Every verb the parser accepts is advertised, so the help cannot drift from the grammar.
        for verb in ["detect", "config", "session", "plugins", "merge"] {
            assert!(
                TAKEOVER_HELP.contains(&format!("/takeover {verb}")),
                "the help must name the {verb} verb: {TAKEOVER_HELP}"
            );
        }
        // The next step is explicit: the first thing to run is recon.
        assert!(
            TAKEOVER_HELP
                .lines()
                .nth(1)
                .is_some_and(|l| l.contains("detect")),
            "the line after the header must be the next step: {TAKEOVER_HELP}"
        );
    }
}
