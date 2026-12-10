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
    // #534: `SendMessage`'s captured description tells the model to use `ListPeers` to discover
    // `uds:` targets. The discovery capability existed (`jack_peer::registry`) but no tool
    // exposed it, so the advertised text named a tool the model could not call. Advertised beside
    // the messaging tool it belongs to; its runner is wired by both live launch paths.
    if !removed.contains(jack_core::LIST_PEERS_TOOL_NAME) {
        tools.push(jack_core::list_peers_tool_definition());
    }
    // #545 layer 3: the resolver. Layer 2 puts a recall id in every shed stub, so the tool that
    // redeems that id must be on the surface — a stub citing an uncallable tool is decoration, which
    // is exactly what the old "session transcript" wording was. Advertised unconditionally rather
    // than only after the first shed: the surface is assembled before the turn runs, so a tool that
    // appeared mid-session would be a capability advertised after it was needed. It is cheap — one
    // string schema — and its dispatch is answered in core.
    if !removed.contains(jack_core::dynmem::RECALL_SHED_TOOL_NAME) {
        tools.push(jack_core::dynmem::recall_shed_tool_definition());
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
    // #680 step 2: the description cap, applied at the ONE builder every launch path shares so a
    // capped surface is what `--dump-tools` reports and what the model is handed. OFF unless
    // `JACK_TOOL_DESC_CAP` names a positive budget, and off is byte-identical (`None` returns the
    // list untouched). The measured reason: 73–77% of the 19.5k-token tool block is description
    // prose, headed by `Agent` at 4,329 tokens of prose against a 466-token schema.
    cap_descriptions(tools, jack_config::tool_desc_cap_from_env())
}

/// The marker a capped description carries, so a model can tell a shortened text from a whole one
/// and so [`cap_description`] can recognise its own output.
const TRUNCATION_MARKER: &str = "[description truncated at ";

/// Cut one tool description to at most `cap` bytes of text (#680 step 2), keeping the opening.
///
/// The opening is where a description carries what the tool does, its argument guidance and any
/// load-bearing warning; the tail is elaboration the model can re-derive. The cut prefers a
/// sentence boundary at or after half the budget, so what survives does not stop mid-clause, and a
/// short marker records that the text was shortened — a model that cannot see the truncation would
/// read a clipped warning as the whole warning.
///
/// `cap` counts **bytes** of UTF-8: it is a character budget in the practical sense and never
/// splits a code point. A description already inside the budget is returned **unchanged**, which is
/// what makes the switch's off arm byte-identical.
#[must_use]
pub fn cap_description(description: &str, cap: usize) -> String {
    // Idempotent: a description that already carries the marker has been capped once, and cutting
    // it again would stack a second marker on the first. The cap must be safe to apply at every
    // seam that advertises a surface (the shared builder and a launch's post-MCP re-append) without
    // the order deciding the text.
    if description.contains(TRUNCATION_MARKER) {
        return description.to_string();
    }
    let trimmed = description.trim_end();
    if trimmed.len() <= cap {
        return description.to_string();
    }
    // The largest char boundary at or below the budget.
    let mut end = cap;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let head = &trimmed[..end];
    // Prefer a sentence end in the tail half, so the kept text is a whole thought.
    let sentence_end = [". ", "! ", "? ", ".\n", "\n"]
        .iter()
        .filter_map(|sep| head.rfind(*sep).map(|i| i + sep.trim_end().len()))
        .max();
    let keep = match sentence_end {
        Some(i) if i >= cap / 2 => &head[..i],
        _ => head,
    };
    format!(
        "{}\n\n{}{} bytes this session (#680 JACK_TOOL_DESC_CAP); the full text is in the \
         tool's module]",
        keep.trim_end(),
        TRUNCATION_MARKER,
        cap
    )
}

/// Apply [`cap_description`] to every definition. `None` returns `tools` untouched.
#[must_use]
pub fn cap_descriptions(mut tools: Vec<ToolDefinition>, cap: Option<usize>) -> Vec<ToolDefinition> {
    if let Some(cap) = cap {
        for def in &mut tools {
            def.description = cap_description(&def.description, cap);
        }
    }
    tools
}

