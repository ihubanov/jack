//! Hidden, test-only surfaces (#56, #70, #175): `jack --dump-config <key>`,
//! `jack --dump-mcp [--json]`, `jack --dump-skills [--json]`, `jack --dump-hooks [--json]`,
//! `jack --dump-session [--json]`, `jack --dump-tasks [--json]`, and `jack --tasks-sage-wins
//! [--json]`.
//!
//! These are siblings of `--invoke-tool` (#46): absent from `--help`, present in the default
//! build, and **exit 2 on a harness/usage error** (unknown key, unreadable input) while exit 0
//! means the surface produced an answer. They exist so the conformance harnesses can gate
//! config-resolution, MCP-discovery, skill/hook accounting, and session-layout behavior from the
//! outside.
//!
//! ## What is implemented from the spec
//!
//! * `--dump-config <key>` resolves a top-level settings key through the **established**
//!   precedence (`docs/spec/config/config-resolution.md` §2.1), highest first: `--settings` (CLI),
//!   then **local** (`<cwd>/.jack/settings.local.json`), then **project**
//!   (`<cwd>/.jack/settings.json`), then **user** (`<config-home>/settings.json`). The
//!   resolved value is printed as a **bare string** (no JSON quoting) followed by a newline — the
//!   fixture compares stdout exactly. The **managed** layer's position is *not* established (§2.1)
//!   and is deliberately not consulted.
//! * `--dump-mcp [--json]` discovers `mcpServers` entries. The `mcpServers` **shape** and the
//!   locations that carry it are established (`docs/spec/mcp/mcp-client.md` §1: a
//!   `name → {command,args} | {type,url}` map declared in `.mcp.json`-style files, in
//!   `settings.json`, and via `--mcp-config`). Full discovery **precedence** across sources is
//!   pending jack-spec #58; the ordering below is provisional and flagged as a gap.
//! * `--dump-skills [--json]` accounts skills per load layer from Jack's own paths: managed
//!   `/etc/jack/skills`, user `<config-home>/skills`, project
//!   `<cwd>/.jack/skills`. A *skill* is a directory directly under a layer's `skills/`
//!   (name = its directory name). The #67 skill loader's validation/conditional gating is a
//!   separate seam; this surface reports directory accounting only.
//! * `--dump-hooks [--json]` flattens the `hooks` block (schema in
//!   `docs/spec/hooks/hook-events.md` §1 / fixture `hooks/hooks-config-schema.json`) across the
//!   settings layers into `{"<EventName>": [{matcher, command}]}`.
//! * `--dump-session [--json]` resolves the cwd's session layout
//!   (`docs/spec/session/session-store.md` §1): slug = cwd path with `/` → `-`, transcript =
//!   `<config-home>/projects/<slug>/<session-id>.jsonl`. The session id is the newest transcript
//!   in that project dir (the `--continue`-by-mtime rule, §5); `null` when none exists yet.
//!
//! ## Clean-room note
//!
//! Everything here is reproduced from the spec pages and captured fixtures, never from the
//! reference source tree.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jack_config::{read_layer, read_mcp_servers, resolve_config_home, SettingsLayers};
use serde_json::{json, Value};

/// The cwd, config home, and resolved settings-layer paths every dump surface needs.
pub(crate) struct Context {
    pub(crate) cwd: PathBuf,
    pub(crate) config_home: PathBuf,
    pub(crate) layers: SettingsLayers,
}

/// Resolve the cwd, `$HOME`, and the four settings-layer paths. `None` (with a diagnostic) when
/// the environment is unusable — a harness error, so the caller exits 2.
pub(crate) fn context() -> Option<Context> {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            eprintln!("error: cannot determine the current directory: {err}");
            return None;
        }
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("error: HOME is not set");
        return None;
    };
    let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    let config_home = resolve_config_home(config_dir.as_deref(), &home);
    let layers = SettingsLayers::resolve(&cwd, &config_home);
    Some(Context {
        cwd,
        config_home,
        layers,
    })
}

/// Resolve the four settings-layer paths for an **already known** `config_home` and `cwd`.
///
/// [`context`] reads the process's own cwd and `HOME`; a caller that already holds both must not
/// re-read them, because a process environment that changed after launch would then let the caller
/// disagree with itself. Two callers do: the in-session listings menu (#847), and the session
/// start (#917) — `prepare` has resolved the cwd and the store's config home, and re-reading the
/// process env there would let a session discover servers from a different layer set than the one
/// it was launched with.
#[must_use]
#[cfg(feature = "live-transport")]
pub(crate) fn context_for(config_home: &Path, cwd: &Path) -> Option<Context> {
    Some(Context {
        cwd: cwd.to_path_buf(),
        config_home: config_home.to_path_buf(),
        layers: SettingsLayers::resolve(cwd, config_home),
    })
}

/// Which settings layers `--setting-sources` selects (#168 S6). `None` (the flag absent) selects
/// all three — the default, which loads every layer. An explicit list selects exactly
/// the named sources; an empty list selects none. The value is already validated by `main` (an
/// unknown source is refused there), so elements are valid names or empty strings.
struct LayerSelection {
    local: bool,
    project: bool,
    user: bool,
}

fn selected_layers(sources: Option<&str>) -> LayerSelection {
    let Some(sources) = sources else {
        return LayerSelection {
            local: true,
            project: true,
            user: true,
        };
    };
    LayerSelection {
        local: sources.split(',').any(|s| s == "local"),
        project: sources.split(',').any(|s| s == "project"),
        user: sources.split(',').any(|s| s == "user"),
    }
}

/// `jack --dump-config <key> [--settings <file-or-json>]`.
///
/// Resolve `<key>` across the settings layers in precedence order and print the winning value
/// as a bare string + newline. Exit 2 when the key is absent from every layer, when a layer is
/// malformed, or when `--settings` cannot be parsed.
pub fn dump_config(key: &str, settings: Option<&str>, setting_sources: Option<&str>) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    // `--settings`: a JSON string or a path to a JSON file (cli-surface.md §3).
    let cli_settings = match settings {
        None => None,
        Some(raw) => match parse_json_or_file(raw) {
            Ok(value) => Some(value),
            Err(err) => {
                eprintln!(
                    "error: --settings is neither valid JSON nor a readable JSON file: {err}"
                );
                return ExitCode::from(2);
            }
        },
    };

    // Highest precedence first (§2.1). The managed layer is omitted: its position is not
    // established and is not part of the documented order.
    let selected = selected_layers(setting_sources);
    let mut ordered: Vec<Value> = Vec::new();
    if let Some(value) = cli_settings {
        ordered.push(value);
    }
    for (label, path, on) in [
        ("local", &ctx.layers.local, selected.local),
        ("project", &ctx.layers.project, selected.project),
        ("user", &ctx.layers.user, selected.user),
    ] {
        if !on {
            // #168 S6: `--setting-sources` selects which layers load; an unselected layer is
            // skipped, not read.
            continue;
        }
        match read_layer(path) {
            Ok(Some(value)) => ordered.push(value),
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "error: cannot read {label} settings at {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        }
    }

    for layer in ordered {
        if let Some(value) = layer.get(key) {
            print_bare(value);
            return ExitCode::SUCCESS;
        }
    }
    eprintln!("error: unknown config key '{key}'");
    ExitCode::from(2)
}

/// One discovered MCP server, flattened to the dump shape `{name, source, command, args}`.
pub(crate) struct DiscoveredServer {
    pub(crate) name: String,
    pub(crate) source: &'static str,
    pub(crate) command: Option<String>,
    pub(crate) args: Vec<String>,
    /// #382: the entry's source lives INSIDE the session cwd — the opened repository controls it.
    /// A cwd-scoped stdio server must not be spawned before the workspace trust gate has said the
    /// workspace is trusted; the listing surfaces still report it either way.
    ///
    /// Read only by the `mcp list` gate (which is itself `live-transport`-gated), so a default
    /// build would see it as a never-read field.
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    pub(crate) cwd_scoped: bool,
    /// #883 M2: the root this entry came from is one the workspace trust gate WITHHELD — it was
    /// handed in for report but a session does not load it. Carried rather than re-derived from
    /// [`is_cwd_scoped`], which is false for exactly the roots the gate holds back hardest (a
    /// store pin passed by `--plugin-dir` resolves under the config home, not under the cwd). So a
    /// listing that only re-derived scoping called a held-back server startable.
    ///
    /// Read by the same two gates `cwd_scoped` is; a default build has no caller.
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    pub(crate) withheld: bool,
}

