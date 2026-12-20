//! One listing of the agents, skills, commands and hooks a session loads, each with the layer it
//! came from and the file it was read out of (#739).
//!
//! ## Why this exists
//!
//! Before #739 there was no in-session way to see WHICH assets were loaded or whether each was
//! project-level or user-wide. `jack agents` listed agents (CLI only); skills were visible only
//! through the hidden `--dump-skills`; commands and hooks had no listing at all (hooks only via
//! the hidden `--dump-hooks`). An operator who had just run `/takeover config` had no way to tell
//! what that run had actually put where.
//!
//! ## It reports resolution, it does not decide it
//!
//! This module adds **no precedence rule**. Every row is read from a loader that already runs:
//! [`crate::skills::discovered`] (which is `jack_skills::discover_layers` over the managed / user /
//! project layers plus each plugin root), [`jack_core::SUBAGENT_TYPES`],
//! [`crate::plugin_cmd::plugin_payloads`], and the settings layers' `hooks` blocks. The "which one
//! wins" column is the exchange's OWN rule: `SkillSet::get` is a `find` over discovery order, and
//! discovery order is bundled → managed → user → project → plugin, so the FIRST row of a name is
//! the one a turn would load. One helper ([`mark_duplicates`]) applies that same first-wins rule to
//! the other kinds, so the marker cannot disagree with the loader it describes.
//!
//! ## What is deliberately NOT listed as loaded
//!
//! A directory the importer writes but no consumer reads is **not** reported as loaded — that
//! distinction is the point of this surface:
//!   * agents come only from the built-in table and a plugin root. File-based agents under
//!     `<cwd>/.jack/agents` are #743's work, so listing them as loaded would be a lie;
//!   * commands are dispatched from the built-in registry and a plugin root only;
//!   * hooks come from the settings layers and a plugin root's `hooks/hooks.json`.
//!
//! When a later issue makes one of those directories load, its discovery plugs in here and the row
//! appears with its real source label.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// The servers disabled for THIS session (#847), and the last failure seen for each server.
///
/// Session state, not config: `x` hides a server until the session ends rather than rewriting the
/// operator's settings, and the error is only ever what a reconnect just reported. Both are held
/// here because the menu is presentation and the driver would otherwise thread two more maps
/// through its loop for two small facts.
///
/// `tui`-gated with the menu (which implies `live-transport`, where `spawn_and_connect` lives): a
/// default-feature build has no menu to open, so these would be dead code under `-D warnings`.
#[cfg(feature = "tui")]
static MCP_OFF: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(feature = "tui")]
static MCP_ERRORS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The servers disabled for this session.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn mcp_disabled() -> Vec<String> {
    MCP_OFF.lock().unwrap().clone()
}

/// Hide `name` for the session, or show it again when it is already hidden.
#[cfg(feature = "tui")]
pub(crate) fn mcp_toggle(name: &str) {
    let mut off = MCP_OFF.lock().unwrap();
    match off.iter().position(|n| n == name) {
        Some(i) => {
            off.remove(i);
        }
        None => off.push(name.to_string()),
    }
}

/// Record `error` against `name` (or clear it, on a `None`).
#[cfg(feature = "tui")]
fn mcp_record(name: &str, error: Option<String>) {
    let mut errors = MCP_ERRORS.lock().unwrap();
    errors.retain(|(n, _)| n != name);
    if let Some(error) = error {
        errors.push((name.to_string(), error));
    }
}

/// The last failure reported for `name`, for the MCP tab's "Last error" column.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn mcp_last_error(name: &str) -> Option<String> {
    MCP_ERRORS
        .lock()
        .unwrap()
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, e)| e.clone())
}

/// What `l` shows for `name`: the last error the reconnect recorded, or a plain statement that
/// nothing has failed yet.
///
/// There is no log FILE for a workspace MCP server today (its stderr is not captured anywhere this
/// build reads back), so this reports the one failure this session actually measured rather than
/// promising a log that would be empty.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn mcp_log(name: &str) -> String {
    match mcp_last_error(name) {
        Some(error) => format!("{name} — last error:\n{error}"),
        None => format!("{name} — no failure recorded this session"),
    }
}

/// The server's "Last error" cell, shortened to one line for the table.
#[cfg(feature = "tui")]
fn mcp_error_cell(name: &str) -> String {
    match mcp_last_error(name) {
        Some(error) => error.lines().next().unwrap_or_default().to_string(),
        None => String::new(),
    }
}

