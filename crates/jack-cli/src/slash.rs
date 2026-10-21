//! Slash-command DISPATCH (#171, S9) — what a leading `/name` means on each surface.
//!
//! **Spec:** `docs/spec/core/slash-dispatch.md` (observed CLI
//! `1.0.0-local+ge737d8bf8.20261020`; fixture
//! `conformance/fixtures/core/171-slash-dispatch-noninteractive.json`).
//!
//! The contract (§3) is **one resolver, two surfaces**. This module is the non-interactive
//! (`-p`) half; the interactive resolver — the built-in table ∪ loaded skills, with its local
//! actions — lives in [`crate::interactive`].
//!
//! * **Non-interactive (`-p`)** — `/name` is a **skill lookup only**. There are no built-ins, so
//!   `/help`, `/model`, `/clear`, `/exit` and `/quit` are `Unknown skill: <name>` (exit 0, no model
//!   request). A bare `/` prints the usage line; a resolved skill expands a `<command-message>`
//!   wrapper into the turn.
//!
//! Dispatch is **local and happens before any provider call** (§3.2), so an unresolved name never
//! reaches the model.
//!
//! ## Observed vs Jack's own choices
//!
//! * `--disable-slash-commands` **empties the skill registry** — observed. Its effect on the
//!   interactive **built-ins** is **not observed**; disabling them too is a Jack design choice
//!   inferred from the flag name and is declared non-coverage (§1.4, §5.2).
//! * `/exit` is the exact command; `/quit` is accepted as an alias — an **architect ruling**
//!   (2026-10-20), not an observation (§2.4, §5.1).
//! * The wrapper a resolved skill injects is the one captured for `orchestrate` (#177,
//!   `docs/spec/agents/bundled-commands.md` §5). Applying it to an arbitrary skill body is Jack's
//!   generalisation, declared non-coverage.
//!
//! **Declared non-coverage** (unobserved, not invented): the held `--input-format stream-json`
//! surface is not wired (the contract was captured for `-p` only); the bytes the observed CLI sends
//! for a doubled slash (`//x` → `x`? → `/x`?) are not directly observed, so Jack sends the prompt
//! unchanged (it is model-bound, never a lookup — the property that WAS observed); and the JSON
//! framing of a bare-`/` run is not pinned (only the plain-text line was captured).

use std::path::Path;

/// The line a bare `-p "/"` prints, observed verbatim (§1.3).
pub(crate) const USAGE_LINE: &str = "Commands are in the form `/command [args]`";

/// What a submitted non-interactive prompt means after dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dispatch {
    /// Model-bound text. Contains the prompt unchanged: ordinary input, or the `//` escape (which
    /// is model-bound, never a command lookup).
    Model(String),
    /// A bare `/` — print the observed usage line and exit 0, no model request.
    BareUsage,
    /// `/<name>` resolved to no skill — emit `Unknown skill: <name>` and exit 0, no model request.
    UnknownSkill(String),
    /// `/<name>` resolved to a skill — the expanded turn text to send instead of the raw prompt.
    Skill(String),
}

/// Resolve a **non-interactive** (`-p`) prompt against the skill registry.
///
/// * `disabled` (`--disable-slash-commands`) empties the registry, so every `/name` is
///   [`Dispatch::UnknownSkill`] — the observed behaviour.
/// * A **doubled** leading slash is the observed escape for a literal slash: it is model-bound and
///   never a lookup (§1.2, §3.3). The exact byte transform is unobserved, so the prompt is passed
///   through unchanged.
/// * A bare `/` is [`Dispatch::BareUsage`].
/// * Anything without a leading single slash is model-bound unchanged.
pub(crate) fn dispatch_noninteractive(
    prompt: &str,
    disabled: bool,
    config_home: &Path,
    cwd: &Path,
) -> Dispatch {
    let trimmed = prompt.trim_start();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return Dispatch::Model(prompt.to_string());
    };
    if rest.starts_with('/') {
        return Dispatch::Model(prompt.to_string());
    }
    if rest.trim().is_empty() {
        return Dispatch::BareUsage;
    }
    let (name, args) = split_name_args(rest);
    if disabled {
        return Dispatch::UnknownSkill(name.to_string());
    }
    match crate::skills::discovered(config_home, cwd).get(name) {
        Some(skill) => Dispatch::Skill(expand_skill(&skill.body, name, args)),
        None => Dispatch::UnknownSkill(name.to_string()),
    }
}

/// Split `name args…` into the name and the trimmed remainder.
fn split_name_args(rest: &str) -> (&str, &str) {
    match rest.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (rest, ""),
    }
}

