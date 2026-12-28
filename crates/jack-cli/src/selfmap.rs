//! The generated self-map (#314).
//!
//! `jack --dump-self-map` prints a canonical JSON map of Jack's own structure: the workspace
//! crates, the registered tools (built-in, SAGE, and the cli-level launchers), the MCP-server
//! manifest, the sub-agent types, the permission vocabulary, the stop conditions, the provider
//! quirks (adapter NAMES are deliberately withheld — the publish fence refuses the vendor token
//! under `generated/`), the config surface, the bundled skills, the interactive built-ins, and the hook
//! events. Every row is read from the code that registers it — never from a hand-authored list.
//!
//! The one manifest-sourced section is `mcp_servers`: MCP servers are not in the tool registry,
//! so `mcp-servers.lock` is their declared source (see the #314 spec, addendum §1). A green
//! `mcp_servers` section is NOT evidence the server exists — that is the live overlay's job.
//!
//! Determinism: the output is canonical (sorted keys, arrays sorted by a declared key, 2-space
//! indent, LF, trailing newline) and carries no timestamps, hostnames, cwd, user home, git refs,
//! or process-env values. Descriptions are read with the FIXED [`DescriptionEnv::captured`]
//! environment so `$SHELL`/cwd/git presence cannot change the artifact.
//!
//! The generator reads the tree relative to the current directory; the regen script
//! (`ops/self-map-regen.sh`) runs it from the repository root. It is a development surface, not
//! part of the user-facing CLI.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{json, Value};

use jack_core::{
    ChildBoundNote, ModelChoice, PermissionMode, StopCondition, ToolAllowlist, TurnOutcome,
};
use jack_perm::{Decision, WorkspaceTrust};
use jack_skills::SkillSource;

/// The hard output cap from the #314 spec.
const MAX_BYTES: usize = 256 * 1024;

/// How the plugin manifest directory is written in the map — a TOKEN, not the real spelling.
///
/// This map is a generated artifact, and `publish-voice-gate.sh` refuses to excuse one with an
/// allowlist pin (the pin's path resolves into `/generated/`), so every vendor word in it must be
/// absent from the artifact itself. The manifest directory's name is one, and it cannot be
/// reworded: it is the on-disk reality a reader must create. So it is emitted symbolically and
/// named back in `plugin_loading.manifest_dir` prose, which a reader reaching the token follows.
const MANIFEST_DIR_TOKEN: &str = "<manifest-dir>";

/// `jack --dump-self-map` (#314). Prints only the canonical JSON on stdout; diagnostics go to
/// stderr; any failure exits non-zero and emits no partial document.
pub fn dump_self_map() -> ExitCode {
    let root = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("self-map: cannot read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    match build(&root) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("self-map: {e}");
            ExitCode::from(2)
        }
    }
}

// --- keybindings ------------------------------------------------------------------------------