/// #847: the menu rows for one tab, from the same discovery the slash commands and the CLI run.
///
/// The tabs are a PRESENTATION of the existing listing: an agents row is an agents listing row, and
/// so on down the kinds. Keeping them one resolver is what stops the menu and `/agents` disagreeing
/// about a source layer, and it is why this reads [`rows_for`] rather than a second walk.
///
/// Tools and MCP are the two the text listings do not cover, so they are built here:
/// * a tool row's "From" is the `mcp__<server>__` prefix its name carries, or `built-in`;
/// * an MCP row is a discovered server with its transport as the status column.
///
/// `disabled` is the session's disabled server set — the MCP tab offers Enable on exactly those and
/// Disable on the rest, so the action a row carries always matches its own status.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn menu_rows_for(
    tab: jack_tui::asset_menu::Tab,
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
    disabled: &[String],
) -> Vec<jack_tui::asset_menu::MenuRow> {
    use jack_tui::asset_menu::{MenuRow, Tab};
    match tab {
        Tab::Agents | Tab::Skills => {
            let kind = match tab {
                Tab::Agents => Kind::Agents,
                _ => Kind::Skills,
            };
            let rows = rows_for(kind, config_home, cwd, plugin_dirs);
            // #902: an installed plugin's agents are discovered TWICE — once through the plugin
            // root and once through the Squire package — so the same agent listed under two
            // sources drew two rows and counted twice. Keep one row per agent per plugin (skills
            // genuinely differ by layer and stay as they are).
            let rows = if tab == Tab::Agents {
                dedupe_same_agent(rows)
            } else {
                rows
            };
            // #796: the source becomes a heading of its own and the NAME column carries the short
            // name, exactly as the text listing renders it. Printing `plugin:<project>` on all
            // 22 rows of one plugin is what put three names on one wrapped line at 80 columns.
            let clashing = clashing_bare_names(&rows);
            // Group-contiguous order, so one source is never split by another and a heading is
            // printed once.
            let mut ordered: Vec<&Row> = rows.iter().collect();
            ordered.sort_by(|a, b| {
                a.source
                    .cmp(&b.source)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            ordered
                .into_iter()
                .map(|row| {
                    // The cells follow the tab's columns: Name, Source, description, then the
                    // columns this listing has no data for stay empty rather than shifting the
                    // table out of alignment. Agents adds Tools/Model (unknown to a static
                    // listing); skills adds Shadowed by, which discovery DOES know.
                    let description = if row.disabled_in_project {
                        if row.description.is_empty() {
                            "disabled in this project".to_string()
                        } else {
                            format!("{} (disabled in this project)", row.description)
                        }
                    } else {
                        row.description.clone()
                    };
                    let mut cells = vec![row.source.clone(), description];
                    match tab {
                        Tab::Agents => cells.extend([String::new(), String::new()]),
                        _ => cells.push(row.shadowed_by.clone().unwrap_or_default()),
                    }
                    MenuRow::new(
                        display_name(row, &clashing),
                        cells,
                        row.path.to_string_lossy().into_owned(),
                    )
                    .in_group(row.source.clone())
                })
                .collect()
        }
        Tab::Tools => tool_rows(),
        Tab::Mcp => mcp_rows(config_home, cwd, plugin_dirs, disabled),
    }
}

/// The Tools tab's rows: the live tool roster, with the server a bridged tool came from.
///
/// This reads the same `default_set()` a turn registers, so a tool that is not registered is not
/// listed. An `mcp__<server>__<tool>` name is unpacked into its server; anything else is the
/// session's own.
#[cfg(feature = "tui")]
fn tool_rows() -> Vec<jack_tui::asset_menu::MenuRow> {
    use jack_tui::asset_menu::MenuRow;
    let set = jack_tools::default_set();
    let mut rows: Vec<MenuRow> = set
        .definitions()
        .into_iter()
        .map(|def| {
            let name = def["name"].as_str().unwrap_or_default().to_string();
            let description = def["description"].as_str().unwrap_or_default().to_string();
            let from = name
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split_once("__").map(|(server, _)| server))
                .unwrap_or("built-in");
            MenuRow::new(
                name.clone(),
                vec![from.to_string(), description, "yes".into()],
                name,
            )
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

/// The MCP tab's rows: each discovered server, its transport, and whether it is disabled.
///
/// The status cell is what the action keys key off ([`menu_rows_for`]), so a server reached
/// with `x` on a disabled row reads "disabled" and offers Enable, never Disable.
#[cfg(feature = "tui")]
fn mcp_rows(
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
    disabled: &[String],
) -> Vec<jack_tui::asset_menu::MenuRow> {
    use jack_tui::asset_menu::{MenuRow, RowAction};
    let Some(ctx) = crate::dump::context_for(config_home, cwd) else {
        return Vec::new();
    };
    let Ok(servers) = crate::dump::discover_servers(&ctx, None, false, plugin_dirs) else {
        return Vec::new();
    };
    let excluded = crate::plugin_exclude::excluded(cwd);
    servers
        .into_iter()
        .map(|server| {
            let plugin_excluded = mcp_server_is_excluded(&server.name, &excluded);
            let is_disabled = plugin_excluded || disabled.iter().any(|name| name == &server.name);
            let transport = match &server.command {
                Some(command) => format!("stdio: {command}"),
                None => "remote".to_string(),
            };
            let status = if plugin_excluded {
                "disabled in this project"
            } else if is_disabled {
                "disabled"
            } else {
                "configured"
            };
            // Columns are Server, Status, Tools, Version, Last error. Tool count and version need a
            // live connection this listing does not open, so they stay blank rather than guessed;
            // the transport is in the detail. The error is the one thing here this session measured.
            MenuRow::new(
                server.name.clone(),
                vec![
                    status.to_string(),
                    String::new(),
                    String::new(),
                    mcp_error_cell(&server.name),
                ],
                format!("{} ({})\nsource: {}", server.name, transport, server.source),
            )
            .acting(if is_disabled {
                RowAction::Enable
            } else {
                RowAction::Disable
            })
        })
        .collect()
}

/// Whether an MCP server's qualified name (`plugin_<plugin>_<server>`, the spelling `turn.rs` and
/// `dump::discover_servers` use) belongs to a plugin excluded in this project (#356).
#[cfg(feature = "tui")]
#[must_use]
fn mcp_server_is_excluded(name: &str, excluded: &[String]) -> bool {
    name.strip_prefix("plugin_").is_some_and(|rest| {
        excluded.iter().any(|plugin| {
            rest.strip_prefix(plugin.as_str())
                .is_some_and(|tail| tail.starts_with('_'))
        })
    })
}

/// #847: the per-tab row counts the menu header summarises.
///
/// Built once when the menu opens and refreshed after an action, because the menu holds only its
/// OPEN tab — a count read off the menu would report the other three as zero.
#[cfg(feature = "tui")]
#[must_use]
pub(crate) fn menu_counts(
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
    disabled: &[String],
) -> Vec<(jack_tui::asset_menu::Tab, usize)> {
    use jack_tui::asset_menu::Tab;
    Tab::ALL
        .into_iter()
        .map(|tab| {
            (
                tab,
                menu_rows_for(tab, config_home, cwd, plugin_dirs, disabled).len(),
            )
        })
        .collect()
}

/// #847: re-spawn an MCP server and prove it with a handshake.
///
/// A stale or dead server (Squire after a new release) is the case this exists for: the discovered
/// config is spawned again through the SAME `spawn_and_connect` a session start uses, so a
/// reconnect cannot invent a launch the start would have refused. The connection is dropped at
/// once — the point is the round-trip, not a session this function cannot hand back.
#[cfg(feature = "tui")]
pub(crate) async fn mcp_reconnect(
    name: &str,
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
) -> Result<(), String> {
    let ctx = crate::dump::context_for(config_home, cwd).ok_or("no context")?;
    // M1 (#382 review): this is the FOURTH spawn site, so it goes through the SAME trust gate the
    // other three do — a repository-controlled (cwd-scoped) server is not spawned in an untrusted
    // workspace. Discovery is unfiltered only to report WHY a name is missing: a name held back by
    // the gate says so, rather than claiming it is not configured.
    let (servers, skipped) = crate::dump::discover_connectable_servers(
        &ctx,
        None,
        false,
        plugin_dirs,
        crate::cwd_is_trusted(&ctx.cwd),
    )
    .map_err(|_| "could not read the MCP config".to_string())?;
    if skipped.iter().any(|skipped_name| skipped_name == name) {
        return Err(format!(
            "{name} was not started: the workspace is not trusted \
             (run `jack --trust-workspace` to trust it)"
        ));
    }
    let server = servers
        .into_iter()
        .find(|server| server.name == name)
        .ok_or_else(|| format!("{name} is not configured"))?;
    let command = server
        .command
        .ok_or_else(|| format!("{name} is remote; reconnect is not established for it"))?;
    let config = jack_mcp::McpServerConfig {
        name: server.name.clone(),
        transport: jack_mcp::TransportConfig::Stdio {
            command,
            args: server.args.clone(),
            env: Default::default(),
        },
    };
    // `spawn_and_connect` lives in the `tui`-gated turn module; the menu is only ever built there.
    let outcome = crate::turn::spawn_and_connect(&config)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string());
    // The error column and `l` both read what lands here, so the record is kept on EITHER result:
    // a success clears the stale error the table was showing.
    mcp_record(name, outcome.clone().err());
    outcome
}

/// The four things this surface lists (#739). Each maps to a subcommand and to a slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Sub-agents the model may spawn: the built-in set plus each plugin root's `agents/*.md`.
    ///
    /// Its only constructor is the TUI's `/agents` arm (`interactive.rs`), which the
    /// default-feature build does not compile — the CLI spelling of this kind is `jack agents`,
    /// whose roster format predates #739 and is pinned by its own tests.
    #[allow(dead_code)]
    Agents,
    /// Markdown skills across the bundled / managed / user / project / plugin layers.
    Skills,
    /// Slash commands: the built-in registry plus each plugin root's `commands/*.md`.
    Commands,
    /// Hook entries: the settings layers' `hooks` plus each plugin root's `hooks/hooks.json`.
    Hooks,
}

impl Kind {
    /// The plural heading the text listing prints and the JSON envelope names.
    #[must_use]
    pub(crate) fn heading(self) -> &'static str {
        match self {
            Kind::Agents => "agents",
            Kind::Skills => "skills",
            Kind::Commands => "commands",
            Kind::Hooks => "hooks",
        }
    }
}

/// One listed asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    /// The name the operator would type, spawn, or see in the prompt.
    pub name: String,
    /// The source label: `built-in`, `managed`, `user`, `project`, `local`, or `plugin:<name>`.
    pub source: String,
    /// The file it was read from; a synthetic `<built-in>/…` path for a compiled-in entry.
    pub path: PathBuf,
    /// When a same-name asset exists in another layer, the source that WINS. `None` when this row
    /// is the winner (or the only one of its name).
    pub shadowed_by: Option<String>,
    /// The one-line description the asset's own frontmatter carries — the column that turns a bare
    /// name into a decision (#796). Empty when the source has none, which draws a bare name.
    pub description: String,
    /// #356: the row's plugin is excluded in THIS project. The row stays in the listing — visibly
    /// off rather than silently absent — and both the text render and `--json` say so.
    pub disabled_in_project: bool,
}

