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
//! ## Tracking the release
//!
//! The launch asks npm for `@latest` (`npx -y @sniffski/squire@latest`), so each start resolves
//! the newest published release instead of a version compiled into Jack. Squire's owner confirmed
//! `@latest` is always a stable release and that a bare `npx` start needs no backend: provisioned
//! Appium or Playwright is required to *use* the browser tools, never to start or advertise them.
//!
//! `JACK_SQUIRE_VERSION=<x.y.z>` is the escape hatch — an operator debugging a regression pins the
//! exact release. It is deliberately the **only** Jack-side knob on the launch: Jack inherits
//! Squire's own defaults and env (`APPIUM_MCP_WEB_ONLY`, the focus guard) untouched and does not
//! patch the server's behaviour.
//!
//! Two things make a floating tag safe to ship. A resolved release is remembered as the
//! **last-known-good** one, and a later start that cannot spawn (offline, or a broken `@latest`)
//! retries that version instead of losing the server. And the manifest below stays as the
//! pre-connect/offline roster, so a session whose server never connects still advertises tools.
//!
//! ## Roster
//!
//! The manifest is what the server advertised when it was captured. A newer release can drift from
//! it, so once the server connects its own `tools/list` replaces the manifest for the rest of the
//! process.
//!
//! ## What is NOT here yet
//!
//! The manifest carries one-line descriptions and permissive schemas. The live server's exact
//! `inputSchema`s would be better; they arrive with a follow-up that can afford to re-advertise
//! mid-session. An absent `npx`/Node runtime surfaces as a named error on the **first call** — the
//! session itself is never blocked, which is the same fail-open shape a dead configured server has.

use jack_mcp::{McpServerConfig, McpTool, ServerSession, TransportConfig};
use jack_provider::ToolDefinition;
// `McpTool` implements `jack_tools::Tool`, not the provider's: the roster refresh reads a
// connected tool through these accessors to build model-facing definitions.
use jack_tools::Tool as _;
use serde_json::Value;

/// #746: every notice this module raises goes through the session-notice seam rather than straight
/// to stderr. The defect it fixes: the first Squire call `eprintln!`-ed its install notice while
/// the TUI owned the terminal, and the renderer parks the cursor in the composer row — so the
/// sentence was painted into the operator's input box, as if they had typed it. It could not be
/// cleared either: ratatui repaints only cells whose BUFFER value changed, and the buffer never held
/// those bytes. See [`crate::notice_sink`] for why the sink is process-wide and synchronous.
use crate::notice_sink::emit as emit_notice;

/// The built-in server's name; also the `mcpServers` key a user config overrides.
pub(crate) const SQUIRE: &str = "squire";

/// The npm package the server ships as.
pub(crate) const SQUIRE_PACKAGE: &str = "@sniffski/squire";

/// The tag the launch resolves on every start.
///
/// Deliberately `latest`, **not** a bare package name: `npx` reuses a cached bare spec, so only an
/// explicit `@latest` re-resolves the tag each start. Squire has no update mechanism of its own —
/// it never contacts npm and its own plugin pin is bumped by hand — so this is the whole of Jack's
/// update story.
pub(crate) const SQUIRE_TAG: &str = "latest";

/// The operator's escape hatch: `JACK_SQUIRE_VERSION=1.31.2` pins that exact release.
pub(crate) const VERSION_ENV: &str = "JACK_SQUIRE_VERSION";

/// The exact npm spec the launch hands `npx`.
#[must_use]
pub(crate) fn launch_spec() -> String {
    match resolved_pin() {
        Some(version) => format!("{SQUIRE_PACKAGE}@{version}"),
        None => format!("{SQUIRE_PACKAGE}@{SQUIRE_TAG}"),
    }
}

/// The override, if it names a real `x.y.z`. Anything else is ignored with a named warning rather
/// than handed to npm: `npx` would happily treat `../evil` or `latest` as a spec.
#[must_use]
pub(crate) fn resolved_pin() -> Option<String> {
    let raw = std::env::var(VERSION_ENV).ok()?;
    let raw = raw.trim();
    if is_release_version(raw) {
        return Some(raw.to_string());
    }
    if !raw.is_empty() {
        // #746: reachable mid-turn — `spec_and_version` calls this on the first call of a session,
        // which is after the renderer took the screen.
        emit_notice(&format!(
            "warning: {VERSION_ENV}=`{raw}` is not an x.y.z release; ignoring it and launching \
             {SQUIRE_PACKAGE}@{SQUIRE_TAG}"
        ));
    }
    None
}

/// A plain three-part numeric release. Deliberately strict: a pre-release tag or a range would
/// make "the version that worked" ambiguous for the last-known-good fallback.
fn is_release_version(raw: &str) -> bool {
    let parts: Vec<&str> = raw.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Where the last release that actually started is remembered, under the config home so it
/// survives the process that discovered it.
fn last_good_path() -> std::path::PathBuf {
    last_good_path_in(&config_home_from_env())
}

/// The same path, resolved against an explicit home — the background npm lookup cannot read the
/// process environment safely from a blocking thread, so the caller captures it first.
fn last_good_path_in(base: &std::path::Path) -> std::path::PathBuf {
    base.join("squire-last-good.txt")
}

/// Jack's config home, resolved the one way the rest of the CLI resolves it.
fn config_home_from_env() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    jack_config::resolve_config_home(
        std::env::var(jack_config::CONFIG_DIR_KEYS[0])
            .ok()
            .as_deref(),
        &home,
    )
}

