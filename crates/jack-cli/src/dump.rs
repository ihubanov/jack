//! Hidden, test-only surfaces (#56): `jack --dump-config <key>` and `jack --dump-mcp [--json]`.
//!
//! These are siblings of `--invoke-tool` (#46): absent from `--help`, present in the default
//! build, and **exit 2 on a harness/usage error** (unknown key, unreadable input) while exit 0
//! means the surface produced an answer. They exist so the conformance harnesses can gate
//! config-resolution and MCP-discovery behavior from the outside.
//!
//! ## What is implemented from the spec
//!
//! * `--dump-config <key>` resolves a top-level settings key through the **established**
//!   precedence (`docs/spec/config/config-resolution.md` §2.1), highest first: `--settings` (CLI),
//!   then **local** (`<cwd>/.claude-local/settings.local.json`), then **project**
//!   (`<cwd>/.claude-local/settings.json`), then **user** (`<config-home>/settings.json`). The
//!   resolved value is printed as a **bare string** (no JSON quoting) followed by a newline — the
//!   fixture compares stdout exactly. The **managed** layer's position is *not* established (§2.1)
//!   and is deliberately not consulted.
//! * `--dump-mcp [--json]` discovers `mcpServers` entries. The `mcpServers` **shape** and the
//!   locations that carry it are established (`docs/spec/mcp/mcp-client.md` §1: a
//!   `name → {command,args} | {type,url}` map declared in `.mcp.json`-style files, in
//!   `settings.json`, and via `--mcp-config`). Full discovery **precedence** across sources is
//!   pending jack-spec #58; the ordering below is provisional and flagged as a gap.
//!
//! ## Clean-room note
//!
//! Everything here is reproduced from the spec pages and captured fixtures, never from the
//! reference source tree.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jack_config::{read_layer, read_mcp_servers, resolve_config_home, SettingsLayers};
use serde_json::{json, Value};

/// The cwd + resolved settings-layer paths every dump surface needs.
struct Context {
    cwd: PathBuf,
    layers: SettingsLayers,
}

/// Resolve the cwd, `$HOME`, and the four settings-layer paths. `None` (with a diagnostic) when
/// the environment is unusable — a harness error, so the caller exits 2.
fn context() -> Option<Context> {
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
    let config_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let config_home = resolve_config_home(config_dir.as_deref(), &home);
    let layers = SettingsLayers::resolve(&cwd, &config_home);
    Some(Context { cwd, layers })
}

/// `jack --dump-config <key> [--settings <file-or-json>]`.
///
/// Resolve `<key>` across the settings layers in precedence order and print the winning value
/// as a bare string + newline. Exit 2 when the key is absent from every layer, when a layer is
/// malformed, or when `--settings` cannot be parsed.
pub fn dump_config(key: &str, settings: Option<&str>) -> ExitCode {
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
    let mut ordered: Vec<Value> = Vec::new();
    if let Some(value) = cli_settings {
        ordered.push(value);
    }
    for (label, path) in [
        ("local", &ctx.layers.local),
        ("project", &ctx.layers.project),
        ("user", &ctx.layers.user),
    ] {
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
struct DiscoveredServer {
    name: String,
    source: &'static str,
    command: Option<String>,
    args: Vec<String>,
}

/// `jack --dump-mcp [--json] [--mcp-config <json-or-file>]`.
///
/// Discover `mcpServers` from the spec-established locations and print them. With `--json` the
/// output is a JSON array of `{name, source, command, args}`; without it, one tab-separated line
/// per server. Exit 2 on a malformed `--mcp-config`.
pub fn dump_mcp(json_out: bool, mcp_config: Option<&str>) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    // Discovery order — **provisional pending #58**. It uses the established settings precedence
    // (local > project > user, §2.1) and treats `--mcp-config` as highest (CLI input, §1); the
    // rank of a project `.mcp.json` relative to the settings layers is *not* established.
    let sources: Vec<(&'static str, PathBuf)> = vec![
        ("local-settings", ctx.layers.local.clone()),
        ("project-settings", ctx.layers.project.clone()),
        ("project-mcp-file", ctx.cwd.join(".mcp.json")),
        ("user-settings", ctx.layers.user.clone()),
    ];

    let mut found: Vec<DiscoveredServer> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    // `--mcp-config` first (highest precedence): a JSON string or a file with an `mcpServers` map.
    if let Some(raw) = mcp_config {
        let root = match parse_json_or_file(raw) {
            Ok(value) => value,
            Err(err) => {
                eprintln!(
                    "error: --mcp-config is neither valid JSON nor a readable JSON file: {err}"
                );
                return ExitCode::from(2);
            }
        };
        append_servers(&mut found, &mut seen, "cli", servers_map(&root));
    }

    for (source, path) in sources {
        let map = match read_mcp_servers(&path) {
            Ok(map) => map,
            Err(err) => {
                eprintln!(
                    "error: cannot read MCP servers from {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        };
        append_servers(&mut found, &mut seen, source, map);
    }

    found.sort_by(|a, b| a.name.cmp(&b.name));

    if json_out {
        let array: Vec<Value> = found
            .iter()
            .map(|server| {
                json!({
                    "name": server.name,
                    "source": server.source,
                    "command": server.command,
                    "args": server.args,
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
    ExitCode::SUCCESS
}

/// Append servers from a raw `mcpServers` map, skipping names already seen (first source wins).
fn append_servers(
    found: &mut Vec<DiscoveredServer>,
    seen: &mut Vec<String>,
    source: &'static str,
    map: Option<std::collections::BTreeMap<String, Value>>,
) {
    let Some(map) = map else {
        return;
    };
    for (name, config) in map {
        if seen.iter().any(|s| s == &name) {
            continue;
        }
        seen.push(name.clone());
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
        found.push(DiscoveredServer {
            name,
            source,
            command,
            args,
        });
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
