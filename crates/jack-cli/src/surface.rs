//! The **advertised tool surface** (#216): the one list of tool definitions the model is given.
//!
//! `--dump-tools` and the live `-p` turn both report the SAME list built here, so the surface the
//! report describes and the surface the model is handed cannot drift apart. Before, `dump_tools`
//! (`dump.rs`) derived its list from `jack_tools::default_set()` alone and silently omitted the two
//! cli-level launcher tools that are **not** jack-tools built-ins — `SendMessage` (#104, the
//! peer/teammate tool) and `Agent` (#181, the sub-agent launcher) — so `--dump-tools` printed **13**
//! names while the model on a real turn saw **15**.
//!
//! This module is deliberately **ungated** (#216): `--dump-tools` is a default-build surface, so the
//! builder it calls must resolve without the `live-transport` feature. The builder's inputs are all
//! ungated — `jack_tools::ToolSet`, `jack_core::{send_message_tool_definition, agent_tool_definition}`
//! (both re-exported from `jack-core`'s root), and `jack_provider::ToolDefinition`.
//!
//! There is ONE builder for every launch path: the `-p` turn, `--dump-tools`, and the interactive
//! session all advertise `advertised_tool_definitions`. The interactive path used to be a
//! separate builder that omitted `SendMessage` because it wired no runner for it (#216); #341
//! wired the runner, so a second list would be an identical copy that can only drift.

use jack_core::{
    agent_tool_definition, send_message_tool_definition, team_create_tool_definition,
    team_delete_tool_definition,
};
use jack_provider::ToolDefinition;

/// The jack-tools built-ins, as `ToolDefinition`s — the shared core of every advertised surface.
///
/// `set.names()` yields exactly the tools the caller left on the set, in registration order.
fn builtin_definitions(set: &jack_tools::ToolSet) -> Vec<ToolDefinition> {
    set.names()
        .filter_map(|name| set.get(name))
        .map(|tool| ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.schema(),
        })
        .collect()
}

/// The tool definitions **advertised to the model**, built in ONE place (#216).
///
/// `jack_tools::default_set()` (as registered/disallowed by the caller) plus the cli-level
/// launcher tools that are **not** jack-tools built-ins: `SendMessage` (#104, the peer/teammate
/// tool), `Agent` (#181, the sub-agent launcher) and `StopWorker` (#399, the targeted stop).
/// `--dump-tools` reports this list and both live launch paths advertise it, so the surface the
/// report describes and the surface the model is given cannot drift apart (before, the dump path
/// omitted the launchers: 13 vs 15).
/// `removed` is `--disallowed-tools`' removal set ([`crate::toolsel::DeniedTools::removed`]): the
/// two launchers live OUTSIDE the `ToolSet`, so `ToolSet::disallow` could never drop them, and
/// without this filter `--disallowed-tools Agent` left the tool both advertised and callable
/// (#348). The caller applies the same set to the builtins (through `disallow`) and to every
/// other advertised list (MCP), so one removal decision reaches the whole surface.
#[must_use]
pub fn advertised_tool_definitions(
    set: &jack_tools::ToolSet,
    removed: &std::collections::BTreeSet<String>,
) -> Vec<ToolDefinition> {
    let mut tools = builtin_definitions(set);
    // `SendMessage` is not a jack-tools built-in; it is the teammate/peer tool (#104) and is
    // advertised so the model can address a peer with `to: "uds:<path>"`.
    if !removed.contains("SendMessage") {
        tools.push(send_message_tool_definition());
    }
    // The `Agent` tool (#181): the subagent launcher. Advertised so the model can actually call
    // `run_in_background`; without it the free-lead jewel was unreachable from the binary (the
    // #140 shape). Its runner is wired to a real dispatcher in `turn::prepare`.
    if !removed.contains("Agent") {
        tools.push(agent_tool_definition());
    }
    // #399: the lead must be able to stop ONE worker by name while others keep running, so the
    // targeted stop is advertised beside the launcher it manages.
    if !removed.contains("StopWorker") {
        tools.push(jack_core::stop_worker_tool_definition());
    }
    // #431: the team lifecycle, advertised beside `SendMessage` and `Agent` because it is the same
    // mechanism — `TeamCreate` writes the `teams/<name>/` directory `SendMessage` mails and the
    // `Agent {team_name}` joins, and `TeamDelete` removes it. Without the pair a team could be
    // addressed but never created, and the capture shows both tools on the observed surface.
    if !removed.contains(jack_core::TEAM_CREATE_TOOL_NAME) {
        tools.push(team_create_tool_definition());
    }
    if !removed.contains(jack_core::TEAM_DELETE_TOOL_NAME) {
        tools.push(team_delete_tool_definition());
    }
    // #431: a lane also needs to READ a background task's output and to STOP it by id. Both are
    // task-registry tools beside the launcher they manage, advertised on every surface that runs
    // the launcher's registry.
    if !removed.contains("TaskOutput") {
        tools.push(jack_core::task_output_tool_definition());
    }
    if !removed.contains("TaskStop") {
        tools.push(jack_core::task_stop_tool_definition());
    }
    tools
}

/// Drop the launch-removed names from a bridged-tool list BEFORE it joins the deferred pool.
///
/// The pool is what `find_tools` loads from, so an unfiltered entry would let the model load a
/// tool `--disallowed-tools` dropped from the request (#348). One definition, so the `-p` and
/// interactive launches cannot filter differently.
///
/// Gated with its two callers (`turn`, `interactive`): in the default build neither is compiled,
/// and clippy runs `-D warnings`, so an ungated copy would be dead code.
#[cfg(feature = "live-transport")]
pub(crate) fn without_removed(
    defs: &mut Vec<ToolDefinition>,
    removed: &std::collections::BTreeSet<String>,
) {
    defs.retain(|def| !removed.contains(&def.name));
}