impl Row {
    /// Whether this row lost to another layer's copy. Only the tests ask the yes/no question —
    /// `listing_row` needs the winner's NAME, so it reads `shadowed_by` directly.
    #[cfg(test)]
    #[must_use]
    fn is_shadowed(&self) -> bool {
        self.shadowed_by.is_some()
    }
}

/// #357: Squire ships BUILT IN (#315) — the operator never installed it as a plugin — so every
/// Squire row is labelled this, whichever door it arrived through (the `squire:` prefix, the
/// `SkillSource::Squire` layer, or the resolver's package).
const SQUIRE_SOURCE_LABEL: &str = "built-in \u{00b7} squire";

/// The operator-facing label for a skill layer. A plugin skill is namespaced `<plugin>:<skill>`,
/// so the plugin's own name is read back off the prefix the loader put there.
#[must_use]
fn skill_source_label(source: jack_skills::SkillSource, name: &str) -> String {
    match source {
        // "built-in" is the spelling the issue asks for; the loader calls this layer `bundled`
        // because it is compiled in, and that internal name stays in `--dump-skills`.
        jack_skills::SkillSource::Bundled => "built-in".to_string(),
        // #357: Squire ships built in (#315), so its layer reads as built in — the namespaced
        // names (`squire:web-driving`) already say which built-in it is.
        jack_skills::SkillSource::Squire => SQUIRE_SOURCE_LABEL.to_string(),
        // #882: the source install's own root, labelled by the directory it is read from so the
        // operator can see the row lives outside Jack's tree (and is therefore not frozen in it).
        jack_skills::SkillSource::Source => "source".to_string(),
        other => match other.as_str() {
            "plugin" => match name.split_once(':') {
                Some((plugin, _)) => plugin_label(Some(plugin)),
                None => "plugin".to_string(),
            },
            label => label.to_string(),
        },
    }
}

/// Fill in [`Row::shadowed_by`] for rows whose names can repeat across layers.
///
/// The winner is the FIRST row of that name in discovery order, because `SkillSet::get` is a
/// `find` over that order. Keeping the rule here means every kind is marked the same way rather
/// than each re-deriving it.
fn mark_duplicates(rows: &mut [Row]) {
    let mut winner_of: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (idx, row) in rows.iter().enumerate() {
        winner_of.entry(row.name.clone()).or_insert(idx);
    }
    // Read the winners' sources BEFORE mutating, so there is no aliasing borrow.
    let winners: std::collections::HashMap<String, String> = winner_of
        .into_iter()
        .map(|(name, idx)| (name, rows[idx].source.clone()))
        .collect();
    for (idx, row) in rows.iter_mut().enumerate() {
        if let Some(winner) = winners.get(&row.name) {
            // The row that is itself the winner keeps `None`; every later copy names it.
            row.shadowed_by = (winner != &row.source).then(|| winner.clone());
        }
        let _ = idx;
    }
}

/// Whether `source` is `plugin:<name>` for a plugin excluded in this project (#356).
///
/// The excluded record keys on the plugin manifest NAME, which is the `<name>` after `plugin:` on
/// every plugin-owned row's source label. Any other label (`built-in`, `user`, `project`,
/// `squire`, `squire-plugin:<version>`) preserves no `plugin:` prefix and never matches.
#[must_use]
fn source_is_excluded(source: &str, excluded: &[String]) -> bool {
    source
        .strip_prefix("plugin:")
        .is_some_and(|name| excluded.iter().any(|n| n == name))
}

/// Every skill the session loads, with its layer, its path and — for a duplicated name — the layer
/// that wins.
#[must_use]
pub(crate) fn skills_rows(config_home: &Path, cwd: &Path, plugin_dirs: &[PathBuf]) -> Vec<Row> {
    let set = crate::skills::discovered(config_home, cwd, plugin_dirs);
    let excluded = crate::plugin_exclude::excluded(cwd);
    let mut rows: Vec<Row> = set
        .skills()
        .iter()
        .map(|skill| {
            let source = skill_source_label(skill.source, &skill.name);
            let disabled_in_project = source_is_excluded(&source, &excluded);
            Row {
                name: skill.name.clone(),
                source,
                path: skill.path.clone(),
                shadowed_by: None,
                description: first_line(&skill.description),
                disabled_in_project,
            }
        })
        .collect();
    mark_duplicates(&mut rows);
    rows
}

/// Every agent the session can spawn: the built-in sub-agent table plus each plugin root's
/// `agents/*.md`.
///
/// File-based agents under `<cwd>/.jack/agents` are **not** listed: nothing loads them yet (#743),
/// and a listing that claimed them would be the "it is on disk, so it must be active" confusion
/// this issue exists to end.
#[must_use]
pub(crate) fn agents_rows(plugin_dirs: &[PathBuf], cwd: &Path) -> Vec<Row> {
    let excluded = crate::plugin_exclude::excluded(cwd);
    let mut rows: Vec<Row> = jack_core::SUBAGENT_TYPES
        .iter()
        .map(|name| Row {
            name: (*name).to_string(),
            source: "built-in".to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            // The registered definition's `when_to_use` is the same sentence the agent-type
            // reminder sends, so the listing and the model's roster describe a type the same way.
            // `when_to_use` is `&'static str`, so the borrow of it is needless even though the
            // definition itself is a temporary.
            description: first_line(jack_core::subagent_definition(Some(name)).when_to_use),
            disabled_in_project: false,
        })
        .collect();
    for def in crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs) {
        let (plugin, bare) = split_plugin_name(&def.name);
        let source = plugin_label(plugin.as_deref());
        let disabled_in_project = source_is_excluded(&source, &excluded);
        rows.push(Row {
            name: def.name,
            source,
            path: plugin_path(plugin_dirs, plugin.as_deref(), "agents", &bare, ".md"),
            shadowed_by: None,
            description: first_line(&def.description),
            disabled_in_project,
        });
    }
    // #797/#357: the installed Squire's own agents, each with the file it was actually read
    // from. Squire ships built in (#315), so the source label says so — never the package or
    // cache origin string, which read as a plugin the operator installed.
    if let Some(source) =
        crate::squire_assets::home().and_then(|home| crate::squire_assets::resolve(&home))
    {
        for agent in source.agents() {
            rows.push(Row {
                name: format!("squire:{}", agent.name),
                source: SQUIRE_SOURCE_LABEL.to_string(),
                path: source
                    .root()
                    .join("agents")
                    .join(format!("{}.md", agent.name)),
                shadowed_by: None,
                description: first_line(&agent.summary),
                disabled_in_project: false,
            });
        }
    }
    mark_duplicates(&mut rows);
    rows
}

