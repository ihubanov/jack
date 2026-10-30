//! Built-in MCP servers (#315): shipped with Jack and started **on first use**.
//!
//! A built-in is not an extra `--mcp-config` entry. It is a server Jack knows about without the
//! user wiring anything up, and the one constraint that shapes this module is cost: the operator's
//! browser server is a Node process of roughly 70 MB, so an idle session must never pay for it.
//!
//! ## Why a checked-in manifest
//!
//! Deferred-tool selection (#305) needs a tool's **name and description** before the model can
//! discover it, and discovery happens before any tool call. If the definition came from the live
//! server, the server would have to start at session start — the exact cost this module avoids.
//! So the manifest below is committed with the tree: a session gets the descriptors for free, and
//! the child process starts only when a call actually arrives. `Lazy::tool` is that seam.
//!
//! The launch spec pins the release Squire's owner confirmed (`npx -y @sniffski/squire@1.31.2`).
//! The pin lives here because `bundle.lock` carries no `SQUIRE_TAG`; a test reds if the lock gains
//! one, so the two cannot drift apart silently. The manifest claims no version of its own.
//!
//! ## What is NOT here yet
//!
//! The manifest carries one-line descriptions and permissive schemas. The live server's exact
//! `inputSchema`s would be better; they arrive with a follow-up that can afford to re-advertise
//! mid-session. An absent `npx`/Node runtime surfaces as a named error on the **first call** — the
//! session itself is never blocked, which is the same fail-open shape a dead configured server has.

use jack_mcp::{McpServerConfig, McpTool, ServerSession, TransportConfig};
use jack_provider::ToolDefinition;
use serde_json::Value;

/// The built-in server's name; also the `mcpServers` key a user config overrides.
pub(crate) const SQUIRE: &str = "squire";

/// The npm package the server ships as.
pub(crate) const SQUIRE_PACKAGE: &str = "@sniffski/squire";

/// The release pinned in the launch, confirmed by Squire's owner.
///
/// An unpinned `npx -y` resolves `latest` on every cold cache, which is what turned a working
/// launch into the `Invalid Version` failure on the operator's laptop. `bundle.lock` carries no
/// `SQUIRE_TAG`, so the pin lives here and a test reds if the two ever disagree.
pub(crate) const SQUIRE_VERSION: &str = "1.31.2";

/// The exact npm spec the launch hands `npx`.
#[must_use]
pub(crate) fn pinned_package() -> String {
    format!("{SQUIRE_PACKAGE}@{SQUIRE_VERSION}")
}

/// The lowest Node the pinned package runs on. `npx` *is* Node, so a launch below the floor fails
/// as an npm `EBADENGINE` several layers down unless it is named here first.
const NODE_FLOOR: (u32, u32) = (22, 12);

/// The first call spawns the server, and a **cold** `npx` install of the package took 157 s on the
/// operator's laptop. The timeout has to clear that, or a slow first run reads as a hang.
const FIRST_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Shown on the first call, because a 157-second silence looks exactly like a hung tool. Built from
/// [`pinned_package`] so the note cannot name a different release than the launch.
pub(crate) fn starting_squire_note() -> String {
    format!(
        "starting Squire (first run installs {}; this can take a few minutes)",
        pinned_package()
    )
}

/// The requirement as it appears in every floor error, so a named error always says what to
/// install rather than only that something went wrong.
fn node_floor_requirement() -> String {
    format!("needs Node >= {}.{}", NODE_FLOOR.0, NODE_FLOOR.1)
}

/// The floor belongs to the `npx` launch, not to every [`Lazy`] spawn: `npx` *is* Node, so the
/// check makes sense only where the child is npm resolving the pinned package. A built-in that
/// launches some other command (a stub in tests, an operator override) is not held to it.
fn launches_through_npx(config: &McpServerConfig) -> bool {
    match &config.transport {
        TransportConfig::Stdio { command, .. } => {
            std::path::Path::new(command)
                .file_name()
                .is_some_and(|name| name == std::ffi::OsStr::new("npx"))
        }
        TransportConfig::Remote { .. } => false,
    }
}

