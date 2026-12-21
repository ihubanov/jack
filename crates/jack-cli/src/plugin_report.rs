//! Per-plugin compatibility report (#741, requirement 3).
//!
//! The operator's question was "how do I takeover plugins as well?", and an honest answer needs to
//! say more than "installed": a plugin copied from another install may carry components Jack loads
//! and components that will quietly do nothing. This module answers that per plugin — what loads,
//! what is inert, and which hooks depend on an environment Jack does not provide.
//!
//! **Read-only.** Nothing here writes, spawns, or enables. It is a description of a payload, run
//! against either the source root or the cached copy, so `plugin install` can report what the
//! operator is actually getting before a session ever sees it.
//!
//! Spec: `docs/spec/plugins/plugin-format-interop.md` §7 (install is inert; `hooks/` are parsed, not
//! fired) and §8 (a plugin's `.mcp.json` is data until the plugin is enabled).

use std::path::Path;

use crate::plugin_ident::MCP_FILE;

/// One component kind a payload may carry, and what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// The kind, spelled as the operator sees it (`skills`, `agents`, `hooks`, …).
    pub kind: &'static str,
    /// The names found, sorted. Empty means the kind is absent — not an error (spec §4.4).
    pub names: Vec<String>,
}

impl Component {
    /// Whether the payload carries any of this kind.
    #[must_use]
    pub fn present(&self) -> bool {
        !self.names.is_empty()
    }
}

/// What one plugin root carries, and what will not travel cleanly (#741).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatibilityReport {
    /// The plugin's manifest name.
    pub plugin: String,
    /// Every kind, in reporting order, present or not.
    pub components: Vec<Component>,
    /// Reasons a component may not work, in discovery order. Empty means nothing was flagged.
    pub warnings: Vec<String>,
}

impl CompatibilityReport {
    /// One line per component plus one per warning — the body of the install message.
    ///
    /// A kind that is absent is still listed, as `none`: "the report says there are no hooks" and
    /// "the report did not look for hooks" must not read the same to an operator.
    #[must_use]
    pub fn render(&self) -> String {
        let mut lines = Vec::with_capacity(self.components.len() + self.warnings.len() + 1);
        for component in &self.components {
            lines.push(if component.present() {
                format!(
                    "  {}: {} ({})",
                    component.kind,
                    component.names.len(),
                    component.names.join(", ")
                )
            } else {
                format!("  {}: none", component.kind)
            });
        }
        for warning in &self.warnings {
            lines.push(format!("  ! {warning}"));
        }
        lines.join("\n")
    }
}

/// Variables a hook command may reference and still resolve under Jack that come from the
/// **inherited** environment rather than from Jack's own export list.
///
/// Deliberately small and explicit: anything NOT covered here or by
/// [`jack_core::hooks::PLUGIN_ROOT_ENVS`] is reported, because a hook written for another tool
/// commonly interpolates that tool's own root or config variable, and Jack sets neither. Reporting
/// the unknown name (rather than guessing at its meaning) keeps the module free of any claim about
/// how another product behaves — the clean-room rule the interop documents.
const JACK_ENV: &[&str] = &["HOME", "PATH", "PWD", "JACK_CONFIG_DIR"];

/// Whether Jack sets `name` for a hook command (#736).
///
/// The plugin-root names are **derived from** [`jack_core::hooks::PLUGIN_ROOT_ENVS`] — the same
/// constant `merge_plugin_hooks` expands and exports into the hook's command line — so this report
/// and the executor cannot drift on a rename or a second spelling. They used to be a hand-written
/// list here, which is how `jack plugin install` came to warn that `JACK_PLUGIN_ROOT` was "not
/// set" by the very code that exports it.
fn jack_sets(name: &str) -> bool {
    JACK_ENV.contains(&name) || jack_core::hooks::PLUGIN_ROOT_ENVS.contains(&name)
}