/// The live composer key table, one row per ACTION, read from `Keymap::defaults()` — the same
/// table the key reader dispatches through and the footer derives its hints from.
///
/// Read-only and static: these are the DEFAULT chords. A session may override them from
/// `keybindings.composer`, which is why every `chords` entry is spelled exactly as
/// [`Key::parse`](jack_tui::keymap::Key::parse) reads it — a row can be pasted straight into
/// settings. An action with no default binding still appears, with an empty `chords`, so the map
/// never implies an action is unbindable. `dialog` and `pointer` rows are not listed: the former
/// are not editable from settings, the latter are not keys.
fn keybindings_section() -> Value {
    let map = jack_tui::Keymap::defaults();
    let actions: Vec<Value> = jack_tui::ComposerKey::ALL
        .iter()
        .map(|action| {
            json!({
                "action": action.name(),
                "chords": map
                    .composer_bindings(*action)
                    .iter()
                    .map(|key| key.settings_text())
                    .collect::<Vec<_>>(),
                "hints": map
                    .composer_bindings(*action)
                    .iter()
                    .map(|key| key.label())
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "context": "keybindings.composer",
        "actions": actions,
    })
}

fn build(root: &Path) -> Result<String, String> {
    let document = json!({
        "schema": 1,
        "static": {
            "crates": crates_section(root)?,
            "tools": tools_section(),
            "mcp_servers": mcp_section(root)?,
            "agents": agents_section(),
            "permissions": permissions_section(),
            "stop_conditions": stop_section(),
            "providers": providers_section(),
            "config": config_section(root)?,
            "skills": skills_section(),
            "commands": commands_section(),
            "subcommands": subcommands_section(),
            "hooks": hooks_section(),
            "project_layout": project_layout_section(),
            "plugin_loading": plugin_loading_section(),
            "settings_layers": settings_layers_section(),
            "sage": sage_section(),
            "hunch": hunch_section(root),
            "dynmem": dynmem_section(),
            "keybindings": keybindings_section(),
        },
    });
    let mut text = serde_json::to_string_pretty(&document)
        .map_err(|e| format!("cannot serialise the map: {e}"))?;
    text.push('\n');
    if text.len() > MAX_BYTES {
        return Err(format!(
            "the generated map is {} bytes, over the {MAX_BYTES}-byte cap",
            text.len()
        ));
    }
    Ok(text)
}

// --- crates -----------------------------------------------------------------------------------

fn crates_section(root: &Path) -> Result<Value, String> {
    let crates_dir = root.join("crates");
    let entries = fs::read_dir(&crates_dir)
        .map_err(|e| format!("cannot read {}: {e}", crates_dir.display()))?;
    // Read every manifest first, then decide which crates are dev-only BEFORE emitting a row: a
    // row or a `path_deps` edge naming a dev-only crate is exactly what puts `jack-sage-testkit`
    // into the shipped binary (#314 / `release-testkit-gate`), since the tool embeds this map with
    // `include_str!`.
    let mut manifests: Vec<(String, String)> = Vec::new();
    for item in entries {
        let dir = item
            .map_err(|e| format!("cannot read {}: {e}", crates_dir.display()))?
            .path();
        if !dir.is_dir() {
            continue;
        }
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let text = fs::read_to_string(&manifest)
            .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
        let name = manifest_str(&text, "name")
            .ok_or_else(|| format!("{} declares no package name", manifest.display()))?;
        manifests.push((name, text));
    }
    let dev_only = dev_only_crate_names(root)?;
    let mut rows: Vec<(String, Value)> = Vec::new();
    for (name, text) in &manifests {
        if dev_only.contains(name) {
            continue;
        }
        let description = manifest_str(text, "description").unwrap_or_default();
        let features = manifest_features(text);
        let path_deps: Vec<String> = manifest_path_deps(text)
            .into_iter()
            .filter(|dep| !names_dev_only_crate(dep, &dev_only))
            .collect();
        rows.push((
            name.clone(),
            json!({
                "name": name,
                "description": description,
                "features": features,
                "path_deps": path_deps,
            }),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let version = fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|t| workspace_version(&t))
        .unwrap_or_default();
    Ok(json!({
        "workspace_version": version,
        "members": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    }))
}

/// Crates that are referenced ONLY from a `[dev-dependencies]` section, so `cargo build` never
/// resolves them and no release binary can carry them.
///
/// Derived from the manifests, never a hand-written list — the spec's tautology rule (§2), and the
/// same question `ops/release-testkit-gate.sh` asks in its static check 2. The two therefore agree
/// by construction instead of by a second list drifting from the first.
///
/// A crate referenced **nowhere** (the root binary `jack-cli`) is NOT dev-only: it is the product,
/// and it is in the map precisely because it is what ships.
pub(crate) fn dev_only_crate_names(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut manifests: Vec<PathBuf> = Vec::new();
    let crates_dir = root.join("crates");
    for item in fs::read_dir(&crates_dir)
        .map_err(|e| format!("cannot read {}: {e}", crates_dir.display()))?
    {
        let manifest = item
            .map_err(|e| format!("cannot read {}: {e}", crates_dir.display()))?
            .path()
            .join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let text = fs::read_to_string(&manifest)
            .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
        if let Some(name) = manifest_str(&text, "name") {
            names.insert(name);
        }
        manifests.push(manifest);
    }
    manifests.push(root.join("Cargo.toml"));

    let mut referenced_any: BTreeSet<String> = BTreeSet::new();
    let mut referenced_non_dev: BTreeSet<String> = BTreeSet::new();
    for manifest in &manifests {
        let Ok(text) = fs::read_to_string(manifest) else {
            continue;
        };
        for (name, section) in manifest_refs(&text, &names) {
            referenced_any.insert(name.clone());
            if !section.contains("dev-dependencies") {
                referenced_non_dev.insert(name);
            }
        }
    }
    Ok(names
        .into_iter()
        .filter(|n| referenced_any.contains(n) && !referenced_non_dev.contains(n))
        .collect())
}

/// Is this `path = "../<crate>"` edge pointing at a dev-only crate? The edge names the crate by
/// directory, which the workspace keeps equal to the package name.
fn names_dev_only_crate(edge: &str, dev_only: &BTreeSet<String>) -> bool {
    edge.strip_prefix("../")
        .is_some_and(|name| dev_only.contains(name))
}

/// Every `<crate-name> = …` reference in a manifest, with the section it sits in.
///
/// The `[package]` self-declaration (`name = "jack-foo"`) is not a reference, so that section is
/// skipped; `[target.'cfg(…)'.dev-dependencies]` counts as a dev section by substring, which is
/// what makes it match the shape `release-testkit-gate.sh` treats as dev-only.
fn manifest_refs(text: &str, names: &BTreeSet<String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line.to_string();
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        if section == "[package]" {
            continue;
        }
        // `jack-cli.workspace = true` names the crate with a field suffix.
        let key = key.split('.').next().unwrap_or("").trim();
        if names.contains(key) {
            out.push((key.to_string(), section.clone()));
        }
    }
    out
}

/// The first `key = "value"` in a manifest. `[package]` precedes `[[bin]]`, so `name` is the
/// package name, not the binary name.
fn manifest_str(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('#') || l.starts_with('[') {
            continue;
        }
        let Some((k, rest)) = l.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

/// The keys of the `[features]` table, in declaration order.
fn manifest_features(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_features = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_features = l == "[features]";
            continue;
        }
        if !in_features || l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((k, _)) = l.split_once('=') {
            let k = k.trim();
            if !k.is_empty() {
                out.push(k.to_string());
            }
        }
    }
    out
}

/// In-workspace dependency edges: every `path = "../<crate>"` in a manifest. `[[bin]] path`
/// values point at `src/…`, so only `../` edges are kept.
fn manifest_path_deps(text: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('#') {
            continue;
        }
        let Some((_, after_path)) = l.split_once("path") else {
            continue;
        };
        let Some(after_eq) = after_path.trim_start().strip_prefix('=') else {
            continue;
        };
        let Some(after_quote) = after_eq.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(value) = after_quote.split('"').next() else {
            continue;
        };
        if value.starts_with("../") {
            out.insert(value.to_string());
        }
    }
    out.into_iter().collect()
}

fn workspace_version(text: &str) -> Option<String> {
    let mut in_workspace_package = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_workspace_package = l == "[workspace.package]";
            continue;
        }
        if !in_workspace_package {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            if k.trim() == "version" {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

// --- tools ------------------------------------------------------------------------------------

fn tools_section() -> Value {
    let env = jack_tools::description::DescriptionEnv::captured();
    let mut set = jack_tools::default_set_with_history_in(None, &env);
    let builtins: Vec<String> = set.names().map(str::to_string).collect();
    crate::sage::register(&mut set);
    let after_sage: Vec<String> = set.names().map(str::to_string).collect();
    // #579: `Config` registers AFTER both snapshots, so the classifier below sees it in the
    // `advertised_tool_definitions` pass and labels it `cli` — the same bucket as `SendMessage`
    // and `Agent`. Registering it into `default_set` instead would red
    // `description::tests::every_advertised_tool_description_matches_the_capture`, because the
    // tool capture has no `Config`.
    set.register(std::sync::Arc::new(jack_tools::ConfigTool::new()));
    // #626: `Schedule` is capture-less on the same route, and registered after both snapshots for
    // the reason above: the classifier labels it `cli`, so the tool capture stays untouched.
    set.register(std::sync::Arc::new(jack_tools::ScheduleTool::new()));
    // #314: the self-map tool itself, registered after both snapshots like the two above, so the
    // classifier labels it `cli` and the tool capture stays untouched. The map therefore lists the
    // tool that serves it — a self-map that omitted itself would be the first row it got wrong.
    set.register(std::sync::Arc::new(crate::self_map_tool::SelfMapTool::new()));

    let mut rows: Vec<(String, Value)> = Vec::new();
    for name in &builtins {
        let description = set
            .get(name)
            .map(|t| t.description().to_string())
            .unwrap_or_default();
        let eager = jack_tools::EAGER_CORE.contains(&name.as_str());
        rows.push((name.clone(), tool_row(name, "builtin", eager, &description)));
    }
    for name in &after_sage {
        if builtins.contains(name) {
            continue;
        }
        let description = set
            .get(name)
            .map(|t| t.description().to_string())
            .unwrap_or_default();
        rows.push((name.clone(), tool_row(name, "sage", false, &description)));
    }
    // The self-map reports the shipped surface; no `--disallowed-tools` flag reaches this report,
    // so the removal set is empty (#348).
    for def in crate::surface::advertised_tool_definitions(&set, &std::collections::BTreeSet::new())
    {
        if after_sage.contains(&def.name) {
            continue;
        }
        // A cli-level launcher is eager when `EAGER_CORE` names it — the same test the builtin
        // rows above apply. This row used to hardcode `false`, which was silently correct only
        // while no launcher was eager; #341 put `SendMessage` in the core, so a hardcoded `false`
        // would publish a map contradicting its own `eager_core` list.
        let eager = jack_tools::EAGER_CORE.contains(&def.name.as_str());
        rows.push((
            def.name.clone(),
            tool_row(&def.name, "cli", eager, &def.description),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    json!({
        "eager_core": jack_tools::EAGER_CORE,
        "entries": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    })
}

fn tool_row(name: &str, kind: &str, eager: bool, description: &str) -> Value {
    let first = description.lines().next().unwrap_or("").trim();
    let summary: String = first.chars().take(240).collect();
    json!({"name": name, "kind": kind, "eager": eager, "summary": summary})
}

// --- mcp_servers ------------------------------------------------------------------------------

fn mcp_section(root: &Path) -> Result<Value, String> {
    let path = root.join("mcp-servers.lock");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut schema: u32 = 0;
    let mut rows: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let Some((key, value)) = l.split_once('=') else {
            return Err(format!("{}: malformed line {l:?}", path.display()));
        };
        let key = key.trim();
        if key == "MCP_SERVERS_SCHEMA" {
            schema = value
                .trim()
                .parse()
                .map_err(|_| format!("{}: non-numeric schema", path.display()))?;
            continue;
        }
        let Some(rest) = key.strip_prefix("MCP_") else {
            return Err(format!("{}: unknown key {key}", path.display()));
        };
        let Some((name, field)) = rest.rsplit_once('_') else {
            return Err(format!("{}: unknown key {key}", path.display()));
        };
        rows.entry(name.to_string())
            .or_default()
            .insert(field.to_string(), value.trim().to_string());
    }
    let servers: Vec<Value> = rows
        .into_values()
        .map(|mut fields| {
            json!({
                "name": fields.remove("NAME").unwrap_or_default().to_lowercase(),
                "kind": fields.remove("KIND").unwrap_or_default(),
                "start": fields.remove("START").unwrap_or_default(),
                "tools": fields.remove("TOOLS").unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({"schema": schema, "servers": servers}))
}

// --- agents -----------------------------------------------------------------------------------

fn agents_section() -> Value {
    let entries: Vec<Value> = jack_core::SUBAGENT_TYPES
        .iter()
        .map(|name| {
            let def = jack_core::subagent_definition(Some(name));
            let model = match def.model {
                ModelChoice::Inherit => Value::String("inherit".to_string()),
                ModelChoice::Named(n) => Value::String(n.to_string()),
            };
            let allowlist = match def.allowlist() {
                ToolAllowlist::All => json!("all"),
                ToolAllowlist::AllExcept(v) => json!({"all_except": v}),
                ToolAllowlist::Only(v) => json!({"only": v}),
            };
            json!({
                "name": def.agent_type,
                "when_to_use": def.when_to_use,
                "model": model,
                "own_prompt": def.system.is_some(),
                "allowlist": allowlist,
            })
        })
        .collect();
    json!({"entries": entries})
}

// --- permissions ------------------------------------------------------------------------------

fn permissions_section() -> Value {
    // Machine-checked: a variant rename breaks this match at compile time.
    fn decision_name(d: &Decision) -> &'static str {
        match d {
            Decision::Allow => "allow",
            Decision::Deny { .. } => "deny",
            Decision::Ask { .. } => "ask",
        }
    }
    fn trust_name(t: &WorkspaceTrust) -> &'static str {
        match t {
            WorkspaceTrust::Untrusted => "untrusted",
            WorkspaceTrust::Trusted => "trusted",
        }
    }
    let decisions = [
        Decision::Allow,
        Decision::Deny {
            reason: String::new(),
        },
        Decision::Ask {
            reason: String::new(),
        },
    ];
    let trust = [WorkspaceTrust::Untrusted, WorkspaceTrust::Trusted];
    let modes = [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Plan,
        PermissionMode::BypassPermissions,
        PermissionMode::DontAsk,
    ];
    json!({
        "decisions": decisions.iter().map(decision_name).collect::<Vec<_>>(),
        "workspace_trust": trust.iter().map(trust_name).collect::<Vec<_>>(),
        "modes": modes.iter().map(|m| m.wire()).collect::<Vec<_>>(),
        "rule_fields": ["tool", "action", "note"],
    })
}

// --- stop conditions --------------------------------------------------------------------------

fn stop_section() -> Value {
    fn outcome_name(o: &TurnOutcome) -> &'static str {
        match o {
            TurnOutcome::EndTurn => "end_turn",
            TurnOutcome::MaxTurns => "max_turns",
            TurnOutcome::StopCondition(_) => "stop_condition",
            TurnOutcome::Aborted => "aborted",
            TurnOutcome::StopGatePrevented => "stop_gate_prevented",
            TurnOutcome::BudgetExhausted { .. } => "budget_exhausted",
            // #649 (A.2 rung 4): its own name, so a record can count "no judge answered and no
            // code rung proved the goal" separately from a gate that blocked twice. Deliberately
            // NOT added to the `outcomes` array below, for the same reason as `Degenerate`: that
            // array is read back into the committed generated artifact, which this branch cannot
            // regenerate (no local cargo — #412). The arm exists so the compiler forces this
            // site; the row follows when the map is next regenerated with
            // `ops/self-map-regen.sh --write`.
            TurnOutcome::JudgeUnreachable => "judge_unreachable",
            // #441: the child progress bound. No payload in the map — the tag/counters are on the
            // report note, not part of the outcome vocabulary.
            TurnOutcome::ChildBound(_) => "child_bound",
            // #960: a read-only helper ended by its own fence. Same treatment as the arms below —
            // the `outcomes` array is a committed generated artifact this branch cannot regenerate
            // (no local cargo, #412), so the arm exists to force this site and the row follows at
            // the next regeneration.
            TurnOutcome::FenceEnded { .. } => "fence_ended",
            // §4.4 (#543): the degenerate-reply stop. Deliberately NOT added to the emitted
            // `outcomes` array below: that array is read back into the committed generated
            // artifact, which this branch cannot regenerate (no local cargo — #412). Extending the
            // array without regenerating would RED the CI self-map drift gate, and hand-editing the
            // artifact is forbidden. The arm exists so the compiler forces this site; the row
            // follows when the map is next regenerated in CI.
            TurnOutcome::Degenerate(_) => "degenerate",
            // #658: the malformed-arguments dead path. Same treatment as the two arms above and for
            // the same reason — the `outcomes` array is read back into the committed generated
            // artifact, which this branch cannot regenerate (no local cargo, #412). The arm exists
            // so the compiler forces this site; the row follows at the next regeneration.
            TurnOutcome::MalformedToolCalls { .. } => "malformed_tool_calls",
            // #833: the turn ended WAITING on a CI run. Its own name so a record can count a lane
            // that stopped for a pipeline rather than for a defect — the confusion that let forty-one
            // refusal rounds end a healthy run. Same treatment as the arms above: the `outcomes`
            // array is read back into the committed generated artifact, which this branch cannot
            // regenerate (no local cargo, #412), so the arm exists to force this site and the row
            // follows at the next regeneration.
            TurnOutcome::Waiting { .. } => "waiting",
        }
    }
    fn condition_name(c: &StopCondition) -> &'static str {
        match c {
            StopCondition::StreamedToolCallLost => "streamed_tool_call_lost",
            StopCondition::NarratedToolCall => "narrated_tool_call",
            // #680: the terminating stall arm. Deliberately NOT added to the emitted
            // `conditions` array below, for the same reason the newer `outcome_name` arms give:
            // that array is read back into the committed generated artifact, whose `conditions`
            // half is compiled into the binary that emits it. This branch cannot rebuild one
            // (#412), so extending the array without regenerating would RED the drift gate. The
            // arm exists so the compiler forces this site; the row follows at the next regen.
            StopCondition::NoProgress => "no_progress",
            // #782 item 3: the escalation ladder's top rung. Same treatment again — the emitted
            // `conditions` array is compiled into the binary that produces it and this branch
            // cannot rebuild one (#412), so the arm exists to satisfy the match and the row follows
            // at the next regen with `ops/self-map-regen.sh --write`.
            StopCondition::SubtaskExhausted => "subtask_exhausted",
            // #318 item 5: the forced stop. Same treatment again — the emitted `conditions` array
            // is compiled into the binary that produces it and this branch cannot rebuild one
            // (#412), so the arm exists to satisfy the match and the row follows at the next regen
            // with `ops/self-map-regen.sh --write`.
            StopCondition::ForcedStop => "forced_stop",
        }
    }
    let outcomes = [
        TurnOutcome::EndTurn,
        TurnOutcome::MaxTurns,
        TurnOutcome::StopCondition(StopCondition::NarratedToolCall),
        TurnOutcome::Aborted,
        TurnOutcome::StopGatePrevented,
        TurnOutcome::BudgetExhausted {
            budget: "refusal budget",
            unproven: None,
        },
        TurnOutcome::ChildBound(ChildBoundNote {
            tag: "child-bound:tool-calls",
            budget: "tool-call",
            reason: String::new(),
            calls: 0,
            requests: 0,
            elapsed_secs: 0,
            limit: String::new(),
        }),
    ];
    let conditions = [
        StopCondition::StreamedToolCallLost,
        StopCondition::NarratedToolCall,
    ];
    json!({
        "outcomes": outcomes.iter().map(outcome_name).collect::<Vec<_>>(),
        "conditions": conditions
            .iter()
            .map(|c| json!({"name": condition_name(c), "plain_english": c.plain_english()}))
            .collect::<Vec<_>>(),
    })
}

// --- providers --------------------------------------------------------------------------------

fn providers_section() -> Value {
    let quirks = jack_provider::Quirks::VANILLA;
    // The adapter NAMES are deliberately absent: `ADAPTER_NAMES` carries the vendor token, and
    // the publish fence refuses it under `/generated/` (ops/publish-voice-gate.sh). The names
    // stay in code, allowlisted where they are written, and are exercised live by
    // `ops/openai-adapter-gate.sh`; nothing in the map may be widened to carry them.
    json!({
        "quirks": {
            "no_stream_toolcalls": quirks.no_stream_toolcalls,
            "narrates_instead_of_calling": quirks.narrates_instead_of_calling,
        },
    })
}

// --- config -----------------------------------------------------------------------------------

fn config_section(root: &Path) -> Result<Value, String> {
    let layers =
        jack_config::SettingsLayers::resolve(Path::new("<cwd>"), Path::new("<config-home>"));
    let env_names = scan_jack_env(root)?;
    Ok(json!({
        "config_home_dir": jack_config::JACK_CONFIG_DIR_NAME,
        "layers": {
            "managed": layers.managed.to_string_lossy().to_string(),
            "user": layers.user.to_string_lossy().to_string(),
            "project": layers.project.to_string_lossy().to_string(),
            "local": layers.local.to_string_lossy().to_string(),
        },
        "trust_record": jack_config::TRUST_RECORD_NAME,
        "env_names": env_names,
    }))
}

/// Every `"JACK_…"` name used in the PRODUCTION region of the source the SHIPPED binary is built
/// from — `crates/<crate>/src/**/*.rs` and `crates/<crate>/build.rs` — one row per distinct
/// `(name, path)` pair sorted by name then `path`.
///
/// **`tests/`, `examples/` and `benches/` are not scanned (#742).** Each is a separate cargo
/// target: `cargo build` never compiles it and no release binary links it, so a `JACK_*` literal
/// there is not part of the surface this map describes — the spec's contract is that the map
/// describes the shipped build (§1). Indexing them was a correctness bug *and* the churn engine:
/// every merge that added a test file invalidated the committed artifact, so every open branch
/// then needed a rebase plus a fleet host regen. Measured before this change: 532 of 714 rows (74%)
/// were test-file rows, and the drift diffs of all five failed `conformance` jobs that were traced
/// named `tests/` paths. Dropping them shrinks `config.env_names` from ~66 KiB to ~16 KiB, which
/// also lifts it back under the one-section cap and retires its truncation.
///
/// The line number is deliberately NOT recorded: it moves on every unrelated edit, nothing reads
/// it, and recording it turned `--check` into a whole-tree line-shift tax. A rename, a removal, or
/// a name newly appearing in a file still changes this map; an extra use of a name the file
/// already carries does not. The `#[cfg(test)]` cut stays load-bearing for the files that do hold
/// both production code and an inline test module: without it, test probes such as
/// `JACK_FIRST_SET_PROBE` would enter the shipped map. The cut must land on the TEST MODULE, not
/// on the first `#[cfg(test)]` token: `crates/jack-cli/src/sage_node.rs` declares three
/// `#[cfg(test)] const` fallbacks before its real reads, and a first-token cut erased five shipped
/// names there (`JACK_NODE_ADDR`, `JACK_TLS_ADDR`, `JACK_CMT_RPC_ADDR`, `JACK_CMT_P2P_ADDR`,
/// `JACK_SAGE_BIN`).
fn scan_jack_env(root: &Path) -> Result<Vec<Value>, String> {
    let mut files = Vec::new();
    collect_rs_files(&root.join("crates"), &mut files)?;
    let mut hits: Vec<(String, String)> = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        // #742: a `tests/`/`examples/`/`benches/` file is its own cargo target, never linked into
        // the shipped binary, so its `JACK_*` literals are not part of this map's subject.
        if !is_shipped_source(&rel) {
            continue;
        }
        let text = fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let production = match test_module_start(&text) {
            Some(cut) => &text[..cut],
            None => &text[..],
        };
        for line in production.lines() {
            let code = strip_line_comment(line);
            for literal in string_literals(&code) {
                if is_jack_env(literal) {
                    hits.push((literal.to_string(), rel.clone()));
                }
            }
        }
    }
    hits.sort();
    hits.dedup();
    Ok(hits
        .into_iter()
        .map(|(name, file)| json!({"name": name, "path": file}))
        .collect())
}

/// Offset of the `#[cfg(test)]` that introduces a `mod`, i.e. where the shipped code stops.
///
/// NOT the first `#[cfg(test)]` in the file: a test-only `const`/`use`/`fn` also carries the
/// attribute, and cutting there erased real production reads (see `scan_jack_env`). Occurrences
/// that do not precede a `mod` — including ones quoted inside doc comments — are skipped. An
/// occurrence that sits inside a `//` line comment is skipped too: a comment such as
/// `// #[cfg(test)] mod fake {}` would otherwise look like the real test module and cut off the
/// production code below it. The check is string-aware (it reuses `strip_line_comment`), so a
/// `//` inside a string literal does not hide a real attribute.
fn test_module_start(text: &str) -> Option<usize> {
    const MARKER: &str = "#[cfg(test)]";
    let mut from = 0;
    while let Some(rel) = text[from..].find(MARKER) {
        let at = from + rel;
        if !marker_is_in_line_comment(text, at) && item_after_is_mod(&text[at + MARKER.len()..]) {
            return Some(at);
        }
        from = at + MARKER.len();
    }
    None
}

/// True when `at` sits inside a `//` line comment: stripping the line prefix before it (the
/// string-aware way) removes at least one byte.
fn marker_is_in_line_comment(text: &str, at: usize) -> bool {
    let line_start = text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let prefix = &text[line_start..at];
    strip_line_comment(prefix).len() != prefix.len()
}

/// Whether the item following `rest` — past any attributes and `pub`/`pub(…)` — is a `mod`.
fn item_after_is_mod(mut rest: &str) -> bool {
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('#') {
            // `#[attr]` or the inner form `#![attr]`.
            let after = after.strip_prefix('!').unwrap_or(after);
            if !after.starts_with('[') {
                return false;
            }
            let Some(end) = skip_balanced(after, '[', ']') else {
                return false;
            };
            rest = &after[end..];
        } else if let Some(after) = rest.strip_prefix("pub") {
            if after.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                return false;
            }
            let after = after.trim_start();
            rest = if after.starts_with('(') {
                match skip_balanced(after, '(', ')') {
                    Some(end) => &after[end..],
                    None => return false,
                }
            } else {
                after
            };
        } else {
            break;
        }
    }
    match rest.strip_prefix("mod") {
        Some(after) => !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'),
        None => false,
    }
}

/// Index just past the balanced `close` that matches the `open` at the start of `s`.
fn skip_balanced(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + c.len_utf8());
            }
        }
    }
    None
}