/// Judge the `node --version` output against [`NODE_FLOOR`]. Pure, so the verdict can be pinned
/// without depending on the Node the test runner happens to have.
fn check_node_version(raw: &str) -> Result<(), String> {
    let requirement = node_floor_requirement();
    let version = raw.trim().trim_start_matches('v');
    let mut parts = version.split('.');
    let major: u32 = parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or_else(|| {
            format!(
                "could not read a Node version from `{}`; {requirement}",
                raw.trim()
            )
        })?;
    let minor: u32 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    if (major, minor) < NODE_FLOOR {
        return Err(format!("Node {version} is too old; {requirement}"));
    }
    Ok(())
}

/// Name the Node floor before `npx` fails deep inside npm with an `EBADENGINE` that reads as a
/// mysterious install error. `npx` is Node, so there is no launch at all below the floor.
fn ensure_node_floor() -> Result<(), String> {
    ensure_node_floor_with("node")
}

/// [`ensure_node_floor`] over a named binary, so the absent-Node arm is testable with a command
/// that cannot exist instead of trusting the runner's toolchain.
fn ensure_node_floor_with(node: &str) -> Result<(), String> {
    let output = std::process::Command::new(node)
        .arg("--version")
        .output()
        .map_err(|err| {
            format!(
                "`node` was not runnable ({err}); Jack's built-in Squire {}",
                node_floor_requirement()
            )
        })?;
    check_node_version(&String::from_utf8_lossy(&output.stdout))
}

/// The manifest `include_str!` — descriptors only, never a connection.
const SQUIRE_MANIFEST: &str = include_str!("../builtin/squire-tools.json");

/// A built-in server: its launch config and the descriptors a deferred session can offer.
pub(crate) struct Builtin {
    /// The server name (`mcpServers` key, and the `mcp__<name>__` prefix).
    pub name: String,
    /// How to start it.
    pub config: McpServerConfig,
    /// The tools it advertises, as definitions (schemas from the manifest).
    pub defs: Vec<ToolDefinition>,
}

/// What the user's settings say about the built-in (`docs/spec/config/config-resolution.md`:
/// local → project → user, the first layer that decides wins).
#[derive(Debug, PartialEq)]
pub(crate) enum Setting {
    /// Nothing said: the built-in behaves as shipped.
    Default,
    /// `"disabledMcpServers": ["squire"]` in any layer.
    Disabled,
    /// A `mcpServers.squire` entry: the user's config replaces the built-in's launch, and the
    /// server connects eagerly as a configured one does.
    Overridden(Value),
}

/// Resolve the built-in's setting from the layered settings files.
#[must_use]
pub(crate) fn setting(layers: &jack_config::SettingsLayers) -> Setting {
    for path in [&layers.local, &layers.project, &layers.user] {
        let Ok(Some(value)) = jack_config::read_layer(path) else {
            continue;
        };
        if let Some(disabled) = value.get("disabledMcpServers").and_then(Value::as_array) {
            if disabled.iter().any(|name| name.as_str() == Some(SQUIRE)) {
                return Setting::Disabled;
            }
        }
        if let Some(entry) = value
            .get("mcpServers")
            .and_then(|servers| servers.get(SQUIRE))
        {
            return Setting::Overridden(entry.clone());
        }
    }
    Setting::Default
}