/// The tools this launch must not advertise because their **backend is absent** (#680).
///
/// Gated with its two callers (`turn`, `interactive`): the default build compiles neither module,
/// and clippy runs `-D warnings`, so an ungated copy would be dead code there. `test` is included so
/// this module's own tests exercise the decision in every build that has tests.
///
/// The stop-gate corpus (`661-35-A`) found the defect class: a tool stayed in the model's tool list
/// while the thing that answers it was not there, so every call failed with the same error. Two
/// shapes are covered, and both are decided at session start, from state the session already has:
///
/// - `WebSearch` — its browser backend is either a configured `JACK_SQUIRE_ENDPOINT` or an `npx` on
///   `PATH`; with neither, every search fails "no `npx` was found".
/// - the SAGE tools that need the **node** — with no reachable node each one answers with the same
///   "node unavailable" refusal.
///
/// `sage_backlog` and `sage_task` are deliberately NOT here: they are served by Jack's LOCAL task
/// store, so they are honest without a node (#436), and `remember_fact` stages locally and commits at
/// turn end (#303). Withholding them would withdraw tools that work — the mirror of the defect.
///
/// The inputs are arguments, not read from the process, so this is a pure function a test can pin
/// from both sides (absent ⇒ withheld, present ⇒ unchanged) without inheriting the runner's `PATH`
/// or its node. Returns the withheld names **with the reason**, so the launch can say why rather
/// than leave the model to notice a tool is gone.
/// The three tools whose only backend is a reachable SAGE **node** (#885).
///
/// One definition, shared by the withholding and the re-offer that lifts it, so the two can never
/// disagree about which names are node-backed.
// Gated with its users: only the interactive launch (which implies `live-transport`) re-offers,
// so in the plain build this would be dead code and clippy runs `-D warnings`. `any(test)` keeps
// the module's own tests compiling in a default build.
#[cfg(any(feature = "live-transport", test))]
pub const NODE_BACKED_TOOLS: [&str; 3] = ["sage_recall", "sage_reflect", "sage_turn"];

#[cfg(any(feature = "live-transport", test))]
pub fn unavailable_backends(node_live: bool, websearch_backend: bool) -> Vec<(String, String)> {
    let mut withheld: Vec<(String, String)> = Vec::new();
    if !websearch_backend {
        withheld.push((
            "WebSearch".to_string(),
            "no browser backend: no npx on PATH and JACK_SQUIRE_ENDPOINT is unset".to_string(),
        ));
    }
    if !node_live {
        for name in NODE_BACKED_TOOLS {
            withheld.push((
                name.to_string(),
                "no SAGE node is reachable, so this call could only fail".to_string(),
            ));
        }
    }
    withheld
}

/// Apply [`unavailable_backends`] to `set`, returning what was withdrawn.
///
/// Removal goes through [`jack_tools::ToolSet::disallow`] — the same primitive `--disallowed-tools`
/// uses (#348) — so a withheld tool is genuinely **unavailable** rather than denied at call time:
/// the model never sees it in the list, and the deferred pool cannot re-register it.
#[cfg(any(feature = "live-transport", test))]
pub fn withhold_unavailable_backends(
    set: &mut jack_tools::ToolSet,
    node_live: bool,
    websearch_backend: bool,
) -> Vec<(String, String)> {
    let withheld = unavailable_backends(node_live, websearch_backend);
    let names: std::collections::BTreeSet<String> =
        withheld.iter().map(|(name, _)| name.clone()).collect();
    set.disallow(&names);
    withheld
}