/// The version a previous start proved, if any. This is what a failed `@latest` falls back to.
#[must_use]
pub(crate) fn last_good() -> Option<String> {
    let raw = std::fs::read_to_string(last_good_path()).ok()?;
    let raw = raw.trim();
    is_release_version(raw).then(|| raw.to_string())
}

/// Record the version a start proved. Best-effort: a read-only config home must not fail a launch.
fn remember_last_good(version: &str) {
    remember_last_good_at(&config_home_from_env(), version);
}

/// The same write against an explicit home (see [`last_good_path_in`]).
fn remember_last_good_at(base: &std::path::Path, version: &str) {
    if !is_release_version(version) {
        return;
    }
    let path = last_good_path_in(base);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    std::fs::write(path, format!("{version}\n")).ok();
}

/// The lowest Node the pinned package runs on. `npx` *is* Node, so a launch below the floor fails
/// as an npm `EBADENGINE` several layers down unless it is named here first.
const NODE_FLOOR: (u32, u32) = (22, 12);

/// The lowest Squire that carries the reCAPTCHA solver and the default-on captcha tools (#555).
///
/// Duplicated from `jack_tools::bundled_squire`, which owns the launch decision but is a private
/// module behind `webfetch` — jack-cli does not enable that feature, so it cannot name it here.
const SOLVER_FLOOR: (u32, u32, u32) = (1, 34, 13);

/// Whether `version` is at or above [`SOLVER_FLOOR`]. Anything that does not parse is below it.
fn meets_solver_floor(version: &str) -> bool {
    // Read positionally with a default, so a short string like `1.34` answers instead of
    // panicking on the missing part.
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let found = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    found >= SOLVER_FLOOR
}

/// A Squire already unpacked in the `npx` cache, as `(version, dist entry point)` (#842).
///
/// The cache is the operator's own earlier install, so launching from it means the first browser
/// request after an upgrade never waits on npm. Newest release first, never below the solver
/// floor, and a directory whose entry point is missing is skipped rather than launched.
fn cached_copy() -> Option<(String, std::path::PathBuf)> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
    cached_copy_in(&home)
}

/// [`cached_copy`] against scoped overrides, falling back to the process environment (#842).
///
/// A `HOME` override wins over the real one, which is what lets a test point the scan at a fake
/// cache without `std::env::set_var`.
fn cached_copy_with_env(
    env: &std::collections::BTreeMap<String, String>,
) -> Option<(String, std::path::PathBuf)> {
    match env.get("HOME") {
        Some(home) => cached_copy_in(std::path::Path::new(home)),
        None => cached_copy(),
    }
}