/// The shipped Squire built-in: the browser-driving face of the operator's MCP server.
///
/// The manifest hand-picks the browser tools. The live server advertises more (device management,
/// simulators, geolocation); those are simply not offered, and the ones that are still defer
/// through §7 like any other pooled tool, so a session that never loads one pays one-line stubs.
#[must_use]
pub(crate) fn squire() -> Builtin {
    let manifest: Value = serde_json::from_str(SQUIRE_MANIFEST)
        .expect("the checked-in Squire manifest is valid JSON");
    let defs = manifest
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    Some(ToolDefinition {
                        name: format!("mcp__{SQUIRE}__{}", tool.get("name")?.as_str()?),
                        description: tool.get("description")?.as_str()?.to_string(),
                        input_schema: tool.get("inputSchema").cloned()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Builtin {
        name: SQUIRE.to_string(),
        config: McpServerConfig {
            name: SQUIRE.to_string(),
            transport: TransportConfig::Stdio {
                command: "npx".to_string(),
                args: vec!["-y".to_string(), pinned_package()],
            },
        },
        defs,
    }
}

/// A built-in whose child process starts on the **first call** and never before (#315 item 1).
///
/// The session is a [`tokio::sync::OnceCell`], so every later call reuses the same process; a
/// failed start is cached too (the tool reports the reason on the call that needed it, which is
/// the only place a user could act on it).
pub(crate) struct Lazy {
    builtin: Builtin,
    session: tokio::sync::OnceCell<Result<ServerSession, String>>,
}

impl Lazy {
    /// Wrap a built-in. Nothing is spawned here — that is the point.
    #[must_use]
    pub fn new(builtin: Builtin) -> Self {
        Self {
            builtin,
            session: tokio::sync::OnceCell::new(),
        }
    }

    /// The server's advertised definitions (manifest descriptors, no connection).
    #[must_use]
    pub fn defs(&self) -> &[ToolDefinition] {
        &self.builtin.defs
    }

    /// The `mcp__<server>__` prefix this server owns.
    #[must_use]
    pub fn owns(&self, wire_name: &str) -> bool {
        wire_name.starts_with(&format!("mcp__{}__", self.builtin.name))
    }

    /// The tool for `wire_name`, starting the server on the first call.
    ///
    /// # Errors
    ///
    /// The spawn/handshake failure, verbatim, so the tool result names the real cause (a missing
    /// `npx` reads as such rather than as an empty tool list).
    pub(crate) async fn tool(&self, wire_name: &str) -> Result<&McpTool, String> {
        let name = self.builtin.name.clone();
        let session = self
            .session
            .get_or_init(|| async {
                // The floor is about `npx` being Node, so it gates only that launch; every other
                // stdio child spawns exactly as it did before the check existed.
                if launches_through_npx(&self.builtin.config) {
                    ensure_node_floor().map_err(|err| {
                        format!("built-in MCP server `{name}` could not start: {err}")
                    })?;
                    eprintln!("{}", starting_squire_note());
                }
                let connect = crate::turn::spawn_and_connect(&self.builtin.config);
                let session: ServerSession = tokio::time::timeout(FIRST_CALL_TIMEOUT, connect)
                    .await
                    .map_err(|_| {
                        format!(
                            "built-in MCP server `{name}` did not finish starting within {}s \
                             (a cold `npx` install of {} can take minutes; check the network or proxy)",
                            FIRST_CALL_TIMEOUT.as_secs(),
                            pinned_package()
                        )
                    })?
                    .map_err(|err| {
                        format!("built-in MCP server `{name}` could not start: {err}")
                    })?;
                Ok(session)
            })
            .await;
        let session = session.as_ref().map_err(Clone::clone)?;
        session.tool(wire_name).ok_or_else(|| {
            format!(
                "built-in MCP server `{}` does not advertise `{wire_name}`",
                self.builtin.name
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_tools::Tool;

    /// The launch spec is pinned to the release Squire's owner named. `bundle.lock` carries no
    /// `SQUIRE_TAG`, so the pin lives in this crate and the guard below reds if the two disagree —
    /// an unpinned `npx -y` resolves `latest` on a cold cache, which is what broke the launch.
    #[test]
    fn the_launch_is_the_pinned_package() {
        let manifest: Value = serde_json::from_str(SQUIRE_MANIFEST).unwrap();
        assert!(manifest.get("version").is_none(), "no invented version");
        let lock = include_str!("../../../bundle.lock");
        assert!(
            !lock.contains("SQUIRE_TAG="),
            "revisit the pin when the lock gains one"
        );
        assert_eq!(
            pinned_package(),
            "@sniffski/squire@1.31.2",
            "the owner's pin"
        );
        match &squire().config.transport {
            TransportConfig::Stdio { command, args } => {
                assert_eq!(command, "npx");
                assert_eq!(args, &["-y".to_string(), pinned_package()]);
                assert_ne!(
                    args[1], SQUIRE_PACKAGE,
                    "a bare package name resolves `latest` on every cold cache"
                );
            }
            other => panic!("the built-in launches over stdio, got {other:?}"),
        }
        assert!(
            starting_squire_note().contains(SQUIRE_VERSION),
            "the note names the release the launch installs"
        );
    }

    /// Every descriptor is in the server's namespace, unique, and carries a schema + description.
    #[test]
    fn the_manifest_offers_unique_deferred_descriptors() {
        let builtin = squire();
        assert_eq!(builtin.name, "squire");
        assert_eq!(builtin.defs.len(), 32, "the manifest roster");
        let mut seen = std::collections::HashSet::new();
        for def in &builtin.defs {
            assert!(def.name.starts_with("mcp__squire__"), "{}", def.name);
            assert!(seen.insert(def.name.clone()), "duplicate {}", def.name);
            assert!(
                !def.description.is_empty(),
                "{} has no description",
                def.name
            );
            assert_eq!(def.input_schema["type"], "object", "{}", def.name);
        }
    }

    /// The user's switch and an override both win over the shipped default.
    #[test]
    fn settings_can_disable_or_override_the_builtin() {
        let home = std::env::temp_dir().join(format!("jack-315-settings-{}", std::process::id()));
        std::fs::create_dir_all(home.join("user")).unwrap();
        std::fs::create_dir_all(home.join("project")).unwrap();
        let layers = jack_config::SettingsLayers {
            managed: home.join("managed.json"),
            user: home.join("user/settings.json"),
            project: home.join("project/settings.json"),
            local: home.join("project/settings.local.json"),
        };
        assert_eq!(setting(&layers), Setting::Default);
        std::fs::write(layers.user.clone(), r#"{"disabledMcpServers":["squire"]}"#).unwrap();
        assert_eq!(setting(&layers), Setting::Disabled);
        std::fs::write(
            layers.local.clone(),
            r#"{"mcpServers":{"squire":{"command":"echo"}}}"#,
        )
        .unwrap();
        assert_eq!(
            setting(&layers),
            Setting::Overridden(serde_json::json!({"command": "echo"}))
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// Ownership is prefix-based: a same-named foreign server must not be captured.
    #[test]
    fn owns_only_its_own_wire_prefix() {
        let lazy = Lazy::new(squire());
        assert!(lazy.owns("mcp__squire__playwright_navigate"));
        assert!(!lazy.owns("mcp__squireling__playwright_navigate"));
        assert!(!lazy.owns("mcp__other__squire"));
        assert!(!lazy.owns("WebFetch"));
    }

    /// The floor keeps its teeth, and every below-floor arm names the version to install. The
    /// verdict is judged from a supplied version string, so it does not depend on the runner's
    /// Node (which is exactly what broke the stub tests when the check was unconditional).
    #[test]
    fn the_floor_rejects_an_old_node_and_names_the_requirement() {
        let err = check_node_version("v22.11.0").unwrap_err();
        assert!(err.contains("22.11.0"), "{err}");
        assert!(err.contains(">= 22.12"), "{err}");
        // No Node at all is the other under-the-floor arm: it must still name the requirement,
        // not just the OS error.
        let err = ensure_node_floor_with("/nonexistent-jack-392-node").unwrap_err();
        assert!(err.contains("not runnable"), "{err}");
        assert!(err.contains(">= 22.12"), "{err}");
    }

    #[test]
    fn the_floor_accepts_the_floor_and_above() {
        check_node_version("v22.12.0").unwrap();
        check_node_version("v24.4.1\n").unwrap();
        assert!(check_node_version("nonsense").is_err());
    }

    /// The floor is about `npx` being Node, so only that launch consults it; the stub transports
    /// in the `Lazy` tests below must spawn exactly as they did before the check landed.
    #[test]
    fn the_floor_gates_only_the_npx_launch() {
        assert!(launches_through_npx(&squire().config));
        let stub = McpServerConfig {
            name: SQUIRE.to_string(),
            transport: TransportConfig::Stdio {
                command: "python3".to_string(),
                args: Vec::new(),
            },
        };
        assert!(!launches_through_npx(&stub));
    }

    /// The core witness of item 1: constructing the built-in starts NOTHING, the first call
    /// starts it, and the second call reuses the same child.
    ///
    /// The child is the clean-room probe server (#7), which appends its JSON-RPC traffic to
    /// `MCP_PROBE_LOG` and opens the log at process start — so one `initialize` in the log is one
    /// spawn, and that is what this counts rather than trusting a timestamp.
    #[tokio::test]
    async fn the_server_starts_on_the_first_call_and_is_reused() {
        let probe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../conformance/tools/mcp_probe_server.py");
        if !probe.is_file() {
            eprintln!("skipping: probe server absent at {}", probe.display());
            return;
        }
        if !std::process::Command::new("python3")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            eprintln!("skipping: python3 unavailable");
            return;
        }
        let log = std::env::temp_dir().join(format!(
            "jack-315-lazy-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::env::set_var("MCP_PROBE_LOG", &log);
        let inits = || {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter(|line| line.starts_with("IN ") && line.contains("\"initialize\""))
                .count()
        };

        let builtin = Builtin {
            name: SQUIRE.to_string(),
            config: McpServerConfig {
                name: SQUIRE.to_string(),
                transport: TransportConfig::Stdio {
                    command: "python3".to_string(),
                    args: vec![probe.display().to_string()],
                },
            },
            defs: Vec::new(),
        };
        let lazy = Lazy::new(builtin);
        assert!(
            !log.exists(),
            "constructing the built-in must start nothing"
        );

        let tool = lazy
            .tool("mcp__squire__probe_echo")
            .await
            .expect("the probe server advertises probe_echo");
        assert_eq!(inits(), 1, "the first call starts exactly one child");
        let second = lazy.tool("mcp__squire__probe_echo").await.unwrap();
        assert_eq!(inits(), 1, "a second call reuses the running child");
        assert_eq!(tool.name(), second.name());

        // A name the server does not advertise is a named error, not a spawn.
        let err = lazy
            .tool("mcp__squire__no_such_tool")
            .await
            .err()
            .expect("an unadvertised name must be a named error");
        assert!(err.contains("does not advertise"), "{err}");
        assert_eq!(inits(), 1);

        std::fs::remove_file(&log).ok();
    }

    /// The failing arm: a launch command that cannot run reports the cause on the call and does
    /// not poison the session's other tools.
    #[tokio::test]
    async fn a_failed_start_is_a_named_error() {
        let lazy = Lazy::new(Builtin {
            name: SQUIRE.to_string(),
            config: McpServerConfig {
                name: SQUIRE.to_string(),
                transport: TransportConfig::Stdio {
                    command: "/nonexistent-jack-315-binary".to_string(),
                    args: Vec::new(),
                },
            },
            defs: Vec::new(),
        });
        let err = lazy
            .tool("mcp__squire__anything")
            .await
            .err()
            .expect("a launch command that cannot run must be a named error");
        assert!(err.contains("could not start"), "{err}");
        assert!(err.contains("/nonexistent-jack-315-binary"), "{err}");
    }
}