/// Expand a resolved skill into the turn text: the observed `<command-message>` /
/// `<command-name>` / `<command-args>` wrapper (§1.3, `bundled-commands.md` §5) followed by the
/// skill body. The wrapper is the observed shape; appending the body is Jack's own choice.
pub(crate) fn expand_skill(body: &str, name: &str, args: &str) -> String {
    let mut out = format!(
        "<command-message>{name}</command-message>\n<command-name>/{name}</command-name>\n"
    );
    if !args.is_empty() {
        out.push_str(&format!("<command-args>{args}</command-args>\n"));
    }
    out.push_str(body);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Emit the `Unknown skill: <name>` result the `-p` surface observed (exit 0, no model request).
///
/// `json`/`stream-json` carry the fixture's result object (`type`, `subtype`, `is_error`,
/// `num_turns`, `duration_api_ms`, `result`); `text` prints the bare sentence. The captured run
/// is `--output-format json` only — the stream-json framing for this dispatch result is
/// declared non-coverage, and the fields emitted here are exactly the observed ones.
pub(crate) fn emit_unknown_skill(name: &str, format: &str) {
    emit_result(&format!("Unknown skill: {name}"), format);
}

/// Emit the bare-`/` usage line (exit 0, no model request).
pub(crate) fn emit_bare_usage(format: &str) {
    emit_result(USAGE_LINE, format);
}

/// Print one local dispatch result.
fn emit_result(text: &str, format: &str) {
    if format == "json" || format == "stream-json" {
        let record = serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "num_turns": 1,
            "duration_api_ms": 0,
            "result": text,
        });
        println!("{record}");
    } else {
        println!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("jack-slash-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A user-layer skill (`<config-home>/skills/<name>/SKILL.md`).
    fn write_skill(home: &Path, name: &str, body: &str) {
        let dir = home.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(jack_skills::SKILL_FILE),
            format!("---\nname: {name}\ndescription: probe skill\n---\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn non_slash_text_is_model_bound_unchanged() {
        let home = scratch("plain-home");
        assert_eq!(
            dispatch_noninteractive("hello world", false, &home, &home),
            Dispatch::Model("hello world".into())
        );
    }

    #[test]
    fn a_bare_slash_prints_the_usage_line() {
        let home = scratch("bare-home");
        assert_eq!(
            dispatch_noninteractive("/", false, &home, &home),
            Dispatch::BareUsage
        );
        assert_eq!(
            dispatch_noninteractive("   /   ", false, &home, &home),
            Dispatch::BareUsage
        );
    }

    #[test]
    fn the_five_builtin_names_are_unknown_skills_noninteractively() {
        // §1.3: the `-p` surface has NO built-ins; every S9 name is a skill lookup that fails.
        let home = scratch("builtins-home");
        for name in ["help", "model", "clear", "exit", "quit"] {
            assert_eq!(
                dispatch_noninteractive(&format!("/{name}"), false, &home, &home),
                Dispatch::UnknownSkill(name.into()),
                "{name}"
            );
        }
    }

    #[test]
    fn a_doubled_slash_is_literal_and_model_bound() {
        // §1.2/§3.3: `//zzz` is the escape for a literal leading slash; never a lookup.
        let home = scratch("escape-home");
        assert_eq!(
            dispatch_noninteractive("//zzz", false, &home, &home),
            Dispatch::Model("//zzz".into())
        );
    }

    #[test]
    fn a_resolved_skill_expands_the_command_wrapper() {
        let home = scratch("skill-home");
        write_skill(&home, "probe", "Do the probe thing.");
        let d = dispatch_noninteractive("/probe now", false, &home, &home);
        let Dispatch::Skill(text) = d else {
            panic!("expected a resolved skill");
        };
        assert!(
            text.contains("<command-message>probe</command-message>"),
            "{text}"
        );
        assert!(
            text.contains("<command-name>/probe</command-name>"),
            "{text}"
        );
        assert!(text.contains("<command-args>now</command-args>"), "{text}");
        assert!(text.contains("Do the probe thing."), "{text}");
        // No args → no `<command-args>` block.
        let Dispatch::Skill(text) = dispatch_noninteractive("/probe", false, &home, &home) else {
            panic!("expected a resolved skill");
        };
        assert!(!text.contains("<command-args>"), "{text}");
    }

    #[test]
    fn the_flag_empties_the_registry_so_a_real_skill_is_unknown() {
        // §1.4/§5.2: the observed half of `--disable-slash-commands` — a REAL skill becomes
        // `Unknown skill: <name>`.
        let home = scratch("disabled-home");
        write_skill(&home, "probe", "Do the probe thing.");
        assert!(matches!(
            dispatch_noninteractive("/probe", false, &home, &home),
            Dispatch::Skill(_)
        ));
        assert_eq!(
            dispatch_noninteractive("/probe", true, &home, &home),
            Dispatch::UnknownSkill("probe".into())
        );
    }

    #[test]
    fn an_unresolved_name_is_unknown_skill_with_its_arguments_ignored() {
        let home = scratch("unknown-home");
        assert_eq!(
            dispatch_noninteractive("/nope some args", false, &home, &home),
            Dispatch::UnknownSkill("nope".into())
        );
    }
}