/// [`cached_copy`] against an explicit home, so the scan can be pinned without the runner's cache.
fn cached_copy_in(home: &std::path::Path) -> Option<(String, std::path::PathBuf)> {
    let mut found: Vec<(String, std::path::PathBuf)> = Vec::new();
    for dir in std::fs::read_dir(home.join(".npm/_npx")).ok()? {
        let Ok(dir) = dir else { continue };
        let root = dir.path().join("node_modules/@sniffski/squire");
        // The entry point, not merely the directory: a half-written install has the folder and no
        // `dist`, and launching that fails exactly where the cache was meant to save the wait.
        let entry = root.join("dist/index.js");
        if !entry.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(root.join("package.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(version) = manifest.get("version").and_then(Value::as_str) else {
            continue;
        };
        // A cache entry older than the floor answers an empty reply on a Google widget, so it
        // would spend the mandatory engine fallback silently — the same reason a pin below the
        // floor is refused.
        if !meets_solver_floor(version) {
            continue;
        }
        found.push((version.to_string(), entry));
    }
    found.sort_by_key(|a| std::cmp::Reverse(version_key(&a.0)));
    found.into_iter().next()
}

/// A release's parts, for ordering one cached copy against another.
fn version_key(version: &str) -> Vec<u32> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// The first call spawns the server, and a **cold** `npx` install of a new release took 56-157 s
/// on the owner's measurement (157 s on the operator's laptop). The usual stdio connect is ~120 s,
/// which is not enough, so the budget here is well clear of the worst case or a slow first run
/// reads as a hang.
const FIRST_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// The same notice for an explicit spec (the fallback retry names the version it is installing).
fn install_notice(spec: &str) -> String {
    format!(
        "installing Squire ({spec})… the first run of a new release can take a few minutes; this is \
         not a hang"
    )
}

/// What `@latest` currently points at, asked of npm once a start has proved the network works.
///
/// Needed because the server's own `serverInfo.version` is hardcoded (`1.0.0` in 1.31.x), so the
/// handshake cannot say which release was launched — and a last-known-good fallback with no
/// version to name is not a fallback at all.
fn resolve_latest_version() -> Option<String> {
    let mut probe = std::process::Command::new("npm");
    probe.args(["view", &format!("{SQUIRE_PACKAGE}@latest"), "version"]);
    // #385: the npm version probe is a tool child like the node floor probe above.
    jack_tools::child_env::apply_child_env_scrub(&mut probe);
    let output = probe.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    is_release_version(&version).then_some(version)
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
        TransportConfig::Stdio { command, .. } => std::path::Path::new(command)
            .file_name()
            .is_some_and(|name| name == std::ffi::OsStr::new("npx")),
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

/// [`ensure_node_floor`] under scoped overrides, so the probe resolves `node` on the SAME `PATH`
/// the launch will use (#842) — never on one path to approve and another to spawn.
fn ensure_node_floor_env(env: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    if env.is_empty() {
        return ensure_node_floor();
    }
    ensure_node_floor_with_env("node", env)
}

/// [`ensure_node_floor`] over a named binary, so the absent-Node arm is testable with a command
/// that cannot exist instead of trusting the runner's toolchain.
fn ensure_node_floor_with(node: &str) -> Result<(), String> {
    ensure_node_floor_with_env(node, &Default::default())
}

/// [`ensure_node_floor_with`] with the child environment applied to the version probe.
fn ensure_node_floor_with_env(
    node: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let mut probe = std::process::Command::new(node);
    probe.arg("--version");
    // #385: the version probe is a child like any other, so the session's secret-bearing
    // variables are not inherited. Applied BEFORE the config `env` map, so a value the launch
    // declares still reaches the probe (#842 keeps probe and launch on the same env) — the
    // same order the MCP stdio spawn uses.
    jack_tools::child_env::apply_child_env_scrub(&mut probe);
    probe.envs(env);
    let output = probe.output().map_err(|err| {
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
                args: vec!["-y".to_string(), launch_spec()],
                env: Default::default(),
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
    /// The connected server's own roster, bridged to model-facing definitions. Empty until the
    /// server connects, and never populated for a start that failed (the manifest then stands).
    connected_defs: std::sync::OnceLock<Vec<ToolDefinition>>,
    /// `PATH`/`HOME` overrides for this start, or the process environment when empty (#842).
    ///
    /// The cache SCAN reads `HOME` and the spawned child reads both, so one map serves the two:
    /// a caller that pins a fake home here cannot end up scanning one home and launching from
    /// another.
    env: std::collections::BTreeMap<String, String>,
}

impl Lazy {
    /// Wrap a built-in. Nothing is spawned here — that is the point.
    #[must_use]
    pub fn new(builtin: Builtin) -> Self {
        Self {
            builtin,
            session: tokio::sync::OnceCell::new(),
            connected_defs: std::sync::OnceLock::new(),
            env: Default::default(),
        }
    }

    /// Scoped `PATH`/`HOME` for this start, instead of the process environment (#842).
    ///
    /// The overrides reach the cache scan and the child alike, and — unlike `std::env::set_var` —
    /// they disturb no other test sharing the binary.
    #[cfg(test)]
    #[must_use]
    pub fn with_env(mut self, env: std::collections::BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// The server's advertised definitions (manifest descriptors, no connection).
    ///
    /// Once the server has connected this is its own `tools/list`, which is how a release newer
    /// than the checked-in manifest gets its new tools offered. Until then (and forever, for a
    /// session whose server never starts) it is the manifest.
    #[must_use]
    pub fn defs(&self) -> &[ToolDefinition] {
        match self.session.get() {
            Some(Ok(_)) => self
                .connected_defs
                .get()
                .map_or(&self.builtin.defs, |defs| &defs[..]),
            _ => &self.builtin.defs,
        }
    }

    /// The `mcp__<server>__` prefix this server owns.
    #[must_use]
    pub fn owns(&self, wire_name: &str) -> bool {
        wire_name.starts_with(&format!("mcp__{}__", self.builtin.name))
    }
}

/// #315: the deferred catalogue is built before this server exists, so it is widened from the
/// running server's own `tools/list` on later turns. See [`crate::deferred::LiveRoster`].
impl crate::deferred::LiveRoster for Lazy {
    fn wire_prefix(&self) -> String {
        format!("mcp__{}__", self.builtin.name)
    }

    fn live_definitions(&self) -> Option<Vec<ToolDefinition>> {
        // `None` until the first call has started the server: the catalogue must not change just
        // because a session was opened.
        self.session.get()?;
        let defs = self.connected_defs.get()?;
        if defs.is_empty() {
            return None;
        }
        Some(defs.clone())
    }
}

impl Lazy {
    /// Start the server over `spec` when this launch goes through `npx`; otherwise start it as
    /// configured.
    ///
    /// The rewrite belongs to the `npx` launch and to nothing else. `spec` is an npm package spec,
    /// so writing it into the args of a command that is not `npx` hands that command arguments it
    /// cannot parse — a probe server started as `python3 -y @sniffski/squire@latest` exits before
    /// the handshake and surfaces as a broken pipe, which reads as "the server is down" rather
    /// than "we gave it the wrong argv". A stub, an operator override, or a test probe keeps the
    /// command line it was configured with.
    async fn connect_with(&self, spec: String, name: &str) -> Result<ServerSession, String> {
        let mut config = self.builtin.config.clone();
        // Read BEFORE the mutable borrow below: `launches_through_npx` inspects the very
        // transport that the `if let` is already borrowing through.
        let rewrite_args = launches_through_npx(&config);
        if let TransportConfig::Stdio { args, env, .. } = &mut config.transport {
            if rewrite_args {
                *args = vec!["-y".to_string(), spec.clone()];
            }
            env.extend(self.env.clone());
        }
        let connect = crate::turn::spawn_and_connect(&config);
        let session: ServerSession = tokio::time::timeout(FIRST_CALL_TIMEOUT, connect)
            .await
            .map_err(|_| {
                // The cold-install sentence is about `npx`; a configured command has no install
                // to blame, so naming one would send the reader after a cause that cannot exist.
                let hint = if launches_through_npx(&config) {
                    format!(
                        "a cold `npx` install of {spec} can take minutes; check the network \
                         or proxy"
                    )
                } else {
                    "the configured command did not complete the MCP handshake".to_string()
                };
                format!(
                    "built-in MCP server `{name}` did not finish starting within {}s ({hint})",
                    FIRST_CALL_TIMEOUT.as_secs()
                )
            })?
            .map_err(|err| format!("built-in MCP server `{name}` could not start: {err}"))?;
        Ok(session)
    }

    /// Start the server from an already-unpacked copy instead of handing npm a spec (#842).
    ///
    /// `node <entry>` is the same program `npx -y <spec>` ends up running — `npx` only resolves and
    /// installs the package first — so the child, the transport and the handshake are unchanged and
    /// only the install is skipped.
    async fn connect_entry(
        &self,
        entry: &std::path::Path,
        name: &str,
    ) -> Result<ServerSession, String> {
        let mut config = self.builtin.config.clone();
        if let TransportConfig::Stdio { command, args, env } = &mut config.transport {
            *command = "node".to_string();
            *args = vec![entry.to_string_lossy().into_owned()];
            env.extend(self.env.clone());
        }
        let connect = crate::turn::spawn_and_connect(&config);
        let session: ServerSession = tokio::time::timeout(FIRST_CALL_TIMEOUT, connect)
            .await
            .map_err(|_| {
                format!(
                    "built-in MCP server `{name}` did not finish starting within {}s (a cached \
                     Squire did not complete the MCP handshake)",
                    FIRST_CALL_TIMEOUT.as_secs()
                )
            })?
            .map_err(|err| format!("built-in MCP server `{name}` could not start: {err}"))?;
        Ok(session)
    }

    /// Resolve the release this start should use: the explicit pin if one was given, else the
    /// floating tag. The version is split back out of the spec so it can be logged and remembered.
    fn spec_and_version(&self) -> (String, String) {
        match resolved_pin() {
            Some(pin) => (format!("{SQUIRE_PACKAGE}@{pin}"), pin),
            None => (launch_spec(), SQUIRE_TAG.to_string()),
        }
    }

    /// The tool for `wire_name`, starting the server on the first call.
    ///
    /// A start that fails on the floating tag retries the **last version that worked** before
    /// giving up, so an offline laptop or a broken `@latest` costs one retry instead of the server.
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
                // The floor, the last-good bookkeeping and the npm lookup all belong to the `npx`
                // launch. A configured server (a stub, a probe, an operator override) has no
                // upstream release to float on, so none of it applies: the retry would replay a
                // failure the server cannot fix, and the lookup would spawn `npm` from a process
                // that has nothing to do with this server.
                let floats = launches_through_npx(&self.builtin.config);
                if floats {
                    ensure_node_floor_env(&self.env).map_err(|err| {
                        format!("built-in MCP server `{name}` could not start: {err}")
                    })?;
                }
                let (spec, version) = self.spec_and_version();
                let pinned = resolved_pin().is_some();
                // #842: the operator's own cache already holds a Squire, so first use after an
                // upgrade launches that instead of waiting minutes for npm. Only for the floating
                // tag — an explicit pin names the release the operator wants, cache or not.
                let cached = if floats && !pinned {
                    cached_copy_with_env(&self.env)
                } else {
                    None
                };
                // #315: which release actually came up. A pin names itself; a floating tag does
                // NOT, because the server's `serverInfo.version` is hardcoded — so the number has
                // to come from npm. Remembering the FAILED `latest` here would poison the fallback
                // and lose the server for good on the next start.
                //
                // Gated on `floats`: only the `npx` launch has a release to name. A configured
                // server (a stub, a probe, an override) runs whatever binary it was given, so an
                // exported `JACK_SQUIRE_VERSION` names a version THAT child never ran — recording
                // it would put a release in `squire-last-good.txt` that no Squire start proved.
                let mut resolved = if floats && pinned {
                    Some(version)
                } else {
                    None
                };
                let mut session = match &cached {
                    Some((cached_version, entry)) => {
                        emit_notice(&format!(
                            "using Squire {cached_version} from the local cache; npm is not \
                             contacted"
                        ));
                        let launched = self.connect_entry(entry, &name).await;
                        if launched.is_ok() {
                            resolved = Some(cached_version.clone());
                        }
                        launched
                    }
                    None => {
                        // Every install of a new release looks like a hang for its first minute, so
                        // the notice is owed only to the launch that can actually install — which
                        // is exactly the launch the cache missed.
                        //
                        // #746: this is the exact call that painted over the composer row. It is the
                        // first Squire call of a session, so it lands with the TUI already drawing —
                        // `emit_notice` hands the line to the renderer as a transcript note whenever
                        // one is installed, and keeps the stderr write for headless runs.
                        if floats {
                            emit_notice(&install_notice(&spec));
                        }
                        self.connect_with(spec.clone(), &name).await
                    }
                };
                if floats && session.is_err() && !pinned {
                    if let Some(fallback) = last_good() {
                        let fallback_spec = format!("{SQUIRE_PACKAGE}@{fallback}");
                        // #746: mid-turn, like the install notice above — same surface.
                        emit_notice(&format!(
                            "warning: Squire {SQUIRE_TAG} did not start; retrying the last \
                             version that worked ({fallback})"
                        ));
                        session = self.connect_with(fallback_spec, &name).await;
                        if session.is_ok() {
                            // The last-good file already names `fallback`, so it is left alone.
                            resolved = Some(fallback.clone());
                            jack_provider::debug::log(&format!(
                                "jack-squire: {SQUIRE_TAG} failed to start; fell back to \
                                 last-known-good {fallback}"
                            ));
                        }
                    }
                }
                let session = session?;
                if let Some(version) = resolved.clone() {
                    remember_last_good(&version);
                } else if floats {
                    // Floating, no fallback: ask npm in the BACKGROUND. A cold or blackholed
                    // registry must not hold the first call open — the server is already up, and
                    // the answer only decides what to retry on some later start.
                    let home = config_home_from_env();
                    std::mem::drop(tokio::task::spawn_blocking(move || {
                        if let Some(version) = resolve_latest_version() {
                            remember_last_good_at(&home, &version);
                        }
                    }));
                }
                // Requirement 3: the connected server's roster wins over the checked-in manifest,
                // so a release newer than the manifest still offers its new tools. An empty
                // answer keeps the manifest — a server that advertises nothing has nothing better
                // to offer, and losing every descriptor would be the worse failure.
                let advertised: Vec<ToolDefinition> = session
                    .tools
                    .iter()
                    .map(|tool| ToolDefinition {
                        name: tool.name().to_string(),
                        description: tool.description().to_string(),
                        input_schema: tool.schema(),
                    })
                    .collect();
                if !advertised.is_empty() {
                    self.connected_defs.set(advertised).ok();
                }
                // #315: the resolved release is what the operator asked to see under `--debug`.
                // `spec` alone says `@latest`, which names the TAG and not the version in use.
                //
                // Three absent cases are named apart, because "unresolved" alone would claim a
                // queued npm lookup on a launch that never asked npm anything.
                let unresolved = if floats {
                    "unresolved (floating, npm lookup queued)"
                } else {
                    "n/a (not an npx launch: no upstream release)"
                };
                jack_provider::debug::log(&format!(
                    "jack-squire: launched spec={spec} version={} pinned={pinned} \
                     tools_advertised={} fallback_roster={}",
                    resolved.as_deref().unwrap_or(unresolved),
                    session.tools.len(),
                    self.builtin.defs.len()
                ));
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

    /// The tool for `wire_name`, running the call and, when the tool needs one, creating the
    /// browser session first (#82).
    ///
    /// Squire's web tools address the server's **active** session, so the first browser request of
    /// a fresh server has none and fails with "no web session" — the operator then has to ask a
    /// second time, after being told to call `create_session` by hand. The model named a browsing
    /// tool; a session is exactly what makes it meaningful, so it is created here and the call
    /// runs in one turn.
    ///
    /// Only a tool that ACTS IN a session is covered. The session tools themselves are not, or the
    /// implicit create would answer an explicit `create_session` with a second one. Mobile
    /// (`appium_*`) tools are left alone: they need a device session, and a browser one would be
    /// the wrong kind.
    ///
    /// Detection asks the server rather than guessing: `list_sessions` is read-only and its
    /// "No active sessions found." answer is the condition. Best-effort — a probe that fails, or a
    /// create that fails, leaves the call to report its own error exactly as before.
    pub(crate) async fn call_with_session(
        &self,
        wire_name: &str,
        input: &Value,
        ctx: &jack_tools::ToolContext,
    ) -> Result<jack_tools::Outcome, String> {
        let mcp = self.tool(wire_name).await?;
        let created = self.create_session_if_none(wire_name, ctx).await;
        let mut out = mcp.call(input.clone(), ctx).await;
        if let Some(note) = created {
            if let jack_tools::Outcome::Ok { content, .. } = &mut out {
                *content = if content.is_empty() {
                    note
                } else {
                    format!("{note}\n\n{content}")
                };
            }
        }
        Ok(out)
    }

    /// Create a browser session when `wire_name` acts in one and the server reports none.
    ///
    /// Answers the note to prepend to the call's own result, or `None` when nothing was created.
    async fn create_session_if_none(
        &self,
        wire_name: &str,
        ctx: &jack_tools::ToolContext,
    ) -> Option<String> {
        if !needs_a_session(&self.builtin.name, wire_name) {
            return None;
        }
        let prefix = format!("mcp__{}__", self.builtin.name);
        let session = self.session.get()?.as_ref().ok()?;
        let probe = session.tool(&format!("{prefix}list_sessions"))?;
        let seen = probe.call(serde_json::json!({}), ctx).await;
        let text = match seen {
            jack_tools::Outcome::Ok { content, .. } => content,
            // A probe that cannot answer must not make the real call fail.
            _ => return None,
        };
        if !text.contains("No active sessions found") {
            return None;
        }
        let create = session.tool(&format!("{prefix}create_session"))?;
        // `platform` is the schema's only required field; `headless` is left at Squire's own
        // default so a pane that shares a View (#853) keeps whichever it would have had.
        let made = create
            .call(serde_json::json!({ "platform": "web" }), ctx)
            .await;
        match made {
            jack_tools::Outcome::Ok { content, .. } => Some(format!(
                "no browser session was open; one was created for this call \
                 (platform=web) so it could run now.\n\n{content}"
            )),
            jack_tools::Outcome::Error { message } => Some(format!(
                "no browser session was open and creating one failed ({message}); \
                 the call below ran without it."
            )),
            jack_tools::Outcome::Denied { reason } => {
                Some(format!("creating the browser session was denied: {reason}"))
            }
        }
    }
}

/// Tools that manage sessions rather than act inside one.
const SESSION_MANAGEMENT: [&str; 5] = [
    "create_session",
    "list_sessions",
    "select_session",
    "delete_session",
    "select_platform",
];

/// Whether `wire_name` acts inside a browser session and so needs one to exist first.
///
/// The tool must belong to `server`: another MCP server's `playwright_*` name is not served by
/// this session, so creating one for it would hand that server a session id it cannot use. Within
/// the owning server it is `playwright_*` only, minus the session management above — see
/// [`Lazy::call_with_session`] for why the other families are left out.
fn needs_a_session(server: &str, wire_name: &str) -> bool {
    let Some(tool) = wire_name.strip_prefix(&format!("mcp__{server}__")) else {
        return false;
    };
    tool.starts_with("playwright_") && !SESSION_MANAGEMENT.contains(&tool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_tools::Tool;

    /// Serialises every case that reads or writes `VERSION_ENV`. Tests in one binary run in
    /// parallel, so without this the two spec cases race on a process-global.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// #82: exactly the `playwright_*` family gets the implicit session. A session tool must not
    /// (the implicit create would answer an explicit `create_session` with a second one), and a
    /// mobile `appium_*` tool must not either (it needs a device session, not a browser one).
    ///
    /// Only the OWNING server's tools count: a `playwright_*` name from another MCP server is not
    /// served by this session, so creating one would hand that server a session id it cannot use.
    #[test]
    fn only_the_playwright_family_wants_an_implicit_session() {
        for name in [
            "mcp__squire__playwright_list_tabs",
            "mcp__squire__playwright_navigate",
            "mcp__squire__playwright_get_url",
        ] {
            assert!(
                needs_a_session("squire", name),
                "{name} must want a session"
            );
        }
        for name in [
            "mcp__squire__create_session",
            "mcp__squire__list_sessions",
            "mcp__squire__select_session",
            "mcp__squire__delete_session",
            "mcp__squire__select_platform",
            "mcp__squire__appium_click",
            "mcp__squire__appium_screenshot",
            // Another server's tool, and a non-MCP name.
            "mcp__other__playwright_list_tabs",
            "Bash",
        ] {
            assert!(!needs_a_session("squire", name), "{name} must not want one");
        }
        // The same tool name under its own server does want one.
        assert!(needs_a_session("other", "mcp__other__playwright_list_tabs"));
    }
    /// The launch floats on `@latest` (Squire has no update mechanism of its own, so this is the
    /// whole update story), and a bare package name is NOT used: `npx` reuses a cached bare spec,
    /// while `@latest` re-resolves the tag on each start.
    #[test]
    fn the_launch_floats_on_latest() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let manifest: Value = serde_json::from_str(SQUIRE_MANIFEST).unwrap();
        assert!(manifest.get("version").is_none(), "no invented version");
        std::env::remove_var(VERSION_ENV);
        assert_eq!(launch_spec(), "@sniffski/squire@latest");
        match &squire().config.transport {
            TransportConfig::Stdio { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(
                    args,
                    &["-y".to_string(), "@sniffski/squire@latest".to_string()]
                );
                assert_ne!(
                    args[1], SQUIRE_PACKAGE,
                    "a bare spec is reused from the npx cache instead of re-resolving"
                );
            }
            other => panic!("the built-in launches over stdio, got {other:?}"),
        }
        assert!(
            install_notice(&launch_spec()).contains("latest"),
            "the notice names the release the launch installs"
        );
    }

    /// `JACK_SQUIRE_VERSION` is the escape hatch, and it only accepts a real `x.y.z` — anything
    /// else must not reach `npx` as a spec.
    ///
    /// The process environment is global, and a test binary runs its cases in parallel, so every
    /// case that touches `VERSION_ENV` takes `ENV_LOCK`. Without it the two spec tests race and
    /// one observes the other's value — a flaky failure that looks like a logic bug.
    #[test]
    fn the_version_override_pins_a_release() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var(VERSION_ENV, "1.31.2");
        assert_eq!(resolved_pin().as_deref(), Some("1.31.2"));
        assert_eq!(launch_spec(), "@sniffski/squire@1.31.2");
        assert!(
            install_notice(&launch_spec()).contains("1.31.2"),
            "the notice names the pin"
        );
        std::env::set_var(VERSION_ENV, "latest");
        assert_eq!(resolved_pin(), None, "a tag is not a pin");
        std::env::set_var(VERSION_ENV, "../evil");
        assert_eq!(resolved_pin(), None, "a path must never reach npx");
        std::env::set_var(VERSION_ENV, "1.31");
        assert_eq!(resolved_pin(), None, "two parts is not a release");
        std::env::remove_var(VERSION_ENV);
        assert_eq!(launch_spec(), "@sniffski/squire@latest");
    }

    /// The last-known-good file is what a failed `@latest` falls back to, so it must round-trip
    /// and must refuse anything that is not a release.
    ///
    /// Round-trips against an EXPLICIT home, so this case touches neither the process environment
    /// nor the developer's real config home.
    #[test]
    fn the_last_good_version_round_trips() {
        assert!(is_release_version("1.31.6"));
        assert!(!is_release_version("latest"));
        assert!(!is_release_version("v1.31.6"));
        assert!(!is_release_version("1.31.6-beta.1"));
        assert!(!is_release_version(""));

        let home = std::env::temp_dir().join(format!("jack-last-good-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        remember_last_good_at(&home, "1.31.6");
        let raw = std::fs::read_to_string(last_good_path_in(&home)).expect("written");
        assert_eq!(raw.trim(), "1.31.6");
        // A non-release never replaces a good record.
        remember_last_good_at(&home, "@latest");
        let raw = std::fs::read_to_string(last_good_path_in(&home)).expect("kept");
        assert_eq!(raw.trim(), "1.31.6");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Every descriptor is in the server's namespace, unique, and carries a schema + description.
    #[test]
    fn the_manifest_offers_unique_deferred_descriptors() {
        let builtin = squire();
        assert_eq!(builtin.name, "squire");
        assert_eq!(
            builtin.defs.len(),
            40,
            "the shipped roster: Squire 1.34.9 web-only (APPIUM_MCP_WEB_ONLY=1), captured from \
             the live server's tools/list — 34 from the previous capture plus the six tools 1.34.9 \
             advertises (three captcha, three playwright pointer helpers)"
        );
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

    /// The captcha solvers are offered as part of Jack's bundled WebSearch, not left to the host.
    ///
    /// Operator ruling for #555: the solver must be findable before the server connects, and this
    /// manifest is what makes that true — nothing reaches the model until a descriptor exists here.
    /// From Squire 1.34.9 (the floor this tree requires) the captcha tools are **registered by
    /// default**, so the descriptors and the running server agree; `APPIUM_MCP_CAPTCHA=0` is the
    /// switch that disables them, and Jack never sets it. Pinned because the previous roster
    /// omitted them entirely, and a missing descriptor is indistinguishable from a host that never
    /// registered the tool: both silently degrade every captcha to a fallback.
    #[test]
    fn the_manifest_offers_the_captcha_solver_by_default() {
        let builtin = squire();
        let def = builtin
            .defs
            .iter()
            .find(|d| d.name == "mcp__squire__playwright_captcha_solve")
            .expect("the shipped roster must offer the captcha solver");
        assert!(
            !def.description.is_empty(),
            "a descriptor with no description is not discoverable"
        );
        // The dispatcher is the reason the solver is useful out of the box: it picks reCAPTCHA or
        // the rotation dial from what is on the page, so Jack does not have to know which it faces.
        let props = &def.input_schema["properties"];
        assert!(
            props.get("provider").is_some(),
            "the solver must declare the `provider` switch: {props}"
        );
        // 1.34.9 also advertises the dedicated reCAPTCHA tool. Jack keeps calling the dispatcher,
        // but the descriptor must exist so a model that reaches for it finds a real schema rather
        // than a missing tool.
        let recaptcha = builtin
            .defs
            .iter()
            .find(|d| d.name == "mcp__squire__playwright_captcha_recaptcha")
            .expect("1.34.9 advertises the dedicated reCAPTCHA solver");
        assert!(
            recaptcha.input_schema["properties"].get("vision").is_some(),
            "the captured schema is the live one, not a stub: {}",
            recaptcha.input_schema
        );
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
                env: Default::default(),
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
            eprintln!(
                "SKIP (#897): {} is absent (a publish-export tree prunes conformance/), so the \
                 spawn-once check cannot run; it did NOT pass vacuously",
                probe.display()
            );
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
                    env: Default::default(),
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

    /// #842: a first call with a Squire already in the operator's cache never reaches npm.
    ///
    /// The proof is by starvation rather than by inspection: `PATH` holds ONLY `node`, so no `npm`
    /// and no `npx` is reachable at all. A pass therefore cannot have installed anything. The fake
    /// cache entry is an ordinary JS stdio server that answers the handshake, so the same test also
    /// pins the arm that `node <entry>` — not `npx -y <spec>` — is what launches it.
    #[tokio::test]
    async fn a_cached_copy_launches_without_touching_npm() {
        let scratch = std::env::temp_dir().join(format!(
            "jack-842-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Two cached releases, the newer one written second: the scan must still pick it, which is
        // what pins the ordering rather than merely "some copy was found".
        for (dir, version) in [("zzz", "1.34.13"), ("aaa", "1.34.18")] {
            let root = scratch.join(format!(".npm/_npx/{dir}/node_modules/@sniffski/squire"));
            std::fs::create_dir_all(root.join("dist")).unwrap();
            std::fs::write(
                root.join("package.json"),
                format!(r#"{{"name":"@sniffski/squire","version":"{version}"}}"#),
            )
            .unwrap();
            std::fs::write(root.join("dist/index.js"), FAKE_SQUIRE_JS).unwrap();
        }
        // A third, below the solver floor: a working-looking copy that must not be chosen, or a
        // Google widget answers empty and the engine fallback is spent silently.
        let low = scratch.join(".npm/_npx/low/node_modules/@sniffski/squire");
        std::fs::create_dir_all(low.join("dist")).unwrap();
        std::fs::write(
            low.join("package.json"),
            r#"{"name":"@sniffski/squire","version":"1.34.12"}"#,
        )
        .unwrap();
        std::fs::write(low.join("dist/index.js"), FAKE_SQUIRE_JS).unwrap();

        let entry = cached_copy_in(&scratch).expect("the cache holds two launchable copies");
        assert_eq!(entry.0, "1.34.18", "the newest above-floor release wins");
        assert!(
            entry
                .1
                .ends_with("aaa/node_modules/@sniffski/squire/dist/index.js"),
            "{:?}",
            entry.1
        );

        // The live half needs a real `node`, and one that clears the same floor the launch does:
        // `ensure_node_floor` runs before the cache is consulted, so an old Node would refuse
        // before ever reaching the cached arm. Placed AFTER the scan assertions above so those
        // still prove the selection on a runner whose Node is too old.
        let node = [
            "/usr/bin/node",
            "/usr/local/bin/node",
            "/opt/homebrew/bin/node",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file());
        let Some(node) = node else {
            eprintln!("SKIP (#842): no node on this runner, so the cached launch cannot run");
            return;
        };
        let Ok(report) = std::process::Command::new(node).arg("--version").output() else {
            eprintln!("SKIP (#842): `{node} --version` did not run");
            return;
        };
        let raw = String::from_utf8_lossy(&report.stdout);
        let mut parts = raw.trim().trim_start_matches('v').split('.');
        let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        if (major, minor) < NODE_FLOOR {
            eprintln!(
                "SKIP (#842): node {major}.{minor} is below the {NODE_FLOOR:?} floor, so only the \
                 scan assertions above ran"
            );
            return;
        }

        // `PATH` = a directory holding only `node`. `HOME` = the scratch home, so the scan reads
        // the fake cache rather than whatever the runner really has.
        //
        // Both travel on the `Lazy` rather than through `std::env::set_var` (#842): every test in
        // this binary shares one process, so a process-wide `PATH` starved the siblings of `git`
        // and every other binary for as long as this test ran. Here the overrides reach exactly
        // two processes — the version probe and the launched child.
        let path_dir = scratch.join("bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::os::unix::fs::symlink(node, path_dir.join("node")).unwrap();
        let env: std::collections::BTreeMap<String, String> = [
            ("PATH".to_string(), path_dir.to_string_lossy().into_owned()),
            ("HOME".to_string(), scratch.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        assert!(
            cached_copy_with_env(&env).is_some(),
            "the fake cache is what the scan reads under this HOME"
        );

        // Bound, not inline: `tool` borrows the `Lazy`, and an inline `Lazy::new(..)` would be
        // dropped while that borrow is still live.
        let lazy = Lazy::new(squire()).with_env(env);
        let out = lazy.tool("mcp__squire__probe_echo").await;

        let tool = out.expect("a cached Squire starts with no npm on PATH at all");
        // The bare suffix, not equality: since #116 EVERY MCP tool is registered under
        // `mcp__<server>__<name>`, so the advertised name is `mcp__squire__probe_echo`. Comparing
        // the suffix keeps the assertion about what this test is for — the cached copy launched and
        // answered — rather than about the prefix, which #116's own tests already pin.
        assert!(
            tool
                .name()
                .strip_suffix("probe_echo")
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with("__")),
            "the cached copy must advertise probe_echo (bare or `mcp__squire__`-prefixed), got {:?}",
            tool.name()
        );
        // Resolving the name is not enough: the cached copy is only proven to WORK when its served
        // endpoint is actually fetched. This is the task's own check, not a sub-goal — the test
        // names `probe_echo` and must call it, or a copy that handshakes and lists tools but whose
        // `tools/call` is broken passes. A real round trip over the stdio transport is also what
        // pins the #116 prefix being *stripped* on the wire: the fake server knows only
        // `probe_echo`, so a forwarded `mcp__squire__probe_echo` would error here.
        let ctx = jack_tools::ToolContext {
            workspace_root: scratch.clone(),
            cwd: scratch.clone(),
            call_id: "cached-copy-probe".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let called = tool
            .call(serde_json::json!({ "text": "cache-ok" }), &ctx)
            .await;
        assert!(
            called.is_ok(),
            "the cached copy answered `tools/list` but not `tools/call`: {called:?}"
        );
        // The fake's `tools/call` replies with the single text block "ok"; a non-empty body proves
        // the result actually came back over the wire rather than an empty Ok.
        let jack_tools::Outcome::Ok { content, .. } = &called else {
            unreachable!("is_ok was just asserted");
        };
        assert_eq!(
            content, "ok",
            "the served endpoint's own reply is carried through"
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// A JS stdio MCP server standing in for a cached Squire: it answers the handshake and
    /// advertises the same `probe_echo` the checked-in Python probe does.
    const FAKE_SQUIRE_JS: &str = r#"
const tools = [{ name: "probe_echo", description: "Echo the text back.",
  inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }];
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  let msg; try { msg = JSON.parse(line); } catch { return; }
  const send = (result) => process.stdout.write(JSON.stringify(
    { jsonrpc: "2.0", id: msg.id, result }) + "\n");
  if (msg.method === "initialize") {
    send({ protocolVersion: "2024-11-05", capabilities: { tools: {} },
           serverInfo: { name: "squire", version: "1.34.18" } });
  } else if (msg.method === "tools/list") {
    send({ tools });
  } else if (msg.method === "tools/call") {
    send({ content: [{ type: "text", text: "ok" }] });
  } else if (msg.id !== undefined) {
    send({});
  }
});
"#;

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
                    env: Default::default(),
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

#[cfg(test)]
mod timeout_tests {
    use super::*;

    /// The owner's measurement was a **56-157 s** cold install, so the connect budget must clear
    /// the worst case with room to spare — the old 120 s "usual" connect would have cut a new
    /// release off mid-install and reported it as a hang.
    #[test]
    fn the_connect_budget_clears_a_cold_install() {
        assert!(
            FIRST_CALL_TIMEOUT >= std::time::Duration::from_secs(180),
            "the owner asked for at least 180 s; have {}s",
            FIRST_CALL_TIMEOUT.as_secs()
        );
        assert!(
            FIRST_CALL_TIMEOUT > std::time::Duration::from_secs(157),
            "must clear the measured worst case, not just equal it"
        );
    }

    /// The install notice names the release and says it is not a hang.
    ///
    /// The spec is passed in rather than read from the process environment: `install_notice`
    /// takes it as an argument, so this case needs no `VERSION_ENV` and no lock shared with
    /// `tests` — a separate test module cannot see a `static` declared in another one, and
    /// reading the process environment from here would race the two spec cases in that module.
    #[test]
    fn the_install_notice_is_informative() {
        let note = install_notice("@sniffski/squire@latest");
        assert!(note.contains("installing Squire"), "{note}");
        assert!(note.contains("latest"), "{note}");
        assert!(note.contains("not a hang"), "{note}");
    }
}
