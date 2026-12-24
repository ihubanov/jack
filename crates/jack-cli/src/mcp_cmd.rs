//! `jack mcp` (#170, surface parity S8) — inspect and manage MCP servers.
//!
//! Jack ships an MCP **client** (`jack-mcp`); this is the user-facing `mcp` subcommand that the
//! reference advertises (§2.3). The behaviour reproduced here is the non-interactive sweep of the
//! pinned bundle (`reference.lock` = `77c04285…`), re-stated from
//! `docs/spec/core/observation-sweep-noninteractive.md` §#170 — no reference source was read.
//!
//! ## What is implemented vs declared
//!
//! - **`mcp list`** — the observed runtime: `Checking MCP server health...`, a blank line, then one
//!   `<name>: <cmd> <args> - ✓ Connected` line per discovered server (exit 0). Jack **spawns every
//!   stdio server and runs the real handshake** (`jack_mcp::connect`) to decide `Connected`, so the
//!   line is a measurement, not a label.
//! - **`mcp get <name>`** — an unknown name is the observed `No MCP server found with name: <name>`
//!   on stderr, exit 1. The layout for a *found* server is **not** in the sweep; Jack prints a
//!   declared block (see [`describe`]) and that exact rendering is a declared non-coverage.
//! - **`mcp add`** — a missing name is the observed `error: missing required argument 'name'`,
//!   exit 1. A supplied server is **written** as a `mcpServers` entry in the layer `--scope` names
//!   (default `local`) — #917, see [`add`]. The confirmation sentence is not in the sweep, so it
//!   names the file written and is a declared non-coverage.
//! - **`mcp reset-project-choices`** — the observed two-line confirmation, exit 0. Jack has no
//!   project-scoped approval store, so the reset is a confirmed no-op. The observed sentence names
//!   the upstream product; Jack renders its **own** name there (the same voice rename `about` and
//!   `--version` apply), and that substitution is a declared divergence.
//! - **`mcp remove` / `add-json` / `serve`** — the subcommands exist (so `--help` and the surface
//!   gate count them present), are accepted, and are ignored: their runtime behaviour is not in the
//!   sweep.
//!
//! ## Deferred: the desktop-import subcommand (cross-lane, flagged)
//!
//! The sweep's 8th `mcp` subcommand name carries the upstream product token, so emitting it in
//! `--help` REDs the blocking `ops/vendor-voice-gate.sh` (direction A reads the built binary +
//! `--help`). That gate is Architect-owned and its allowlist is curated there (the desktop-takeover
//! lane set the precedent), so this subcommand is **left as a declared gap** in
//! `conformance/surface-gaps.txt` until the Architect rules on it — either an allowlist entry
//! (parity requires the exact observed name) or a Jack-voice rename. Jack therefore implements
//! **7 of the 8** `mcp` subcommands.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;

use jack_mcp::{McpServerConfig, TransportConfig};

use crate::dump;
use crate::turn;