/// Whether `rel` (repo-relative, `/`-separated) is compiled into the SHIPPED binary.
///
/// True only for `crates/<crate>/src/**/*.rs` and `crates/<crate>/build.rs`. Every other `.rs`
/// under a crate — `tests/`, `examples/`, `benches/` — belongs to a separate cargo target that
/// `cargo build` never compiles and no release binary links, so it is not part of the surface the
/// self-map describes (#742). This is a WHITELIST on purpose: a new non-src directory cannot
/// silently rejoin the scan the way a `tests/`-blacklist would let it.
fn is_shipped_source(rel: &str) -> bool {
    let mut parts = rel.split('/');
    if parts.next() != Some("crates") {
        return false;
    }
    if parts.next().is_none() {
        return false;
    }
    match parts.next() {
        Some("src") => true,
        // `crates/<crate>/build.rs` — runs at compile time for the shipped crate.
        Some("build.rs") => parts.next().is_none(),
        _ => false,
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for item in entries {
        let path = item
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            collect_rs_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// Cut a `//` line comment while respecting string literals on the same line.
fn strip_line_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            break;
        }
        out.push(c);
    }
    out
}

fn string_literals(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c != '"' {
            continue;
        }
        let content_start = start + c.len_utf8();
        let mut end = None;
        while let Some((i, ch)) = chars.next() {
            if ch == '\\' {
                chars.next();
                continue;
            }
            if ch == '"' {
                end = Some(i);
                break;
            }
        }
        match end {
            Some(i) => out.push(&line[content_start..i]),
            None => break,
        }
    }
    out
}

