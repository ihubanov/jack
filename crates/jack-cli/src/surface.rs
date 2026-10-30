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
//! Both launch paths build their list here so the builtin-collection loop exists **once**: the
//! `-p`/`--dump-tools` surface is `advertised_tool_definitions` (set + `SendMessage` + `Agent`),
//! and the `interactive` surface is `advertised_tool_definitions_interactive` (set + `Agent` only —
//! it wires no `SendMessage` runner, and advertising a tool with no runner is the #140 shape).

use jack_core::{agent_tool_definition, send_message_tool_definition};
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
/// `jack_tools::default_set()` (as registered/disallowed by the caller) plus the two cli-level
/// launcher tools that are **not** jack-tools built-ins: `SendMessage` (#104, the peer/teammate
/// tool) and `Agent` (#181, the sub-agent launcher). `--dump-tools` reports this list and the `-p`
/// turn advertises this list, so the surface the report describes and the surface the model is
/// given cannot drift apart (before, the dump path omitted both launchers: 13 vs 15).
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

/// The definitions the `interactive` path advertises: the set + `Agent`, and **no** `SendMessage`.
///
/// Interactive shares one `Agent` across turns but wires no `SendMessage` runner, so it must not
/// advertise that tool (the #140 shape). Sharing the builtin loop keeps the two surfaces from
/// drifting in everything *except* the one launcher delayed by the wired runners.
///
/// `#[cfg(feature = "tui")]`: its only caller is the `tui`-gated `interactive` module, so in the
/// default build the fn would be dead code (and clippy runs `-D warnings`). Gating it to its
/// consumer keeps the default build clean without `allow(dead_code)`.
#[cfg(feature = "tui")]
#[must_use]
pub fn advertised_tool_definitions_interactive(
    set: &jack_tools::ToolSet,
    removed: &std::collections::BTreeSet<String>,
) -> Vec<ToolDefinition> {
    let mut tools = builtin_definitions(set);
    // The `Agent` tool (#181): advertised so the model can call `run_in_background`, with its
    // runner wired to the real dispatcher in `interactive`. `removed` drops it under
    // `--disallowed-tools Agent` — the same removal the `-p` surface applies (#348).
    if !removed.contains("Agent") {
        tools.push(agent_tool_definition());
    }
    // #399: same targeted stop as the `-p` surface — the interactive lead shares one `Agent` and
    // one task registry, so it needs the same one-worker handle.
    if !removed.contains("StopWorker") {
        tools.push(jack_core::stop_worker_tool_definition());
    }
    tools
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

    /// The interactive surface advertises only `Agent`, so only `Agent` is removable there.
    #[cfg(feature = "tui")]
    #[test]
    fn the_interactive_surface_removal_takes_only_agent() {
        let set = jack_tools::default_set();
        let before = advertised_tool_definitions_interactive(&set, &BTreeSet::new());
        assert!(names(&before).contains("Agent"));
        let removed: BTreeSet<String> = ["Agent".to_string()].into_iter().collect();
        let after = names(&advertised_tool_definitions_interactive(&set, &removed));
        let expected: BTreeSet<String> = names(&before).difference(&removed).cloned().collect();
        assert_eq!(after, expected);
        assert_eq!(before.len() - 1, after.len());
    }
}
