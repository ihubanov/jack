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
//!   exit 1. Persisting a new server to a config file is **not established** and Jack does not
//!   write it: a supplied server is accepted-and-ignored (the same non-coverage `--agent`/`--agents`
//!   took in #169).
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
    // accepted-and-ignored (persistence is a declared non-coverage).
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
/// `mcp list` and `--dump-mcp` cannot disagree about which servers a plugin contributes.
pub async fn run(
    cmd: &McpCommand,
    mcp_config: Option<&str>,
    strict: bool,
    plugin_dirs: &[PathBuf],
) -> ExitCode {
    match cmd {
        McpCommand::List => list(mcp_config, strict, plugin_dirs).await,
        McpCommand::Get { name } => get(name, mcp_config, strict, plugin_dirs),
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
async fn list(mcp_config: Option<&str>, strict: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let Some(ctx) = dump::context() else {
        return ExitCode::from(2);
    };
    let servers = match dump::discover_servers(&ctx, mcp_config, strict, plugin_dirs) {
        Ok(servers) => servers,
        Err(code) => return code,
    };

    // The observed stdout is `Checking MCP server health...` + a blank line, then the server lines.
    println!("Checking MCP server health...");
    println!();
    for server in &servers {
        let label = command_line(server);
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
fn get(name: &str, mcp_config: Option<&str>, strict: bool, plugin_dirs: &[PathBuf]) -> ExitCode {
    let Some(ctx) = dump::context() else {
        return ExitCode::from(2);
    };
    let servers = match dump::discover_servers(&ctx, mcp_config, strict, plugin_dirs) {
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

/// `mcp add [options] <name> <command> [args…]` — a MISSING name is the observed refusal. A
/// supplied name is accepted-and-ignored: Jack does not persist servers (declared non-coverage).
///
/// The options (`-t/--transport`, `-s/--scope`, `-e/--env`, `-H/--header`, `--client-id`,
/// `--client-secret`, `--callback-port`) are part of the surface but carry no established runtime.
/// Each takes a value (per the observed `--help`), so parsing mirrors clap: an option consumes the
/// next token as its value unless it is inline (`--transport=http`), and `--` ends the options. The
/// name is the first positional reached; an option's value is never mistaken for it.
fn add(extra: &[String]) -> ExitCode {
    let mut has_name = false;
    let mut iter = extra.iter();
    while let Some(tok) = iter.next() {
        if tok == "--" {
            // Everything after the separator is positional; the first is the name.
            has_name = iter.next().is_some();
            break;
        }
        if tok.starts_with('-') {
            if !tok.contains('=') {
                let _ = iter.next(); // skip the option's value
            }
        } else {
            has_name = true;
            break;
        }
    }
    if !has_name {
        eprintln!("error: missing required argument 'name'");
        return ExitCode::from(1);
    }
    // Accepted-and-ignored (see the fn doc) — the observed missing-arg refusal above is the whole
    // established contract.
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

    #[test]
    fn add_without_a_name_is_refused_with_the_observed_wording() {
        assert_eq!(add(&[]), ExitCode::from(1));
        // Options alone are still no name.
        assert_eq!(add(&["-t".into(), "stdio".into()]), ExitCode::from(1));
    }

    #[test]
    fn add_with_a_name_is_accepted() {
        assert_eq!(add(&["demo".into(), "node".into()]), ExitCode::SUCCESS);
    }
}