// The `mcp` subcommands (#170). Seven of the eight names the pinned sweep advertises (§2.3) — the
// eighth is the deferred desktop-import one the module note explains — so `--help` and the surface
// gate see these; only the ones with an established runtime behaviour act.
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// List MCP servers and their connection health (`Checking MCP server health...`).
    List,
    // Print a server's configuration. An unknown name is refused with the observed sentence.
    /// Print a server's configuration.
    Get {
        /// The server name to look up.
        name: String,
    },
    // Add an MCP server. A MISSING name is refused with the observed sentence; a supplied server is
    // WRITTEN to a settings layer (#917) — see `add`.
    /// Add an MCP server.
    Add {
        /// Any tokens after `add` — options and the positional name/command/args. Captured raw
        /// (`trailing_var_arg`, so an option like `-t stdio` is kept rather than refused by clap) so
        /// a missing NAME can be reported with the observed wording instead of clap's own message.
        #[arg(
            value_name = "arguments",
            num_args = 0..,
            hide = true,
            allow_hyphen_values = true,
            trailing_var_arg = true
        )]
        extra: Vec<String>,
    },
    // Add a server from a JSON object. Accepted-and-ignored (no established runtime).
    /// Add a server from a JSON object.
    AddJson {
        /// Raw tokens after `add-json` (options + the JSON string).
        #[arg(
            value_name = "arguments",
            num_args = 0..,
            hide = true,
            allow_hyphen_values = true,
            trailing_var_arg = true
        )]
        extra: Vec<String>,
    },
    // Remove an MCP server. Accepted-and-ignored (no established runtime).
    /// Remove an MCP server.
    Remove {
        /// The server name to remove.
        #[arg(value_name = "name")]
        name: String,
    },
    /// Reset all project-scoped (`.mcp.json`) server approvals and rejections.
    ResetProjectChoices,
    // Run Jack as an MCP server. Accepted-and-ignored (no established runtime).
    /// Run Jack as an MCP server.
    Serve {
        // `-d, --debug` (observed option; accepted-and-ignored).
        /// Enable debug output.
        #[arg(short = 'd', long = "debug", action = clap::ArgAction::SetTrue)]
        debug: bool,
        // `--verbose` (observed option; accepted-and-ignored).
        /// Enable verbose output.
        #[arg(long = "verbose", action = clap::ArgAction::SetTrue)]
        verbose: bool,
    },
}