/// Every slash command the session serves: the built-in registry (the ONE registry the menu,
/// `/help` and the stream-json init all derive from) plus each plugin root's `commands/*.md`.
#[must_use]
pub(crate) fn commands_rows(plugin_dirs: &[PathBuf], cwd: &Path) -> Vec<Row> {
    let excluded = crate::plugin_exclude::excluded(cwd);
    let mut rows: Vec<Row> = jack_tui::slash_menu::COMMANDS
        .iter()
        .map(|command| Row {
            name: command.name.to_string(),
            source: "built-in".to_string(),
            path: PathBuf::from("<built-in>").join(command.name.trim_start_matches('/')),
            shadowed_by: None,
            description: first_line(command.description),
            disabled_in_project: false,
        })
        .collect();
    for def in crate::plugin_cmd::plugin_commands(plugin_dirs) {
        let (plugin, bare) = split_plugin_name(&def.name);
        let source = plugin_label(plugin.as_deref());
        let disabled_in_project = source_is_excluded(&source, &excluded);
        rows.push(Row {
            name: format!("/{}", def.name),
            source,
            path: plugin_path(plugin_dirs, plugin.as_deref(), "commands", &bare, ".md"),
            shadowed_by: None,
            description: first_line(&def.description),
            disabled_in_project,
        });
    }
    mark_duplicates(&mut rows);
    rows
}

/// Every hook entry the session's settings layers declare, plus each plugin root's
/// `hooks/hooks.json`.
///
/// The row name is the event plus its matcher and command, because an event alone does not
/// identify an entry and the command is what the operator is auditing.
#[must_use]
pub(crate) fn hooks_rows(
    layers: &jack_config::SettingsLayers,
    plugin_dirs: &[PathBuf],
    cwd: &Path,
) -> Vec<Row> {
    let excluded = crate::plugin_exclude::excluded(cwd);
    let mut rows = Vec::new();
    for (label, path) in [
        ("managed", &layers.managed),
        ("user", &layers.user),
        ("project", &layers.project),
        ("local", &layers.local),
    ] {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue; // an absent layer declares no hooks — not an error
        };
        let Ok(root) = serde_json::from_str::<Value>(&text) else {
            continue; // a malformed layer is the settings loader's finding, not this listing's
        };
        if let Some(events) = root.get("hooks").and_then(Value::as_object) {
            push_hook_events(&mut rows, events, label, path, &excluded);
        }
    }
    for (plugin, hooks) in crate::plugin_cmd::plugin_payloads(plugin_dirs).hooks {
        // #121: `hooks` is ALREADY the inner object — the shared loader unwraps the file's
        // `"hooks"` wrapper. The second `get("hooks")` here was always `None`, so every plugin hook
        // was skipped and `jack hooks` reported nothing while the same hooks fired normally.
        if let Some(events) = hooks.as_object() {
            let path = plugin_root(plugin_dirs, Some(&plugin))
                .map(|root| root.join("hooks").join("hooks.json"))
                .unwrap_or_else(|| PathBuf::from("<plugin>").join("hooks").join("hooks.json"));
            push_hook_events(
                &mut rows,
                events,
                &format!("plugin:{plugin}"),
                &path,
                &excluded,
            );
        }
    }
    rows
}

/// Flatten one `hooks` object into `event [matcher] command` rows.
fn push_hook_events(
    rows: &mut Vec<Row>,
    events: &serde_json::Map<String, Value>,
    source: &str,
    path: &Path,
    excluded: &[String],
) {
    for (event, containers) in events {
        let Some(containers) = containers.as_array() else {
            continue;
        };
        for container in containers {
            let matcher = container
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or("*");
            let Some(inner) = container.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for hook in inner {
                let Some(command) = hook.get("command").and_then(Value::as_str) else {
                    continue;
                };
                rows.push(Row {
                    name: format!("{event} [{matcher}] {command}"),
                    source: source.to_string(),
                    path: path.to_path_buf(),
                    shadowed_by: None,
                    // The row name already carries the event, matcher and command, which IS what
                    // an operator audits a hook by — there is no fourth thing to annotate.
                    description: String::new(),
                    disabled_in_project: source_is_excluded(source, excluded),
                });
            }
        }
    }
}

/// The first line of a description, trimmed — a frontmatter value is one line by convention, but a
/// folded `>` block or a stray newline would otherwise break the listing's one-row-per-asset shape.
#[must_use]
fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// `plugin:bare` → (`Some(plugin)`, `bare`).
#[must_use]
fn split_plugin_name(name: &str) -> (Option<String>, String) {
    match name.split_once(':') {
        Some((plugin, bare)) => (Some(plugin.to_string()), bare.to_string()),
        None => (None, name.to_string()),
    }
}

/// The source label for a plugin-owned row.
///
/// #357: Squire is BUILT IN (#315) and reaches this seam through the `squire:` prefix — the
/// package door and a `--plugin-dir` root both produce it — so it is never labelled a plugin the
/// operator added.
#[must_use]
fn plugin_label(plugin: Option<&str>) -> String {
    match plugin {
        Some("squire") => SQUIRE_SOURCE_LABEL.to_string(),
        Some(p) => format!("plugin:{p}"),
        None => "plugin".to_string(),
    }
}

/// The `--plugin-dir` root whose manifest names `plugin`. `None` when no root matches (an
/// installed plugin whose root was not passed in this call).
#[must_use]
fn plugin_root(plugin_dirs: &[PathBuf], plugin: Option<&str>) -> Option<PathBuf> {
    let plugin = plugin?;
    plugin_dirs
        .iter()
        .find(|root| crate::plugin_cmd::plugin_name(root).as_deref() == Some(plugin))
        .cloned()
}

/// The on-disk path of one plugin-owned entry, by the layout the loader reads.
#[must_use]
fn plugin_path(
    plugin_dirs: &[PathBuf],
    plugin: Option<&str>,
    kind_dir: &str,
    bare: &str,
    suffix: &str,
) -> PathBuf {
    plugin_root(plugin_dirs, plugin)
        .map(|root| root.join(kind_dir).join(format!("{bare}{suffix}")))
        .unwrap_or_else(|| {
            PathBuf::from("<plugin>")
                .join(kind_dir)
                .join(format!("{bare}{suffix}"))
        })
}

/// The rows for `kind`, discovered from the session's own inputs.
#[must_use]
pub(crate) fn rows_for(
    kind: Kind,
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[PathBuf],
) -> Vec<Row> {
    match kind {
        Kind::Agents => agents_rows(plugin_dirs, cwd),
        Kind::Skills => skills_rows(config_home, cwd, plugin_dirs),
        Kind::Commands => commands_rows(plugin_dirs, cwd),
        Kind::Hooks => {
            let layers = jack_config::SettingsLayers::resolve(cwd, config_home);
            hooks_rows(&layers, plugin_dirs, cwd)
        }
    }
}

/// How many rows came from each source, in the order each source first appears (so `built-in`
/// leads wherever a kind has one).
#[must_use]
pub(crate) fn counts_by_source(rows: &[Row]) -> Vec<(String, usize)> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for row in rows {
        if !counts.contains_key(&row.source) {
            order.push(row.source.clone());
        }
        *counts.entry(row.source.clone()).or_insert(0) += 1;
    }
    order
        .into_iter()
        .map(|source| {
            let n = counts.get(&source).copied().unwrap_or(0);
            (source, n)
        })
        .collect()
}

/// The bare names carried by MORE than one source — those keep their qualified spelling in the
/// NAME column, because the short form would put two identical rows under two headings.
///
/// Shared by the text listing and the overlay table so the two surfaces cannot disagree about
/// which names are ambiguous.
#[must_use]
fn clashing_bare_names(rows: &[Row]) -> std::collections::HashSet<String> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for row in rows {
        *seen.entry(split_plugin_name(&row.name).1).or_insert(0) += 1;
    }
    seen.into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(bare, _)| bare)
        .collect()
}