/// **#885** — hand back the node-backed tools the launch withheld, now that a node answers.
///
/// The withholding above is decided at session start and nothing used to lift it, so a launch that
/// began before the node answered hid `sage_recall`/`sage_reflect`/`sage_turn` for the WHOLE
/// session, even after recall started working. `withheld` is the session's one record of what it
/// took away: only names in it are readmitted, so a tool `--disallowed-tools` removed stays removed
/// and a locally-served tool that was never withheld is not touched. Returns the names readmitted.
///
/// The caller passes `node_live` rather than probing here, because the probe is expensive and
/// belongs to whoever owns the transport.
// Gated with its one caller (`interactive`, under `live-transport`), with `any(test)` so this
// module's tests still exercise the decision in a default build.
#[cfg(any(feature = "live-transport", test))]
pub fn reoffer_node_backed_tools(
    set: &mut jack_tools::ToolSet,
    withheld: &std::collections::BTreeSet<String>,
    node_live: bool,
    surface: &crate::sage::SageSurface,
) -> Vec<String> {
    if !node_live {
        return Vec::new();
    }
    let readmitted: Vec<String> = NODE_BACKED_TOOLS
        .iter()
        .filter(|name| withheld.contains(**name))
        .map(|name| (*name).to_string())
        .collect();
    // Per name, not `sage::register_with`: that adds all six SAGE tools, which would resurrect a
    // name the launch removed (#348) or one that was never withheld.
    for name in &readmitted {
        crate::sage::register_node_tool(set, surface.clone(), name);
    }
    readmitted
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
    // #680 step 2: the bridge-appended tools (MCP, the built-in squire roster) reach the request
    // through THIS seam rather than the shared builder, so the description cap is applied here too
    // — otherwise "every advertised description is capped" would hold only for the built-ins, and
    // an MCP server's own prose would ride every request untouched. Idempotent, so a definition
    // already capped by the builder is returned unchanged.
    let defs = cap_descriptions(defs, jack_config::tool_desc_cap_from_env());
    tools.extend(defs.into_iter().filter(|def| !present.contains(&def.name)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn names(defs: &[ToolDefinition]) -> BTreeSet<String> {
        defs.iter().map(|def| def.name.clone()).collect()
    }

    /// #680 acceptance, absent side: with **no** backend, the tool is not advertised.
    ///
    /// The stop-gate defect was a tool offered while nothing could answer it, so every call failed
    /// the same way. Pinned from the pure decision AND from its effect on a real `ToolSet`, because a
    /// decision that nothing applies is exactly the "capability exists, nothing calls it" shape this
    /// tree keeps finding.
    #[test]
    fn an_absent_backend_withholds_the_tool_it_served() {
        let mut set = jack_tools::default_set();
        assert!(
            set.get("WebSearch").is_some(),
            "precondition: WebSearch is registered before the withholding"
        );

        let withheld = withhold_unavailable_backends(&mut set, false, false);

        assert!(
            set.get("WebSearch").is_none(),
            "WebSearch has no browser backend, so it must not be advertised"
        );
        let names: Vec<&str> = withheld.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"WebSearch"), "{names:?}");
        for node_tool in ["sage_recall", "sage_reflect", "sage_turn"] {
            assert!(
                names.contains(&node_tool),
                "{node_tool} needs the node: {names:?}"
            );
        }
        // Every withholding carries the reason the launch logs, never a bare name.
        assert!(withheld.iter().all(|(_, reason)| !reason.trim().is_empty()));
    }

    /// #680 acceptance, present side: with the backend present the surface is **unchanged** — the
    /// withholding must be a lock on an absent backend, not a quiet removal of the tools.
    #[test]
    fn a_present_backend_leaves_the_surface_unchanged() {
        let mut set = jack_tools::default_set();
        let before: Vec<String> = set.names().map(str::to_string).collect();

        let withheld = withhold_unavailable_backends(&mut set, true, true);

        assert!(withheld.is_empty(), "nothing is withheld: {withheld:?}");
        let after: Vec<String> = set.names().map(str::to_string).collect();
        assert_eq!(before, after, "a present backend must advertise as before");
    }

    /// The #436 line, which the withholding must not cross: `sage_backlog`/`sage_task` are served by
    /// Jack's LOCAL task store, and `remember_fact` stages locally, so all three are honest with no
    /// node at all. Withdrawing them would be the same defect mirrored — a working tool hidden.
    #[test]
    fn withholding_never_drops_the_locally_served_sage_tools() {
        let withheld = unavailable_backends(false, false);
        let names: Vec<&str> = withheld.iter().map(|(name, _)| name.as_str()).collect();
        for local in ["sage_backlog", "sage_task", "remember_fact"] {
            assert!(
                !names.contains(&local),
                "{local} is served without a node (#436) and must stay advertised: {names:?}"
            );
        }
    }

    /// **#885 acceptance** — a node that comes up AFTER the launch re-offers exactly the names the
    /// launch withheld, and the tools are dispatchable again, not merely advertised.
    ///
    /// The launch withholds at session start (#680); before #885 nothing ever lifted it, so a lane
    /// whose node was slow to start hid the memory tools for the whole session — even after recall
    /// had started working. Both halves matter here: the names come back into the set (what the
    /// runner dispatches) and the caller is TOLD which ones, so it can re-advertise them.
    #[test]
    fn a_node_that_comes_up_reoffers_exactly_the_withheld_tools() {
        let surface = crate::sage::SageSurface::new(None);
        let mut set = jack_tools::default_set();
        let withheld: BTreeSet<String> = withhold_unavailable_backends(&mut set, false, true)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        // Precondition: the node-backed tools really are gone before the node answers.
        for name in NODE_BACKED_TOOLS {
            assert!(set.get(name).is_none(), "{name} must start withheld");
        }

        let readmitted = reoffer_node_backed_tools(&mut set, &withheld, true, &surface);

        let mut expected: Vec<String> =
            NODE_BACKED_TOOLS.iter().map(|n| (*n).to_string()).collect();
        expected.sort();
        let mut got = readmitted.clone();
        got.sort();
        assert_eq!(got, expected, "exactly the node-backed tools come back");
        for name in NODE_BACKED_TOOLS {
            assert!(
                set.get(name).is_some(),
                "{name} must be offered again once the node is live"
            );
        }
    }

    /// **#885 acceptance, the other side** — a node that stays down leaves the surface exactly as
    /// the launch left it. The re-offer must be a response to a live node, never a blanket
    /// re-registration that would re-advertise tools that still cannot answer (#680's defect).
    #[test]
    fn a_node_that_stays_down_keeps_the_tools_withheld() {
        let surface = crate::sage::SageSurface::new(None);
        let mut set = jack_tools::default_set();
        let withheld: BTreeSet<String> = withhold_unavailable_backends(&mut set, false, true)
            .into_iter()
            .map(|(name, _)| name)
            .collect();

        let readmitted = reoffer_node_backed_tools(&mut set, &withheld, false, &surface);

        assert!(
            readmitted.is_empty(),
            "{readmitted:?} came back with no node"
        );
        for name in NODE_BACKED_TOOLS {
            assert!(set.get(name).is_none(), "{name} is still withheld");
        }
    }

    /// #885 — only names actually withheld come back. A tool `--disallowed-tools` removed was never
    /// in the record, so the blanket `sage::register_with` (which adds all six SAGE tools) would
    /// resurrect it; the per-name re-offer must not (#348).
    #[test]
    fn the_reoffer_leaves_a_disallowed_tool_removed() {
        let surface = crate::sage::SageSurface::new(None);
        let mut set = jack_tools::default_set();
        let mut withheld: BTreeSet<String> = withhold_unavailable_backends(&mut set, false, true)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        // The launch removed `sage_turn` itself, so it is absent from the record.
        withheld.remove("sage_turn");

        let readmitted = reoffer_node_backed_tools(&mut set, &withheld, true, &surface);

        assert!(
            !readmitted.contains(&"sage_turn".to_string()),
            "{readmitted:?}"
        );
        assert!(
            set.get("sage_turn").is_none(),
            "a --disallowed-tools removal outlives the re-offer"
        );
        assert!(set.get("sage_recall").is_some());
        assert!(set.get("sage_reflect").is_some());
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

    /// #534: `ListPeers` is on the one advertised surface, beside the `SendMessage` text that
    /// names it, and `--disallowed-tools ListPeers` removes exactly that name.
    #[test]
    fn the_surface_advertises_list_peers_beside_send_message() {
        let set = jack_tools::default_set();
        let before = names(&advertised_tool_definitions(&set, &BTreeSet::new()));
        assert!(
            before.contains("ListPeers"),
            "the surface must carry the discovery tool SendMessage's text names: {before:?}"
        );
        assert!(before.contains("SendMessage"), "{before:?}");
        let removed: BTreeSet<String> = ["ListPeers".to_string()].into_iter().collect();
        let after = names(&advertised_tool_definitions(&set, &removed));
        assert_eq!(
            after,
            before
                .difference(&removed)
                .cloned()
                .collect::<BTreeSet<String>>(),
            "removal takes exactly ListPeers"
        );
        assert!(after.contains("SendMessage"), "the messaging tool stays");
    }

    /// #534: the advertised `ListPeers` schema is the captured one
    /// (`conformance/fixtures/agents/tools-agents.json`), not a hand-written stand-in.
    #[test]
    fn list_peers_uses_the_captured_definition() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/agents/tools-agents.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 ListPeers capture comparison cannot run; it did NOT pass vacuously"
            );
            return;
        };
        let captured: serde_json::Value = serde_json::from_str(&raw).expect("the capture parses");
        let entry = captured["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .find(|tool| tool["name"] == "ListPeers")
            .expect("the capture carries ListPeers");
        let definition = jack_core::list_peers_tool_definition();
        assert_eq!(definition.name, "ListPeers");
        assert_eq!(definition.input_schema, entry["input_schema"]);
        assert_eq!(
            definition.description,
            jack_core::LIST_PEERS_TOOL_DESCRIPTION
        );
    }

    /// Every tool name the captured surface carries, so a description that names one is
    /// checked against what this surface advertises.
    /// #897: `None` when the capture is absent (a publish export prunes `conformance/`) — the
    /// caller reports it and skips instead of panicking on a withheld file.
    fn captured_tool_names() -> Option<Vec<String>> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/tools/tools.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 advertised-vocabulary check cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&raw).expect("the capture parses");
        Some(
            entries
                .iter()
                .filter_map(|entry| entry["name"].as_str().map(str::to_string))
                .collect(),
        )
    }

    /// Whole-word containment: `Read` matches the tool, `Thread` does not.
    fn mentions(text: &str, name: &str) -> bool {
        let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        text.match_indices(name).any(|(start, _)| {
            let before = text[..start].chars().next_back();
            let after = text[start + name.len()..].chars().next();
            !is_word(before) && !is_word(after)
        })
    }

    /// The names from `vocabulary` that some advertised description mentions while the surface
    /// does NOT advertise them — the #534 class (the `SendMessage` text named `ListPeers`, which
    /// was never pushed). Pure, so the planted control below drives it directly.
    fn unadvertised_tool_references(
        defs: &[ToolDefinition],
        vocabulary: &[String],
    ) -> BTreeSet<String> {
        let advertised: BTreeSet<&str> = defs.iter().map(|def| def.name.as_str()).collect();
        let mut missing = BTreeSet::new();
        for def in defs {
            for name in vocabulary {
                if !advertised.contains(name.as_str()) && mentions(&def.description, name) {
                    missing.insert(name.clone());
                }
            }
        }
        missing
    }

    /// #534 acceptance: no advertised tool's description may name a captured tool the surface does
    /// not advertise. The planted control proves the check catches the original defect.
    #[test]
    fn every_tool_an_advertised_description_names_is_advertised() {
        let set = jack_tools::default_set();
        let defs = advertised_tool_definitions(&set, &BTreeSet::new());
        // `Grep` is the one captured built-in behind an optional feature (`grep-tool`, off by
        // default). A build without it CANNOT advertise it, so a captured description that still
        // names it (EnterPlanMode's) is a build-configuration divergence, not the #534 class —
        // a tool this surface omitted while it had a definition to advertise. Drop it from the
        // vocabulary only when the build genuinely lacks it; with the feature on it is advertised
        // and stays in the check.
        let has_grep = set.names().any(|name| name == "Grep");
        let Some(captured) = captured_tool_names() else {
            return;
        };
        let vocabulary: Vec<String> = captured
            .into_iter()
            .filter(|name| name != "Grep" || has_grep)
            .collect();
        assert!(!vocabulary.is_empty(), "the capture must not be empty");
        let missing = unadvertised_tool_references(&defs, &vocabulary);
        assert!(
            missing.is_empty(),
            "advertised descriptions name tools that are NOT advertised: {missing:?}"
        );

        // Planted control: with ListPeers removed, `SendMessage`'s captured text still names it,
        // so the check MUST report it. A check that cannot see the historical defect is vacuous.
        let without: Vec<ToolDefinition> = defs
            .iter()
            .filter(|def| def.name != "ListPeers")
            .cloned()
            .collect();
        assert!(
            unadvertised_tool_references(&without, &vocabulary).contains("ListPeers"),
            "the check must catch a description naming an unadvertised tool"
        );
    }
    /// #680 step 2: a description already inside the budget comes back **byte-identical**.
    ///
    /// This is what makes the switch's off arm indistinguishable from pre-#680 on the tools that
    /// were never large: the cap must be a trim, never a reformatter.
    #[test]
    fn cap_description_leaves_a_short_text_untouched() {
        let text = "Executes a given bash command and returns its output.";
        assert_eq!(cap_description(text, 800), text);
        assert_eq!(cap_description(text, text.len()), text);
        // Trailing whitespace alone must not be enough to trigger a rewrite.
        let padded = format!("{text}\n\n");
        assert_eq!(cap_description(&padded, text.len()), padded);
    }

    /// #680 step 2: a long description keeps its opening, is cut at a sentence boundary, and says
    /// so. The marker is load-bearing: a model that cannot see the truncation would read a clipped
    /// warning as the whole warning.
    #[test]
    fn cap_description_keeps_the_opening_and_marks_the_cut() {
        let text = "Executes a given bash command. The working directory persists between \
                    commands, but shell state does not. Prefer a dedicated tool where one exists, \
                    because a shell command is a request to run arbitrary code."
            .repeat(4);
        let capped = cap_description(&text, 200);

        assert!(
            capped.starts_with("Executes a given bash command."),
            "the opening must survive: {capped:?}"
        );
        assert!(
            capped.contains(TRUNCATION_MARKER),
            "the cut must be visible"
        );
        assert!(
            capped.contains("200"),
            "the marker names the budget: {capped:?}"
        );
        let kept = capped
            .split(TRUNCATION_MARKER)
            .next()
            .unwrap_or_default()
            .len();
        assert!(kept <= 200 + 2, "kept {kept} bytes over a 200-byte budget");
        assert!(
            capped.len() < text.len(),
            "the cap did not shorten anything"
        );
        // The sentence preference held: the kept text ends on a full stop, not mid-clause.
        assert!(
            capped.trim_end().contains('.'),
            "the kept text should end at a sentence: {capped:?}"
        );
    }

    /// #680 step 2: capping is idempotent, so it can be applied at both seams — the shared builder
    /// and a launch's post-MCP re-append — without the order deciding the text.
    #[test]
    fn cap_description_is_idempotent() {
        let text = "One sentence here. Another sentence follows it. A third one closes the text."
            .repeat(6);
        let once = cap_description(&text, 120);
        let twice = cap_description(&once, 120);
        assert_eq!(once, twice, "a second cap must not stack a second marker");
        assert_eq!(once.matches(TRUNCATION_MARKER).count(), 1);
    }

    /// #680 step 2: the budget never splits a UTF-8 code point — the cap is a byte budget applied
    /// on char boundaries, so a description full of non-ASCII prose still yields valid text.
    #[test]
    fn cap_description_never_splits_a_code_point() {
        let text =
            "Grüße — a description with multi-byte characters, repeated for length. ".repeat(20);
        for cap in [40, 41, 42, 43, 100, 101] {
            let capped = cap_description(&text, cap);
            let kept = capped.split(TRUNCATION_MARKER).next().unwrap_or_default();
            assert!(kept.len() <= cap + 2, "cap {cap} kept {} bytes", kept.len());
            // The kept text is a PREFIX of the original: the cut landed on a char boundary and
            // no code point was mangled (a byte-offset cut would have panicked or mis-sliced).
            assert!(
                text.starts_with(kept.trim_end()),
                "cap {cap}: the kept text is not a prefix of the original"
            );
        }
    }

    /// #680 step 2: with no budget, the definition list is returned **untouched** — the switch's
    /// off arm, asserted on the same shape the launch actually passes through.
    #[test]
    fn cap_descriptions_with_no_budget_changes_nothing() {
        let defs = vec![ToolDefinition {
            name: "Bash".to_string(),
            description: "Executes a given bash command. ".repeat(200),
            input_schema: serde_json::json!({"type": "object"}),
        }];
        let after = cap_descriptions(defs.clone(), None);
        assert_eq!(
            after, defs,
            "no budget must mean byte-identical definitions"
        );
    }

    /// #680 step 2: with a budget, EVERY definition is capped and nothing else about the tool
    /// changes — same names, same order, same schemas. A switch that also dropped or reordered a
    /// tool would be the #680 stop-gate defect in a new form.
    #[test]
    fn cap_descriptions_caps_every_definition_and_changes_nothing_else() {
        let schema = serde_json::json!({"type": "object", "properties": {}});
        let defs = vec![
            ToolDefinition {
                name: "Small".to_string(),
                description: "Short and sweet.".to_string(),
                input_schema: schema.clone(),
            },
            ToolDefinition {
                name: "Large".to_string(),
                description: "A long preamble sentence. ".repeat(300),
                input_schema: schema.clone(),
            },
        ];
        let after = cap_descriptions(defs.clone(), Some(100));

        assert_eq!(
            after.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["Small", "Large"],
            "names and order are unchanged"
        );
        for (before, capped) in defs.iter().zip(&after) {
            assert_eq!(
                before.input_schema, capped.input_schema,
                "the schema is untouched"
            );
        }
        assert_eq!(
            after[0].description, defs[0].description,
            "a small tool is untouched"
        );
        assert!(
            after[1].description.len() < defs[1].description.len(),
            "the large tool must actually shrink"
        );
        assert!(after[1].description.contains(TRUNCATION_MARKER));
    }
}