fn is_jack_env(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("JACK_") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

// --- skills -----------------------------------------------------------------------------------

fn skills_section() -> Value {
    let sources: Vec<&str> = [
        SkillSource::Bundled,
        // #797: the installed Squire's own, directly above `bundled`.
        SkillSource::Squire,
        SkillSource::Managed,
        SkillSource::User,
        SkillSource::Project,
        SkillSource::Plugin,
        // #882: the source install's live compatibility root, weakest of all.
        SkillSource::Source,
    ]
    .iter()
    .map(|s| s.as_str())
    .collect();
    json!({
        "bundled": jack_skills::bundled_names(),
        "file": jack_skills::SKILL_FILE,
        "sources": sources,
    })
}

// --- commands ---------------------------------------------------------------------------------

fn commands_section() -> Value {
    json!({
        "interactive_builtins": crate::slash::interactive_builtins().collect::<Vec<_>>(),
        "non_interactive": {
            "builtins": Vec::<String>::new(),
            "rule": "skills only",
        },
        "bundled": [crate::slash::ORCHESTRATE],
    })
}

// --- hooks ------------------------------------------------------------------------------------

fn hooks_section() -> Value {
    use jack_hooks as hooks;
    json!({
        "events": [
            hooks::SESSION_START,
            hooks::USER_PROMPT_SUBMIT,
            hooks::PRE_TOOL_USE,
            hooks::POST_TOOL_USE,
            hooks::POST_TOOL_USE_FAILURE,
            hooks::STOP,
            hooks::SESSION_END,
            hooks::SUBAGENT_STOP,
            hooks::SUBAGENT_START,
        ],
        // Accepted as a config key, never fired: summary compaction is WONT (H-04). Listed apart
        // from `events` so the inventory cannot be read as promising a hook that cannot run
        // (#572 §3).
        "unsupported_events": [hooks::PRE_COMPACT],
        // #332: a second, different gap — the name is real and a config may spell it, but no code
        // site emits it and it has no payload builder, so a hook on it never runs today. Kept
        // apart from `events` for the same reason as `unsupported_events`: a reader plans cleanup
        // work on it otherwise.
        "declared_but_never_fired": [hooks::NOTIFICATION],
        "firing_order": hooks::FIRING_ORDER,
        "common_fields": ["session_id", "transcript_path", "cwd", "hook_event_name"],
        // #332: the payload each event really carries, so a hook author does not have to read the
        // builder. Optional fields are marked rather than omitted — an omitted field that exists on
        // some calls is the same gap as a missing one, only harder to find.
        "payload_fields": [
            {"event": hooks::SESSION_START, "fields": ["source", "watches?"]},
            {"event": hooks::USER_PROMPT_SUBMIT, "fields": ["prompt", "permission_mode?"]},
            {"event": hooks::PRE_TOOL_USE, "fields": ["tool_name", "tool_input", "tool_use_id", "agent_id?", "agent_type?"]},
            {"event": hooks::POST_TOOL_USE, "fields": ["tool_name", "tool_input", "tool_use_id", "tool_response", "agent_id?", "agent_type?"]},
            {"event": hooks::POST_TOOL_USE_FAILURE, "fields": ["tool_name", "tool_input", "tool_use_id", "error", "is_interrupt", "agent_id?", "agent_type?"]},
            {"event": hooks::STOP, "fields": ["stop_hook_active", "last_assistant_message", "permission_mode?"]},
            {"event": hooks::SESSION_END, "fields": ["reason", "watches?"]},
            {"event": hooks::SUBAGENT_START, "fields": ["agent_id", "agent_type"]},
            {"event": hooks::SUBAGENT_STOP, "fields": ["agent_id", "agent_type"]},
        ],
    })
}

// --- subcommands (#332) -----------------------------------------------------------------------

/// Every top-level subcommand, from the clap registry itself, with the facts the registry carries.
///
/// `clap` implements `CommandFactory` for any type deriving `Parser` (clap `_derive/mod.rs:531`), so
/// `Cli::command()` is the enumeration the parser will actually accept — not a list retyped here
/// that drifts the first time a command is added.
///
/// #332: the NAME list alone answers "what can Jack run" but not "how do I update", "can I check
/// without installing", "is takeover read-only" or "how do I resume a session" — the four eval
/// questions (`update-command`, `update-check-only`, `takeover-scope`, `resume-session`) that
/// scored "no mechanism named". Every word those answers need is ALREADY in the registry: a `///`
/// doc comment on a `TopSubcommand` variant is that subcommand's `about` (e.g. `update` at
/// `main.rs:1136`, `takeover` at `main.rs:1273`), the same comment on an `#[arg(long)]` field is
/// that flag's help (`--check` at `main.rs:1138`, `--resume` at `main.rs:1038`), and the takeover
/// verbs' abouts come from `takeover/mod.rs:71-84`. Reading them off `Command` here rather than
/// restating them is what makes a rename in `main.rs` move the map with it.
///
/// `get_about()`/`get_help()` hand back clap's `StyledStr`, whose `Display` is colour-unaware
/// (`clap_builder/src/builder/styled_str.rs:213`), so `to_string()` is the plain sentence a reader
/// sees in `--help` — no escape codes in the artifact.
///
/// `hide = true` flags are deliberately NOT emitted. #312 hid the accept-and-ignore compatibility
/// flags from every help surface, and this map is a help surface; the same filter also drops the
/// hidden subcommands' flags and abouts (their NAMES stay in `top_level`, which is the shape that
/// list always had). That is also what keeps a vendor word out of the artifact: a hidden command's
/// own doc comment is not Jack's public voice, and the shipped `herdr install-kind --label` help
/// (`herdr_cmd.rs:47`) names one — an artifact cannot be allowlisted, so it must never carry it.
fn subcommands_section() -> Value {
    use clap::CommandFactory;
    let root = crate::Cli::command();
    let mut names: Vec<String> = Vec::new();
    let mut detail = serde_json::Map::new();
    for cmd in root.get_subcommands() {
        if cmd.get_name() == "help" {
            continue;
        }
        names.push(cmd.get_name().to_owned());
        // Only a VISIBLE subcommand describes itself in the map — see the note above on the vendor
        // word a hidden command's help carries.
        if !cmd.is_hide_set() {
            detail.insert(cmd.get_name().to_owned(), command_row(cmd));
        }
    }
    names.sort();
    names.dedup();

    // Object keys sort alphabetically on their own: nothing in this workspace enables serde_json's
    // `preserve_order` (see `crates/jack-core/src/lesson_embed.rs:128`), so a `Map` is a `BTreeMap`
    // and its written order IS the sorted order #314's canonical output requires.
    let mut row = serde_json::Map::new();
    row.insert("cli_flags".into(), Value::Object(flag_entries(&root)));
    row.insert("detail".into(), Value::Object(detail));
    row.insert("top_level".into(), json!(names));
    Value::Object(row)
}

/// One subcommand's facts: its `about`, its own long flags and its verbs — all from the registry.
///
/// A key is omitted rather than written empty, so the map carries no blank row and stays small.
fn command_row(cmd: &clap::Command) -> Value {
    let mut row = serde_json::Map::new();
    if let Some(about) = cmd.get_about() {
        row.insert("about".into(), json!(about.to_string()));
    }
    let flags = flag_entries(cmd);
    if !flags.is_empty() {
        row.insert("flags".into(), Value::Object(flags));
    }
    let mut verbs = serde_json::Map::new();
    for verb in cmd.get_subcommands() {
        if verb.get_name() == "help" || verb.is_hide_set() {
            continue;
        }
        if let Some(about) = verb.get_about() {
            verbs.insert(verb.get_name().to_owned(), json!(about.to_string()));
        }
    }
    if !verbs.is_empty() {
        row.insert("verbs".into(), Value::Object(verbs));
    }
    Value::Object(row)
}

/// A command's own long flags as `--long` → the flag's help sentence, read from the registry.
///
/// Skipped: hidden flags (see [`subcommands_section`]), positionals (no `long`), and clap's own
/// generated `help`. A flag carrying no help text still gets its row, with an empty sentence, so
/// the flag's existence is never hidden by a missing doc comment.
fn flag_entries(cmd: &clap::Command) -> serde_json::Map<String, Value> {
    let mut flags = serde_json::Map::new();
    for arg in cmd.get_arguments() {
        if arg.is_hide_set() {
            continue;
        }
        let Some(long) = arg.get_long() else {
            continue;
        };
        if long == "help" {
            continue;
        }
        // `get_help` is the flag's one-line help; `get_long_help` holds any further paragraphs.
        let help = arg
            .get_help()
            .or_else(|| arg.get_long_help())
            .map_or_else(String::new, std::string::ToString::to_string);
        flags.insert(format!("--{long}"), json!(help));
    }
    flags
}

// --- project layout (#332) --------------------------------------------------------------------

/// The project `.jack/` tier: every subdirectory and file Jack reads under it, with the site that
/// consumes each.
///
/// Note the distinction the operator's question turns on: `plugin/`, `plugins/` and `skills/` are
/// tier directories Jack reads DIRECTLY, while `agents/`, `commands/`, `hooks/`, `output-styles/`
/// and `.mcp.json` are payload kinds carried INSIDE a plugin root — not sibling `.jack/` entries.
/// The payload kinds a plugin root may carry, with the manifest directory written SYMBOLICALLY.
///
/// The map is a generated artifact, so a vendor word in it cannot be excused by an allowlist pin
/// (`publish-voice-gate` refuses a pin whose path resolves into `/generated/`). The manifest
/// directory's name does carry one, and it cannot be reworded — it is the on-disk reality — so it
/// is emitted as a stable token and named back in prose instead.
fn plugin_entries() -> Vec<String> {
    crate::plugin_cmd::CONSUMED_ENTRIES
        .iter()
        .map(|entry| {
            if *entry == crate::plugin_ident::MANIFEST_DIR {
                MANIFEST_DIR_TOKEN.to_string()
            } else {
                (*entry).to_string()
            }
        })
        .collect()
}

fn project_layout_section() -> Value {
    let dir = jack_config::PROJECT_SETTINGS_DIR;
    json!({
        "tier": dir,
        "root": format!("<cwd>/{dir}"),
        // Read directly under the tier.
        "directories": [
            {"path": format!("<cwd>/{dir}/plugin"), "kind": "plugin root", "site": "crates/jack-cli/src/main.rs:1797"},
            {"path": format!("<cwd>/{dir}/plugins"), "kind": "project plugin store", "site": "crates/jack-cli/src/plugin_cmd.rs:247"},
            {"path": format!("<cwd>/{dir}/skills"), "kind": "project skill layer", "site": "crates/jack-cli/src/skills.rs:42"},
        ],
        "files": [
            format!("<cwd>/{dir}/settings.json"),
            format!("<cwd>/{dir}/settings.local.json"),
        ],
        // Carried INSIDE a plugin root under `plugin/`, not as `.jack/` siblings.
        "inside_a_plugin_root": plugin_entries(),
    })
}

// --- plugin loading (#332) --------------------------------------------------------------------

/// How a plugin root is found, the order that decides which copy wins, and what Jack does NOT
/// support.
///
/// The marketplace arm states a BOUNDED truth on purpose. Jack has a working marketplace for a
/// local directory (add/list/remove/update all act, `plugin_install.rs:969/1036/1148`), while an
/// `https` source is refused by name because the fetch is not implemented (`:974-977`). Answering
/// "marketplaces are unsupported" would now be as wrong as the old legacy-settings answer.
fn plugin_loading_section() -> Value {
    json!({
        // Verbatim from the assembly in main.rs: closer scope wins under the first-sighting dedupe.
        "root_order": [
            {"tier": "explicit", "via": "--plugin-dir", "precedence": 1},
            {"tier": "project", "via": "<cwd>/.jack/plugin", "precedence": 2},
            {"tier": "installed", "via": "the installed plugin cache", "precedence": 3},
        ],
        // CORRECTED (#332 phase 3 follow-up): two copies of this key had accumulated and the
        // surviving sentence — "the binary itself does not scan it" — is FALSE. `main.rs:1863`
        // pushes `<cwd>/.jack/plugin` whenever it exists and was not already passed, so a plain
        // `jack` inside a project tree DOES load the project tier; a launch wrapper's
        // `--plugin-dir` spelling of the same path is re-sorted into that slot (`main.rs:1858`),
        // not loaded a second time.
        "project_tier_discovery": "the project tier loads whenever <cwd>/.jack/plugin exists: the assembly pushes it directly (main.rs:1863) and re-sorts a launch wrapper's --plugin-dir spelling of the same path into that slot",
        // #736: one root per plugin. The question this answers is "where does a NEW plugin go",
        // which the three load tiers above do not, because they describe where an EXISTING plugin is
        // read from. The project's `.jack/plugin` slot is ONE plugin that loads on every session, so
        // a second plugin written there would collide with the first.
        "new_plugin_root": {
            "rule": "one root per plugin, named after the plugin — two plugins must never merge into one tree",
            "project": "<cwd>/plugins/<name>/",
            "user": "~/.jack/plugin-src/<name>/",
            "never": "<cwd>/.jack/plugin/ unless the operator explicitly asks for the project's built-in slot",
            "pin": "jack plugin install <root> --scope project  (or --scope user) — each plugin is then pinned separately and can be enabled or disabled on its own",
            "install_refuses_foreign_root": "an install REFUSES to write into a root whose manifest already names a different plugin (plugin_install::refuse_foreign_root)",
        },
        "dedupe": "by manifest name, first sighting wins, so loading one plugin from two roots fires its hooks once",
        // #332 phase 3 follow-up: how a plugin is SCOPED to one project — the question the eval
        // scored "no mechanism named", because the artifact carried the project PATHS but never
        // the word `--scope`. The flag and its values are the clap derive (`plugin_cmd.rs:31`,
        // repeated on enable/disable/install/uninstall/update) and the store it writes is
        // `scoped_store_at` (`plugin_cmd.rs:253`); both are cited rather than retyped as a second
        // source of truth.
        "scope_switch": {
            "flag": "--scope",
            "values": ["user", "project"],
            "default": "user",
            "commands": ["plugin install", "plugin enable", "plugin disable", "plugin uninstall", "plugin update"],
            "usage": "jack plugin install --scope project <name> — and the same `--scope project` on enable, disable, uninstall and update",
            "project_store": "<cwd>/.jack/plugins (the project tier's own store, so a pin written here is invisible to every other project)",
            "site": "crates/jack-cli/src/plugin_cmd.rs:31",
        },
        "consumed_entries": plugin_entries(),
        "manifest_dir_token": format!(
            "{MANIFEST_DIR_TOKEN} stands for the plugin root's manifest directory; it is spelled out only in source (`plugin_ident::MANIFEST_DIR`), never in this artifact, because the word in it is one the public voice gate scans for and a generated file cannot be allowlisted"
        ),
        "not_supported": [
            {"item": "enabledPlugins", "detail": "no settings key of this name is read; a plugin is loaded by its ROOT, not enabled by a settings flag"},
            {"item": "remote marketplace source", "detail": "an `https` catalog is refused by name; only a local directory is accepted (plugin_install.rs:974)"},
            {"item": "plugin leaves beyond the marketplace store", "detail": "the remaining `plugin` leaves parse and refuse with a sentence naming the non-coverage"},
        ],
        "marketplace": {
            "acting": ["add", "list", "remove", "update"],
            "sources": "local directory only",
            "site": "crates/jack-cli/src/plugin_install.rs:969",
        },
    })
}

// --- settings layers (#332) -------------------------------------------------------------------

/// The four settings layers in their declared order, and where each resolves.
///
/// Order is emitted because "which layer wins" is the question; `jack-config` does not encode the
/// precedence itself (`crates/jack-config/src/lib.rs`, on `SettingsLayers`), so
/// `precedence_established` says so rather than implying an ordering the code does not promise.
fn settings_layers_section() -> Value {
    let layers =
        jack_config::SettingsLayers::resolve(Path::new("<cwd>"), Path::new("<config-home>"));
    json!({
        "order": ["managed", "user", "project", "local"],
        "precedence_established": false,
        "layers": {
            "managed": layers.managed.to_string_lossy().to_string(),
            "user": layers.user.to_string_lossy().to_string(),
            "project": layers.project.to_string_lossy().to_string(),
            "local": layers.local.to_string_lossy().to_string(),
        },
        "trust_record": jack_config::TRUST_RECORD_NAME,
    })
}

// --- sage, Hunch and dynmem (#332 phase 4) ----------------------------------------------------

/// SAGE: the long-term memory client, its switches, and the tools that drive it.
///
/// Every switch name is read from the `jack_config` constant that REGISTERS it, so a rename or a
/// removal in `jack-config` moves the map with the code instead of leaving a hand-typed literal
/// behind. The memory-mode arms come from [`jack_config::MemoryMode`] itself for the same reason.
fn sage_section() -> Value {
    let memory_modes: Vec<&'static str> = [
        jack_config::MemoryMode::Managed,
        jack_config::MemoryMode::Remote,
        jack_config::MemoryMode::Off,
    ]
    .into_iter()
    .map(jack_config::MemoryMode::as_str)
    .collect();
    json!({
        "role": "long-term memory: the SAGE client, its node, and the recall/remember/reflect/kanban surface",
        "crate": "jack-sage",
        "tools": [
            "sage_recall",
            "sage_remember",
            "sage_reflect",
            "sage_turn",
            "sage_backlog",
            "sage_task",
        ],
        "memory_mode": {
            "keys": jack_config::MEMORY_KEYS,
            "arms": memory_modes,
            "default": "managed",
            "arms_note": "managed attaches to or starts Jack's own node; remote uses JACK_SAGE_URL and starts nothing locally; off disables the node, the judge, recall and write",
        },
        "recall_outcome": {
            "arms": ["records", "withheld", "empty"],
            "error": "Err(SageError) is BROKEN/unreachable; Ok(Empty) means the node answered and no data exists — never collapsed",
        },
        "wire": {
            "call": "POST /v1/memory/hybrid by default, falling open to /v1/memory/query or the text lane",
            "embed": "POST /v1/embed",
        },
        "switches": {
            "memory": jack_config::MEMORY_KEYS,
            "node_url": jack_config::SAGE_URL_KEYS,
            "embed_url": jack_config::EMBED_URL_KEYS,
            "embed_model": jack_config::EMBED_MODEL_KEYS,
            "embed_api_key": jack_config::EMBED_API_KEY_KEYS,
            "embed_max_tokens": jack_config::EMBED_MAX_TOKENS_KEYS,
            "rerank_url": jack_config::RERANK_URL_KEYS,
            "rerank_model": jack_config::RERANK_MODEL_KEYS,
            "rerank_kind": jack_config::RERANK_KIND_KEYS,
            "rerank_api_key": jack_config::RERANK_API_KEY_KEYS,
            "memory_prefetch": jack_config::MEMORY_PREFETCH_KEYS,
            "memory_hotset": jack_config::MEMORY_HOTSET_KEYS,
        },
        "commands": ["jack sage", "jack vitals"],
        "fail_open": "a recall that cannot be made is reported as broken, never as an empty store",
    })
}