/// Drop the rows that list the SAME agent of the SAME plugin under a second source spelling
/// (#902).
///
/// Drop the rows whose NAME is repeated (#902).
///
/// An installed plugin is reached through two doors: its `--plugin-dir` root (`source =
/// plugin:squire`, name `squire:reviewer`) and the package the Squire resolver reads
/// (`source = squire-plugin:0.9.18`, the same name). Both doors describe one file, so the table
/// drew the agent twice and counted it twice. The first discovery wins and the later row is
/// dropped.
///
/// The key is the NAME, because the doors differ only in `source` and the same agent must collapse
/// across them. A genuinely different agent carries a different name — another plugin's
/// `other:reviewer` is prefixed differently — so it survives.
#[cfg(any(feature = "tui", test))]
#[must_use]
fn dedupe_same_agent(rows: Vec<Row>) -> Vec<Row> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|row| seen.insert(row.name.clone()))
        .collect()
}

/// The one-line per-source count summary, e.g. `skills: 5 total (built-in 4 · user 1)`.
///
/// This is the tail `/takeover config` prints so the operator sees what landed where. #796 picked
/// the `·` separator and dropped the `total` word at the operator's own request, so the line reads
/// as a census rather than a sentence.
#[must_use]
pub(crate) fn summary_line(kind: Kind, rows: &[Row]) -> String {
    let counts = counts_by_source(rows);
    let detail = if counts.is_empty() {
        "none".to_string()
    } else {
        counts
            .iter()
            .map(|(source, n)| format!("{source} {n}"))
            .collect::<Vec<_>>()
            .join(" \u{00b7} ")
    };
    format!("{}: {} ({detail})", kind.heading(), rows.len())
}

/// `text`, cut to `width` characters with a trailing ellipsis when it does not fit.
///
/// Counted in `chars`, not bytes, so a description carrying a non-ASCII dash cannot be split
/// mid-codepoint.
#[must_use]
pub(crate) fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width <= 1 {
        return "\u{2026}".repeat(width);
    }
    let kept: String = text.chars().take(width - 1).collect();
    format!("{}\u{2026}", kept.trim_end())
}

/// The width a NON-TUI listing lays out to: `COLUMNS` when the shell exports a sane one, else 100.
///
/// The session passes its live pane width instead (`TuiUi::pane_width`), so this is the CLI-only
/// fallback. A too-small value (a bare `COLUMNS=0`) is ignored rather than laying out to nothing.
#[must_use]
pub(crate) fn cli_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|w| *w > 20)
        .unwrap_or(100)
}

/// The widest the name column is allowed to grow; a long plugin-qualified name is truncated rather
/// than pushing every description off the row.
const NAME_COLUMN_MAX: usize = 28;

/// The label the row prints for its NAME column (#796).
///
/// The *short* name — the bare `<agent>` of a `plugin:<agent>` pair — because the group heading
/// already names the plugin and repeating it on all 21 rows is the noise the issue reports. The
/// qualified name is used only where it disambiguates: the same bare name loaded from more than one
/// source would otherwise put two identical rows under two headings.
fn display_name(row: &Row, clashing: &std::collections::HashSet<String>) -> String {
    let bare = split_plugin_name(&row.name).1;
    if clashing.contains(&bare) {
        row.name.clone()
    } else {
        bare
    }
}

/// One listing row: the name column padded, then the description.
///
/// #796: the path is gone from the row — `.md` filenames were a third of the noise and the source
/// heading already locates the asset — so the description is the only content and is truncated to
/// whatever the width leaves. A shadow marker rides the row when another layer wins the name.
#[must_use]
fn listing_row(row: &Row, name: String, name_col: usize, width: usize) -> String {
    // `width` is a budget for the ROW, and the caller indents it by two.
    let budget = width.saturating_sub(2);
    let shadow = row
        .shadowed_by
        .as_deref()
        .map(|winner| format!(" (shadowed by {winner})"))
        .unwrap_or_default();
    // #356: an excluded plugin stays listed, marked off rather than absent.
    let disabled = if row.disabled_in_project {
        " (disabled in this project)"
    } else {
        ""
    };

    let mut line = truncate(&name, name_col);
    let pad = name_col.saturating_sub(line.chars().count());
    line.push_str(&" ".repeat(pad));
    line.push_str("  ");

    let fixed = name_col + 2 + shadow.chars().count() + disabled.chars().count();
    let desc_budget = budget.saturating_sub(fixed);
    if desc_budget > 0 && !row.description.is_empty() {
        line.push_str(&truncate(&row.description, desc_budget));
    }
    line.push_str(&shadow);
    line.push_str(disabled);
    line
}

/// The text listing: a per-source count line, then **one row per asset** carrying its description,
/// under a heading per source.
///
/// #796: the row used to be the name, with the path indented beneath it, and no description at all
/// — two junk lines per entry that said nothing about which one to pick. It is now one row per
/// asset: the short name, padded, then the first line of its description cut to the width. Rows
/// sort by name inside each group so a 27-agent roster can be scanned.
#[must_use]
pub(crate) fn render(kind: Kind, rows: &[Row], width: usize) -> String {
    let mut out = summary_line(kind, rows);
    out.push('\n');
    if rows.is_empty() {
        out.push_str(&format!("\nno {} loaded\n", kind.heading()));
        return out;
    }
    // A bare name carried by more than one source falls back to its qualified spelling.
    let clashing = clashing_bare_names(rows);
    // One column width for the whole listing, so descriptions line up; at least one cell, so a
    // single-letter name still gets its separator.
    let name_col = rows
        .iter()
        .map(|row| display_name(row, &clashing).chars().count())
        .max()
        .unwrap_or(0)
        .clamp(1, NAME_COLUMN_MAX);
    for (source, count) in counts_by_source(rows) {
        out.push_str(&format!("\n{source} ({count}):\n"));
        let mut group: Vec<&Row> = rows.iter().filter(|row| row.source == source).collect();
        group.sort_by_key(|row| row.name.to_lowercase());
        for row in group {
            out.push_str("  ");
            out.push_str(&listing_row(
                row,
                display_name(row, &clashing),
                name_col,
                width,
            ));
            out.push('\n');
        }
    }
    out
}