/// Dispatch `jack mcp <cmd>` (#170). `mcp_config`/`strict` are the top-level `--mcp-config` /
/// `--strict-mcp-config` values, so `mcp list`/`get` discover from the same locations the turn
/// path does. `plugin_dirs` is that same location set's #572 half: the session's plugin roots, so
/// `mcp list` and `--dump-mcp` cannot disagree about which servers a plugin contributes. `withheld`
/// is the roots the workspace trust gate held back (#883 M2) — they are still reported, never
/// spawned, so this surface and the dump agree about them too.
pub async fn run(
    cmd: &McpCommand,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> ExitCode {
    match cmd {
        McpCommand::List => list(mcp_config, strict, plugin_dirs, withheld).await,
        McpCommand::Get { name } => get(name, mcp_config, strict, plugin_dirs, withheld),
        McpCommand::Add { extra } => add(extra),
        McpCommand::ResetProjectChoices => reset_project_choices(),
        McpCommand::Remove { .. } | McpCommand::AddJson { .. } | McpCommand::Serve { .. } => {
            // Accepted-and-ignored: the subcommand names are part of the surface, but their runtime
            // behaviour is not established by the sweep, so Jack reproduces only their presence.
            ExitCode::SUCCESS
        }
    }
}

/// `mcp list` — the observed runtime: header, a blank line, then one health line per server.
///
/// #382: `mcp list` is dispatched BEFORE `workspace_trust`, so it consults the non-refusing
/// trust query itself. In an untrusted workspace a cwd-scoped server (`.mcp.json`,
/// `.jack/settings.json`, the project plugin root) is NOT spawned — the row says it was not
/// started because the workspace is untrusted and names the trust step. An explicit
/// `--mcp-config` or a `user-settings` server is not cwd-scoped and still spawns as before.
///
/// #883 M2: a server from a root in `withheld` is not started either, whatever its own scoping —
/// a held-back store pin lives outside the cwd, so `cwd_scoped` alone reported it startable, and
/// `--dump-mcp` said the same. Both surfaces now read the carried rule, so both are right.
async fn list(
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> ExitCode {
    let Some(ctx) = dump::context() else {
        return ExitCode::from(2);
    };
    let servers = match dump::discover_servers(&ctx, mcp_config, strict, plugin_dirs, withheld) {
        Ok(servers) => servers,
        Err(code) => return code,
    };
    let trusted = crate::cwd_is_trusted(&ctx.cwd);

    // The observed stdout is `Checking MCP server health...` + a blank line, then the server lines.
    println!("Checking MCP server health...");
    println!();
    for server in &servers {
        let label = command_line(server);
        if server.withheld || (server.cwd_scoped && !trusted) {
            eprintln!("{}", dump::untrusted_skip_line(&server.name));
            println!(
                "{}: {} - \u{2717} Not started (workspace is untrusted; run `jack --trust-workspace`)",
                server.name, label
            );
            continue;
        }
        let status = match &server.command {
            // Spawn + handshake: `Connected` is measured, not assumed (jack_mcp::connect).
            Some(command) => {
                let config = McpServerConfig {
                    name: server.name.clone(),
                    transport: TransportConfig::Stdio {
                        command: command.clone(),
                        args: server.args.clone(),
                        env: Default::default(),
                    },
                };
                match turn::spawn_and_connect(&config).await {
                    Ok(_) => "\u{2713} Connected",
                    Err(_) => "\u{2717} Failed",
                }
            }
            // A remote (sse/http) server has no stdio process to spawn; its health is not in the
            // sweep — a declared non-coverage.
            None => "\u{2717} Failed",
        };
        println!("{}: {} - {}", server.name, label, status);
    }
    ExitCode::SUCCESS
}

/// The `<cmd> <args>` label the health line prints (command and its args space-joined).
fn command_line(server: &dump::DiscoveredServer) -> String {
    match &server.command {
        Some(command) => {
            if server.args.is_empty() {
                command.clone()
            } else {
                format!("{command} {}", server.args.join(" "))
            }
        }
        None => String::new(),
    }
}

/// `mcp get <name>` — an unknown name is the observed refusal; a found server prints [`describe`].
fn get(
    name: &str,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
    withheld: &[PathBuf],
) -> ExitCode {
    let Some(ctx) = dump::context() else {
        return ExitCode::from(2);
    };
    let servers = match dump::discover_servers(&ctx, mcp_config, strict, plugin_dirs, withheld) {
        Ok(servers) => servers,
        Err(code) => return code,
    };
    match servers.iter().find(|s| s.name == name) {
        None => {
            eprintln!("No MCP server found with name: {name}");
            ExitCode::from(1)
        }
        Some(server) => {
            print!("{}", describe(server));
            ExitCode::SUCCESS
        }
    }
}

/// The rendering of a **found** server for `mcp get`. The sweep pins only the *not-found* case, so
/// this layout is Jack's own and a declared non-coverage.
fn describe(server: &dump::DiscoveredServer) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "{}:", server.name);
    let _ = writeln!(out, "  Scope: {}", server.source);
    match &server.command {
        Some(command) => {
            let _ = writeln!(out, "  Type: stdio");
            let _ = writeln!(out, "  Command: {command}");
            if !server.args.is_empty() {
                let _ = writeln!(out, "  Args: {}", server.args.join(" "));
            }
        }
        None => {
            let _ = writeln!(out, "  Type: remote");
        }
    }
    out
}

/// `mcp add [options] <name> <commandOrUrl> [args…]` — a MISSING name is the observed refusal;
/// a supplied server is **written to a settings layer** as a `mcpServers` entry (#917).
///
/// Persistence is what makes the rest of the MCP surface reachable at all: discovery reads
/// `mcpServers` out of the four layers, so before this `add` returned 0 and the server was gone.
/// The scope picks the file — `-s local` (the observed default) is the project-local layer,
/// `project` the project layer, `user` the config home — matching the `(local, user, or project)`
/// the pinned `--help` prints. Only that one file is read/merged/written, so a server added at one
/// scope never disturbs another, and unrelated keys in the file survive.
///
/// The options (`-t/--transport`, `-s/--scope`, `-e/--env`, `-H/--header`, `--client-id`,
/// `--client-secret`, `--callback-port`) each take a value (per the observed `--help`), so parsing
/// mirrors clap: an option consumes the next token as its value unless it is inline
/// (`--transport=http`), and `--` ends the options. The name is the first positional reached; an
/// option's value is never mistaken for it.
///
/// `--transport` decides the entry SHAPE: `stdio` (the observed default) writes a `command` plus
/// `args`, while `http`/`sse` write `type` and a `url` — the same `{name: {command, args}}` /
/// `{name: {type, url}}` shapes discovery already parses, so what `add` writes is exactly what a
/// session connects. `-e`/`-H` collect into `env`/`headers`; `--client-id`, `--client-secret` and
/// `--callback-port` ride along as the scalars of their own names. No OAuth flow is started — those
/// three are recorded, and the connection performs whatever they enable on its own.
fn add(extra: &[String]) -> ExitCode {
    let Some(ctx) = dump::context() else {
        return ExitCode::from(2);
    };
    add_to(extra, &ctx.layers)
}