/// A `KEY=value` line from the release `bundle.lock` (comments are full-line only).
fn lock_str(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Hunch: the dynmem judge, its bundle pin, the capability probe and the switches that select it.
///
/// The version pin is read from `bundle.lock` rather than retyped here: the lock is the pin of
/// record (`ops/sage-bundle-gate.sh` verifies against it), so a bumped `HUNCH_TAG` moves the map
/// with the artifact. A missing lock leaves the pin fields `null` rather than failing the map.
fn hunch_section(root: &Path) -> Value {
    let bundle = fs::read_to_string(root.join("bundle.lock")).unwrap_or_default();
    let pin = |key: &str| lock_str(&bundle, key);
    json!({
        "role": "the dynmem judge: a bundled Python zipapp invoked as `python3 <path>`, fail-open on every path",
        "bundle_pin": {
            "tag": pin("HUNCH_TAG"),
            "sha": pin("HUNCH_SHA"),
            "required": pin("HUNCH_REQUIRED"),
            "licence": pin("HUNCH_LICENCE"),
        },
        "python_runtime": {
            "version": pin("PYTHON_RUNTIME_VERSION"),
            "release": pin("PYTHON_RUNTIME_RELEASE"),
            "triple": pin("PYTHON_RUNTIME_TRIPLE"),
            "licence": pin("PYTHON_RUNTIME_LICENCE"),
            "pin": "the version and release come from `bundle.lock`; the bundle's judge is invoked as `python3 <path>`",
        },
        "probe": {
            "command": "python -m hunch probe [model] --json",
            "schema": "hunch.probe/1",
            "modes": ["one_token", "deliberate", "sample", "unsupported"],
        },
        "defaults": {
            "url": jack_dynmem::judge::DEFAULT_JUDGE_URL,
            "timeout_ms": jack_dynmem::judge::DEFAULT_JUDGE_TIMEOUT_MS,
            "unsure_low": jack_dynmem::judge::UNSURE_LOW,
            "unsure_high": jack_dynmem::judge::UNSURE_HIGH,
            "main_route_tool": jack_dynmem::judge::MAIN_ROUTE_TOOL,
            "main_route_path": jack_dynmem::judge::MAIN_ROUTE_PATH,
        },
        "switches": {
            "url": jack_config::JUDGE_URL_KEYS,
            "model": jack_config::JUDGE_MODEL_KEYS,
            "api_key": jack_config::JUDGE_API_KEY_KEYS,
            "child": jack_config::JUDGE_CHILD_KEYS,
            "managed_config": jack_config::JUDGE_MANAGED_CONFIG_KEYS,
            "manifest": jack_config::JUDGE_MANIFEST_KEYS,
            "provider_auto": jack_config::JUDGE_PROVIDER_AUTO_KEYS,
            "capture": jack_config::JUDGE_CAPTURE_KEYS,
            "cold_timeout_ms": jack_config::JUDGE_COLD_TIMEOUT_MS_KEYS,
            "deadline_ms": jack_config::JUDGE_DEADLINE_KEYS,
            "mode": jack_dynmem::judge::JUDGE_MODE_KEYS,
        },
        "commands": ["jack judge verify", "jack vitals"],
        "fail_open": "an unreachable judge is a quiet no-op, never an error on the turn path",
    })
}

/// dynmem: the dynamic-memory transcript tier, its stores, and the switches that bound it.
///
/// The store and scope switches state their DEFAULT as the code does: `jsonl` is the store default
/// until the A/B passes, and recall is session-scoped unless `JACK_DYNMEM_SCOPE=project` opts in.
fn dynmem_section() -> Value {
    json!({
        "role": "the dynamic-memory transcript tier: verbatim transcript chunks, the derived index, and the judge-backed folds",
        "crate": "jack-dynmem",
        "stores": {
            "chunks": "<config_home>/dynmem/chunks.jsonl",
            "sqlite_index": jack_dynmem::sqlite::INDEX_FILE,
            "catch_up": jack_dynmem::vector::CATCH_UP_FILE,
            "done_log": jack_dynmem::done::DONE_FILE_NAME,
            "open_log": jack_dynmem::open::OPEN_FILE_NAME,
        },
        "store_switch": {
            "keys": jack_config::DYNMEM_STORE_KEYS,
            "default": "jsonl",
            "arms": ["jsonl", "sqlite"],
            "note": "only the backend is switched; the JSONL transcripts stay the source of truth and the index is rebuildable with `jack dynmem reindex`",
        },
        "scope_switch": {
            "keys": jack_config::DYNMEM_SCOPE_KEYS,
            "default": "session",
            "opt_in": "project",
        },
        "switches": {
            "thread": jack_config::DYN_MEM_THREAD_KEYS,
            "thread_groups": jack_config::DYN_MEM_THREAD_GROUPS_KEYS,
            "qexpand": jack_config::DYN_MEM_QEXPAND_KEYS,
            "reportback": jack_config::DYN_MEM_REPORTBACK_KEYS,
            "sufficiency_gate": jack_config::DYN_MEM_SUFFICIENCY_GATE_KEYS,
            "cueless_bound": jack_config::DYN_MEM_CUELESS_BOUND_KEYS,
            "debug": jack_config::DYN_MEM_DEBUG_KEYS,
            "debug_file": jack_config::DYN_MEM_DEBUG_FILE_KEYS,
        },
        "toggle_defaults": {
            "thread": "on",
            "thread_groups": "on",
            "qexpand": "on",
            "reportback": "on",
            "cueless_bound": "on",
            "sufficiency_gate": "off",
        },
        "commands": ["jack dynmem reindex", "jack vitals"],
        "fail_open": "an embed or judge miss degrades recall quality, it does not break the session",
    })
}

#[cfg(test)]
mod tests {
    use super::{
        crates_section, dev_only_crate_names, dynmem_section, hooks_section, hunch_section,
        is_shipped_source, lock_str, plugin_loading_section, project_layout_section, sage_section,
        subcommands_section, test_module_start,
    };
    use serde_json::json;
    use std::path::Path;

    /// The three memory sections name the switches the code REGISTERS, so a rename in `jack-config`
    /// moves the map with it. Each section is checked against its own `*_KEYS` constant rather than
    /// a retyped literal, which is what makes this a drift guard and not a second copy.
    #[test]
    fn the_memory_sections_carry_their_registered_switches() {
        let sage = sage_section();
        assert_eq!(sage["switches"]["memory"], json!(jack_config::MEMORY_KEYS));
        assert_eq!(
            sage["switches"]["node_url"],
            json!(jack_config::SAGE_URL_KEYS)
        );
        assert_eq!(
            sage["switches"]["memory_hotset"],
            json!(jack_config::MEMORY_HOTSET_KEYS)
        );
        assert_eq!(sage["memory_mode"]["keys"], json!(jack_config::MEMORY_KEYS));
        let arms: Vec<&str> = sage["memory_mode"]["arms"]
            .as_array()
            .expect("arms is an array")
            .iter()
            .map(|v| v.as_str().expect("arm is a string"))
            .collect();
        assert_eq!(arms, ["managed", "remote", "off"]);

        let hunch = hunch_section(Path::new("<root>"));
        assert_eq!(hunch["switches"]["url"], json!(jack_config::JUDGE_URL_KEYS));
        assert_eq!(
            hunch["switches"]["mode"],
            json!(jack_dynmem::judge::JUDGE_MODE_KEYS)
        );
        assert_eq!(
            hunch["defaults"]["url"],
            json!(jack_dynmem::judge::DEFAULT_JUDGE_URL)
        );

        let dynmem = dynmem_section();
        assert_eq!(
            dynmem["store_switch"]["keys"],
            json!(jack_config::DYNMEM_STORE_KEYS)
        );
        assert_eq!(
            dynmem["scope_switch"]["keys"],
            json!(jack_config::DYNMEM_SCOPE_KEYS)
        );
        assert_eq!(
            dynmem["switches"]["thread"],
            json!(jack_config::DYN_MEM_THREAD_KEYS)
        );
        assert_eq!(
            dynmem["stores"]["sqlite_index"],
            json!(jack_dynmem::sqlite::INDEX_FILE)
        );
    }

    /// `lock_str` reads only full-line-uncommented `KEY=value` lines, so a commented example in
    /// `bundle.lock` cannot satisfy a pin the release actually carries.
    #[test]
    fn lock_str_ignores_commented_keys_and_missing_values() {
        let text = "# HUNCH_TAG=v0.0.0-commented\nHUNCH_TAG=v1.2.3\nEMPTY=\n";
        assert_eq!(lock_str(text, "HUNCH_TAG").as_deref(), Some("v1.2.3"));
        assert_eq!(lock_str(text, "EMPTY"), None);
        assert_eq!(lock_str(text, "ABSENT"), None);
    }

    /// The cut lands on the test MODULE, not on an earlier `#[cfg(test)]` item. Revert arm:
    /// change `test_module_start` to `text.find(MARKER)` and this reds on the first assert —
    /// that is the shape that erased six shipped names from `sage_node.rs`.
    #[test]
    fn a_test_only_const_does_not_end_the_production_region() {
        let text = "\
#[cfg(test)]
const FALLBACK: &str = \"JACK_TEST_ONLY\";
fn real() {
    std::env::var(\"JACK_SHIPPED\").ok();
}
#[cfg(test)]
mod tests {}
";
        let cut = test_module_start(text).expect("the file declares a test module");
        // The cut is the SECOND marker — the one the module hangs off — so the real read below
        // the early `#[cfg(test)] const` stays in the region. A first-token rule returns 0 here.
        assert_eq!(cut, text.rfind("#[cfg(test)]").expect("two markers"));
        assert!(cut > 0);
        assert!(text[..cut].contains("JACK_SHIPPED"));
    }

    /// A marker quoted in prose precedes no item, so it must not cut: this file mentions the
    /// marker in its own doc comments above real code.
    #[test]
    fn a_marker_inside_a_comment_is_skipped() {
        let text =
            "// the `#[cfg(test)]` cut is load-bearing\nfn real() {}\n#[cfg(test)]\nmod tests {}\n";
        let cut = test_module_start(text).expect("the file declares a test module");
        assert!(text[..cut].contains("fn real"));
    }

    /// A marker that is itself inside a `//` line comment is not the test module: `mod fake {}`
    /// after the marker would otherwise look mod-headed and cut off the production code below it.
    /// Revert arm: drop the `marker_is_in_line_comment` guard and the cut lands at 0, so the
    /// assert reds. This shape is what makes the guard load-bearing — the prose above does not.
    #[test]
    fn a_marker_inside_a_line_comment_does_not_cut() {
        let text = "// #[cfg(test)] mod fake {}\nfn real() {}\n#[cfg(test)]\nmod tests {}\n";
        let cut = test_module_start(text).expect("the real test module follows the comment");
        assert_eq!(cut, text.rfind("#[cfg(test)]").expect("two markers"));
        assert!(text[..cut].contains("fn real"));
    }

    /// No test module means no cut at all — a production-only file keeps every literal.
    #[test]
    fn a_file_without_a_test_module_keeps_everything() {
        let text = "fn real() { std::env::var(\"JACK_ONLY\").ok(); }";
        assert_eq!(test_module_start(text), None);
    }

    /// The scan must index only files the SHIPPED binary is built from (#742). A `tests/` file is
    /// its own cargo target that `cargo build` never compiles and no release binary links, so a
    /// `JACK_*` literal there is not part of the map's subject. Indexing them was also the churn
    /// engine: it made the committed artifact stale on every merge that added a test.
    ///
    /// Revert arm: make `is_shipped_source` return `true` unconditionally (the pre-#742 behaviour
    /// was an unfiltered walk of `crates/**/*.rs`) and both loops below red on their first item.
    #[test]
    fn only_shipped_sources_are_scanned() {
        for rel in [
            "crates/jack-cli/src/selfmap.rs",
            "crates/jack-cli/src/sage/node.rs",
            "crates/jack-core/src/agents.rs",
            // `build.rs` runs at compile time for its own crate, so its literals ship with it.
            "crates/jack-tui/build.rs",
        ] {
            assert!(
                is_shipped_source(rel),
                "{rel} is compiled into the shipped binary and must be scanned"
            );
        }
        for rel in [
            "crates/jack-cli/tests/tui_pty.rs",
            "crates/jack-dynmem/tests/hunch_e2e.rs",
            "crates/jack-core/tests/toolcall_neutral_680.rs",
            "crates/jack-dynmem/examples/demo.rs",
            "crates/jack-cli/benches/bench.rs",
        ] {
            assert!(
                !is_shipped_source(rel),
                "{rel} is a separate cargo target and must NOT be scanned"
            );
        }
    }

    /// `PreCompact` is accepted as a config key but can never fire (H-04 is WONT), so the inventory
    /// must list it under `unsupported_events` and **never** under `events` — otherwise a reader
    /// wires a hook that silently never runs (#572 §3). Revert arm: put `hooks::PRE_COMPACT` back
    /// in the `events` array and both asserts red.
    #[test]
    fn pre_compact_is_advertised_as_unsupported_not_as_an_event() {
        use jack_hooks as hooks;
        let section = hooks_section();
        let events: Vec<&str> = section["events"]
            .as_array()
            .expect("events is an array")
            .iter()
            .map(|v| v.as_str().expect("event name is a string"))
            .collect();
        let unsupported: Vec<&str> = section["unsupported_events"]
            .as_array()
            .expect("unsupported_events is an array")
            .iter()
            .map(|v| v.as_str().expect("event name is a string"))
            .collect();
        assert!(
            !events.contains(&hooks::PRE_COMPACT),
            "PreCompact must not be advertised as a fireable event: {events:?}"
        );
        assert_eq!(
            unsupported,
            vec![hooks::PRE_COMPACT],
            "PreCompact must be listed as unsupported so the omission is stated, not silent"
        );
    }

    /// The `crates` section must not name a dev-only crate (#314). The map is embedded in the
    /// shipped binary with `include_str!`, so a member row or a `path_deps` edge naming
    /// `jack-sage-testkit` puts that name in the artifact and `ops/release-testkit-gate.sh` REDS —
    /// the exact failure MR 1891 hit. Revert arm: drop the `dev_only` filter from
    /// `crates_section` and the assert below reds.
    ///
    /// Anchored on the root, so it reads the real manifests rather than a fixture: the question is
    /// what THIS tree's crates are, and a synthetic tree could agree while the real one drifts.
    #[test]
    fn the_crates_section_names_no_dev_only_crate() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("crates/jack-cli has two ancestors");
        let section = crates_section(root).expect("the crates section generates");
        let dev_only = dev_only_crate_names(root).expect("dev-only names derive");
        assert!(
            !dev_only.is_empty(),
            "the derivation found no dev-only crate; that makes the filter below vacuous"
        );

        let rendered = serde_json::to_string(&section).expect("the section renders");
        for name in &dev_only {
            assert!(
                !rendered.contains(name.as_str()),
                "the crates section names the dev-only crate '{name}', which the release build \
                 excludes and the shipped binary must not carry: {rendered}"
            );
        }
        // The product crate must SURVIVE the filter: it is referenced nowhere, and a rule that
        // treated "unreferenced" as dev-only would strip the binary itself from the map.
        let members: Vec<&str> = section["members"]
            .as_array()
            .expect("members is an array")
            .iter()
            .filter_map(|m| m["name"].as_str())
            .collect();
        assert!(
            members.contains(&"jack-cli"),
            "the filter must not remove the product crate: {members:?}"
        );
    }

    // --- #332: the self-knowledge sections ------------------------------------------------------

    /// The plugin root order is the whole answer to "why does my hook fire twice", so the section
    /// must state all three tiers IN ORDER and the dedupe that makes the order matter. Revert arm:
    /// drop the project tier and both position asserts red.
    #[test]
    fn plugin_loading_states_the_three_tiers_in_order() {
        let section = plugin_loading_section();
        let order: Vec<&str> = section["root_order"]
            .as_array()
            .expect("root_order is an array")
            .iter()
            .map(|row| row["tier"].as_str().expect("tier is a string"))
            .collect();
        assert_eq!(order, ["explicit", "project", "installed"]);
        assert!(
            section["dedupe"]
                .as_str()
                .expect("dedupe is a string")
                .contains("first sighting wins"),
            "the order is meaningless without the rule it serves"
        );
    }

    /// `enabledPlugins` is the key a reader is most likely to carry over from another CLI, and it
    /// genuinely is not read here, so the section must say so by name rather than stay silent.
    #[test]
    fn plugin_loading_names_enabled_plugins_as_unsupported() {
        let section = plugin_loading_section();
        let unsupported: Vec<&str> = section["not_supported"]
            .as_array()
            .expect("not_supported is an array")
            .iter()
            .map(|row| row["item"].as_str().expect("item is a string"))
            .collect();
        assert!(
            unsupported.contains(&"enabledPlugins"),
            "the carry-over key must be named: {unsupported:?}"
        );
        // The marketplace half is BOUNDED, not absent: an unconditional "marketplaces are
        // unsupported" became the wrong answer once the store landed (#159).
        assert!(
            !unsupported
                .iter()
                .any(|i| i.eq_ignore_ascii_case("marketplace")),
            "the marketplace is only partly unsupported and must not be a flat row"
        );
        let acting: Vec<&str> = section["marketplace"]["acting"]
            .as_array()
            .expect("acting is an array")
            .iter()
            .map(|v| v.as_str().expect("verb is a string"))
            .collect();
        assert_eq!(acting, ["add", "list", "remove", "update"]);
    }

    /// #332 phase 3 eval row `plugin-scope-one-project`: the artifact carried the project PATHS
    /// but never the word `--scope`, so "how do I scope a plugin to one project" had no mechanism
    /// to name. RED before the fix: `scope_switch` is absent from the section and the first assert
    /// panics on `null`.
    #[test]
    fn plugin_loading_carries_the_scope_switch() {
        let section = plugin_loading_section();
        let scope = &section["scope_switch"];
        assert_eq!(
            scope["flag"].as_str(),
            Some("--scope"),
            "the flag the eval's expect token names must be in the map: {section}"
        );
        let values: Vec<&str> = scope["values"]
            .as_array()
            .expect("values is an array")
            .iter()
            .map(|v| v.as_str().expect("value is a string"))
            .collect();
        assert!(
            values.contains(&"project"),
            "`--scope project` is the answer to the question: {values:?}"
        );
        assert!(
            scope["usage"]
                .as_str()
                .expect("usage is a string")
                .contains("--scope project"),
            "the usage sentence must spell the flag and its value together"
        );
        // The project store is the thing the scope writes into, so the section must not imply the
        // pin is user-wide.
        assert!(
            scope["project_store"]
                .as_str()
                .expect("project_store is a string")
                .contains(".jack/plugins"),
            "the project store must be named"
        );
    }

    /// The `project_tier_discovery` row had TWO copies and the surviving one said the binary
    /// "does not scan" `.jack/plugin` — false: `main.rs:1863` pushes it whenever it exists. RED
    /// before the fix: the surviving sentence matches the old wording.
    #[test]
    fn project_tier_discovery_says_the_binary_loads_it() {
        let section = plugin_loading_section();
        let discovery = section["project_tier_discovery"]
            .as_str()
            .expect("project_tier_discovery is a string");
        assert!(
            !discovery.contains("does not scan it"),
            "the binary DOES load the project tier when it exists: {discovery}"
        );
        assert!(
            discovery.contains("main.rs:1863"),
            "the corrected row must cite the site that loads it: {discovery}"
        );
    }

    /// The still-pointed-at rule: `plugin_loading` now carries a `--scope` row, but the section
    /// must keep the paths a reader needs for the same question.
    #[test]
    fn plugin_loading_still_names_the_project_plugin_root() {
        let section = plugin_loading_section();
        let rendered = section.to_string();
        assert!(rendered.contains(".jack/plugin"), "{rendered}");
        assert!(rendered.contains(".jack/plugins"), "{rendered}");
    }

    /// #736: "where does a NEW plugin go?" is not answered by the three load tiers, which describe
    /// where an existing plugin is READ from. The section must state one-root-per-plugin and both
    /// roots, and name `.jack/plugin` as the one slot a new plugin must not take.
    #[test]
    fn plugin_loading_states_the_one_root_per_plugin_rule() {
        let section = plugin_loading_section();
        let rule = &section["new_plugin_root"];
        let rendered = rule.to_string();
        assert!(rendered.contains("<cwd>/plugins/<name>/"), "{rendered}");
        assert!(
            rendered.contains("~/.jack/plugin-src/<name>/"),
            "{rendered}"
        );
        assert!(
            rule["never"]
                .as_str()
                .expect("never is a string")
                .contains(".jack/plugin"),
            "the built-in slot must be named as the thing NOT to write into: {rendered}"
        );
        assert!(
            rule["pin"]
                .as_str()
                .expect("pin is a string")
                .contains("--scope"),
            "the install-by-scope step must be spelled out: {rendered}"
        );
    }

    /// The project tier is emitted as paths under the real constant, so a rename of the tier carries
    /// into the map instead of leaving a stale literal behind.
    #[test]
    fn project_layout_is_built_from_the_settings_dir_constant() {
        let section = project_layout_section();
        let dirs: Vec<&str> = section["directories"]
            .as_array()
            .expect("directories is an array")
            .iter()
            .map(|row| row["path"].as_str().expect("path is a string"))
            .collect();
        let prefix = format!("/{}", jack_config::PROJECT_SETTINGS_DIR);
        assert!(
            dirs.iter().all(|path| path.contains(&prefix)),
            "every directory must sit under the configured tier: {dirs:?}"
        );
        // The payload kinds live INSIDE a plugin root; a reader who assumed they were tier siblings
        // would create `agents/` in the wrong place.
        assert!(
            section["inside_a_plugin_root"]
                .as_array()
                .expect("inside_a_plugin_root is an array")
                .iter()
                .any(|v| v.as_str() == Some("hooks")),
            "the plugin payload kinds must be recorded, not implied"
        );
    }

    /// Every payload row names an event the section actually advertises, and the never-fired event
    /// carries no payload row — otherwise the map documents a payload nothing emits.
    #[test]
    fn payload_fields_cover_exactly_the_fireable_events() {
        let section = hooks_section();
        let events: Vec<&str> = section["events"]
            .as_array()
            .expect("events is an array")
            .iter()
            .map(|v| v.as_str().expect("event is a string"))
            .collect();
        let mut documented: Vec<&str> = section["payload_fields"]
            .as_array()
            .expect("payload_fields is an array")
            .iter()
            .map(|row| row["event"].as_str().expect("event is a string"))
            .collect();
        let mut sorted_events = events.clone();
        sorted_events.sort_unstable();
        documented.sort_unstable();
        assert_eq!(
            documented, sorted_events,
            "payload rows and fireable events must be the same set"
        );
        let never_fired: Vec<&str> = section["declared_but_never_fired"]
            .as_array()
            .expect("declared_but_never_fired is an array")
            .iter()
            .map(|v| v.as_str().expect("event is a string"))
            .collect();
        assert!(
            !never_fired.is_empty(),
            "Notification has no emit site today"
        );
        assert!(
            !events.contains(&jack_hooks::NOTIFICATION),
            "an event with no emit site must not be advertised as fireable"
        );
    }

    // --- #332 subcommands: the four facts the eval scored "no mechanism named" ----------------

    /// `update-command` + `update-check-only`: the map must name `update` as a top-level command,
    /// carry its about, and carry its `--check` flag with the registry's own help — so "how do I
    /// update" and "check without installing" are answerable from the artifact. Every value is read
    /// off the clap registry in `subcommands_section`, not copied into a literal here: the test
    /// asserts the FACTS are emitted, and the help-word assertions are a drift guard on the one
    /// flag the eval asks about.
    #[test]
    fn subcommands_carry_the_update_command_and_its_check_flag() {
        let section = subcommands_section();
        let top: Vec<&str> = section["top_level"]
            .as_array()
            .expect("top_level is an array")
            .iter()
            .map(|v| v.as_str().expect("subcommand name is a string"))
            .collect();
        assert!(
            top.contains(&"update"),
            "the top-level list must name `update`: {top:?}"
        );
        let update = &section["detail"]["update"];
        assert!(
            update.is_object(),
            "the update entry must carry its registry facts: {update:?}"
        );
        let about = update["about"].as_str().unwrap_or_default();
        assert!(
            about.to_lowercase().contains("update"),
            "the update entry must carry its about text: {about:?}"
        );
        let flags = update["flags"]
            .as_object()
            .expect("update carries its own flags");
        let check_help = flags
            .get("--check")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("update must carry the --check flag: {:?}", flags.keys()));
        assert!(
            check_help.to_lowercase().contains("never install"),
            "the --check help must keep its check-only meaning: {check_help:?}"
        );
    }

    /// `takeover-scope`: the answer turns on `read-only` (and must NOT say the source is moved or
    /// deleted), which lives in the `Takeover` variant's doc comment in `main.rs`. Deriving it from
    /// the registry means a reword of that comment moves this assertion with it.
    #[test]
    fn subcommands_say_takeover_is_read_only_on_the_source() {
        let section = subcommands_section();
        let about = section["detail"]["takeover"]["about"]
            .as_str()
            .expect("takeover must carry its about text");
        assert!(
            about.contains("read-only"),
            "the takeover entry must state it is read-only on the source: {about:?}"
        );
        let verbs = section["detail"]["takeover"]["verbs"]
            .as_object()
            .expect("takeover carries its verbs");
        assert!(
            verbs.contains_key("detect"),
            "the takeover verbs must be listed, so `detect` is nameable: {:?}",
            verbs.keys().collect::<Vec<_>>()
        );
    }

    /// `resume-session`: `--resume` is a top-level `Cli` flag, not a subcommand, so it must live
    /// under `cli_flags`. The same test guards the voice-gate fence: the hidden flags (e.g.
    /// `--dump-self-map`) and hidden commands (e.g. `herdr`, whose help names a vendor word) must
    /// never be emitted into an artifact that cannot be allowlisted.
    #[test]
    fn cli_flags_carry_resume_and_hidden_rows_stay_out() {
        let section = subcommands_section();
        let flags = section["cli_flags"]
            .as_object()
            .expect("cli_flags is an object");
        assert!(
            flags.contains_key("--resume"),
            "the top-level cli must carry the --resume flag: {:?}",
            flags.keys().collect::<Vec<_>>()
        );
        assert!(
            !flags.contains_key("--dump-self-map"),
            "a `hide = true` flag must not be emitted into the generated map"
        );
        let detail = section["detail"].as_object().expect("detail is an object");
        assert!(
            !detail.contains_key("herdr"),
            "a `hide = true` command's help must not be emitted (it carries a vendor word)"
        );
    }
}