/// The `--json` document: one object per row plus the per-source counts.
#[must_use]
pub(crate) fn json_document(kind: Kind, rows: &[Row]) -> Value {
    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "name": row.name,
                "source": row.source,
                "path": row.path.to_string_lossy(),
                "shadowed_by": row.shadowed_by,
                "disabled_in_project": row.disabled_in_project,
            })
        })
        .collect();
    let counts: serde_json::Map<String, Value> = counts_by_source(rows)
        .into_iter()
        .map(|(source, n)| (source, Value::from(n)))
        .collect();
    json!({
        "kind": kind.heading(),
        "total": rows.len(),
        "counts": Value::Object(counts),
        "items": items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch dir (no `tempfile` dep).
    fn scratch(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-739-assets-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_skill(root: &Path, dir_name: &str, name: &str) {
        let dir = root.join(dir_name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(jack_skills::SKILL_FILE),
            format!("---\nname: {name}\ndescription: {name} skill\n---\nbody of {name}\n"),
        )
        .unwrap();
    }

    /// #739's own witness: a scratch HOME with one USER skill, one PROJECT skill, and a
    /// SAME-NAME shadow. The listing must show both sources and mark which one wins.
    ///
    /// Fails if the listing collapses the duplicate into one row (hiding the shadowed copy) or
    /// marks no winner (leaving the operator unable to tell which copy a turn would load).
    #[test]
    fn a_user_skill_a_project_skill_and_a_shadow_both_list_with_the_winner_marked() {
        let home = scratch("home");
        let cwd = scratch("cwd");
        write_skill(&home.join("skills"), "user-only", "user-only");
        write_skill(
            &cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills"),
            "project-only",
            "project-only",
        );
        write_skill(&home.join("skills"), "shared", "shared");
        write_skill(
            &cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills"),
            "shared",
            "shared",
        );

        let rows = skills_rows(&home, &cwd, &[]);
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert!(names.contains(&"user-only"), "user skill listed: {names:?}");
        assert!(
            names.contains(&"project-only"),
            "project skill listed: {names:?}"
        );

        // BOTH copies of `shared` are listed — the shadowed one is not silently dropped.
        let shared: Vec<&Row> = rows.iter().filter(|row| row.name == "shared").collect();
        assert_eq!(
            shared.len(),
            2,
            "both layers of the same name must appear: {shared:?}"
        );
        let sources: Vec<&str> = shared.iter().map(|row| row.source.as_str()).collect();
        assert!(
            sources.contains(&"user") && sources.contains(&"project"),
            "both sources must be shown: {sources:?}"
        );

        // Exactly one copy wins, and the loser names it.
        let winners: Vec<&&Row> = shared.iter().filter(|row| !row.is_shadowed()).collect();
        assert_eq!(
            winners.len(),
            1,
            "exactly one copy of a duplicated name wins: {shared:?}"
        );
        let loser = shared
            .iter()
            .find(|row| row.is_shadowed())
            .expect("one copy is shadowed");
        assert_eq!(
            loser.shadowed_by.as_deref(),
            Some(winners[0].source.as_str()),
            "the shadowed row must name the winning source"
        );

        // The marker must be the loader's own answer (`find` over discovery order).
        let resolved = crate::skills::discovered(&home, &cwd, &[]);
        let winner = resolved.get("shared").expect("`shared` resolves");
        assert_eq!(
            skill_source_label(winner.source, &winner.name),
            winners[0].source,
            "the marked winner must be the layer the loader's own lookup returns"
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// The text form carries the per-source counts and every row's real path.
    /// The text form counts per source and names every asset. #796 dropped the file path from the
    /// row — the source heading locates it and `--json` still carries it — so the count line is
    /// what identifies the layer here, not a path.
    #[test]
    fn the_text_form_counts_per_source_and_names_each_asset() {
        let home = scratch("text-home");
        let cwd = scratch("text-cwd");
        write_skill(&home.join("skills"), "solo", "solo");
        let rows = skills_rows(&home, &cwd, &[]);
        let text = render(Kind::Skills, &rows, 100);
        assert!(text.contains("user 1"), "per-source count: {text}");
        assert!(text.contains("solo"), "the skill must be named: {text}");
        // The layer is identified by its own heading row; #796 removed the path from the asset row.
        assert!(
            text.lines().any(|line| line.trim() == "user (1):"),
            "the source is never headed:\n{text}"
        );
        assert!(
            text.contains("built-in"),
            "the compiled-in bundled layer is still reported: {text}"
        );
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// The JSON form is what `jack skills --json` emits: rows plus counts, machine-readable.
    #[test]
    fn the_json_form_carries_every_row_its_source_and_the_counts() {
        let home = scratch("json-home");
        let cwd = scratch("json-cwd");
        write_skill(&home.join("skills"), "solo", "solo");
        let rows = skills_rows(&home, &cwd, &[]);
        let doc = json_document(Kind::Skills, &rows);
        assert_eq!(doc["kind"], "skills");
        assert_eq!(doc["total"], rows.len());
        assert_eq!(doc["counts"]["user"], 1);
        let items = doc["items"].as_array().expect("items is an array");
        assert!(items
            .iter()
            .any(|item| item["name"] == "solo" && item["source"] == "user"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// An empty set is reported as empty, never as a bare zero with no heading.
    #[test]
    fn an_empty_kind_says_so_rather_than_printing_a_bare_zero() {
        let text = render(Kind::Hooks, &[], 100);
        assert!(text.contains("hooks: 0 (none)"), "{text}");
        assert!(text.contains("no hooks loaded"), "{text}");
    }

    /// #796: one row per asset — the name and what it does on the SAME line, so a listing is
    /// scannable instead of two junk lines per entry. The `.md` path is GONE from the row.
    #[test]
    fn a_row_carries_the_name_and_its_description_on_one_line() {
        let home = scratch("one-row-home");
        let cwd = scratch("one-row-cwd");
        write_skill(&home.join("skills"), "solo", "solo");
        let rows = skills_rows(&home, &cwd, &[]);
        let text = render(Kind::Skills, &rows, 120);
        let row = text
            .lines()
            .find(|line| line.contains("solo"))
            .unwrap_or_else(|| panic!("the skill must have a row:\n{text}"));
        // The description the fixture wrote (`solo skill`) rides the name's row.
        assert!(
            row.contains("solo skill"),
            "the description shares the row: {row}"
        );
        // #796: the `.md` filename is noise — the source heading already locates it.
        assert!(
            !row.contains(".md") && !row.contains("SKILL.md"),
            "the row still prints a filename: {row}"
        );
        assert!(
            !text.lines().any(|line| line.trim().starts_with('/')),
            "no row is a bare path:\n{text}"
        );
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// #796: the groups are sorted and given their own heading rows, so a large roster can be
    /// scanned rather than read top-to-bottom in load order.
    #[test]
    fn groups_are_headed_and_rows_sort_within_them() {
        let mk = |name: &str| Row {
            name: name.to_string(),
            source: "plugin:acme".to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            description: "d".to_string(),
            disabled_in_project: false,
        };
        let rows = vec![mk("acme-zulu"), mk("acme-alpha"), mk("acme-mike")];
        let text = render(Kind::Agents, &rows, 80);
        assert!(
            text.contains("plugin:acme (3):"),
            "the group is headed:\n{text}"
        );
        let order: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("acme-"))
            .map(str::trim)
            .collect();
        assert_eq!(order.len(), 3, "one row per agent:\n{text}");
        assert!(order[0].starts_with("acme-alpha"), "sorted:\n{text}");
        assert!(order[2].starts_with("acme-zulu"), "sorted:\n{text}");
    }

    /// #796: two sources carrying the same bare name is the ONE case the qualified name is used,
    /// so the two rows cannot read as a duplicate; a unique name prints short.
    #[test]
    fn a_clashing_bare_name_falls_back_to_the_qualified_form() {
        let mk = |name: &str, source: &str| Row {
            name: name.to_string(),
            source: source.to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            description: "d".to_string(),
            disabled_in_project: false,
        };
        let rows = vec![
            mk("acme:reviewer", "plugin:acme"),
            mk("other:reviewer", "plugin:other"),
            mk("acme:solo-one", "plugin:acme"),
        ];
        let text = render(Kind::Agents, &rows, 100);
        assert!(
            text.contains("acme:reviewer") && text.contains("other:reviewer"),
            "a clashing bare name is qualified:\n{text}"
        );
        assert!(
            text.contains("solo-one") && !text.contains("acme:solo-one"),
            "a unique name stays short:\n{text}"
        );
    }

    /// #357: Squire ships BUILT IN (`builtin_mcp.rs`, #315) — the operator never installed it as
    /// a plugin — so its assets are labelled `built-in · squire`, never `plugin:squire`, while
    /// the namespaced names (`squire:web-driving`, `squire:browser-driver`) stay as they are.
    #[test]
    fn squire_assets_are_labelled_built_in_not_a_plugin() {
        assert_eq!(
            skill_source_label(jack_skills::SkillSource::Squire, "squire:web-driving"),
            "built-in \u{00b7} squire",
            "a Squire-layer skill is built in, not a plugin the operator added"
        );
        assert_eq!(
            plugin_label(Some("squire")),
            "built-in \u{00b7} squire",
            "a Squire agent reached through the squire: prefix is still built in"
        );
        assert_eq!(
            plugin_label(Some("acme")),
            "plugin:acme",
            "a plugin the operator added keeps its plugin: label"
        );
    }

    /// #357: the /agents tab draws one heading per source, so a `built-in · squire` row sits in
    /// the built-in block (the heading reads `built-in · squire (N):`) and is never headed
    /// `plugin:squire`.
    #[test]
    fn the_agents_listing_heads_squire_under_built_in() {
        let mk = |name: &str, source: &str| Row {
            name: name.to_string(),
            source: source.to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            description: "d".to_string(),
            disabled_in_project: false,
        };
        let rows = vec![
            mk("Explore", "built-in"),
            mk("squire:presenter", "built-in \u{00b7} squire"),
        ];
        let text = render(Kind::Agents, &rows, 80);
        assert!(
            text.contains("built-in (1):") && text.contains("built-in \u{00b7} squire (1):"),
            "Squire is headed as built in:\n{text}"
        );
        assert!(
            !text.contains("plugin:squire"),
            "Squire is never labelled a plugin:\n{text}"
        );
    }

    /// #902: one plugin is reachable through two doors — its `--plugin-dir` root and the package
    /// the Squire resolver reads — so the same agent arrived twice and the header counted it twice.
    /// The pair whose NAME *and* SOURCE repeat collapses to the first discovery; a genuinely
    /// different name keeps both rows.
    #[test]
    fn the_same_agent_from_two_doors_is_listed_once() {
        let mk = |name: &str, source: &str| Row {
            name: name.to_string(),
            source: source.to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            description: "d".to_string(),
            disabled_in_project: false,
        };
        let rows = vec![
            mk("squire:reviewer", "plugin:squire"),
            mk("squire:reviewer", "plugin:squire"),
            mk("squire:reviewer", "squire-plugin:0.9.18"),
            mk("squire:tester", "plugin:squire"),
            // The same bare name from a DIFFERENT plugin is a real second agent, not a duplicate.
            mk("other:reviewer", "plugin:other"),
        ];
        let kept = dedupe_same_agent(rows);
        assert_eq!(kept.len(), 3, "one row per agent: {kept:#?}");
        assert_eq!(
            kept.iter().filter(|r| r.name == "squire:reviewer").count(),
            1,
            "the repeated agent is collapsed"
        );
        assert!(
            kept.iter().any(|r| r.name == "other:reviewer"),
            "a same-named agent of another plugin survives"
        );
    }

    /// #796: the exact golden listing for `/agents` — the snapshot the issue asks for, one per
    /// command. There is no `insta` in this workspace, so the expectation is a literal here.
    ///
    /// It pins the summary line, the per-source heading, the padded name column and the
    /// description on the name's own row, so any change to the layout has to be re-reviewed.
    #[test]
    fn the_agents_listing_matches_the_golden_text() {
        let mk = |name: &str, description: &str| Row {
            name: name.to_string(),
            source: "plugin:acme".to_string(),
            path: PathBuf::from("<built-in>").join(name),
            shadowed_by: None,
            description: description.to_string(),
            disabled_in_project: false,
        };
        let rows = vec![
            mk("acme-ops", "runs the deploys"),
            mk("acme-review", "reviews a change"),
        ];
        let expected = [
            "agents: 2 (plugin:acme 2)",
            "",
            "plugin:acme (2):",
            "  acme-ops     runs the deploys",
            "  acme-review  reviews a change",
            "",
        ]
        .join("\n");
        assert_eq!(render(Kind::Agents, &rows, 80), expected);
    }

    /// #796: the exact golden listing for `/skills`, the same contract as the agents snapshot
    /// above, plus the shadow marker that only this listing carries.
    #[test]
    fn the_skills_listing_matches_the_golden_text() {
        let rows = vec![
            Row {
                name: "deploy".to_string(),
                source: "user".to_string(),
                path: PathBuf::from("/tmp/skills/deploy/SKILL.md"),
                shadowed_by: None,
                description: "ships a release".to_string(),
                disabled_in_project: false,
            },
            Row {
                name: "deploy".to_string(),
                source: "project".to_string(),
                path: PathBuf::from("/tmp/proj/.jack/skills/deploy/SKILL.md"),
                shadowed_by: Some("user".to_string()),
                description: "ships a release".to_string(),
                disabled_in_project: false,
            },
        ];
        let expected = [
            "skills: 2 (user 1 \u{00b7} project 1)",
            "",
            "user (1):",
            "  deploy  ships a release",
            "",
            "project (1):",
            "  deploy  ships a release (shadowed by user)",
            "",
        ]
        .join("\n");
        assert_eq!(render(Kind::Skills, &rows, 80), expected);
    }

    /// #796: a narrow pane truncates the DESCRIPTION; the row never exceeds the width.
    #[test]
    fn a_narrow_pane_truncates_the_description() {
        let long = "x".repeat(200);
        let rows = vec![Row {
            name: "solo".to_string(),
            source: "user".to_string(),
            path: PathBuf::from("/tmp/skills/solo/SKILL.md"),
            shadowed_by: None,
            description: long,
            disabled_in_project: false,
        }];
        let text = render(Kind::Skills, &rows, 60);
        let row = text
            .lines()
            .find(|line| line.contains("solo"))
            .unwrap_or_else(|| panic!("the row is rendered:\n{text}"));
        assert!(row.contains('\u{2026}'), "the description is cut: {row}");
        assert!(
            row.chars().count() <= 60,
            "the row fits the pane ({} > 60): {row}",
            row.chars().count()
        );
    }

    /// #796: the shadow marker rides the row, naming the layer that wins.
    ///
    /// The winner is the FIRST row of the name in discovery order, and the layers load
    /// bundled → managed → user → project (spec `agents/skills-subagents-teams.md` §1.1, which
    /// lists them in exactly that order of precedence). So the `user` copy beats the `project` one
    /// and it is the PROJECT row that carries the marker.
    #[test]
    fn a_shadowed_row_carries_the_winner_on_its_own_line() {
        let home = scratch("shadow-home");
        let cwd = scratch("shadow-cwd");
        write_skill(&home.join("skills"), "shared", "shared");
        write_skill(
            &cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills"),
            "shared",
            "shared",
        );
        let rows = skills_rows(&home, &cwd, &[]);
        let text = render(Kind::Skills, &rows, 120);
        let loser = text
            .lines()
            .find(|line| line.contains("shared") && line.contains("shadowed by"))
            .unwrap_or_else(|| panic!("the loser's row names its winner:\n{text}"));
        assert!(loser.contains("shadowed by user"), "{loser}");
        // The winner keeps its own row unmarked, so exactly one of the two carries a marker.
        assert_eq!(
            text.matches("shadowed by").count(),
            1,
            "only the beaten copy is marked:\n{text}"
        );
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// #847: a skills row becomes a menu row of the SAME discovery — one cell per column, the
    /// shadow column carrying the winner. A collapse into a different walk would let `/skills`
    /// and the tab disagree about which copy wins.
    #[test]
    #[cfg(feature = "tui")]
    fn a_skills_menu_row_carries_every_column_of_the_listing() {
        let home = scratch("menu-home");
        let cwd = scratch("menu-cwd");
        write_skill(&home.join("skills"), "shared", "shared");
        write_skill(
            &cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills"),
            "shared",
            "shared",
        );

        let rows = menu_rows_for(jack_tui::asset_menu::Tab::Skills, &home, &cwd, &[], &[]);
        // Both copies survive the mapping: the tab shows the loser rather than collapsing it.
        let shared: Vec<_> = rows.iter().filter(|row| row.name == "shared").collect();
        assert_eq!(
            shared.len(),
            2,
            "both layers of the name are listed: {shared:?}"
        );
        // Name, Source, Use it when…, Shadowed by — the tab's four columns. A mapping that dropped
        // a cell would shift the shadow column off its heading.
        assert!(rows.iter().all(|row| row.cells.len() == 3), "{rows:?}");
        // The shadow column is the loader's own answer, exactly as the listing's is.
        let resolved = crate::skills::discovered(&home, &cwd, &[]);
        let winner_label = skill_source_label(
            resolved.get("shared").expect("`shared` resolves").source,
            "shared",
        );
        let winner = shared
            .iter()
            .find(|row| row.cells[0] == winner_label)
            .unwrap_or_else(|| panic!("the winner is listed: {shared:?}"));
        assert_eq!(winner.cells[2], "", "the winner's shadow column is empty");
        for loser in shared.iter().filter(|row| row.cells[0] != winner_label) {
            assert_eq!(
                loser.cells[2], winner_label,
                "the beaten copy names the winner"
            );
        }

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// #847: the tools tab is the LIVE roster, and a bridged tool reports the server it came from
    /// rather than pretending to be built in.
    #[test]
    #[cfg(feature = "tui")]
    fn a_tool_row_names_the_server_a_bridged_tool_came_from() {
        let rows = tool_rows();
        assert!(!rows.is_empty(), "the roster is never empty");
        // `Bash` is the session's own, so its From cell is `built-in`.
        let bash = rows.iter().find(|row| row.name == "Bash").unwrap();
        assert_eq!(bash.cells[0], "built-in");
        // Every row has the tab's three cells after the name (From, What it does, Loaded).
        assert!(rows.iter().all(|row| row.cells.len() == 3));
        // Rows are sorted, so the tab is stable across opens.
        let mut names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        let sorted = {
            let mut n = names.clone();
            n.sort_unstable();
            n
        };
        names.dedup();
        assert_eq!(names, sorted, "rows come out sorted");
    }

    /// #847: `x` hides a server for the session and `x` again shows it — the toggle must be its own
    /// inverse, or a re-enabled server could never come back.
    #[test]
    #[cfg(feature = "tui")]
    fn an_mcp_toggle_hides_and_restores_the_same_server() {
        mcp_toggle("scratch-server");
        assert!(mcp_disabled().iter().any(|n| n == "scratch-server"));
        mcp_toggle("scratch-server");
        assert!(!mcp_disabled().iter().any(|n| n == "scratch-server"));
    }

    /// #847: `l` reports the last measured failure, and says so plainly when none has happened
    /// (there is no log file to tail, so an empty string would read as a broken log).
    #[test]
    #[cfg(feature = "tui")]
    fn mcp_log_reports_the_last_error_or_its_absence() {
        assert!(mcp_log("never-tried").contains("no failure recorded this session"));
        mcp_record("tried", Some("spawn failed: ENOENT".into()));
        assert!(mcp_log("tried").contains("spawn failed: ENOENT"));
        mcp_record("tried", None);
        assert!(mcp_log("tried").contains("no failure recorded"));
    }

    /// #847: the counts cover every tab, not just the open one — the header shows all four.
    #[test]
    #[cfg(feature = "tui")]
    fn menu_counts_covers_every_tab() {
        let home = scratch("counts-home");
        let cwd = scratch("counts-cwd");
        let counts = menu_counts(&home, &cwd, &[], &[]);
        assert_eq!(counts.len(), jack_tui::asset_menu::Tab::ALL.len());
        assert!(
            counts
                .iter()
                .any(|(tab, n)| *tab == jack_tui::asset_menu::Tab::Tools && *n > 0),
            "the tool roster is counted, not reported as zero: {counts:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// #356: a plugin excluded in this project is LISTED and marked off — never silently absent —
    /// and the `--json` document carries the same boolean the text suffix shows.
    #[test]
    fn a_disabled_in_project_row_stays_listed_and_is_marked_in_text_and_json() {
        let rows = vec![
            Row {
                name: "acme:reviewer".to_string(),
                source: "plugin:acme".to_string(),
                path: PathBuf::from("<plugin>").join("agents/acme-reviewer.md"),
                shadowed_by: None,
                description: "reviews a change".to_string(),
                disabled_in_project: true,
            },
            Row {
                name: "solo".to_string(),
                source: "built-in".to_string(),
                path: PathBuf::from("<built-in>/solo"),
                shadowed_by: None,
                description: "always on".to_string(),
                disabled_in_project: false,
            },
        ];
        let text = render(Kind::Agents, &rows, 100);
        let row = text
            .lines()
            .find(|line| line.contains("reviewer"))
            .unwrap_or_else(|| panic!("the excluded plugin's agent is still listed:\n{text}"));
        assert!(
            row.contains("(disabled in this project)"),
            "the row carries the project-disable suffix: {row}"
        );
        assert!(
            !text
                .lines()
                .find(|line| line.contains("solo"))
                .unwrap_or_default()
                .contains("disabled in this project"),
            "a non-excluded row is not marked: {text}"
        );

        let doc = json_document(Kind::Agents, &rows);
        let items = doc["items"].as_array().expect("items is an array");
        let excluded = items
            .iter()
            .find(|item| item["name"] == "acme:reviewer")
            .expect("the excluded plugin's agent is in the JSON");
        assert_eq!(excluded["disabled_in_project"], true);
        let kept = items
            .iter()
            .find(|item| item["name"] == "solo")
            .expect("the non-excluded row is in the JSON");
        assert_eq!(kept["disabled_in_project"], false);
    }

    /// #356: the exclusion record keys on the manifest NAME after `plugin:`; no other source label
    /// (`user`, `project`, `squire`, `squire-plugin:<version>`) may match a plugin exclusion.
    #[test]
    fn an_excluded_name_matches_only_the_plugin_source_label_it_names() {
        let excluded = vec!["acme".to_string()];
        assert!(source_is_excluded("plugin:acme", &excluded));
        assert!(!source_is_excluded("plugin:other", &excluded));
        assert!(!source_is_excluded("user", &excluded));
        assert!(!source_is_excluded("squire", &excluded));
        assert!(!source_is_excluded("squire-plugin:0.9.18", &excluded));
        assert!(!source_is_excluded("built-in", &excluded));
    }

    /// #356: end to end through `skills_rows` — a plugin skill whose manifest name is in
    /// `.jack/exclude-plugins` gets the disabled-in-project flag; the row stays in the listing.
    #[test]
    fn a_project_exclusion_marks_a_plugin_skill_row_but_keeps_it_listed() {
        let home = scratch("excl-skills-home");
        let cwd = scratch("excl-skills-cwd");
        let plugin_root = cwd.join("plugin-acme");
        let manifest_dir = plugin_root.join(crate::plugin_ident::MANIFEST_DIR);
        std::fs::create_dir_all(&manifest_dir).unwrap();
        std::fs::write(
            manifest_dir.join(crate::plugin_ident::PLUGIN_FILE),
            r#"{"name":"acme","version":"1.0.0"}"#,
        )
        .unwrap();
        write_skill(&plugin_root.join("skills"), "deploy", "deploy");
        std::fs::create_dir_all(cwd.join(jack_config::PROJECT_SETTINGS_DIR)).unwrap();
        std::fs::write(
            cwd.join(jack_config::PROJECT_SETTINGS_DIR)
                .join("exclude-plugins"),
            "acme\n",
        )
        .unwrap();

        let rows = skills_rows(&home, &cwd, &[plugin_root]);
        let deploy = rows
            .iter()
            .find(|row| row.source == "plugin:acme" && row.name.ends_with("deploy"))
            .unwrap_or_else(|| panic!("the plugin skill is still listed: {rows:?}"));
        assert!(
            deploy.disabled_in_project,
            "the excluded plugin's skill is marked off: {deploy:?}"
        );
        // A non-excluded layer is not marked.
        assert!(
            rows.iter()
                .filter(|row| row.source != "plugin:acme")
                .all(|row| !row.disabled_in_project),
            "only the excluded plugin's rows are marked: {rows:?}"
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&cwd);
    }
}