/// Build the report for the plugin root at `root` (#741).
///
/// Every kind is discovered independently and a missing directory contributes nothing — the §3.3
/// fail-open posture the loader in `plugin_cmd` already takes. A root that cannot be read yields a
/// report with no components rather than an error: the caller has already established the root is
/// readable before it installs anything.
#[must_use]
pub fn report(root: &Path) -> CompatibilityReport {
    let components = vec![
        Component {
            kind: "skills",
            names: skill_dirs(root),
        },
        Component {
            kind: "agents",
            names: markdown_stems(&root.join("agents")),
        },
        Component {
            kind: "commands",
            names: markdown_stems(&root.join("commands")),
        },
        Component {
            kind: "output styles",
            names: markdown_stems(&root.join("output-styles")),
        },
        {
            // A component's names are the distinct things found: two commands under one event are
            // ONE hook, so the event list is deduplicated rather than matching the command count.
            let hooks = hook_commands(root);
            let mut events: Vec<String> = hooks.iter().map(|(event, _)| event.clone()).collect();
            events.sort();
            events.dedup();
            Component {
                kind: "hooks",
                names: events,
            }
        },
        Component {
            kind: "MCP servers",
            names: mcp_servers(root),
        },
    ];

    let mut warnings = Vec::new();
    for (event, command) in hook_commands(root) {
        let missing = unset_variables(&command);
        if missing.is_empty() {
            continue;
        }
        warnings.push(format!(
            "hook `{event}` references {} which Jack does not set; it may not work — \
             the command is parsed, not fired, until the plugin is enabled",
            missing
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // #329 c: a payload that declared dependencies but shipped none is flagged HERE, at install
    // time, so the operator learns before they enable it rather than from a hook failing on every
    // tool call afterwards. `enable` refuses the same condition; this is the earlier of the two
    // moments it can be said, and the report is where an install already speaks.
    if let Some(missing) = super::plugin_install::unmet_dependencies(root) {
        warnings.push(format!(
            "{missing} — it stays DISABLED on `jack plugin enable` until they are installed"
        ));
    }
    if !mcp_servers(root).is_empty() {
        warnings.push(
            "MCP servers are data until the plugin is enabled: enabling runs their commands"
                .to_string(),
        );
    }

    CompatibilityReport {
        plugin: plugin_name(root),
        components,
        warnings,
    }
}

/// The manifest `name`, or the directory name when the manifest cannot be read.
fn plugin_name(root: &Path) -> String {
    crate::plugin_interop::read_manifest(root)
        .map(|manifest| manifest.name)
        .unwrap_or_else(|_| {
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// `skills/<name>/SKILL.md` — a skill is a DIRECTORY carrying that file, not any subdirectory.
fn skill_dirs(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = read_dir_sorted(&root.join("skills"))
        .into_iter()
        .filter(|(_, path)| path.join("SKILL.md").is_file())
        .map(|(name, _)| name)
        .collect();
    names.sort();
    names
}

/// The file stems of `*.md` directly under `dir`.
fn markdown_stems(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = read_dir_sorted(dir)
        .into_iter()
        .filter(|(_, path)| path.is_file() && path.extension().is_some_and(|e| e == "md"))
        .filter_map(|(_, path)| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    names
}

/// `(entry name, path)` pairs under `dir`, ignoring an unreadable directory.
fn read_dir_sorted(dir: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `hooks/hooks.json` as `(event, command)` pairs. Parsed as JSON only; the schema semantics belong
/// to `jack-hooks`, and nothing is fired (spec §7).
///
/// The event name is the key holding an array of matchers; a command lives at `command` under a
/// matcher, or directly under the event in the flatter shape a hand-written file may use. Both are
/// read because a report that silently ignores half the file is worse than no report.
fn hook_commands(root: &Path) -> Vec<(String, String)> {
    let path = root.join("hooks").join("hooks.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    let Some(hooks) = doc.get("hooks").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (event, value) in hooks {
        collect_commands(event, value, &mut out);
    }
    out
}

/// Walk one event's value for `command` strings, at any depth the two observed shapes nest them.
fn collect_commands(event: &str, value: &serde_json::Value, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::String(command) => out.push((event.to_string(), command.clone())),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_commands(event, item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                // Seed only `command`/`cmd`: any other string in the file (a description, a matcher,
                // a `"type": "command"`) is not an executable line and must not be reported as one.
                if matches!(key.as_str(), "command" | "cmd") {
                    if let Some(command) = child.as_str() {
                        out.push((event.to_string(), command.to_string()));
                        continue;
                    }
                }
                // Recurse only into structure. A bare string under any other key is a value the
                // schema carries (`type`), and descending into it would report the string as a hook.
                if !child.is_string() {
                    collect_commands(event, child, out);
                }
            }
        }
        _ => {}
    }
}

/// Environment variables a command interpolates that [`jack_sets`] does not cover.
fn unset_variables(command: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let bytes: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != '$' {
            i += 1;
            continue;
        }
        // A name starts with a letter or `_`. `$5` is a price and `$$` is punctuation; neither
        // interpolates anything, and reporting them would be a false warning about a hook.
        let after = bytes.get(i + 1);
        if after != Some(&'{') && !after.is_some_and(|c| c.is_alphabetic() || *c == '_') {
            i += 1;
            continue;
        }
        let (name, next) = if bytes.get(i + 1) == Some(&'{') {
            let close = bytes[i + 2..].iter().position(|c| *c == '}');
            match close {
                Some(offset) => (
                    bytes[i + 2..i + 2 + offset].iter().collect::<String>(),
                    i + 3 + offset,
                ),
                None => (String::new(), i + 1),
            }
        } else {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_alphanumeric() || bytes[end] == '_') {
                end += 1;
            }
            (bytes[start..end].iter().collect::<String>(), end)
        };
        i = next.max(i + 1);
        // An empty name is a bare `$` — punctuation, not a variable, so it contributes nothing.
        if !name.is_empty() && !jack_sets(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The `mcpServers` keys in `<root>/.mcp.json` (spec §4.4). Absence is not an error: most plugins
/// ship no server, and reading a root stays side-effect free — nothing is spawned or approved here.
fn mcp_servers(root: &Path) -> Vec<String> {
    let path = root.join(MCP_FILE);
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
        // A `.mcp.json` that will not parse contributes nothing and does not abort (spec §8.5).
        return Vec::new();
    };
    let mut names: Vec<String> = doc
        .get("mcpServers")
        .and_then(serde_json::Value::as_object)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-report-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).expect("scratch");
        path
    }

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("dir");
        }
        std::fs::write(path, body).expect("write");
    }

    #[test]
    fn every_component_kind_is_reported_with_its_names() {
        let root = scratch("full");
        write(
            &root
                .join(crate::plugin_ident::MANIFEST_DIR)
                .join(crate::plugin_ident::PLUGIN_FILE),
            r#"{"name":"widget","version":"1.0.0"}"#,
        );
        write(&root.join("skills/demo/SKILL.md"), "body");
        write(&root.join("agents/helper.md"), "body");
        write(&root.join("commands/go.md"), "body");
        write(&root.join("output-styles/terse.md"), "body");
        write(&root.join(MCP_FILE), r#"{"mcpServers":{"api":{}}}"#);

        let report = report(&root);
        assert_eq!(report.plugin, "widget");
        let kinds: Vec<&str> = report.components.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            vec![
                "skills",
                "agents",
                "commands",
                "output styles",
                "hooks",
                "MCP servers"
            ]
        );
        let names = |kind: &str| {
            report
                .components
                .iter()
                .find(|c| c.kind == kind)
                .map(|c| c.names.clone())
                .unwrap_or_default()
        };
        assert_eq!(names("skills"), vec!["demo".to_string()]);
        assert_eq!(names("agents"), vec!["helper".to_string()]);
        assert_eq!(names("commands"), vec!["go".to_string()]);
        assert_eq!(names("output styles"), vec!["terse".to_string()]);
        assert_eq!(names("MCP servers"), vec!["api".to_string()]);
        // A server is data until enable, and the report says so rather than implying it runs.
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("data until the plugin is enabled")));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_empty_root_reports_every_kind_as_none_without_failing() {
        let root = scratch("empty");
        let report = report(&root);
        assert!(report.components.iter().all(|c| !c.present()));
        assert!(report.warnings.is_empty());
        // Absent kinds are still LISTED, so "no hooks" and "did not look" cannot read the same.
        assert!(report.render().contains("hooks: none"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_hook_referencing_an_unset_variable_is_flagged() {
        let root = scratch("hooks");
        write(
            &root.join("hooks/hooks.json"),
            r#"{"hooks":{"PostToolUse":[{"hooks":[{"type":"command",
                "command":"run --root ${SOME_OTHER_TOOL_ROOT}"}]},
                {"hooks":[{"type":"command","command":"run --home $HOME"}]}]}}"#,
        );
        let report = report(&root);
        assert_eq!(
            report
                .components
                .iter()
                .find(|c| c.kind == "hooks")
                .map(|c| c.names.clone())
                .unwrap_or_default(),
            vec!["PostToolUse".to_string()]
        );
        // Exactly one warning: the `$HOME` command resolves and must not be flagged.
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("SOME_OTHER_TOOL_ROOT"));
        assert!(!report.warnings[0].contains("`HOME`"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_hook_command_at_the_flat_shape_is_still_found() {
        let root = scratch("flat");
        write(
            &root.join("hooks/hooks.json"),
            r#"{"hooks":{"Stop":{"command":"notify ${MISSING_VAR}"}}}"#,
        );
        let report = report(&root);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unparsable_mcp_file_contributes_nothing_rather_than_aborting() {
        let root = scratch("badmcp");
        write(&root.join(MCP_FILE), "not json");
        let report = report(&root);
        assert!(report
            .components
            .iter()
            .find(|c| c.kind == "MCP servers")
            .is_some_and(|c| !c.present()));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn variable_extraction_handles_both_spellings() {
        assert_eq!(unset_variables("a ${ONE}"), vec!["ONE"]);
        assert_eq!(unset_variables("a $TWO b"), vec!["TWO"]);
        assert_eq!(unset_variables("a ${ONE} $TWO ${ONE}"), vec!["ONE", "TWO"]);
        assert!(unset_variables("a $HOME ${PATH}").is_empty());
        // A bare `$` and an unterminated `${` are not variables.
        assert!(unset_variables("costs $5").is_empty());
        assert!(unset_variables("a ${UNTERMINATED").is_empty());
    }

    /// #736: `jack plugin install` warned that the plugin-root variable was "not set" by the very
    /// code that exports it (`jack_core::hooks::PLUGIN_ROOT_ENVS`). Both spellings Jack exports
    /// must NOT be flagged in either `$NAME` or `${NAME}` form; a truly unknown name still must be.
    #[test]
    fn the_plugin_root_variables_are_not_flagged_and_a_real_unknown_still_is() {
        let root_envs = jack_core::hooks::PLUGIN_ROOT_ENVS;
        assert_eq!(
            root_envs.len(),
            2,
            "the two plugin-root spellings are what this pins"
        );
        for name in root_envs {
            let brace = unset_variables(&format!("run --root ${{{name}}}/x"));
            let bare = unset_variables(&format!("run --root ${name}/x"));
            assert!(
                brace.is_empty(),
                "`{name}` IS set by Jack; `${{{name}}}` must not warn"
            );
            assert!(
                bare.is_empty(),
                "`{name}` IS set by Jack; `${name}` must not warn"
            );
        }
        // The control: a name Jack does NOT set is still reported, in both spellings.
        for command in [
            "run --root ${SOME_UNSET_VAR}/x",
            "run --root $SOME_UNSET_VAR/x",
        ] {
            assert_eq!(
                unset_variables(command),
                vec!["SOME_UNSET_VAR"],
                "`{command}`"
            );
        }
        // The whole command: the unknown name alone survives, so the warning names exactly it.
        let command = format!(
            "a ${{{}}}/x b ${}/y c $SOME_UNSET_VAR",
            root_envs[0], root_envs[1]
        );
        assert_eq!(
            unset_variables(&command),
            vec!["SOME_UNSET_VAR"],
            "`{command}`"
        );
    }
}
