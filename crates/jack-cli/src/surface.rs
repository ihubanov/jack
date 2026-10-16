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
#[must_use]
pub fn advertised_tool_definitions(set: &jack_tools::ToolSet) -> Vec<ToolDefinition> {
    let mut tools = builtin_definitions(set);
    // `SendMessage` is not a jack-tools built-in; it is the teammate/peer tool (#104) and is
    // advertised so the model can address a peer with `to: "uds:<path>"`.
    tools.push(send_message_tool_definition());
    // The `Agent` tool (#181): the subagent launcher. Advertised so the model can actually call
    // `run_in_background`; without it the free-lead jewel was unreachable from the binary (the
    // #140 shape). Its runner is wired to a real dispatcher in `turn::prepare`.
    tools.push(agent_tool_definition());
    tools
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
pub fn advertised_tool_definitions_interactive(set: &jack_tools::ToolSet) -> Vec<ToolDefinition> {
    let mut tools = builtin_definitions(set);
    // The `Agent` tool (#181): advertised so the model can call `run_in_background`, with its
    // runner wired to the real dispatcher in `interactive`.
    tools.push(agent_tool_definition());
    tools
}