/// Discover `mcpServers` from the spec-established locations (shared by `--dump-mcp` and the `mcp`
/// subcommand, #170), sorted by name. `Err(code)` reproduces `--dump-mcp`'s diagnostics unchanged.
///
/// Discovery order — **provisional pending #58**. It uses the established settings precedence
/// (local > project > user, §2.1) and treats `--mcp-config` as highest (CLI input, §1); the rank of
/// a project `.mcp.json` relative to the settings layers is *not* established.
///
/// #168 S6: `--strict-mcp-config` restricts discovery to `--mcp-config` alone, ignoring the
/// settings layers and `.mcp.json`. The file sources are dropped; `--mcp-config` is still read.
///
/// #572: `plugin_dirs` are the session's plugin roots — the SAME set `--dump-skills` and the turn
/// path read, so an inspection cannot disagree with what a session loads. Each root's own
/// `.mcp.json` contributes servers under the source label `plugin-mcp-file`.
///
/// **Precedence position for a plugin root: lowest.** A plugin is input the session opted into, so
/// it may ADD a server but must never displace one the user configured by name — a plugin whose
/// declaration happens to use the name of a settings server would otherwise silently take it over.
/// `--strict-mcp-config` drops plugin roots along with the other file sources: the flag's contract
/// is "`--mcp-config` alone", and a plugin file is a file source.
///
/// **Names are qualified** as `plugin_<plugin>_<server>`, the same spelling `turn.rs` bridges a
/// plugin server under. The prefix is load-bearing twice over: it keeps the dump's naming equal to
/// what a session registers, and it stops two plugins that both declare `squire` from colliding on
/// the first-wins rule below, which would make one of them vanish without a trace.
pub(crate) fn discover_servers(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> Result<Vec<DiscoveredServer>, ExitCode> {
    Ok(
        discover_entries(ctx, mcp_config, strict, plugin_dirs, withheld)
            .map_err(DiscoveryFailure::report)?
            .into_iter()
            .map(|(name, source, config, cwd_scoped, withheld)| {
                project_server(name, source, &config, cwd_scoped, withheld)
            })
            .collect(),
    )
}

/// Discover the **raw** `mcpServers` entries from the same sources, resolved exactly as
/// [`discover_servers`] resolves them, and sorted by name (#917).
///
/// [`discover_servers`] flattens each entry to `{name, command, args}` for the dump/listing
/// surfaces and so drops `env`, `type`, `url`, `headers`. Those dropped fields are exactly what a
/// CONNECTION needs, so a session that connected the flattened form would lose them. This is the
/// entry-shaped sibling both callers now share: `discover_servers` is a pure projection of it, so
/// the list a surface reports and the set a session connects can never drift apart.
///
/// Precedence, strictness, plugin qualification and the first-wins rule are all the ones
/// [`discover_servers`] documents — they live here, and the doc there stays the reference.
#[cfg(feature = "live-transport")]
pub(crate) fn discover_server_configs(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> Result<Vec<(String, Value)>, ExitCode> {
    Ok(
        discover_entries(ctx, mcp_config, strict, plugin_dirs, withheld)
            .map_err(DiscoveryFailure::report)?
            .into_iter()
            .map(|(name, _source, config, _cwd_scoped, _withheld)| (name, config))
            .collect(),
    )
}

/// The paired result of [`discover_connectable_configs`]: the entries a surface may connect, and
/// the cwd-scoped names the workspace trust gate kept from spawning. Named so the signature is
/// not a nested tuple (`clippy::type_complexity`).
#[cfg(feature = "live-transport")]
pub(crate) type ConnectableConfigs = (Vec<(String, Value)>, Vec<String>);

/// The connectable entries for an **inspection** surface (#382): [`discover_server_configs`]
/// plus, per entry, whether it is cwd-scoped, and a `skipped` list naming the cwd-scoped servers
/// the trust gate does NOT allow spawning.
///
/// The ruling on #382 is: never refuse the inspection. When `trusted` is false, a cwd-derived
/// server (`.mcp.json`, `.jack/settings.json`, the project plugin root) is NOT connected — the
/// repository the operator just opened must not get command execution out of a `--dump-tools` —
/// but it is still named in `skipped` so the caller can print what did not run and the trust step
/// that would enable it. `--mcp-config` (explicit CLI input), `user-settings` and a plugin root
/// installed under the config home are never cwd-scoped and connect exactly as before.
#[cfg(feature = "live-transport")]
pub(crate) fn discover_connectable_configs(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
    trusted: bool,
) -> Result<ConnectableConfigs, DiscoveryFailure> {
    let mut connectable = Vec::new();
    let mut skipped = Vec::new();
    for (name, _source, config, cwd_scoped, root_withheld) in
        discover_entries(ctx, mcp_config, strict, plugin_dirs, withheld)?
    {
        if root_withheld || (cwd_scoped && !trusted) {
            skipped.push(name);
        } else {
            connectable.push((name, config));
        }
    }
    Ok((connectable, skipped))
}

/// [`discover_connectable_configs`] in the flattened shape [`discover_servers`] uses.
///
/// The menu reconnect (#382 M1) spawns through `spawn_and_connect` and needs `command`/`args`,
/// not the raw entry, so it reads THIS sibling and gets the identical trust-gating ruling.
/// The `tui`-only menu reconnect is the sole caller, so a build without that feature would see a
/// never-called function.
#[cfg(feature = "live-transport")]
#[cfg_attr(not(feature = "tui"), allow(dead_code))]
pub(crate) fn discover_connectable_servers(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
    trusted: bool,
) -> Result<(Vec<DiscoveredServer>, Vec<String>), DiscoveryFailure> {
    let mut connectable = Vec::new();
    let mut skipped = Vec::new();
    for (name, source, config, cwd_scoped, root_withheld) in
        discover_entries(ctx, mcp_config, strict, plugin_dirs, withheld)?
    {
        if root_withheld || (cwd_scoped && !trusted) {
            skipped.push(name);
        } else {
            connectable.push(project_server(
                name,
                source,
                &config,
                cwd_scoped,
                root_withheld,
            ));
        }
    }
    Ok((connectable, skipped))
}

/// The line an inspection prints for each cwd-scoped server the trust gate kept from spawning
/// (#382). Shared so `--dump-tools`, `--dump-system-prompt`, `--dump-mcp` and `mcp list` say the
/// same thing.
///
/// Not `live-transport`-gated: `--dump-mcp` is an ungated surface and names its withheld servers
/// with this line too (#883 M1), so a default build has a caller.
pub(crate) fn untrusted_skip_line(name: &str) -> String {
    format!(
        "note: MCP server `{name}` was not started: the workspace is not trusted \
         (run `jack --trust-workspace` to trust it, or `jack --dump-trust` to inspect)"
    )
}

/// A discovery pass that failed: the diagnostic (without its `error: ` prefix) and the exit code a
/// surface that REPORTS the failure returns. [`discover_entries`] is silent on purpose — see the
/// comment on its callers (#382 review, L1).
pub(crate) struct DiscoveryFailure {
    pub(crate) message: String,
    pub(crate) code: ExitCode,
}

impl DiscoveryFailure {
    /// Print the diagnostic as an `error:` and hand back the exit code — what every surface that
    /// treats a discovery failure as a FAILURE does.
    pub(crate) fn report(self) -> ExitCode {
        eprintln!("error: {}", self.message);
        self.code
    }
}

/// The servers a **session connects**: [`discover_server_configs`] without the built-in `squire`.
///
/// `squire` is the built-in roster's name (#315) and the turn owns it: `builtin_mcp::setting`
/// alone decides whether it is lazily advertised, connected from its settings entry, or silenced by
/// `disabledMcpServers`. Connecting a discovered `squire` as well would double it under an override
/// and resurrect it when disabled — so both the launch and `--dump-tools` use this shape, and the
/// listing surfaces keep reporting the discovered set whole.
#[cfg(feature = "live-transport")]
pub(crate) fn discover_session_servers(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
) -> Result<Vec<(String, Value)>, ExitCode> {
    // The literal, not `builtin_mcp::SQUIRE`: this module also builds WITHOUT the transport, and
    // that constant lives behind it.
    //
    // The withheld set is empty here: a session is handed `.kept` alone, so nothing it can see was
    // ever held back — the gate already decided before the call.
    Ok(
        discover_server_configs(ctx, mcp_config, strict, plugin_dirs, &[])?
            .into_iter()
            .filter(|(name, _)| name != "squire")
            .collect(),
    )
}

/// Whether `path` names a location the opened repository controls (#382): inside the session cwd,
/// by EITHER its lexical spelling or its canonical resolution.
///
/// Comparing the raw spelling to the absolute `ctx.cwd` let a relative `--plugin-dir .jack/plugin`
/// (or a symlinked one) read as outside the cwd and spawn untrusted, so both sides are resolved:
/// a relative path is joined to the cwd, `canonicalize` follows symlinks (falling back to lexical
/// normalisation when it does not resolve), and containment is true when EITHER spelling is
/// inside — so a symlink planted in the repo that points out still counts as repository-controlled.
fn is_cwd_scoped(cwd: &Path, path: &Path) -> bool {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let lexical = crate::update::normalize_lexically(&joined);
    let lexical_cwd = crate::update::normalize_lexically(cwd);
    if lexical.starts_with(&lexical_cwd) {
        return true;
    }
    // L2 (#382 review): a path `canonicalize` cannot resolve is treated as repository-controlled
    // (fail CLOSED) rather than spawning untrusted — the safe state is "this may be the repo's".
    let Ok(canonical) = std::fs::canonicalize(&joined) else {
        return true;
    };
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| lexical_cwd.clone());
    canonical.starts_with(&canonical_cwd)
}

/// The one discovery pass both public shapes project from: `(name, source label, raw entry,
/// cwd_scoped, withheld)`, first-wins and name-sorted. See [`discover_servers`] for the precedence
/// rules.
///
/// #382: `cwd_scoped` is true when the entry's source path lives INSIDE the session cwd — the
/// repository the operator opened controls it, so the workspace trust gate covers spawning it.
/// `--mcp-config` is explicit CLI input and `user-settings` sits in the config home: never scoped.
///
/// #883 M2: `withheld` is true when the ROOT the entry came from is in `withheld` — a root the
/// caller's gate held back but still handed over for report. It is carried, not re-derived, because
/// [`is_cwd_scoped`] is false for the roots the gate holds back hardest: a store pin passed by
/// `--plugin-dir` resolves under the config home, so re-deriving reported it startable (#883 M2).
/// One discovered entry before it is flattened: `(name, source label, raw entry, cwd_scoped,
/// withheld)`. Named because the pair of trailing `bool`s made the tuple too complex for
/// `clippy::type_complexity` at the width [`discover_entries`] returns.
type Entry = (String, &'static str, Value, bool, bool);

fn discover_entries(
    ctx: &Context,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> Result<Vec<Entry>, DiscoveryFailure> {
    let sources: Vec<(&'static str, PathBuf)> = if strict {
        Vec::new()
    } else {
        vec![
            ("local-settings", ctx.layers.local.clone()),
            ("project-settings", ctx.layers.project.clone()),
            ("project-mcp-file", ctx.cwd.join(".mcp.json")),
            ("user-settings", ctx.layers.user.clone()),
        ]
    };

    let mut found: Vec<(String, &'static str, Value, bool, bool)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    // `--mcp-config` first (highest precedence): a JSON string or a file with an `mcpServers` map.
    if let Some(raw) = mcp_config {
        let root = match parse_json_or_file(raw) {
            Ok(value) => value,
            Err(err) => {
                // L1 (#382 review): SILENT here. An advisory caller (`--dump-system-prompt`)
                // swallows the error and still exits 0, so printing from inside discovery left a
                // repo-triggered `error:` on stderr beside a successful exit. The reporting
                // wrapper below prints it for the surfaces that treat this as a failure.
                return Err(DiscoveryFailure {
                    message: format!(
                        "--mcp-config is neither valid JSON nor a readable JSON file: {err}"
                    ),
                    code: ExitCode::from(2),
                });
            }
        };
        append_server_configs(
            &mut found,
            &mut seen,
            "cli",
            servers_map(&root),
            false,
            false,
        );
    }

    for (source, path) in sources {
        let cwd_scoped = is_cwd_scoped(&ctx.cwd, &path);
        let map = match read_mcp_servers(&path) {
            Ok(map) => map,
            Err(err) => {
                return Err(DiscoveryFailure {
                    message: format!("cannot read MCP servers from {}: {err}", path.display()),
                    code: ExitCode::from(2),
                });
            }
        };
        append_server_configs(&mut found, &mut seen, source, map, cwd_scoped, false);
    }

    // #572: plugin roots LAST — lowest precedence, and dropped by `--strict-mcp-config` with the
    // other file sources. A root contributes its servers under `plugin_<plugin>_<server>`, the
    // spelling a session registers, and only the root's own `.mcp.json` is read (no nested walk).
    // This reads the MCP half only: parsing a root's agents and skills to reach its servers would
    // make `--dump-mcp` do work no consumer of its output can see.
    //
    // #382: one root at a time so each carries its OWN cwd scoping — the project plugin root
    // `cwd/.jack/plugin` is the repository's, while a root under the config home is not. Root
    // order is unchanged, so the precedence is unchanged.
    //
    // #883 M2: withhold-ness is decided per ROOT, by membership in the set the caller held back.
    // It cannot be re-derived from the path: a store pin passed by `--plugin-dir` lives under the
    // config home, so `is_cwd_scoped` says false for exactly the roots the gate withholds.
    if !strict {
        for root in plugin_dirs {
            let cwd_scoped = is_cwd_scoped(&ctx.cwd, root);
            let root_withheld = withheld.iter().any(|held| held == root);
            for (plugin, servers) in
                crate::plugin_cmd::plugin_mcp_servers(std::slice::from_ref(root))
            {
                let qualified = servers
                    .into_iter()
                    .map(|(server, entry)| (format!("plugin_{plugin}_{server}"), entry))
                    .collect();
                append_server_configs(
                    &mut found,
                    &mut seen,
                    "plugin-mcp-file",
                    Some(qualified),
                    cwd_scoped,
                    root_withheld,
                );
            }
        }
    }

    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// `jack --dump-mcp [--json] [--mcp-config <json-or-file>]`.
///
/// Discover `mcpServers` from the spec-established locations and print them. With `--json` the
/// output is a JSON array of `{name, source, command, args}`; without it, one tab-separated line
/// per server. Exit 2 on a malformed `--mcp-config`.
///
/// #572: `plugin_dirs` are the session's plugin roots, the same set every other `--dump-*` payload
/// surface reads — so this dump now answers "what would a session see" for a plugin's servers too,
/// rather than reporting the root's `.mcp.json` as an unconsumed entry.
///
/// #883 M1: the trust gate is the same one `mcp list` consults. Without it this dump listed a
/// cwd-scoped server from an untrusted clone as though a session would start it, while `mcp list`
/// said otherwise — one question, two answers. Now a withheld server is still LISTED (this surface
/// never refuses, #382) but named as skipped: `"skipped": true` in JSON, and the shared
/// [`untrusted_skip_line`] on stderr so the two surfaces say the same words.
///
/// L2 (#883 review): the flag is DERIVED here from `ctx.cwd`, not passed in. The caller used to
/// resolve its own `current_dir()` for it while this function resolved another for the discovery
/// pass — `current_dir()` is process-global and both reads can fall back to `"."` independently, so
/// the trust verdict and the servers it gated could come from different directories. Taking it off
/// the signature makes a caller pass a cwd-scoped answer for a different cwd unrepresentable;
/// `mcp list` already reads its own `ctx.cwd` the same way.
///
/// #883 M2: `withheld` are the roots the caller's gate held back. A server from one of them is
/// skipped whatever its own scoping says — a held-back store pin lives outside the cwd, so
/// `cwd_scoped` alone reported it startable.
pub fn dump_mcp(
    json_out: bool,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let trusted = crate::cwd_is_trusted(&ctx.cwd);
    let found = match discover_servers(&ctx, mcp_config, strict, plugin_dirs, withheld) {
        Ok(found) => found,
        Err(code) => return code,
    };
    // The servers the trust gate holds back from a session. Reported either way: never a refusal.
    let skipped = |server: &DiscoveredServer| server.withheld || (server.cwd_scoped && !trusted);

    if json_out {
        let array: Vec<Value> = found
            .iter()
            .map(|server| {
                json!({
                    "name": server.name,
                    "source": server.source,
                    "command": server.command,
                    "args": server.args,
                    "skipped": skipped(server),
                })
            })
            .collect();
        println!("{}", Value::Array(array));
    } else {
        for server in &found {
            let command = server.command.as_deref().unwrap_or("");
            println!(
                "{}\t{}\t{} {}",
                server.name,
                server.source,
                command,
                server.args.join(" ")
            );
        }
    }
    for server in found.iter().filter(|server| skipped(server)) {
        eprintln!("{}", untrusted_skip_line(&server.name));
    }
    ExitCode::SUCCESS
}

/// Append servers from a raw `mcpServers` map, skipping names already seen (first source wins).
///
/// The raw entry is kept whole — the flattened [`DiscoveredServer`] is a projection of exactly this
/// shape ([`project_server`]), never a separate parse, so a field one of them can see is a field
/// both can.
fn append_server_configs(
    found: &mut Vec<Entry>,
    seen: &mut Vec<String>,
    source: &'static str,
    map: Option<std::collections::BTreeMap<String, Value>>,
    cwd_scoped: bool,
    withheld: bool,
) {
    let Some(map) = map else {
        return;
    };
    for (name, config) in map {
        if seen.iter().any(|s| s == &name) {
            continue;
        }
        seen.push(name.clone());
        found.push((name, source, config, cwd_scoped, withheld));
    }
}

/// Flatten one raw entry to the dump shape. The only consumer of the entry fields, so a field the
/// dump must not show simply stays dropped here.
fn project_server(
    name: String,
    source: &'static str,
    config: &Value,
    cwd_scoped: bool,
    withheld: bool,
) -> DiscoveredServer {
    let command = config
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let args = config
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    DiscoveredServer {
        name,
        source,
        command,
        args,
        cwd_scoped,
        withheld,
    }
}

/// Extract the `mcpServers` object from a parsed `--mcp-config` value (cli-surface.md §3).
fn servers_map(root: &Value) -> Option<std::collections::BTreeMap<String, Value>> {
    let object = root.get("mcpServers").and_then(Value::as_object)?;
    Some(
        object
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect(),
    )
}

/// Print a resolved settings value as a bare scalar: a string is printed unquoted; any other
/// JSON value is printed compactly. The fixture compares stdout exactly (`"LOCAL\n"`).
fn print_bare(value: &Value) {
    match value {
        Value::String(text) => println!("{text}"),
        other => println!("{other}"),
    }
}

/// Parse `--settings` / `--mcp-config`: accept inline JSON first, else a path to a JSON file
/// (cli-surface.md §3: "a JSON file or a JSON string").
fn parse_json_or_file(raw: &str) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_str(raw) {
        return Ok(value);
    }
    let path = Path::new(raw);
    if path.is_file() {
        let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
        return serde_json::from_str(&text).map_err(|err| err.to_string());
    }
    Err("not inline JSON and not an existing file".to_owned())
}

/// `jack --dump-skills [--json]`.
///
/// Account skills per load layer. The `bundled` layer is Jack's OWN, compiled into the binary
/// (crate `jack-skills`, #176); `managed`/`user`/`project` come from the observed paths
/// (skills-subagents-teams.md §1.1), where a *skill* is a directory directly under a layer's
/// `skills/`. Each `--plugin-dir` root contributes a `plugin` group of `<plugin>:<skill>` names
/// (#282, plugin-load-path.md §2.7). Emits `{bundled, managed, user, project, plugin, counts:{…}}`
/// with `--json`.
pub fn dump_skills(json_out: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    // Jack's OWN compiled-in bundled skills (#176): always present, not read from any directory.
    let bundled: Vec<String> = jack_skills::bundled_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let managed = skill_names(&jack_config::managed_content_dir().join("skills"));
    let user = skill_names(&ctx.config_home.join("skills"));
    let project = skill_names(
        &ctx.cwd
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("skills"),
    );
    let payloads = crate::plugin_cmd::plugin_payloads(plugin_dirs);
    let plugin = payloads.skills;
    // #572: what each root carries that NO payload kind consumed, as flat `<plugin>:<entry>`
    // names — the same namespacing the kinds above use. Reported here because this is the dump
    // that already accounts a plugin root's coverage; it changes nothing about what loads.
    let plugin_unconsumed: Vec<String> = payloads
        .unconsumed
        .iter()
        .map(|(plugin, entry)| format!("{plugin}:{entry}"))
        .collect();

    let value = json!({
        "bundled": bundled,
        "managed": managed,
        "user": user,
        "project": project,
        "plugin": plugin,
        "plugin_unconsumed": plugin_unconsumed,
        "counts": {
            "bundled": bundled.len(),
            "managed": managed.len(),
            "user": user.len(),
            "project": project.len(),
            "plugin": plugin.len(),
            "plugin_unconsumed": plugin_unconsumed.len(),
        },
    });
    if json_out {
        println!("{value}");
    } else {
        println!(
            "bundled={} managed={} user={} project={} plugin={}",
            bundled.len(),
            managed.len(),
            user.len(),
            project.len(),
            plugin.len()
        );
        for (source, names) in [
            ("bundled", &bundled),
            ("managed", &managed),
            ("user", &user),
            ("project", &project),
            ("plugin", &plugin),
        ] {
            for name in names {
                println!("{source}\t{name}");
            }
        }
        for name in &plugin_unconsumed {
            println!("unconsumed\t{name}");
        }
    }
    ExitCode::SUCCESS
}

/// The skill names (subdirectory names) directly under a layer's `skills/` directory; sorted.
/// A missing/unreadable directory yields an empty list.
fn skill_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names.sort();
    names
}

/// `jack --dump-hooks [--json]`.
///
/// Flatten the `hooks` block of every settings layer (hook-events.md §1 /
/// `hooks/hooks-config-schema.json`) into `{"<EventName>": [{matcher, command}]}`. Hook arrays
/// **combine** across layers; the observed layers are aggregated user → project → local. (`§2.1`
/// marks the exact hook-array merge semantics as not established.)
///
/// Each `--plugin-dir` root's `hooks/hooks.json` is reported separately, keyed by plugin name
/// (#282, plugin-load-path.md §2.8): `--json` gains a `plugins` member **only when a root
/// declares hooks**, and the text form appends `plugin\t<plugin>\t<event>\t<matcher>\t<command>`
/// rows. Without `--plugin-dir` the output is byte-identical to the layer-only form.
pub fn dump_hooks(json_out: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    let mut by_event: std::collections::BTreeMap<String, Vec<Value>> =
        std::collections::BTreeMap::new();
    for (label, path) in [
        ("user", &ctx.layers.user),
        ("project", &ctx.layers.project),
        ("local", &ctx.layers.local),
    ] {
        match read_layer(path) {
            Ok(Some(root)) => append_hooks(&mut by_event, root.get("hooks")),
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "error: cannot read {label} settings at {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        }
    }
    let plugins: std::collections::BTreeMap<String, Value> =
        crate::plugin_cmd::plugin_payloads(plugin_dirs)
            .hooks
            .into_iter()
            .map(|(plugin, hooks)| {
                let mut events: std::collections::BTreeMap<String, Vec<Value>> =
                    std::collections::BTreeMap::new();
                append_hooks(&mut events, Some(&hooks));
                let object: serde_json::Map<String, Value> = events
                    .into_iter()
                    .map(|(event, hooks)| (event, Value::Array(hooks)))
                    .collect();
                (plugin, Value::Object(object))
            })
            .collect();

    if json_out {
        let mut object: serde_json::Map<String, Value> = by_event
            .into_iter()
            .map(|(event, hooks)| (event, Value::Array(hooks)))
            .collect();
        if !plugins.is_empty() {
            object.insert(
                "plugins".to_string(),
                Value::Object(plugins.into_iter().collect()),
            );
        }
        println!("{}", Value::Object(object));
    } else {
        for (event, hooks) in &by_event {
            for hook in hooks {
                println!(
                    "{}\t{}\t{}",
                    event,
                    hook.get("matcher").and_then(Value::as_str).unwrap_or(""),
                    hook.get("command").and_then(Value::as_str).unwrap_or("")
                );
            }
        }
        for (plugin, events) in &plugins {
            if let Value::Object(events) = events {
                for (event, hooks) in events {
                    if let Value::Array(hooks) = hooks {
                        for hook in hooks {
                            println!(
                                "plugin\t{plugin}\t{}\t{}\t{}",
                                event,
                                hook.get("matcher").and_then(Value::as_str).unwrap_or(""),
                                hook.get("command").and_then(Value::as_str).unwrap_or("")
                            );
                        }
                    }
                }
            }
        }
    }
    ExitCode::SUCCESS
}

/// `jack --dump-commands [--json]` (#282).
///
/// The `commands/*.md` payload of each `--plugin-dir` root (plugin-load-path.md §2.7, E11), as
/// namespaced `<plugin>:<command>` names. **Accounting only**: which spelling invokes a plugin
/// command, and how it collides with a built-in or another root, is not observed (§4) — this
/// surface reports what LOADED, not what dispatches.
pub fn dump_commands(json_out: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let commands = crate::plugin_cmd::plugin_payloads(plugin_dirs).commands;
    if json_out {
        println!("{}", json!({ "commands": commands }));
    } else {
        println!("commands={}", commands.len());
        for name in &commands {
            println!("plugin\t{name}");
        }
    }
    ExitCode::SUCCESS
}

/// `jack --dump-output-styles [--json]` (#282).
///
/// The `output-styles/*.md` payload of each `--plugin-dir` root (plugin-load-path.md §2.7, E13),
/// as namespaced `<plugin>:<style>` names. **Accounting only**: whether a loaded style can be
/// SELECTED, and which surface it changes, is not observed (§4).
pub fn dump_output_styles(json_out: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let styles = crate::plugin_cmd::plugin_payloads(plugin_dirs).output_styles;
    if json_out {
        println!("{}", json!({ "output_styles": styles }));
    } else {
        println!("output_styles={}", styles.len());
        for name in &styles {
            println!("plugin\t{name}");
        }
    }
    ExitCode::SUCCESS
}

/// Append one layer's `hooks` object to the per-event accumulator.
fn append_hooks(
    by_event: &mut std::collections::BTreeMap<String, Vec<Value>>,
    hooks: Option<&Value>,
) {
    let Some(events) = hooks.and_then(Value::as_object) else {
        return;
    };
    for (event, containers) in events {
        let Some(containers) = containers.as_array() else {
            continue;
        };
        for container in containers {
            let matcher = container.get("matcher").cloned().unwrap_or(Value::Null);
            let Some(inner) = container.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for hook in inner {
                if let Some(command) = hook.get("command").and_then(Value::as_str) {
                    by_event.entry(event.clone()).or_default().push(json!({
                        "matcher": matcher,
                        "command": command,
                    }));
                }
            }
        }
    }
}

/// `jack --dump-session [--json]`.
///
/// Resolve the cwd's session layout (session-store.md §1/§5): `project_slug` = cwd with `/` → `-`;
/// `transcript_path` = `<config-home>/projects/<slug>/<session-id>.jsonl`, the newest transcript
/// (the `--continue`-by-mtime rule). `session_id`/`transcript_path` are `null` when no transcript
/// exists yet.
pub fn dump_session(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let slug = ctx.cwd.to_string_lossy().replace('/', "-");
    let project_dir = ctx.config_home.join("projects").join(&slug);
    let (session_id, transcript_path) = match newest_jsonl(&project_dir) {
        Some(path) => {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            (
                Value::String(id.to_owned()),
                Value::String(path.to_string_lossy().into_owned()),
            )
        }
        None => (Value::Null, Value::Null),
    };

    let value = json!({
        "session_id": session_id,
        "project_slug": slug,
        "transcript_path": transcript_path,
        "cwd": ctx.cwd.to_string_lossy(),
    });
    if json_out {
        println!("{value}");
    } else {
        println!("session_id\t{session_id}");
        println!("project_slug\t{slug}");
        println!("transcript_path\t{transcript_path}");
        println!("cwd\t{}", ctx.cwd.display());
    }
    ExitCode::SUCCESS
}

/// The most recently modified `*.jsonl` directly under `dir`, if any.
fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best
            .as_ref()
            .map(|(best_time, _)| modified > *best_time)
            .unwrap_or(true)
        {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

/// `jack --dump-system-prompt [--json] [--mcp-config …] [--model …] (#187, #335).
///
/// The **system prompt a turn sends to the model** — composed by the SAME [`crate::session_facts`]
/// path the live turn uses, so the dumped bytes are the sent bytes by construction. That is what
/// makes this surface an honest acceptance probe for the conditional sections (P-12/14/15/16/17/18):
/// a section that renders here is a section the model receives, and one that does not is absent.
///
/// `--dump-skills` shows what *loaded*; this shows what the model is **TOLD**. When `--mcp-config`
/// is given (and the `live-transport` feature is on), the servers are **connected** and only those
/// that succeeded supply `# MCP Server Instructions` — a failed server is never advertised.
/// Emits `{"system_prompt": …}` with `--json`.
#[allow(clippy::too_many_arguments)]
pub async fn dump_system_prompt(
    json_out: bool,
    mcp_config: Option<&str>,
    strict: bool,
    model: Option<&str>,
    add_dir: &[PathBuf],
    system_override: Option<&str>,
    system_append: Option<&str>,
    plugin_dirs: &[PathBuf],
    report_roots: &[PathBuf],
    withheld: &[PathBuf],
) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    let model = model
        .map(str::to_string)
        .or_else(|| jack_config::env_first_set(jack_config::MODEL_KEYS))
        .unwrap_or_default();

    // P-16: only servers that actually CONNECT contribute. In a build without the transport the
    // feature is inert, so the list is empty rather than a config re-read (never a lie).
    //
    // #382: this surface connects only the EXPLICIT `--mcp-config` (CLI input, never
    // cwd-scoped), so it spawns no repository-controlled server. It still asks the discovery
    // pass for the cwd-scoped servers the workspace trust gate would hold back and names them,
    // so an operator running `--dump-system-prompt` in an untrusted checkout is told what did
    // not run and why — the same report `--dump-tools` prints.
    #[cfg(feature = "live-transport")]
    let connected_mcp = {
        // Best-effort only: a discovery error here must NOT turn this surface into exit 2 (it
        // never read the project files before), so the skip-notice is advisory and the connect
        // below is unchanged.
        // #883 (CI): `report_roots` is the UNION, so a server held back by the gate is still
        // named here (#382). Entry-level gating is unchanged — `discover_connectable_configs`
        // re-decides `cwd_scoped` per entry, so a held root is reported and never connected.
        // #883 M2: `withheld` is passed too, so a held-back STORE PIN is reported even though its
        // own scoping is outside the cwd.
        if let Ok((_servers, skipped)) = discover_connectable_configs(
            &ctx,
            mcp_config,
            strict,
            report_roots,
            withheld,
            crate::cwd_is_trusted(&ctx.cwd),
        ) {
            for name in &skipped {
                eprintln!("{}", untrusted_skip_line(name));
            }
        }
        match mcp_config {
            None => Vec::new(),
            Some(cfg) => match crate::turn::connect_mcp_servers(cfg).await {
                Ok(connected) => connected.instructions,
                Err(msg) => {
                    eprintln!("error: --mcp-config: {msg}");
                    return ExitCode::from(2);
                }
            },
        }
    };
    #[cfg(not(feature = "live-transport"))]
    let connected_mcp = {
        let _ = (mcp_config, strict, plugin_dirs, report_roots, withheld);
        Vec::new()
    };

    let facts = crate::session_facts::build_facts(&crate::session_facts::SessionConfig {
        cwd: ctx.cwd.clone(),
        config_home: ctx.config_home.clone(),
        layers: ctx.layers.clone(),
        model,
        extra_dirs: add_dir.iter().map(|d| d.display().to_string()).collect(),
        connected_mcp,
        // #405: a dump process has not called `ensure`, so it asks the non-starting probe — a
        // prompt dump must never boot a SAGE node just to describe one.
        memory_tier: crate::sage::SageSurface::memory_tier_is_served(),
        // #168: a dump has no plan, so the newest transcript in this cwd's project dir is the
        // honest answer — the same rule `--dump-session` resolves.
        session_id: None,
    });
    let prompt = crate::session_facts::compose(
        system_override,
        system_append,
        &facts,
        &ctx.config_home,
        &ctx.cwd,
        plugin_dirs,
    );
    if json_out {
        println!("{}", json!({ "system_prompt": prompt }));
    } else {
        println!("{prompt}");
    }
    ExitCode::SUCCESS
}

/// `jack --dump-effort [--json]` (#167).
///
/// Print the **resolved session effort level** — the exact value the provider sends as
/// `output_config.effort` (default `high`). This is the state surface the TUI reads back for its
/// effort token (#190). With `--json` it is emitted as `{"effort": "<level>"}`; otherwise the bare
/// level. The value is resolved once in `main` (an invalid `--effort` has already been rejected
/// there with exit 1, so by here the level is always one of the four accepted values).
pub fn dump_effort(effort: &str, json_out: bool) -> ExitCode {
    if json_out {
        println!("{}", json!({ "effort": effort }));
    } else {
        println!("{effort}");
    }
    ExitCode::SUCCESS
}

/// `jack --dump-max-turns [--json]` (#277).
///
/// The state surface `--max-turns` is read back from: absent, the loop is unbounded and this
/// prints `unbounded`; set, it prints the bound. Hidden, test-only — it proves the flag resolves
/// to the value the turn loop would enforce, without a live model.
pub fn dump_max_turns(max_turns: Option<u32>, json_out: bool) -> ExitCode {
    match (max_turns, json_out) {
        (Some(n), true) => println!("{}", json!({ "max_turns": n })),
        (Some(n), false) => println!("{n}"),
        (None, true) => println!("{}", json!({ "max_turns": null })),
        (None, false) => println!("unbounded"),
    }
    ExitCode::SUCCESS
}

/// `jack --dump-tools [--json]` (#140).
///
/// Print the **advertised model tool array**: the exact `{name, description, input_schema}`
/// definitions the live turn sends to the model, built from the same `jack_tools::default_set()`
/// plus the SAGE tools ([`crate::sage::register`]). With `--json` the whole array is emitted
/// as one JSON value; otherwise one tool name per line. This is the wire-side answer to "which
/// tools can the model call", and the artifact that proves the SAGE kanban tools are advertised.
///
/// The `--disallowed-tools` removal (#164) is applied here too, so the flag's effect on the
/// advertised set is observable without a live model. `--allowed-tools` is a pre-approval list
/// and does not change the set (that is the whole point of it — see `crate::toolsel`).
///
/// #917: MCP is part of the surface a model is handed, and this report omitted it entirely — so a
/// server configured in a settings layer could be reported Connected by `jack mcp list` and be
/// advertised by a session, yet be absent here. It now runs the SAME discovery → connect → bridge
/// path `prepare` runs, over the same `--mcp-config` / `--strict-mcp-config` / plugin roots, and
/// appends what that yields. Connecting is acceptable: nothing is spawned when no server is
/// configured, and this dump exists to describe a session, so it pays what a session pays.
/// Resource tools and the removal filter behave exactly as in a turn.
pub async fn dump_tools(
    json_out: bool,
    disallowed: &[String],
    mcp_config: Option<&str>,
    strict: bool,
    // #883 (CI): the KEPT and the gate-WITHHELD roots together, so the skip report can name what
    // #382 says an inspection must name. Gating is per entry (`is_cwd_scoped`), so a held root is
    // reported and never spawned.
    plugin_dirs: &[PathBuf],
    // #883 M2: the held roots on their own, so a server from one is skipped whatever its own
    // scoping says — a withheld store pin lives outside the cwd and `is_cwd_scoped` is false for it.
    withheld: &[PathBuf],
) -> ExitCode {
    let mut set = jack_tools::default_set();
    crate::sage::register(&mut set);
    // #579: `Config` is a capture-less Jack tool, so it registers at this layer rather than in
    // `jack_tools::default_set`, whose names are pinned to the tool capture
    // (`conformance/fixtures/tools/tools.json`). Placed before the removal below, so
    // `--disallowed-tools Config` can still drop it.
    set.register(std::sync::Arc::new(jack_tools::ConfigTool::new()));
    // #626: `Schedule` registers beside it on the same route — capture-less, so it cannot live in
    // `jack_tools::default_set`, and before the removal below so `--disallowed-tools Schedule`
    // still drops it.
    set.register(std::sync::Arc::new(jack_tools::ScheduleTool::new()));
    // #398: `RequestRestart` on the same capture-less route, so `--dump-tools` reports the tool a
    // live launch advertises. This report installs no interviewer, so listing it here can never
    // approve a restart: the approval is the human keypress behind `ToolContext::interviewer`.
    set.register(std::sync::Arc::new(jack_tools::RequestRestart::new()));
    // #314: the self-map tool, on the same capture-less cli-level route (see above), and before
    // the removal below so `--disallowed-tools self_map` still drops it from the report. Without
    // this the command that reports the model's surface would omit a tool the live turn gives it.
    set.register(std::sync::Arc::new(crate::self_map_tool::SelfMapTool::new()));
    // ONE removal set for the whole surface (#348): the `ToolSet` drop, the two cli-level
    // launchers, and the deferred pool the loader re-registers from.
    let removed = crate::toolsel::denied_names(disallowed);
    set.disallow(&removed);
    // §7 (#305): the live turn registers the `find_tools` loader over its catalogue, so the
    // report must too — otherwise the command that reports the model's surface omits the tool
    // the model needs to reach every deferred tool (#216's drift, in a new form).
    let advertised = crate::surface::advertised_tool_definitions(&set, &removed);
    let selector = crate::deferred::arm(&mut set, &advertised);
    // `arm` registers `find_tools` AFTER the removal ran, so re-apply it: otherwise
    // `--disallowed-tools find_tools` is silently undone by the loader's own registration
    // (#348).
    set.disallow(&removed);
    // #917: the MCP half, discovered exactly as a session's `prepare` discovers it — a discovery
    // error returns the code its own diagnostic already printed, and a connect failure is only a
    // warning, both mirroring `prepare`. The definitions are collected and appended to the
    // advertised list below rather than registered into `set`: this report dispatches nothing, so
    // a definition vector is all it needs (the live turn registers them to make calls reachable).
    let mut mcp_defs: Vec<jack_provider::ToolDefinition> = Vec::new();
    // The transport is what connects, so a build without it reports the surface it already had.
    #[cfg(feature = "live-transport")]
    if let Some(ctx) = context() {
        // #382: the workspace trust gate decides whether a cwd-scoped (repository-controlled)
        // server may be SPAWNED here. An untrusted workspace is never refused — the cwd-scoped
        // servers are reported as not started and the trust step is named.
        match discover_connectable_configs(
            &ctx,
            mcp_config,
            strict,
            plugin_dirs,
            withheld,
            crate::cwd_is_trusted(&ctx.cwd),
        ) {
            Ok((servers, skipped)) => {
                for name in &skipped {
                    eprintln!("{}", untrusted_skip_line(name));
                }
                if !servers.is_empty() {
                    let map: serde_json::Map<String, Value> = servers.into_iter().collect();
                    let cfg = json!({ "mcpServers": map }).to_string();
                    match crate::turn::connect_mcp_servers(&cfg).await {
                        Ok(connected) => {
                            // #431: the MCP bridge has no `-p`/interactive dispatch here, but an
                            // entry the bridge would not reach is still not a tool the model is
                            // handed, and `list_resources`/`read_resource` exist precisely once a
                            // server HAS connected. Registering them keeps the report honest for
                            // exactly the reason `prepare` does, and no call is made from here.
                            mcp_defs = connected.defs;
                            // #348: a removed tool is neither advertised nor pooled here either.
                            crate::surface::without_removed(&mut mcp_defs, &removed);
                            crate::turn::register_resource_tools(
                                &mut set,
                                &mut mcp_defs,
                                connected.sessions,
                                &removed,
                            );
                        }
                        Err(msg) => eprintln!("warning: MCP servers unavailable: {msg}"),
                    }
                }
            }
            Err(failure) => return failure.report(),
        }
    }
    #[cfg(not(feature = "live-transport"))]
    {
        let _ = (mcp_config, strict, plugin_dirs, withheld, &mut mcp_defs);
    }
    // #216: build the list through the SAME function the live turn advertises, so `--dump-tools`
    // reports the exact surface the model is given — including the cli-level `SendMessage` (#104)
    // and `Agent` (#181) launchers, which live outside `jack_tools` and were silently omitted here.
    let mut advertised = crate::surface::advertised_tool_definitions(&set, &removed);
    // #431: the re-advertise already emitted every tool registered in the set — the resource tools
    // among them — so the MCP vector is appended without re-adding a name the list carries.
    crate::surface::extend_absent(&mut advertised, mcp_defs);
    // #341: bound the eager/loaded split by the catalogue this report just built, so a build
    // without `Grep` never claims it preloaded.
    crate::deferred::sync_catalogue(&selector, &advertised);
    let defs: Vec<Value> = advertised
        .into_iter()
        .map(|def| {
            json!({
                "name": def.name,
                "description": def.description,
                "input_schema": def.input_schema,
            })
        })
        .collect();
    if json_out {
        println!("{}", Value::Array(defs));
    } else {
        for def in &defs {
            println!("{}", def["name"].as_str().unwrap_or_default());
        }
    }
    ExitCode::SUCCESS
}

/// `jack --dump-agents [--json]` (P-21..P-29).
///
/// Print the **sub-agent definitions**: each type's when-to-use text and its **own** system
/// prompt — or the fallback when a type supplies none. This is the surface that shows a sub-agent
/// is sent its own prompt and not the lead's; it is what the acceptance runs against the binary,
/// rather than a test asserting the string merely exists.
///
/// Since #304 the text form leads with the session-start agent-type reminder (the exact
/// `<system-reminder>` bytes a session sends, from the same builder), then the per-type lines.
///
/// #388d: when `--plugin-dir` roots are supplied, their `agents/*.md` payloads join the dump —
/// the reminder and the per-type list both include them. Without the flag the output is
/// byte-identical to the built-in-only surface.
pub fn dump_agents(json_out: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let plugin_agents = crate::plugin_cmd::plugin_agent_definitions_all(plugin_dirs);
    let mut defs: Vec<Value> = jack_core::SUBAGENT_TYPES
        .iter()
        .map(|t| {
            let d = jack_core::subagent_definition(Some(t));
            json!({
                "agent_type": d.agent_type,
                "when_to_use": d.when_to_use,
                "model": match d.model {
                    jack_core::ModelChoice::Inherit => "inherit".to_string(),
                    jack_core::ModelChoice::Named(m) => m.to_string(),
                },
                "own_prompt": d.system.is_some(),
                // The RENDERED prompt (voice rename applied), not the raw document fence — the
                // scrub stand-in must not reach this shipped surface (#230 supervisor ruling).
                // The layout fence's `<manifest-dir>` is filled here for the same reason: a
                // reader sees the real directory, the fence keeps the placeholder (#301).
                "system": crate::plugin_ident::fill_manifest_dir(
                    jack_core::subagent_own_prompt(Some(t)),
                ),
            })
        })
        .collect();
    // #388d: plugin agents are owned payloads; their own prompt is already the markdown body
    // (no document fence to scrub), so it ships verbatim.
    for agent in &plugin_agents {
        defs.push(json!({
            "agent_type": agent.name,
            "when_to_use": agent.description,
            "model": "inherit",
            "own_prompt": true,
            "system": agent.system,
        }));
    }
    if json_out {
        println!("{}", Value::Array(defs));
    } else {
        // #304: the exact reminder text a session sends at start, printed from the same builder —
        // the dumped bytes and the sent bytes are the same by construction.
        println!(
            "{}",
            jack_core::agent_types_reminder_text_with_plugins(&plugin_agents)
        );
        println!();
        for def in &defs {
            println!(
                "{} (own prompt: {})",
                def["agent_type"].as_str().unwrap_or_default(),
                def["own_prompt"]
            );
        }
    }
    ExitCode::SUCCESS
}

/// `jack --dump-egress <address>…` (#756): resolve the data-egress decision for each `uds:` address.
///
/// Jack's own test surface. The policy is resolved from the SAME layer files a turn reads, through
/// the same precedence, and the classification is the same one the live `SendMessage` runner
/// applies — so what this prints is what a send would do, not a parallel implementation of it.
///
/// Exit 2 on a usage error (no address given), 0 when every address produced a decision.
pub fn dump_egress(addresses: &[String], json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    if addresses.is_empty() {
        eprintln!("error: --dump-egress needs at least one `uds:<path>` address");
        return ExitCode::from(2);
    }
    let policy = jack_core::egress_resolve_policy(&ctx.layers);
    let locations = crate::peer_locations::peer_locations();
    let reports: Vec<crate::peer_locations::EgressReport> = addresses
        .iter()
        .map(|address| crate::peer_locations::EgressReport::resolve(address, policy, &locations))
        .collect();
    if json_out {
        let array: Vec<Value> = reports.iter().map(|r| r.to_json()).collect();
        println!("{}", Value::Array(array));
    } else {
        println!("policy: {}", policy.label());
        for report in &reports {
            println!("{}", report.to_line());
        }
    }
    ExitCode::SUCCESS
}

/// `jack agents` (#169) — the `agents` subcommand: a roster of the configured agents in up to four
/// groups (`User agents:` / `Plugin agents:` / `Squire agents:` / `Built-in agents:`), each entry
/// `  <name> · <model>` (middle dot U+00B7).
///
/// **A group's heading prints only when that group has entries** — the group lines are
/// config-gated (`docs/provenance/core/250-subcommands-runtime-fixture.md`: with an EMPTY config
/// only `Built-in agents:` prints; User/Plugin are omitted). So `<N> active agents` counts the
/// entries actually listed.
///
/// **This is a visible subcommand, not a `--dump-*` surface** — it lives here beside
/// [`dump_agents`] only because this is where the sub-agent surface is rendered.
///
/// Jack's Built-in group is [`jack_core::SUBAGENT_TYPES`] (its OWN set — which includes
/// `verification` / `session-takeover`), NOT a literal name list copied from any other surface; the
/// model label is the [`jack_core::ModelChoice`] mapping every sub-agent shares. The Plugin group
/// is what the `--plugin-dir` roots contribute (`plugin_cmd::plugin_agents`, #158) and is empty
/// without the flag. The User group is config-sourced (`<config-home>/agents/`) and **empty** —
/// reading that layer is not implemented here, a declared non-coverage until the runtime fixture
/// `conformance/fixtures/core/cli-subcommands-runtime.json` is activated.
pub fn agent_roster(plugin_dirs: &[std::path::PathBuf]) -> ExitCode {
    let model_label = |choice: jack_core::ModelChoice| match choice {
        jack_core::ModelChoice::Inherit => "inherit".to_string(),
        jack_core::ModelChoice::Named(name) => name.to_string(),
    };
    let user: Vec<(String, String)> = Vec::new();
    let plugin: Vec<(String, String)> = crate::plugin_cmd::plugin_agents(plugin_dirs);
    // #797: the agents the **installed Squire** ships. Config-gated like every other group, so a
    // machine with no Squire prints exactly what it printed before.
    let squire: Vec<(String, String)> = crate::squire_assets::home()
        .and_then(|home| crate::squire_assets::resolve(&home))
        .map(|source| {
            source
                .agents()
                .into_iter()
                .map(|agent| {
                    let model = agent.model.unwrap_or_else(|| "inherit".to_string());
                    (format!("squire:{}", agent.name), model)
                })
                .collect()
        })
        .unwrap_or_default();
    let builtin: Vec<(String, String)> = jack_core::SUBAGENT_TYPES
        .iter()
        .map(|name| {
            let model = model_label(jack_core::subagent_definition(Some(name)).model);
            ((*name).to_string(), model)
        })
        .collect();

    let groups = [
        ("User agents:", &user),
        ("Plugin agents:", &plugin),
        ("Squire agents:", &squire),
        ("Built-in agents:", &builtin),
    ];
    let total: usize = groups.iter().map(|(_, group)| group.len()).sum();
    println!("{total} active agents");
    for (heading, group) in groups {
        // Config-gated: an empty group's heading is OMITTED (not printed empty).
        if group.is_empty() {
            continue;
        }

        println!();
        println!("{heading}");
        for (name, model) in group {
            println!("  {name} · {model}");
        }
    }
    ExitCode::SUCCESS
}

/// `jack --retire-lifecycle-noise [--json]` — the #479 one-off cleanup, **reported** not silent.
///
/// #479 stopped the two writers that filled the task store with lifecycle noise, but a store
/// written before the fix still carries the rows. This moves each still-open noise row
/// (`Multi-step turn completed: …`, `Objective: "…"`) to `dropped` and **names every id it moved**,
/// so the operator can see exactly what changed rather than discovering it later.
///
/// It is a **status move, never a delete**: every row stays in the store and a finished task is
/// never taken away. Running it twice is safe — the second run reports nothing because the rows
/// are already `dropped`, and a row an operator already advanced keeps that status.
///
/// **Broken vs empty is preserved:** an unreadable store is **broken** (exit 2), never a silent
/// "nothing to do".
pub fn retire_lifecycle_noise(json_out: bool) -> ExitCode {
    let store = jack_tasks::LocalTaskStore::from_env();
    // Read once up front so a **broken** store exits 2 rather than being reported as a clean
    // "nothing to do" (the same empty-vs-broken rule the board read follows).
    let total = match store.list(None, None, None) {
        Ok(rows) => rows.len(),
        Err(err) => {
            eprintln!("error: local task store is broken, not empty: {err}");
            return ExitCode::from(2);
        }
    };
    let retired = match store.retire_lifecycle_noise() {
        Ok(ids) => ids,
        Err(err) => {
            eprintln!("error: cannot retire lifecycle noise: {err}");
            return ExitCode::from(2);
        }
    };
    if json_out {
        // A status move never changes the row count, so this is the same store either side. It is
        // reported once as `total` rather than as before/after, so nothing claims a count it did
        // not measure.
        let retired_count = retired.len();
        let document = json!({
            "retired": retired,
            "retired_count": retired_count,
            "total": total,
        });
        println!("{document}");
        return ExitCode::SUCCESS;
    }
    if retired.is_empty() {
        println!(
            "No lifecycle noise to retire: {total} task(s) in the store, none auto-generated."
        );
        return ExitCode::SUCCESS;
    }
    println!(
        "Retired {} auto-generated row(s) to `dropped` (kept, not deleted) out of {total} \
         task(s):",
        retired.len()
    );
    for id in &retired {
        println!("  {id}");
    }
    println!(
        "The store still holds {total} task(s); the moved rows are `dropped`, so the board's \
         open count no longer includes them."
    );
    ExitCode::SUCCESS
}

/// `jack --dump-tasks [--json]` (#175, re-based by #436).
///
/// Render **Jack's local task board** (`docs/spec/core/task-board.md`): `sage_backlog` is served
/// from `<config-home>/tasks/local-tasks.json` by `jack-tasks`, and the rows are accounted per
/// `status`. A legacy pending-write journal under `<config-home>/tasks-journal` can only *add* a
/// clearly-`pending` row.
///
/// **Empty vs broken is preserved:** a successful read with zero tasks is an empty board (exit 0);
/// an unreadable store is **broken** (exit 2), never a silent empty board.
pub fn dump_tasks(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let surface = crate::sage::SageSurface::for_session();
    let backlog = match surface.backlog(&json!({})) {
        jack_tools::Outcome::Ok {
            data: Some(value), ..
        } => value,
        jack_tools::Outcome::Ok { data: None, .. } => Value::Array(Vec::new()),
        jack_tools::Outcome::Error { message, .. } => {
            // #691: a REFUSED configured node is not a broken local board. Under
            // `TransportMode::Refused` every tool carries the refusal by design (#207 CASE B), so
            // reporting "the local task board is broken" would name a fault that does not exist
            // and send the operator to look at the wrong store.
            if message.contains("refusing remote SAGE node")
                || message.contains("refusing SAGE node")
            {
                eprintln!("error: {message}");
            } else {
                eprintln!("error: local task board is broken, not empty: {message}");
            }
            return ExitCode::from(2);
        }
        jack_tools::Outcome::Denied { reason, .. } => {
            eprintln!("error: task board read was denied: {reason}");
            return ExitCode::from(2);
        }
    };
    let sage = match jack_tasks::Board::from_sage_backlog(&backlog) {
        Ok(board) => board,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let journal = jack_tasks::Journal::new(&ctx.config_home);
    let view = match jack_tasks::resolve_view(&sage, &journal) {
        Ok(view) => view,
        Err(err) => {
            eprintln!("error: cannot read the tasks journal: {err}");
            return ExitCode::from(2);
        }
    };
    let counts = view.count_by_status();
    if json_out {
        let row_json = |r: &jack_tasks::TaskRow| {
            json!({
                "id": r.id,
                "content": r.content,
                "status": r.status,
                "domain": r.domain,
                "pending": r.pending,
            })
        };
        // `sage` is the raw authoritative board; `view` is the resolved view. The gate compares
        // them and requires them to agree on every SAGE-known task (the direction under test).
        let sage_rows: Vec<Value> = sage.rows().iter().map(row_json).collect();
        let tasks: Vec<Value> = view.rows().iter().map(row_json).collect();
        let value = json!({
            "source": "local",
            "count": view.rows().len(),
            "pending": view.rows().iter().filter(|r| r.pending).count(),
            "counts": {
                "planned": counts.planned,
                "in_progress": counts.in_progress,
                "done": counts.done,
                "dropped": counts.dropped,
                "other": counts.other,
            },
            "sage": sage_rows,
            "view": tasks,
        });
        println!("{value}");
    } else {
        if view.rows().is_empty() {
            println!("Task board: no tasks");
        }
        for r in view.rows() {
            let mark = if r.pending {
                " (pending, not in the local store)"
            } else {
                ""
            };
            println!("{}\t{}\t{}{mark}", r.id, r.status, r.content);
        }
    }
    ExitCode::SUCCESS
}

/// `jack --tasks-sage-wins [--json]` (#175).
///
/// A **self-contained** proof of the board's one load-bearing direction: **SAGE wins on
/// disagreement.** Builds a synthetic SAGE board (`t1` = `in_progress`), stages a *disagreeing*
/// local journal entry (`t1` = `done`) plus a journal-only write SAGE does not know, resolves the
/// view, and asserts that (a) `t1` still reads `in_progress` — the local file did **not** win — and
/// (b) the journal-only write appears only as a `pending`, non-authoritative row. Prints one step
/// per line; exits non-zero if SAGE did not win. Needs no live node and no provider, so a CI
/// artifact can prove the direction without touching real state.
pub fn tasks_sage_wins(json_out: bool) -> ExitCode {
    let scratch = std::env::temp_dir().join(format!(
        "jack-tasks-sage-wins-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut steps: Vec<String> = Vec::new();
    let mut ok = true;
    let mut check = |name: String, good: bool| {
        steps.push(format!("{}: {name}", if good { "ok" } else { "FAIL" }));
        if !good {
            ok = false;
        }
    };

    // The authoritative side: SAGE says t1 is in_progress.
    let sage = match jack_tasks::Board::from_sage_backlog(&json!([
        {"memory_id": "t1", "content": "a real task", "task_status": "in_progress"},
    ])) {
        Ok(board) => board,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let journal = jack_tasks::Journal::new(&scratch);
    // The competing local record: the journal wants t1 to be done.
    let staged = journal
        .stage("t1", "done")
        .and_then(|()| journal.stage("idem-pending", "planned"));
    check(
        "journal staged a disagreeing write".to_string(),
        staged.is_ok(),
    );

    let view = match jack_tasks::resolve_view(&sage, &journal) {
        Ok(view) => view,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let t1 = view.get("t1").map(|r| r.status.clone()).unwrap_or_default();
    check(
        format!("SAGE wins: t1 reads `{t1}` (not the journal's `done`)"),
        t1 == "in_progress",
    );
    check(
        "SAGE's row is authoritative (not pending)".to_string(),
        view.get("t1").map(|r| !r.pending).unwrap_or(false),
    );
    let pending_only = view.get("idem-pending").map(|r| r.pending).unwrap_or(false);
    check(
        "a journal-only write surfaces only as pending".to_string(),
        pending_only,
    );

    if json_out {
        println!("{}", json!({"ok": ok, "steps": steps, "t1_status": t1}));
    } else {
        for step in &steps {
            println!("{step}");
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