/// Append `defs` to `tools`, skipping any name `tools` already carries.
///
/// Both launch paths assemble the catalogue twice: once before arming the deferred selector (so the
/// pooled names are handed to it), then again from the live `ToolSet` after arming — and that
/// second list already contains everything registered, **including the MCP resource tools**. The
/// bridged `mcp_defs` and `builtin_defs` are re-appended onto it, so a name present in both the set
/// and one of those vectors would otherwise reach the model twice under one name. A tool advertised
/// twice in one request is a request a provider can refuse outright, so the re-append defers to what
/// the set already emitted rather than duplicating it.
///
/// This only drops the SECOND copy. The names stay in `mcp_defs`, which is what the selector was
/// armed over, so a pooled tool remains loadable by `find_tools` — the reachability half is the
/// first assembly, not this one.
#[cfg(feature = "live-transport")]
pub(crate) fn extend_absent(tools: &mut Vec<ToolDefinition>, defs: Vec<ToolDefinition>) {
    let present: std::collections::BTreeSet<String> =
        tools.iter().map(|def| def.name.clone()).collect();
    tools.extend(defs.into_iter().filter(|def| !present.contains(&def.name)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn names(defs: &[ToolDefinition]) -> BTreeSet<String> {
        defs.iter().map(|def| def.name.clone()).collect()
    }

    /// #348 acceptance, set-equality shape: the removal takes EXACTLY the names it names —
    /// `before minus named == after` over the same list. An over-eager filter that dropped
    /// everything, or one that dropped one launcher twice, fails this even though both make the
    /// removed name "absent".
    #[test]
    fn the_removal_drops_exactly_the_named_launchers() {
        let set = jack_tools::default_set();
        let before = advertised_tool_definitions(&set, &BTreeSet::new());
        let removed: BTreeSet<String> = ["Agent", "SendMessage"]
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        // The precondition that makes the difference non-empty: both launchers are advertised
        // when nothing is removed.
        assert!(
            names(&before).is_superset(&removed),
            "both launchers must be advertised before the removal: {:?}",
            names(&before)
        );
        let after = advertised_tool_definitions(&set, &removed);
        let expected: BTreeSet<String> = names(&before).difference(&removed).cloned().collect();
        assert_eq!(names(&after), expected);
        assert_eq!(before.len() - after.len(), 2);
    }

    /// A single-name removal leaves the other launcher in place — the filter is per name, not a
    /// "drop both launchers" switch.
    #[test]
    fn removing_one_launcher_keeps_the_other() {
        let set = jack_tools::default_set();
        let removed: BTreeSet<String> = ["Agent".to_string()].into_iter().collect();
        let after = names(&advertised_tool_definitions(&set, &removed));
        assert!(!after.contains("Agent"));
        assert!(after.contains("SendMessage"));
    }
    /// The deferred pool is what `find_tools` loads from, so the removal must reach it too —
    /// otherwise a removed MCP tool stays loadable and the flag is only cosmetic (#348).
    #[cfg(feature = "live-transport")]
    #[test]
    fn the_pool_filter_drops_exactly_the_removed_bridged_tools() {
        let def = |name: &str| ToolDefinition {
            name: name.to_string(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        let mut defs = vec![def("mcp__squire__click"), def("mcp__other__x")];
        let removed: BTreeSet<String> = ["mcp__squire__click".to_string()].into_iter().collect();
        without_removed(&mut defs, &removed);
        let left: Vec<&str> = defs.iter().map(|def| def.name.as_str()).collect();
        assert_eq!(left, ["mcp__other__x"], "only the removed tool is dropped");
    }

    /// #431: both task-registry tools are advertised on the `-p` surface, and each can be removed
    /// by name without disturbing the launcher or the label-based stop beside it.
    #[test]
    fn the_task_tools_are_advertised_and_individually_removable() {
        let set = jack_tools::default_set();
        let before = names(&advertised_tool_definitions(&set, &BTreeSet::new()));
        assert!(before.contains("TaskOutput"), "TaskOutput is advertised");
        assert!(before.contains("TaskStop"), "TaskStop is advertised");

        let removed: BTreeSet<String> = ["TaskOutput"].iter().map(|n| (*n).to_string()).collect();
        let after = names(&advertised_tool_definitions(&set, &removed));
        assert!(!after.contains("TaskOutput"));
        assert!(after.contains("TaskStop"));
        assert!(after.contains("StopWorker"), "the label-based stop stays");
    }

    /// #341: the interactive lead advertises `SendMessage` like the `-p` turn does — there is one
    /// builder now, so the messaging tool cannot be missing from one launch path and present on
    /// the other. The `--disallowed-tools SendMessage` removal reaches it too (#348).
    #[test]
    fn the_surface_advertises_send_message_on_both_launch_paths() {
        let set = jack_tools::default_set();
        let before = names(&advertised_tool_definitions(&set, &BTreeSet::new()));
        assert!(
            before.contains("SendMessage"),
            "the one advertised surface carries the messaging tool: {before:?}"
        );
        let removed: BTreeSet<String> = ["SendMessage".to_string()].into_iter().collect();
        let after = names(&advertised_tool_definitions(&set, &removed));
        assert_eq!(
            after,
            before
                .difference(&removed)
                .cloned()
                .collect::<BTreeSet<String>>(),
            "removal takes exactly the named launcher"
        );
    }
}