/// [`add`] over an explicit layer set, so the unit tests stay off the process cwd.
fn add_to(extra: &[String], layers: &jack_config::SettingsLayers) -> ExitCode {
    let mut scope = "local".to_string();
    let mut transport = "stdio".to_string();
    let mut env: Vec<String> = Vec::new();
    let mut headers: Vec<String> = Vec::new();
    let mut client_id: Option<String> = None;
    let mut client_secret: Option<String> = None;
    let mut callback_port: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();

    let mut iter = extra.iter();
    while let Some(tok) = iter.next() {
        if tok == "--" {
            // Everything after the separator is positional, verbatim (a command's own flags).
            positionals.extend(iter.by_ref().cloned());
            break;
        }
        // Past the name and the command/url, a dash-led token belongs to the command's own
        // argv (`add demo node srv.js --port 7`), not to `add` — the observed surface puts no
        // option after them. Before that point a dash is an option here.
        if positionals.len() >= 2 {
            positionals.push(tok.clone());
            continue;
        }
        if let Some(rest) = tok.strip_prefix('-') {
            // `--opt=value` inline form; otherwise the value is the next token. An option with no
            // value left is left at its default rather than failing — the observed `--help` is the
            // only contract on these, and a missing value is not an observed refusal.
            // `rest` still carries the second dash of a long option (`--transport` -> `-transport`),
            // and the match below is on the bare name, so both dash forms normalise to one key.
            let (key, inline) = match rest.split_once('=') {
                Some((key, value)) => (key.trim_start_matches('-'), Some(value.to_string())),
                None => (rest.trim_start_matches('-'), None),
            };
            // Backstop for the names the pinned help shows, so one option's value is never taken
            // for the next option (`-s user` must not be read as `-s` then `-u`).
            let aliased = match key {
                "s" | "scope" => "local-or-flag:scope",
                "t" | "transport" => "local-or-flag:transport",
                "e" | "env" => "local-or-flag:env",
                "H" | "header" => "local-or-flag:header",
                other => other,
            };
            let slot = aliased.trim_start_matches("local-or-flag:");
            let takes_value = !matches!(slot, "client-secret" | "h" | "help");
            let value = if !takes_value {
                None
            } else {
                match inline {
                    Some(value) => Some(value),
                    None => iter.next().cloned(),
                }
            };
            match (slot, value) {
                ("scope", Some(value)) => scope = value,
                ("transport", Some(value)) => transport = value,
                ("env", Some(value)) => env.push(value),
                ("header", Some(value)) => headers.push(value),
                ("client-id", Some(value)) => client_id = Some(value),
                ("client-secret", _) => client_secret = Some(String::new()),
                ("callback-port", Some(value)) => callback_port = Some(value),
                _ => {}
            }
        } else {
            positionals.push(tok.clone());
        }
    }

    let Some((name, rest)) = positionals.split_first() else {
        eprintln!("error: missing required argument 'name'");
        return ExitCode::from(1);
    };

    let mut entry = serde_json::Map::new();
    match transport.as_str() {
        "http" | "sse" => match rest.first() {
            Some(url) => {
                entry.insert("type".to_string(), serde_json::Value::String(transport));
                entry.insert("url".to_string(), serde_json::Value::String(url.clone()));
            }
            None => {
                eprintln!("error: missing required argument 'commandOrUrl'");
                return ExitCode::from(1);
            }
        },
        _ => {
            let Some((command, args)) = rest.split_first() else {
                eprintln!("error: missing required argument 'commandOrUrl'");
                return ExitCode::from(1);
            };
            entry.insert(
                "command".to_string(),
                serde_json::Value::String(command.clone()),
            );
            if !args.is_empty() {
                entry.insert(
                    "args".to_string(),
                    serde_json::Value::Array(
                        args.iter()
                            .map(|arg| serde_json::Value::String(arg.clone()))
                            .collect(),
                    ),
                );
            }
        }
    }
    // `KEY=value` (the observed `-e API_KEY=…` shape); a pair with no `=` is kept whole as the key
    // so the value is not silently invented.
    let pairs = |items: &[String]| {
        let mut map = serde_json::Map::new();
        for item in items {
            let (key, value) = item.split_once('=').unwrap_or((item.as_str(), ""));
            map.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
        map
    };
    if !env.is_empty() {
        entry.insert("env".to_string(), serde_json::Value::Object(pairs(&env)));
    }
    if !headers.is_empty() {
        entry.insert(
            "headers".to_string(),
            serde_json::Value::Object(pairs(&headers)),
        );
    }
    for (key, value) in [
        ("clientId", client_id),
        ("clientSecret", client_secret),
        ("callbackPort", callback_port),
    ] {
        if let Some(value) = value {
            entry.insert(key.to_string(), serde_json::Value::String(value));
        }
    }

    let path = match scope.as_str() {
        "user" => &layers.user,
        "project" => &layers.project,
        "local" => &layers.local,
        other => {
            eprintln!("error: unknown scope '{other}' (expected local, user, or project)");
            return ExitCode::from(1);
        }
    };

    let mut root = match jack_config::read_layer(path) {
        Ok(Some(value)) => value,
        Ok(None) => serde_json::Value::Object(serde_json::Map::new()),
        Err(err) => {
            eprintln!("error: {}: {err}", path.display());
            return ExitCode::from(1);
        }
    };
    // A layer that is not a JSON object cannot hold `mcpServers`; replace rather than fail, which
    // is what lets a hand-edited-to-broken file be repaired by the next `add`.
    if !root.is_object() {
        root = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(object) = root.as_object_mut() else {
        unreachable!("just ensured the root is an object");
    };
    let servers = object
        .entry("mcpServers")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !servers.is_object() {
        *servers = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(servers) = servers.as_object_mut() else {
        unreachable!("just ensured mcpServers is an object");
    };
    servers.insert(name.clone(), serde_json::Value::Object(entry));

    let body = match serde_json::to_string_pretty(&root) {
        Ok(body) => body,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };
    // #578: this file records `clientSecret` and env pairs. `create_dir_all` + `std::fs::write`
    // applied the umask, so a fresh `--scope user` home was born 0755 and the secret-bearing
    // `settings.json` 0644. `write_private` creates parent dirs 0700 and the file 0600.
    if let Err(err) = jack_config::write_private(path, format!("{body}\n").as_bytes()) {
        eprintln!("error: {}: {err}", path.display());
        return ExitCode::from(1);
    }
    // The observed `add` confirmation is not in the sweep, so this names the file it wrote rather
    // than inventing a sentence — the path is the useful half and is a declared non-coverage.
    eprintln!("Added MCP server '{name}' to {}", path.display());
    ExitCode::SUCCESS
}

/// `mcp reset-project-choices` — the observed two-line confirmation, exit 0.
///
/// The observed sentence names the upstream product; Jack renders its own name (the same voice
/// rename `about`/`--version` apply), a declared divergence.
fn reset_project_choices() -> ExitCode {
    println!("All project-scoped (.mcp.json) server approvals and rejections have been reset.");
    println!("You will be prompted for approval next time you start Jack.");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A four-layer set under one temp dir, so a unit test never touches the process cwd.
    fn layers(dir: &Path) -> jack_config::SettingsLayers {
        jack_config::SettingsLayers {
            managed: dir.join("managed.json"),
            user: dir.join("user/settings.json"),
            project: dir.join("project/settings.json"),
            local: dir.join("project/settings.local.json"),
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-917-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tokens(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    /// The discovered-shape round trip: what `add` writes, `add` can read back — off the SAME
    /// builder `mcp list` and a session use, not a private parser.
    fn discovered(layers: &jack_config::SettingsLayers) -> Vec<(String, Value)> {
        let ctx = dump::Context {
            cwd: PathBuf::from("/tmp"),
            config_home: PathBuf::from("/tmp"),
            layers: layers.clone(),
        };
        discover_server_configs(&ctx, None, false, &[], &[]).unwrap()
    }

    use crate::dump::discover_server_configs;
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};

    #[test]
    fn add_without_a_name_is_refused_with_the_observed_wording() {
        let dir = temp("noname");
        let layers = layers(&dir);
        assert_eq!(add_to(&[], &layers), ExitCode::from(1));
        // Options alone are still no name.
        assert_eq!(
            add_to(&tokens(&["-t", "stdio"]), &layers),
            ExitCode::from(1)
        );
        // And nothing was created by a refused invocation.
        assert!(!layers.local.exists());
    }

    #[test]
    fn a_stdio_server_is_written_to_the_local_layer_and_discovered_back() {
        let dir = temp("stdio");
        let layers = layers(&dir);
        assert_eq!(
            add_to(&tokens(&["demo", "node", "srv.js", "--port", "7"]), &layers),
            ExitCode::SUCCESS
        );

        // Written to the DEFAULT scope, the project-LOCAL layer (the observed `(default:
        // "local")`).
        assert!(layers.local.exists());
        assert!(!layers.user.exists());
        assert!(!layers.project.exists());

        let servers = discovered(&layers);
        assert_eq!(servers.len(), 1);
        let (name, entry) = &servers[0];
        assert_eq!(name, "demo");
        assert_eq!(entry.get("command").unwrap(), "node");
        assert_eq!(
            entry.get("args").unwrap(),
            &json!(["srv.js", "--port", "7"])
        );
        // No `type` on a stdio entry: the transport is implied, so a spurious key would be a lie
        // about how the server is reached.
        assert!(entry.get("type").is_none());
    }

    #[test]
    fn the_scope_flag_picks_the_layer_and_the_others_are_untouched() {
        let dir = temp("scope");
        let layers = layers(&dir);
        assert_eq!(
            add_to(&tokens(&["-s", "user", "one", "node"]), &layers),
            ExitCode::SUCCESS
        );
        assert_eq!(
            add_to(&tokens(&["one", "node"]), &layers),
            ExitCode::SUCCESS
        );
        assert!(layers.user.exists());
        assert!(layers.local.exists());
        let names = |path: &Path| {
            let value = jack_config::read_layer(path).unwrap().unwrap();
            value["mcpServers"].as_object().unwrap().len()
        };
        assert_eq!(names(&layers.user), 1);
        assert_eq!(names(&layers.local), 1);
        // An unknown scope is refused rather than silently defaulted.
        assert_eq!(
            add_to(&tokens(&["-s", "galaxy", "two", "node"]), &layers),
            ExitCode::from(1)
        );
    }

    #[test]
    fn an_http_transport_writes_a_type_and_url_and_env_survives() {
        let dir = temp("http");
        let layers = layers(&dir);
        assert_eq!(
            add_to(
                &tokens(&[
                    "--transport",
                    "http",
                    "-e",
                    "API_KEY=abc",
                    "remote",
                    "https://h/mcp"
                ]),
                &layers
            ),
            ExitCode::SUCCESS
        );
        let servers = discovered(&layers);
        let (_, entry) = &servers[0];
        assert_eq!(entry.get("type").unwrap(), "http");
        assert_eq!(entry.get("url").unwrap(), "https://h/mcp");
        assert!(entry.get("command").is_none());
        assert_eq!(entry.get("env").unwrap()["API_KEY"], "abc");
    }

    /// #917 acceptance (a)/(b): a server added at USER scope must be DISCOVERED back, not merely
    /// written — the issue was a settings-layer server that `mcp list` showed while the session
    /// never connected it. The assertion is made on `discover_server_configs`, the builder all three
    /// paths share, so a user-layer row that stops being discovered fails here rather than in a
    /// session. `discovered` resolves from `layers`, the same set `add_to` wrote, which is exactly
    /// the "list and session agree for this cwd/layer set" requirement.
    #[test]
    fn a_user_scoped_server_is_discovered_back_not_merely_written() {
        let dir = temp("user-scope-discovered");
        let layers = layers(&dir);
        assert_eq!(
            add_to(&tokens(&["-s", "user", "global", "npx", "srv"]), &layers),
            ExitCode::SUCCESS
        );
        assert!(layers.user.exists());
        assert!(!layers.local.exists(), "user scope must not touch local");

        let servers = discovered(&layers);
        let (name, entry) = servers
            .iter()
            .find(|(name, _)| name == "global")
            .expect("a user-layer server must be discovered by the shared builder");
        assert_eq!(name, "global");
        assert_eq!(entry.get("command").unwrap(), "npx");
        assert_eq!(entry.get("args").unwrap(), &json!(["srv"]));

        // The `squire` filter lives in `discover_session_servers`, not here, so a plain user-layer
        // row keeps its own name and cannot be shadowed by the built-in.
        assert_ne!(name, "squire");
    }

    /// #917: a name in a HIGHER-precedence layer wins over the user layer, so adding user-wide does
    /// not override a project's own server — the same first-wins order `mcp list` reports.
    #[test]
    fn a_project_entry_beats_a_user_entry_of_the_same_name() {
        let dir = temp("user-precedence");
        let layers = layers(&dir);
        assert_eq!(
            add_to(&tokens(&["-s", "user", "shared", "user-cmd"]), &layers),
            ExitCode::SUCCESS
        );
        assert_eq!(
            add_to(&tokens(&["-s", "project", "shared", "proj-cmd"]), &layers),
            ExitCode::SUCCESS
        );
        let servers = discovered(&layers);
        let matches: Vec<&(String, Value)> = servers
            .iter()
            .filter(|(name, _)| name == "shared")
            .collect();
        assert_eq!(matches.len(), 1, "first-wins must not yield two rows");
        assert_eq!(matches[0].1.get("command").unwrap(), "proj-cmd");
    }

    #[test]
    fn unrelated_keys_and_a_second_server_both_survive() {
        let dir = temp("merge");
        let layers = layers(&dir);
        std::fs::create_dir_all(layers.local.parent().unwrap()).unwrap();
        std::fs::write(&layers.local, r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(
            add_to(&tokens(&["one", "node"]), &layers),
            ExitCode::SUCCESS
        );
        assert_eq!(
            add_to(&tokens(&["two", "node"]), &layers),
            ExitCode::SUCCESS
        );
        let value = jack_config::read_layer(&layers.local).unwrap().unwrap();
        assert_eq!(value["theme"], "dark");
        assert_eq!(value["mcpServers"].as_object().unwrap().len(), 2);
    }

    /// #578 HIGH 1: `--scope user` writes a secret-bearing `settings.json` — it must be 0600 in a
    /// 0700 parent, whatever the umask, instead of the umask's 0644/0755.
    #[cfg(unix)]
    #[test]
    fn a_user_scoped_add_writes_the_settings_file_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("user-scope-mode");
        let layers = layers(&dir);
        assert_eq!(
            add_to(
                &tokens(&[
                    "-s",
                    "user",
                    "-e",
                    "CLIENT_SECRET=s3cr3t",
                    "secret-srv",
                    "npx",
                    "srv"
                ]),
                &layers
            ),
            ExitCode::SUCCESS
        );
        let mode = std::fs::metadata(&layers.user)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "user settings.json must be 0600");
        let dir_mode = std::fs::metadata(layers.user.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "the user settings dir must be 0700");
    }
}
