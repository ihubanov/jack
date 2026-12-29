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
// #834: the shared `create_session` argument builder and its visibility choice, so this crate
// never spells `platform`/`headless` itself.
use jack_tools::{create_session_args, Visibility};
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
    launch_spec_in(&std::collections::BTreeMap::new())
}

/// [`launch_spec`] against a scoped session environment (#602).
#[must_use]
fn launch_spec_in(env: &std::collections::BTreeMap<String, String>) -> String {
    match resolved_pin_in(env) {
        Some(version) => format!("{SQUIRE_PACKAGE}@{version}"),
        None => format!("{SQUIRE_PACKAGE}@{SQUIRE_TAG}"),
    }
}

/// The override, if it names a real `x.y.z`. Anything else is ignored with a named warning rather
/// than handed to npm: `npx` would happily treat `../evil` or `latest` as a spec.
///
/// Test-only: every launch path resolves through [`resolved_pin_in`] against its own scoped env
/// (#602), so the no-argument form is kept for the pin-parsing cases alone.
#[cfg(test)]
#[must_use]
pub(crate) fn resolved_pin() -> Option<String> {
    resolved_pin_in(&std::collections::BTreeMap::new())
}

/// [`resolved_pin`] against a scoped session environment (#602).
///
/// A scoped env is the WHOLE environment for that launch: when one is given, the process
/// environment is not consulted at all. Falling back per-key to the process env would let a
/// sibling test's `std::env::set_var` (process-global) choose the release a launch resolves —
/// which is exactly #602: the verifier case resolved `@sniffski/squire@1.31.2` (a pin only another
/// case ever set) while the stub npm answered `1.34.19`.
fn resolved_pin_in(env: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let raw = if env.is_empty() {
        std::env::var(VERSION_ENV).ok()?
    } else {
        env.get(VERSION_ENV).cloned()?
    };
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
///
/// #1057 point 1: **one** number for the whole start, shared with the WebSearch path
/// ([`jack_tools::start_watch::START_BOUND`]). Two different figures for the same download — 120 in
/// the PR text, 180 in the code — was the bug the reviewer caught. The handshake itself is bounded
/// separately and shorter below: by the time it runs the process is up.
const FIRST_CALL_TIMEOUT: std::time::Duration = jack_tools::start_watch::START_BOUND;

/// How often the start's watch is read between steps (#1057): short enough that ctrl+k/Esc and the
/// bound land promptly, long enough not to spin.
const START_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// The same notice for an explicit spec (the fallback retry names the version it is installing).
fn install_notice(spec: &str) -> String {
    format!(
        "installing Squire ({spec})… the first run of a new release can take a few minutes; this is \
         not a hang"
    )
}

// ---- #389: the release is resolved and its tarball verified against npm's recorded
// ---- `dist.integrity` BEFORE `npx` runs it. Everything below is jack-cli-local: the shared
// ---- verifier in `jack_tools::bundled_squire` sits behind the `webfetch` feature, which jack-cli
// ---- does not enable, so it cannot name it here. Fail-open is not an option — an unverified copy
// ---- is never launched.

/// A Squire release as npm describes it, resolved before anything runs (#389).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SquireRelease {
    pub(crate) version: String,
    pub(crate) integrity: String,
    pub(crate) tarball: String,
}

/// Parse `npm view @sniffski/squire@<spec> version dist.integrity dist.tarball --json` (#389).
///
/// Both shapes npm's `--json` output takes are accepted: flat dotted keys
/// (`{"version":…,"dist.integrity":…,"dist.tarball":…}`) and a nested `dist` object. A reply
/// missing any of the three, or carrying an integrity that is not a `sha512-` SRI, is a named
/// refusal — never a launch of an unverified copy.
fn parse_view_json(raw: &str) -> Result<SquireRelease, String> {
    let value: Value = serde_json::from_str(raw.trim()).map_err(|err| {
        format!(
            "Jack could not read the Squire release metadata npm returned ({err}); refusing to \
             run an unverified copy. Check your network/proxy or npm config, then retry."
        )
    })?;
    let str_at = |path: &[&str]| -> Option<String> {
        let mut cursor = &value;
        for key in path {
            cursor = cursor.get(*key)?;
        }
        cursor
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let version = str_at(&["version"]);
    let integrity = str_at(&["dist.integrity"]).or_else(|| str_at(&["dist", "integrity"]));
    let tarball = str_at(&["dist.tarball"]).or_else(|| str_at(&["dist", "tarball"]));
    let (Some(version), Some(integrity), Some(tarball)) = (version, integrity, tarball) else {
        return Err(
            "Jack could not find the Squire release's version, dist.integrity and dist.tarball in \
             npm's reply, so it will not run an unverified copy. Check your network/proxy or npm \
             config, then retry."
                .to_string(),
        );
    };
    if !integrity.starts_with("sha512-") {
        return Err(format!(
            "npm recorded a Squire integrity that is not a sha512- SRI ({integrity}); refusing to \
             run a release Jack cannot verify. Check your network/proxy or npm config, then retry."
        ));
    }
    if !is_release_version(&version) {
        return Err(format!(
            "npm named Squire release `{version}`, which is not an x.y.z release; refusing to run \
             it. Check your network/proxy or npm config, then retry."
        ));
    }
    Ok(SquireRelease {
        version,
        integrity,
        tarball,
    })
}

/// Standard base64 with padding. `clipboard.rs` keeps its own copy but that module is `tui`-gated,
/// so the verifier carries the one function it needs rather than a cross-feature dependency.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The SRI string (`sha512-<base64>`) for a tarball's bytes (#389).
///
/// Computed over the **tarball bytes**, never an unpacked directory tree: npm's `dist.integrity` is
/// defined over the packed `.tgz`, so hashing anything else would compare two different things.
fn sha512_integrity(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha512};
    let digest = Sha512::digest(bytes);
    format!("sha512-{}", base64_encode(&digest[..]))
}

/// Whether `tarball`'s bytes match npm's recorded `integrity` (#389).
///
/// SRI allows several space-separated entries and an optional `?options` suffix; each `sha512-`
/// entry is compared, and a record with no `sha512-` entry does not match (a weaker algorithm is
/// not a pass for a sha512 expectation).
fn integrity_matches(recorded: &str, tarball: &[u8]) -> bool {
    let actual = sha512_integrity(tarball);
    recorded.split_whitespace().any(|entry| {
        let bare = entry.split('?').next().unwrap_or(entry);
        bare.eq_ignore_ascii_case(&actual)
    })
}

/// The named refusal when the npm-packed tarball does not match npm's recorded integrity (#389).
///
/// Security's approved wording, verbatim: it names the release, an integrity prefix, that it is
/// refusing to run, and the likely causes to check. There is deliberately no fallback path.
fn integrity_mismatch_error(version: &str, recorded_integrity: &str) -> String {
    let prefix: String = recorded_integrity.chars().take(24).collect();
    format!(
        "the Squire release npm served ({version}) does not match the integrity npm recorded for \
         it ({prefix}…); refusing to run it. Check your network/proxy or npm config, then retry."
    )
}

/// Whether `url` is npm's tarball URL for the Squire package at `version` (#389).
///
/// npm's tarball URL for `@sniffski/squire@<version>` always ends
/// `/@sniffski/squire/-/squire-<version>.tgz`, so a URL naming any other scope, package or version
/// is refused rather than handed to the cache.
fn is_expected_tarball(url: &str, version: &str) -> bool {
    url.ends_with(&format!("/{SQUIRE_PACKAGE}/-/squire-{version}.tgz"))
}

/// The notice when the resolved Squire is a different release from the remembered last-good one
/// (#389). `None` when it is unchanged or there is no remembered one yet.
fn version_change_notice(previous: Option<&str>, current: &str) -> Option<String> {
    let previous = previous?.trim();
    if previous.is_empty() || previous == current {
        return None;
    }
    Some(format!(
        "Squire changed from {previous} to {current} since the last run; its tarball was verified \
         against npm's recorded integrity before launch"
    ))
}

/// A private temp directory for the packed tarball, removed on drop (#389).
///
/// Mode `0700` where the platform supports it, because the tarball is the thing being verified and
/// no other user should be able to swap it between the hash and the cache add.
struct VerifyDir {
    path: std::path::PathBuf,
}

impl VerifyDir {
    fn new() -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-squire-verify-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&path);
        created.map_err(|err| {
            format!(
                "Jack could not create a private temp directory at {} to verify the Squire \
                 tarball ({err}).",
                path.display()
            )
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for VerifyDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The `npm` program to spawn, resolved on the session `PATH` when one is given (#389).
///
/// Resolved to an absolute path, so the verifier runs the same npm the launch's `PATH` names rather
/// than whatever a stray lookup might find. When the session `PATH` is given and names no npm, the
/// answer is `None` — "npm could not be asked" — rather than falling back to a bare `npm` lookup on
/// the process `PATH`, which would be a different environment than the one the launch runs in.
fn npm_program(env: &std::collections::BTreeMap<String, String>) -> Option<String> {
    match env.get("PATH") {
        Some(path) => {
            for dir in std::env::split_paths(path) {
                for name in ["npm", "npm.cmd", "npm.exe"] {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                }
            }
            None
        }
        None => Some("npm".to_string()),
    }
}

/// Run `npm` on the session `PATH` with the child-env scrub applied (#385, #389). `None` when the
/// session `PATH` names no npm at all.
fn npm_command(
    env: &std::collections::BTreeMap<String, String>,
    args: &[String],
) -> Option<std::process::Command> {
    let mut command = std::process::Command::new(npm_program(env)?);
    command.args(args);
    jack_tools::child_env::apply_child_env_scrub(&mut command);
    jack_tools::child_oom::apply_oom_adj(&mut command);
    if let Some(path) = env.get("PATH") {
        command.env("PATH", path);
    }
    Some(command)
}

/// Resolve the Squire release npm would serve for `spec`, or say npm could not be asked (#389).
///
/// `Ok(None)` means npm itself could not answer (absent, offline, registry down) — the caller
/// decides whether that is an offline fallback (a floating tag) or a warning (an explicit pin).
/// `Err` means npm DID answer and the answer is unacceptable (unparseable, no sha512 integrity) —
/// a hard refusal.
fn resolve_release(
    spec: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<Option<SquireRelease>, String> {
    let args = vec![
        "view".to_string(),
        spec.to_string(),
        "version".to_string(),
        "dist.integrity".to_string(),
        "dist.tarball".to_string(),
        "--json".to_string(),
    ];
    let Some(mut command) = npm_command(env, &args) else {
        // No npm on the session PATH: npm cannot be asked, not a refusal.
        return Ok(None);
    };
    let Ok(output) = command.output() else {
        return Ok(None);
    };
    if !output.status.success() {
        return Ok(None);
    }
    parse_view_json(&String::from_utf8_lossy(&output.stdout)).map(Some)
}

/// Download the release tarball without running it, and return its path (#389).
fn pack_release(
    release: &SquireRelease,
    dest: &std::path::Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<std::path::PathBuf, String> {
    let spec = format!("{SQUIRE_PACKAGE}@{}", release.version);
    let args = vec![
        "pack".to_string(),
        spec.clone(),
        "--pack-destination".to_string(),
    ];
    let mut command = npm_command(env, &args).ok_or_else(|| {
        format!(
            "Jack resolved Squire {spec} but no `npm` was found on PATH to download its tarball. \
             Refusing to run an unverified copy."
        )
    })?;
    command.arg(dest);
    let output = command.output().map_err(|err| {
        format!(
            "Jack resolved Squire {spec} but `npm pack` could not run to download its tarball \
             ({err}). Refusing to run an unverified copy; check your network/proxy or npm config, \
             then retry."
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "Jack resolved Squire {spec} but `npm pack` could not download its tarball to verify \
             it ({}). Refusing to run an unverified copy; check your network/proxy or npm config, \
             then retry.",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let expected = format!("sniffski-squire-{}.tgz", release.version);
    let found = std::fs::read_dir(dest)
        .map_err(|err| {
            format!(
                "Jack could not list the Squire tarball directory at {} ({err}).",
                dest.display()
            )
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|entry| entry.file_name().and_then(|n| n.to_str()) == Some(expected.as_str()));
    found.ok_or_else(|| {
        format!(
            "`npm pack` for {spec} did not produce the expected tarball {expected}; refusing to \
             run an unexpected package."
        )
    })
}

/// Verify the npm-packed tarball against npm's recorded `dist.integrity`, then add it to the cache
/// (#389).
///
/// The route-A sequence security approved: pack without running code, sha512 the `.tgz`, compare
/// against `dist.integrity`; on match `npm cache add <tarball>`, on mismatch REFUSE with the named
/// error. There is no branch that continues after a mismatch.
fn verify_release(
    release: &SquireRelease,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let dir = VerifyDir::new()?;
    let tarball = pack_release(release, dir.path(), env)?;
    let bytes = std::fs::read(&tarball).map_err(|err| {
        format!(
            "Jack could not read the packed Squire tarball at {} to verify it ({err}).",
            tarball.display()
        )
    })?;
    if !integrity_matches(&release.integrity, &bytes) {
        return Err(integrity_mismatch_error(
            &release.version,
            &release.integrity,
        ));
    }
    let args = vec!["cache".to_string(), "add".to_string()];
    let mut command = npm_command(env, &args).ok_or_else(|| {
        "no `npm` was found on PATH to add the verified Squire tarball to the cache.".to_string()
    })?;
    command.arg(&tarball);
    let output = command.output().map_err(|err| {
        format!("Jack could not add the verified Squire tarball to the npm cache ({err}).")
    })?;
    if !output.status.success() {
        return Err(format!(
            "Jack verified Squire {} but `npm cache add` failed ({}). Refusing to launch without \
             the verified tarball cached.",
            release.version,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// The outcome of asking npm about the release a launch is about to run (#389).
enum ReleaseCheck {
    /// npm answered and the tarball matched npm's recorded integrity.
    Verified(SquireRelease),
    /// npm could not be asked at all (absent, offline, or no entry). The caller decides: a pin
    /// warns and launches; a floating tag may fall back to the operator's cached copy.
    Unreachable(String),
}

/// Resolve `spec` and verify its tarball, or refuse (#389).
///
/// `Err` is a hard refusal: an integrity mismatch, an unexpected package, a below-floor release, or
/// npm answering with something Jack cannot verify. `Ok(Unreachable)` is npm being unreachable.
fn check_release(
    spec: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<ReleaseCheck, String> {
    let Some(release) = resolve_release(spec, env)? else {
        return Ok(ReleaseCheck::Unreachable(format!(
            "`npm view {spec}` could not resolve the Squire release"
        )));
    };
    if !is_expected_tarball(&release.tarball, &release.version) {
        return Err(format!(
            "npm resolved Squire {spec} to a tarball Jack does not recognise as the Squire package \
             ({}); refusing to run an unexpected package. Check your network/proxy or npm config, \
             then retry.",
            release.tarball
        ));
    }
    if !meets_solver_floor(&release.version) {
        return Err(format!(
            "Squire {} is below the {}.{}.{} release that carries the reCAPTCHA solver; refusing \
             to run it. Unset {VERSION_ENV} to use the bundled latest release, or pin {}.{}.{} or \
             newer.",
            release.version,
            SOLVER_FLOOR.0,
            SOLVER_FLOOR.1,
            SOLVER_FLOOR.2,
            SOLVER_FLOOR.0,
            SOLVER_FLOOR.1,
            SOLVER_FLOOR.2
        ));
    }
    verify_release(&release, env)?;
    Ok(ReleaseCheck::Verified(release))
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
    jack_tools::child_oom::apply_oom_adj(&mut probe);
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

/// The word a browser tool's description starts with (#1057 point 4).
///
/// Three of about 95 runs called a browser tool on a job with no browser — `list_sessions`, because
/// the lead was looking for its helpers. Nothing in the server's own text says the tool needs a
/// browser: `Navigate the AI's currently active tab to a URL` names a tab, and `List all active
/// Appium sessions` names Appium and then the WRONG family. `find_tools` scores a query against
/// name plus the first sentence of the description, so "browser" only reaches a tool that has the
/// word — and these do not.
///
/// Prefixed at the wrapper ([`browser_prefixed`]) rather than in the server, so it costs nothing
/// upstream and applies to both paths: the checked-in manifest, and the connected server's own
/// roster that replaces it. The word leads, so it also leads the one-line summary `find_tools`
/// shows.
///
/// EVERY tool of this server, not only `playwright_*`: the one that was wrongly chosen,
/// `list_sessions`, is an `Appium`-named tool, and the session tools are exactly the ones a lead
/// looks for when it means "my helpers". Marking only the `playwright_` family would have left the
/// recorded miss unmarked.
const BROWSER_PREFIX: &str = jack_tools::BROWSER_MARKER;

/// What a session tool's own words leave open, appended to its description (#1057 point 4).
///
/// The word "sessions" is ambiguous in this session: Jack has helpers (agents, tasks) of its own.
/// `list_sessions` lists NEITHER — it lists the browser and phone sessions this server drives.
/// The first attempt said "Jack's own helper sessions: agent, task, helper", which made a lead
/// expect its helpers and then read a roster of browser sessions. This says the opposite, plainly.
///
/// Appended rather than prefixed: the word "browser" must keep leading, because that is what the
/// caller needs to know before spending a call on this server.
const SESSION_TAIL: &str = " (browser and phone sessions, not Jack's own helpers)";

/// The same description with [`BROWSER_PREFIX`] in front, for a tool of this server.
///
/// Idempotent: a description that already leads with the word is left alone, and [`SESSION_TAIL`]
/// is tagged onto a session tool once, by checking for it.
fn browser_prefixed(name: &str, description: String) -> String {
    let prefixed = if description.starts_with(BROWSER_PREFIX) {
        description
    } else {
        format!("{BROWSER_PREFIX}{description}")
    };
    if name.contains("session") && !prefixed.ends_with(SESSION_TAIL) {
        format!("{prefixed}{SESSION_TAIL}")
    } else {
        prefixed
    }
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
                    let name = format!("mcp__{SQUIRE}__{}", tool.get("name")?.as_str()?);
                    let description = tool.get("description")?.as_str()?.to_string();
                    Some(ToolDefinition {
                        description: browser_prefixed(&name, description),
                        name,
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
    /// When the CURRENT start began, or `None` when nothing is starting (#1057 point 2).
    ///
    /// The bound is spent once, by the call that began the start. A call arriving while it is still
    /// going is told "still starting" at once instead of sitting through a second bound — the stand
    /// #1050 records is a 130 s wait, and repeating it is the defect, not the cure.
    ///
    /// It is a TIMESTAMP and not a flag so it cannot wedge: a start that died with its call is taken
    /// over by the next call once [`jack_tools::start_watch::START_BOUND`] has passed since it began.
    starting: std::sync::Mutex<Option<std::time::Instant>>,
    /// The switches of the call that is asking: where a slow start may be announced, and what can
    /// stop it. Armed per call by [`Lazy::watch_start`], read by [`Lazy::tool`].
    watch: std::sync::Mutex<jack_tools::start_watch::StartWatch>,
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
            starting: Default::default(),
            watch: Default::default(),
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
    ///
    /// The pin is read from THIS launch's scoped env (`with_env`, #842), not the process
    /// environment: a launch handed an env must resolve from that env alone, or a process-global
    /// pin leaks in (#602).
    fn spec_and_version(&self) -> (String, String) {
        match resolved_pin_in(&self.env) {
            Some(pin) => (format!("{SQUIRE_PACKAGE}@{pin}"), pin),
            None => (launch_spec_in(&self.env), SQUIRE_TAG.to_string()),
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
    pub(crate) async fn tool(
        self: &std::sync::Arc<Self>,
        wire_name: &str,
    ) -> Result<&McpTool, String> {
        if self.session.get().is_none() {
            self.start_bounded().await?;
        }
        // #1057 point 2: a start that ran out of its bound returns without a session (it is still
        // running underneath), so the call is told at once rather than waiting a second bound.
        let Some(started) = self.session.get() else {
            return Err(jack_tools::start_watch::still_starting_error(&format!(
                "built-in MCP server `{}`",
                self.builtin.name
            )));
        };
        let session = started.as_ref().map_err(Clone::clone)?;
        session.tool(wire_name).ok_or_else(|| {
            format!(
                "built-in MCP server `{}` does not advertise `{wire_name}`",
                self.builtin.name
            )
        })
    }

    /// Arm this call's start watch: where a slow start may be announced, and what can stop it
    /// (#1057 point 1).
    ///
    /// Taken from the CALL's context, so ctrl+k/Esc and the operator's notice channel reach the
    /// wait the call is about to have, and never a later call's.
    fn watch_start(&self, ctx: &jack_tools::ToolContext) {
        *self.watch.lock().unwrap_or_else(|err| err.into_inner()) =
            jack_tools::start_watch::StartWatch {
                notice: ctx.output.clone(),
                cancelled: ctx.cancelled.clone(),
                bound: jack_tools::start_watch::start_bound(),
            };
    }

    /// Start the server under the call's watch: bounded, stoppable, and owned by ONE call.
    ///
    /// The bound is spent once. A call that arrives while another start is still running is told
    /// "still starting" at once — the same three minutes must not be paid twice for one download.
    /// The timestamp heals a start whose call died: once twice [`jack_tools::start_watch::START_BOUND`]
    /// has passed since it began, the next call takes over rather than reading a wedged flag. Twice,
    /// and not once: the call that spent the bound has already told the lead the server is still
    /// starting, so the very next call must NOT buy a second full wait — that would be the same
    /// three minutes twice over, which is exactly the stand #1050 records.
    async fn start_bounded(self: &std::sync::Arc<Self>) -> Result<(), String> {
        let name = self.builtin.name.clone();
        let subject = format!("built-in MCP server `{name}`");
        let watch = self
            .watch
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let bound = watch.bound;
        // How long a start may keep a later call off before it is assumed dead with its caller.
        let heal_after = bound.saturating_mul(2);
        {
            let mut slot = self.starting.lock().unwrap_or_else(|err| err.into_inner());
            match *slot {
                Some(began) if began.elapsed() < heal_after => {
                    jack_provider::debug::log(&format!(
                        "jack-squire: already starting ({} ms in), not waiting again",
                        began.elapsed().as_millis()
                    ));
                    return Err(jack_tools::start_watch::still_starting_error(&subject));
                }
                _ => *slot = Some(std::time::Instant::now()),
            }
        }
        let began = std::time::Instant::now();
        // Detached ON PURPOSE: the start must outlive the call that gave up on it, and store its own
        // answer when it gets one. Killed with the call, "still starting" would be a claim about a
        // process nobody is driving any more — and the download would only resume on the next call,
        // which is the stand #1050 records.
        let this = std::sync::Arc::clone(self);
        let task_watch = watch.clone();
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let out = this.start_watched(&task_watch).await;
            // A real failure is cached, so the next call reports it instead of paying the wait
            // again. A start that ran out of time is NOT the failure the server has: it keeps
            // running and lands here instead, so the next call finds a session (or a real error) —
            // never a replayed bound sentence.
            let _ = this.session.set(out);
            *this.starting.lock().unwrap_or_else(|err| err.into_inner()) = None;
            let _ = done.send(());
        });
        // The slow line: at half the bound, capped, so a shortened bound still gets it early.
        let slow_at = jack_tools::start_watch::SLOW_START_LINE_AT
            .min(bound / 2)
            .max(std::time::Duration::from_millis(1));
        let mut said_slow = false;
        let mut finished = finished;
        loop {
            if watch.stopped() {
                // The task carries on underneath and stores the answer; this call stops waiting.
                return Err(jack_tools::start_watch::start_cancelled_error(&subject));
            }
            if began.elapsed() >= bound {
                return Err(jack_tools::start_watch::start_bound_error(&subject, bound));
            }
            if !said_slow && began.elapsed() >= slow_at {
                said_slow = true;
                watch.say(jack_tools::start_watch::SLOW_START_NOTICE);
            }
            tokio::select! {
                _ = &mut finished => return Ok(()),
                () = tokio::time::sleep(START_POLL_INTERVAL) => {}
            }
        }
    }

    /// The start itself, with each blocking step logged and moved off the polling thread.
    async fn start_watched(
        &self,
        watch: &jack_tools::start_watch::StartWatch,
    ) -> Result<ServerSession, String> {
        let name = self.builtin.name.clone();
        // The floor, the last-good bookkeeping and the npm lookup all belong to the `npx` launch. A
        // configured server (a stub, a probe, an operator override) has no upstream release to
        // float on, so none of it applies: the retry would replay a failure the server cannot fix,
        // and the lookup would spawn `npm` from a process that has nothing to do with this server.
        let floats = launches_through_npx(&self.builtin.config);
        let (spec, version) = self.spec_and_version();
        let pinned = resolved_pin_in(&self.env).is_some();
        // A first run is announced AT ONCE (point 1): the wait is then a download, and a download
        // nobody announced reads as the hang #1050 records. Only when nothing is cached — and
        // BEFORE the node floor, which is itself a child process and on a cold machine the first
        // thing that can be slow (#1057 point 3).
        if floats && jack_tools::start_watch::never_installed_env(&self.env) {
            watch.say(&jack_tools::start_watch::first_install_notice(&spec));
        }
        if floats {
            // #1057 point 3: the `node --version` probe is a child and blocks its thread, so on this
            // path — where there is no npm folder to blame — nothing used to bound it. Moved off the
            // polling thread so the watch can still fire, and logged like the npm steps so a slow
            // start says where it is.
            jack_provider::debug::log("jack-squire: node floor check begin");
            let floor_started = std::time::Instant::now();
            let env = self.env.clone();
            tokio::task::spawn_blocking(move || ensure_node_floor_env(&env))
                .await
                .map_err(|err| format!("built-in MCP server `{name}` could not start: {err}"))?
                .map_err(|err| format!("built-in MCP server `{name}` could not start: {err}"))?;
            jack_provider::debug::log(&format!(
                "jack-squire: node floor check took {} ms",
                floor_started.elapsed().as_millis()
            ));
        }
        // #389: resolve the release npm would serve and verify its tarball against npm's recorded
        // `dist.integrity` BEFORE `npx` runs anything. Only the `npx` launch has a registry release
        // to verify — a configured server runs whatever binary it was given.
        let mut launch_spec = spec.clone();
        // #315: which release actually came up. A pin names itself; a floating tag does NOT, because
        // the server's `serverInfo.version` is hardcoded — so the number has to come from npm,
        // which is exactly what the #389 check just asked it for.
        let mut resolved: Option<String> = if floats && pinned {
            Some(version.clone())
        } else {
            None
        };
        // Whether npm could not be asked at all (absent, offline). Only then may the #842 cached
        // copy stand in; a reachable npm whose answer is WRONG is a hard refusal below, never a
        // fallback to the cache.
        let mut npm_unreachable = false;
        if floats {
            let check = tokio::task::spawn_blocking({
                let spec = spec.clone();
                let env = self.env.clone();
                move || check_release(&spec, &env)
            })
            .await
            .map_err(|err| format!("built-in MCP server `{name}` could not start: {err}"))?;
            match check? {
                ReleaseCheck::Verified(release) => {
                    if !pinned {
                        if let Some(notice) =
                            version_change_notice(last_good().as_deref(), &release.version)
                        {
                            emit_notice(&notice);
                        }
                    }
                    // Launch the EXACT release that was verified, not the floating tag:
                    // `npx -y @latest` would re-resolve the tag and could install a different
                    // version than the one whose bytes Jack just checked.
                    launch_spec = format!("{SQUIRE_PACKAGE}@{}", release.version);
                    resolved = Some(release.version);
                }
                ReleaseCheck::Unreachable(detail) => {
                    if pinned {
                        // Ruling 6: a pin is the operator's explicit escape hatch. If the registry
                        // cannot be reached to verify it, warn and launch it — a missing entry must
                        // not block an explicitly pinned release.
                        emit_notice(&format!(
                            "warning: could not verify Squire {spec} against npm ({detail}); \
                             launching the pinned release unverified"
                        ));
                    } else {
                        npm_unreachable = true;
                    }
                }
            }
        }
        // #842: the operator's own cache already holds a Squire, so a cold start with npm
        // unreachable launches that instead of waiting minutes for npm. Only for the
        // floating tag, and only when npm could NOT be asked — when npm answers, the #389
        // check above already ran (and refused a mismatch), so the cache is never a way
        // around it.
        let cached = if floats && !pinned && npm_unreachable {
            cached_copy_with_env(&self.env)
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
                    emit_notice(&install_notice(&launch_spec));
                }
                self.connect_with(launch_spec.clone(), &name).await
            }
        };
        if floats && session.is_err() && !pinned {
            if let Some(fallback) = last_good() {
                let fallback_spec = format!("{SQUIRE_PACKAGE}@{fallback}");
                // #389: the last-known-good fallback is a release too, so it is verified
                // before it runs — an unverified copy is never launched, on any path. A
                // registry that cannot be asked keeps the offline fallback working.
                let permitted = matches!(
                    check_release(&fallback_spec, &self.env),
                    Ok(ReleaseCheck::Verified(_) | ReleaseCheck::Unreachable(_))
                );
                if permitted {
                    // #746: mid-turn, like the install notice above — same surface.
                    emit_notice(&format!(
                        "warning: Squire {SQUIRE_TAG} did not start; retrying the last \
                                 version that worked ({fallback})"
                    ));
                    session = self.connect_with(fallback_spec, &name).await;
                    if session.is_ok() {
                        resolved = Some(fallback.clone());
                        jack_provider::debug::log(&format!(
                            "jack-squire: {SQUIRE_TAG} failed to start; fell back to \
                                     last-known-good {fallback}"
                        ));
                    }
                }
            }
        }
        let session = session?;
        if let Some(version) = resolved.clone() {
            remember_last_good(&version);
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
                description: browser_prefixed(tool.name(), tool.description().to_string()),
                input_schema: tool.schema(),
            })
            .collect();
        if !advertised.is_empty() {
            self.connected_defs.set(advertised).ok();
        }
        // #315: the resolved release is what the operator asked to see under `--debug`.
        // `spec` alone says `@latest`, which names the TAG and not the version in use.
        //
        // #389: the version is now resolved UP FRONT (the integrity check asked npm), so
        // "unresolved" means npm could not be asked — not a queued lookup.
        let unresolved = if floats {
            "unresolved (npm could not be asked)"
        } else {
            "n/a (not an npx launch: no upstream release)"
        };
        jack_provider::debug::log(&format!(
            "jack-squire: launched spec={launch_spec} version={} pinned={pinned} \
                     tools_advertised={} fallback_roster={}",
            resolved.as_deref().unwrap_or(unresolved),
            session.tools.len(),
            self.builtin.defs.len()
        ));
        Ok(session)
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
        self: &std::sync::Arc<Self>,
        wire_name: &str,
        input: &Value,
        ctx: &jack_tools::ToolContext,
    ) -> Result<jack_tools::Outcome, String> {
        // #1057: armed from THIS call's context before anything waits, so ctrl+k/Esc and the
        // operator's notice line belong to the wait this call is about to have.
        self.watch_start(ctx);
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
        // #834: the arguments come from the ONE shared builder, so this path can no longer drift
        // from WebSearch's own. `headless: true` is therefore sent here too, explicitly, instead of
        // being left to Squire's default.
        let made = create
            .call(
                create_session_args(None, None, None, Visibility::Headless),
                ctx,
            )
            .await;
        match made {
            jack_tools::Outcome::Ok { content, .. } => Some(format!(
                "no browser session was open; one was created for this call \
                 (platform=web) so it could run now.\n\n{content}"
            )),
            jack_tools::Outcome::Error { message, .. } => Some(format!(
                "no browser session was open and creating one failed ({message}); \
                 the call below ran without it."
            )),
            jack_tools::Outcome::Denied { reason, .. } => {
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

    /// #602: a launch handed a scoped session env resolves its release from THAT env and never
    /// from the process, where a sibling case's `std::env::set_var` lives.
    ///
    /// The overlap that flaked the `feature-gates` job: `the_version_override_pins_a_release` has
    /// `VERSION_ENV=1.31.2` on the process while the verifier case launches through `with_env`, so
    /// the verifier resolved `view @sniffski/squire@1.31.2` and then packed `1.34.19` — the answer
    /// the stub npm gives any spec — and `:2098`'s assertion saw the mismatch.
    #[test]
    fn a_scoped_session_env_is_the_whole_launch_environment_602() {
        let mut scoped = std::collections::BTreeMap::new();
        scoped.insert("PATH".to_string(), "/usr/bin".to_string());
        scoped.insert(VERSION_ENV.to_string(), "1.34.19".to_string());
        assert_eq!(
            Lazy::new(squire()).with_env(scoped).spec_and_version(),
            (
                "@sniffski/squire@1.34.19".to_string(),
                "1.34.19".to_string()
            ),
            "a pin in the scoped env is the one the launch must resolve"
        );

        // A scoped env carrying NO pin must not inherit the process one.
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var(VERSION_ENV, "1.31.2");
        let mut path_only = std::collections::BTreeMap::new();
        path_only.insert("PATH".to_string(), "/usr/bin".to_string());
        let (spec, version) = Lazy::new(squire()).with_env(path_only).spec_and_version();
        std::env::remove_var(VERSION_ENV);
        assert_eq!(
            (spec.as_str(), version.as_str()),
            ("@sniffski/squire@latest", "latest"),
            "a process pin must never reach a launch that asked for a scoped env (#602)"
        );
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
        let lazy = std::sync::Arc::new(Lazy::new(squire()));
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
        let lazy = std::sync::Arc::new(Lazy::new(builtin));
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
        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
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
        let lazy = std::sync::Arc::new(Lazy::new(Builtin {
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
        }));
        let err = lazy
            .tool("mcp__squire__anything")
            .await
            .err()
            .expect("a launch command that cannot run must be a named error");
        assert!(err.contains("could not start"), "{err}");
        assert!(err.contains("/nonexistent-jack-315-binary"), "{err}");
    }

    // ---- #389: the bundled Squire release is verified against npm's recorded `dist.integrity`
    // ---- BEFORE `npx` runs it. These cases drive the REAL launch path with a stub `npm` on the
    // ---- session PATH, so they observe the argv the verifier actually used.

    /// The fixture tarball bytes npm's `pack` stub writes, and the SRI an INDEPENDENT tool records
    /// for them — `python3 -c 'hashlib.sha512(...)'` + `base64`, so the expected value is not
    /// Jack's own output agreeing with itself.
    const TARBALL_PAYLOAD: &str = "squire-fixture-1.34.19";
    /// A one-byte different payload (`1.34.19` → `1.34.18`): the tampered release.
    const TAMPERED_PAYLOAD: &str = "squire-fixture-1.34.18";
    const TARBALL_SRI: &str = "sha512-8Op4uQlvBJsM14sYhLH8OSVnwaGZ8+hXuHj0REDssgUpQiYxGuW8VlGbJcrtwkXvwAVK9c0fydWS9aNgF86KtQ==";
    const TARBALL_URL: &str = "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz";

    /// A stdio MCP server standing in for the launched Squire, so the positive control can get all
    /// the way through the handshake and prove the verified launch still works end to end.
    const STUB_SQUIRE_JS: &str = r#"
const tools = [{ name: "probe_echo", description: "Echo the text back.",
  inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }];
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  let msg; try { msg = JSON.parse(line); } catch { return; }
  const send = (result) => process.stdout.write(JSON.stringify(
    { jsonrpc: "2.0", id: msg.id, result }) + "\n");
  if (msg.method === "initialize") {
    send({ protocolVersion: "2024-11-05", capabilities: { tools: {} },
           serverInfo: { name: "squire", version: "1.34.19" } });
  } else if (msg.method === "tools/list") {
    send({ tools });
  } else if (msg.method === "tools/call") {
    send({ content: [{ type: "text", text: "ok" }] });
  } else if (msg.id !== undefined) {
    send({});
  }
});
"#;

    /// Write an executable stub at `path`.
    fn write_exec(path: &std::path::Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    /// A `node` that clears the floor on `--version` and is the runner's real `node` for anything
    /// else, so both the floor probe and a launched JS server work.
    fn real_node() -> Option<String> {
        [
            "/usr/bin/node",
            "/usr/local/bin/node",
            "/opt/homebrew/bin/node",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .map(str::to_string)
    }

    /// A sandbox whose PATH holds only stubs: `node` (real, with a floor-clearing `--version`),
    /// `npm` (records every argv and answers `view`/`pack`), and `npx` (records its argv and then
    /// runs the stub Squire so a permitted launch still completes the MCP handshake).
    ///
    /// `payload` is what the `pack` stub writes as the tarball, so the caller decides whether the
    /// bytes npm serves match the integrity npm recorded.
    fn integrity_sandbox(
        tag: &str,
        payload: &str,
    ) -> Option<(
        std::path::PathBuf,
        std::collections::BTreeMap<String, String>,
    )> {
        let node = real_node()?;
        let scratch = std::env::temp_dir().join(format!(
            "jack-389-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = scratch.join("bin");
        let npm_log = scratch.join("npm-argv.log");
        let npx_log = scratch.join("npx-argv.log");
        let fake = scratch.join("stub-squire.js");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(&fake, STUB_SQUIRE_JS).unwrap();

        write_exec(
            &bin.join("node"),
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo v22.12.0; exit 0; fi\nexec {node} \"$@\"\n"
            ),
        );
        // `npm view` answers with npm's real JSON shape (flat dotted keys, as the registry probe
        // returned); `npm pack` writes the tarball npm would have served; `npm cache add` is
        // recorded and succeeds. Every argv is appended to a log the test asserts on.
        write_exec(
            &bin.join("npm"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\ncase \"$1\" in\n  view) printf '%s' '{{\"version\":\"1.34.19\",\"dist.integrity\":\"{sri}\",\"dist.tarball\":\"{url}\"}}' ;;\n  pack) printf '%s\\n' '{payload}' > \"$4/sniffski-squire-1.34.19.tgz\" ;;\nesac\nexit 0\n",
                log = npm_log.display(),
                sri = TARBALL_SRI,
                url = TARBALL_URL,
                payload = payload,
            ),
        );
        write_exec(
            &bin.join("npx"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nexec {node} '{fake}'\n",
                log = npx_log.display(),
                fake = fake.display(),
            ),
        );

        let env: std::collections::BTreeMap<String, String> = [
            ("PATH".to_string(), bin.to_string_lossy().into_owned()),
            ("HOME".to_string(), scratch.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        Some((scratch, env))
    }

    fn read_log(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// #389: fixture-based parse of npm's `view … --json` reply, with NO live npm. Both shapes npm
    /// emits are accepted, and the registry probe's real answer (`1.34.19`) is the fixture.
    #[test]
    fn the_npm_view_json_parses_into_version_integrity_and_tarball() {
        let flat = r#"{"version":"1.34.19","dist.integrity":"sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==","dist.tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}"#;
        let release = parse_view_json(flat).expect("flat dotted keys must parse");
        assert_eq!(release.version, "1.34.19");
        assert_eq!(
            release.integrity,
            "sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA=="
        );
        assert_eq!(
            release.tarball,
            "https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"
        );

        let nested = r#"{"version":"1.34.19","dist":{"integrity":"sha512-fV/wIafYIPFNosM1ZNM+hnhpb9rSHiAIO8gISP8MmsNBBB190rlDHwGFUXeKj/5P+d/679oA+Dd/Gy//WvogkA==","tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}}"#;
        assert_eq!(parse_view_json(nested).unwrap(), release);
    }

    /// #389: a reply missing any of the three, a non-`sha512-` integrity, a non-`x.y.z` version, or
    /// non-JSON is a named refusal — never a launch of an unverified copy.
    #[test]
    fn an_unusable_npm_view_reply_is_refused() {
        let missing = r#"{"version":"1.34.19","dist.integrity":"sha512-AAAA"}"#;
        assert!(parse_view_json(missing).is_err(), "{missing}");

        let weak = r#"{"version":"1.34.19","dist.integrity":"sha1-AAAA","dist.tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}"#;
        assert!(parse_view_json(weak).is_err(), "{weak}");

        let bad_ver = r#"{"version":"1.34.19-beta.1","dist.integrity":"sha512-AAAA","dist.tarball":"https://registry.npmjs.org/@sniffski/squire/-/squire-1.34.19.tgz"}"#;
        assert!(parse_view_json(bad_ver).is_err(), "{bad_ver}");

        assert!(parse_view_json("not json").is_err());
    }

    /// #389: the sha512 of a tarball matches npm's recorded SRI exactly (positive control), and a
    /// ONE-BYTE-FLIPPED tarball does NOT match — the tampered-release refusal.
    ///
    /// The fixture bytes carry the trailing newline the `npm pack` stub writes (`printf '%s\n'`),
    /// and `TARBALL_SRI` is that exact byte string hashed by an independent tool (python3
    /// `hashlib.sha512` + base64), not by Jack's own encoder.
    #[test]
    fn a_matching_sha512_passes_and_a_one_byte_flip_is_refused() {
        let good = format!("{TARBALL_PAYLOAD}\n").into_bytes();
        assert!(
            integrity_matches(TARBALL_SRI, &good),
            "a matching sha512 must pass"
        );
        assert_eq!(sha512_integrity(&good), TARBALL_SRI);

        let mut flipped = good.to_vec();
        flipped[0] ^= 0x01;
        assert!(
            !integrity_matches(TARBALL_SRI, &flipped),
            "a one-byte-flipped tarball must be refused"
        );

        let err = integrity_mismatch_error("1.34.19", TARBALL_SRI);
        assert!(
            err.contains("does not match the integrity npm recorded for it"),
            "{err}"
        );
        assert!(err.contains("refusing to run it"), "{err}");
        assert!(err.contains("1.34.19"), "{err}");
    }

    /// #389: a version change from the remembered last-good is noticed; no change is silent; and an
    /// unexpected package name is not a Squire tarball.
    #[test]
    fn a_version_change_is_noticed_and_an_unexpected_package_is_refused() {
        assert!(version_change_notice(None, "1.34.19").is_none());
        assert!(version_change_notice(Some("1.34.19"), "1.34.19").is_none());
        let notice =
            version_change_notice(Some("1.34.18"), "1.34.19").expect("a change must notice");
        assert!(
            notice.contains("1.34.18") && notice.contains("1.34.19"),
            "{notice}"
        );

        assert!(is_expected_tarball(TARBALL_URL, "1.34.19"));
        assert!(!is_expected_tarball(
            "https://registry.npmjs.org/@evil/squire/-/squire-1.34.19.tgz",
            "1.34.19"
        ));
        assert!(!is_expected_tarball(TARBALL_URL, "1.34.18"));
    }

    /// #389 RED: npm's recorded `dist.integrity` must be consulted BEFORE the launch. On unmodified
    /// main nothing asks npm about the release at all — the `npx -y @sniffski/squire@latest` spawn
    /// is the first thing that happens — so the argv log is empty and this fails.
    ///
    /// RED on main. GREEN once the verifier lands.
    #[tokio::test]
    async fn the_release_is_resolved_and_its_tarball_verified_before_npx_spawns() {
        let Some((scratch, env)) = integrity_sandbox("verified", TARBALL_PAYLOAD) else {
            eprintln!("SKIP (#389): no node on this runner");
            return;
        };
        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let out = lazy.tool("mcp__squire__probe_echo").await;
        let argv = read_log(&scratch.join("npm-argv.log"));

        assert!(
            argv.contains("view @sniffski/squire@latest version dist.integrity dist.tarball --json"),
            "the launch must resolve the release's integrity from npm before spawning; npm saw: {argv:?}"
        );
        assert!(
            argv.contains("pack @sniffski/squire@1.34.19 --pack-destination"),
            "the tarball must be packed (without running it) to be verified; npm saw: {argv:?}"
        );
        assert!(
            argv.contains("cache add"),
            "the VERIFIED tarball must be handed to the cache so the launch installs those exact \
             bytes; npm saw: {argv:?}"
        );
        assert!(
            out.is_ok(),
            "a matching sha512 must still launch the server: {:?}",
            out.map(|tool| tool.name().to_string())
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// #389 RED: a tarball whose bytes do not match npm's recorded integrity is REFUSED with the
    /// named error, and neither `npx` nor the cache add is ever reached.
    ///
    /// RED on main. GREEN once the verifier lands.
    #[tokio::test]
    async fn a_tampered_release_is_refused_and_never_spawns_npx() {
        let Some((scratch, env)) = integrity_sandbox("tampered", TAMPERED_PAYLOAD) else {
            eprintln!("SKIP (#389): no node on this runner");
            return;
        };
        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let err = lazy
            .tool("mcp__squire__probe_echo")
            .await
            .err()
            .expect("a tarball that does not match npm's recorded integrity must be refused");
        let argv = read_log(&scratch.join("npm-argv.log"));
        let npx_argv = read_log(&scratch.join("npx-argv.log"));

        assert!(
            err.contains("does not match the integrity npm recorded for it"),
            "the refusal must be the named integrity error, got: {err}"
        );
        assert!(
            err.contains("refusing to run it"),
            "the refusal must say it is refusing to run it, got: {err}"
        );
        assert!(
            argv.contains("pack @sniffski/squire@1.34.19 --pack-destination"),
            "the verifier must have packed the release to compare its bytes: {argv:?}"
        );
        assert!(
            !argv.contains("cache add"),
            "a tampered tarball must never be added to the cache: {argv:?}"
        );
        assert!(
            npx_argv.is_empty(),
            "a tampered release must never spawn `npx`: {npx_argv:?}"
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// #389 RED: the #842 cached-copy fast path must not be a way around the check. An unpacked
    /// copy in the npm cache with no verified record for it is not proof of anything, so an
    /// unverified cache entry must not launch on its own — the launch has to go through the
    /// integrity check first.
    ///
    /// RED on main. GREEN once the verifier lands.
    #[tokio::test]
    async fn an_unverified_cached_copy_cannot_bypass_the_integrity_check() {
        let Some((scratch, env)) = integrity_sandbox("cached-unverified", TAMPERED_PAYLOAD) else {
            eprintln!("SKIP (#389): no node on this runner");
            return;
        };
        // A cache entry exactly like the one #842's own test builds, and NO verified record.
        let root = scratch.join(".npm/_npx/aaa/node_modules/@sniffski/squire");
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"@sniffski/squire","version":"1.34.19"}"#,
        )
        .unwrap();
        std::fs::write(root.join("dist/index.js"), STUB_SQUIRE_JS).unwrap();

        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let out = lazy.tool("mcp__squire__probe_echo").await;
        let err = out
            .err()
            .expect("an unverified cached copy must not launch past the integrity check");
        let argv = read_log(&scratch.join("npm-argv.log"));
        assert!(
            argv.contains("view"),
            "the cached arm must still resolve the release's integrity from npm: {argv:?}"
        );
        assert!(
            err.contains("does not match the integrity npm recorded for it"),
            "the unverified cached copy must end in the named integrity refusal, got: {err}"
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// A transport that answers from a table and records every `tools/call` argument object.
    ///
    /// The CLI's implicit-session path is only reachable through a live `ServerSession`, so the
    /// session is assembled directly and the one thing under test — the ARGUMENTS `create_session`
    /// is invoked with — is captured verbatim rather than inferred from a live server's behaviour.
    struct RecordingTransport {
        /// `(tool name, arguments)`, in call order.
        sent: std::sync::Mutex<Vec<(String, Value)>>,
    }

    #[async_trait::async_trait]
    impl jack_mcp::McpTransport for RecordingTransport {
        fn kind(&self) -> &'static str {
            "recording"
        }

        async fn request(&self, method: &str, params: Value) -> Result<Value, jack_mcp::McpError> {
            assert_eq!(method, "tools/call", "only tool calls are made here");
            let name = params["name"].as_str().unwrap_or_default().to_string();
            let args = params["arguments"].clone();
            self.sent.lock().unwrap().push((name.clone(), args));
            // `list_sessions` must report none, or `create_session_if_none` returns early.
            let text = if name == "list_sessions" {
                "No active sessions found."
            } else {
                "ok"
            };
            Ok(serde_json::json!({ "content": [{ "type": "text", "text": text }] }))
        }

        async fn notify(&self, _method: &str, _params: Value) -> Result<(), jack_mcp::McpError> {
            Ok(())
        }
    }

    /// #834 item (c), the CLI half: the implicit-session path must go through the ONE shared
    /// builder, so it can never spell `platform`/`headless` itself again.
    ///
    /// This is the regression that matters most. The old hand-built `{"platform":"web"}` omitted
    /// `headless` entirely and so silently inherited Squire's default — the field that #834 made
    /// the whole subject. Asserting the argument object EQUALS the builder's output pins both that
    /// the builder is used and that headless is sent explicitly, so a future edit cannot drop
    /// either without failing here.
    #[tokio::test]
    async fn the_implicit_session_creation_uses_the_shared_headless_builder() {
        let transport = std::sync::Arc::new(RecordingTransport {
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let def = |name: &str| jack_mcp::McpToolDef {
            name: name.to_string(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        let session = ServerSession {
            name: SQUIRE.to_string(),
            status: jack_mcp::ServerStatus::Connected,
            tools: vec![
                McpTool::new(SQUIRE, def("list_sessions"), transport.clone()),
                McpTool::new(SQUIRE, def("create_session"), transport.clone()),
            ],
            prompts: Vec::new(),
            resources: Vec::new(),
            instructions: String::new(),
            transport: transport.clone(),
        };
        let lazy = std::sync::Arc::new(Lazy::new(Builtin {
            name: SQUIRE.to_string(),
            config: McpServerConfig {
                name: SQUIRE.to_string(),
                transport: TransportConfig::Stdio {
                    command: "true".to_string(),
                    args: Vec::new(),
                    env: Default::default(),
                },
            },
            defs: Vec::new(),
        }));
        // Private to this module, so the fake session is injected rather than spawned.
        // Not `.expect()`: `set`'s error type is `ServerSession`, which is not `Debug`.
        assert!(
            lazy.session.set(Ok(session)).is_ok(),
            "the session cell is empty until now"
        );

        let scratch = std::env::temp_dir();
        let ctx = jack_tools::ToolContext {
            workspace_root: scratch.clone(),
            cwd: scratch,
            call_id: "834-cli".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let note = lazy
            .create_session_if_none("mcp__squire__playwright_click", &ctx)
            .await;
        assert!(
            note.is_some(),
            "a session was reported missing, so one is created"
        );

        let sent = transport.sent.lock().unwrap();
        let (_, args) = sent
            .iter()
            .find(|(name, _)| name == "create_session")
            .expect("create_session must actually be called");
        assert_eq!(
            *args,
            jack_tools::create_session_args(None, None, None, jack_tools::Visibility::Headless),
            "the CLI must send exactly the shared builder's arguments, not its own object"
        );
        assert_eq!(
            args["headless"], true,
            "#834: headless is the default and is sent explicitly, never left to Squire"
        );
        assert_eq!(args["platform"], "web");
    }

    // ---- #1057: this is the start that twice stood still — 130 s on `list_sessions` with no line
    // ---- and no end. These cases drive the REAL launch path with stubs that sleep, so nothing
    // ---- here reaches a registry.

    /// A sandbox whose stubs stall instead of answering: `npm` sleeps in every command
    /// (`npm_sleeps`), and/or the `node --version` floor probe sleeps (`node_sleeps`). The second
    /// is the wait #1057 point 3 names — it is a child process with no npm folder to blame.
    fn slow_sandbox(
        tag: &str,
        npm_sleeps: bool,
        node_sleeps: bool,
    ) -> Option<(
        std::path::PathBuf,
        std::collections::BTreeMap<String, String>,
    )> {
        let node = real_node()?;
        let scratch = std::env::temp_dir().join(format!(
            "jack-1057-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bin = scratch.join("bin");
        std::fs::create_dir_all(&scratch).unwrap();
        let fake = scratch.join("stub-squire.js");
        std::fs::write(&fake, STUB_SQUIRE_JS).unwrap();

        // The sleeping arm still has to ANSWER, and late: `sleep` then the version, so the floor
        // probe is a wait that eventually succeeds — a silent stub would be an error, not a stall.
        let floor = if node_sleeps {
            "sleep 30; echo v22.12.0".to_string()
        } else {
            "echo v22.12.0".to_string()
        };
        write_exec(
            &bin.join("node"),
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then {floor}; exit 0; fi\nexec {node} \"$@\"\n"
            ),
        );
        let npm = if npm_sleeps {
            "#!/bin/sh\nsleep 30\nexit 0\n".to_string()
        } else {
            "#!/bin/sh\nexit 0\n".to_string()
        };
        write_exec(&bin.join("npm"), &npm);
        write_exec(
            &bin.join("npx"),
            &format!("#!/bin/sh\nexec {node} '{}'\n", fake.display()),
        );

        // The stubs come FIRST, but the real PATH stays behind them: `sleep` lives out there, and a
        // stub dir alone made a sleeper exit at once with no output — which reads as "npm answered
        // nonsense" rather than as the hang these cases are about.
        let behind = std::env::var("PATH").unwrap_or_default();
        let env: std::collections::BTreeMap<String, String> = [
            (
                "PATH".to_string(),
                format!("{}:{behind}", bin.to_string_lossy()),
            ),
            ("HOME".to_string(), scratch.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        Some((scratch, env))
    }

    /// A call context that captures the operator's line and nothing else.
    fn slow_ctx(
        scratch: &std::path::Path,
        said: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        cancelled: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> jack_tools::ToolContext {
        jack_tools::ToolContext {
            workspace_root: scratch.to_path_buf(),
            cwd: scratch.to_path_buf(),
            call_id: "1057".into(),
            allowed_roots: Vec::new(),
            output: Some(std::sync::Arc::new(move |line: &str| {
                said.lock().unwrap().push(line.to_string());
            })),
            background: None,
            interviewer: None,
            cancelled,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// Point 1, the recorded stand: nothing is installed, so the wait is a download — the line is
    /// owed AT ONCE, and the call still ends at ONE bound with a sentence the model can act on.
    ///
    /// RED on main: there is no line and no bound at all, so this sleeps the stub's 30 s.
    #[tokio::test]
    // The process-global bound is serialised on `ENV_LOCK` on purpose, and held across the wait.
    #[allow(clippy::await_holding_lock)]
    async fn a_first_run_says_so_at_once_and_ends_at_the_bound() {
        let Some((scratch, env)) = slow_sandbox("first-line", true, false) else {
            eprintln!("SKIP (#1057): no node on this runner");
            return;
        };
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var(jack_tools::start_watch::BOUND_MS_ENV, "1000");

        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let ctx = slow_ctx(&scratch, said.clone(), None);
        lazy.watch_start(&ctx);

        let began = std::time::Instant::now();
        let call = lazy.tool("mcp__squire__list_sessions").await;
        let elapsed = began.elapsed();
        let err = call
            .err()
            .expect("a start that never finishes must end the call");

        assert!(
            said.lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("first time")),
            "the first-run download must be announced at once; said: {:?}",
            said.lock().unwrap()
        );
        assert!(
            err.contains("did not finish starting within 1s"),
            "the bound must name ONE number and stop the wait: {err}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "the call must end at the bound, not at the stub's own 30 s; took {elapsed:?}"
        );
        std::env::remove_var(jack_tools::start_watch::BOUND_MS_ENV);
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// Point 2, and the one the lead actually feels: the bound is spent ONCE. The very next call
    /// must be told the server is still starting instead of waiting the whole bound again.
    ///
    /// RED on main: the second call waits again, which is the same three minutes twice.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_next_call_is_told_it_is_still_starting_at_once() {
        let Some((scratch, env)) = slow_sandbox("still-starting", true, false) else {
            eprintln!("SKIP (#1057): no node on this runner");
            return;
        };
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var(jack_tools::start_watch::BOUND_MS_ENV, "1000");

        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        lazy.watch_start(&slow_ctx(&scratch, said, None));
        let first = lazy.tool("mcp__squire__list_sessions").await;
        assert!(first.is_err(), "the first call must spend the bound");

        let began = std::time::Instant::now();
        let second = lazy.tool("mcp__squire__list_sessions").await;
        let elapsed = began.elapsed();
        let err = second
            .err()
            .expect("a start still running must not hand over a tool");
        assert!(
            err.contains("still starting"),
            "the second call must be told at once: {err}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(400),
            "the second call must not pay the bound again; took {elapsed:?}"
        );
        std::env::remove_var(jack_tools::start_watch::BOUND_MS_ENV);
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// Point 3: before any npm step there is a child — the `node --version` floor probe. In the
    /// first stand no npm folder existed at all, so this is where the wait really was. It must be
    /// off the polling thread and inside the SAME bound.
    ///
    /// RED on main: the probe blocks the thread on the way in, so nothing can fire.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_start_stalled_in_the_node_floor_is_bounded_too() {
        let Some((scratch, env)) = slow_sandbox("node-floor", false, true) else {
            eprintln!("SKIP (#1057): no node on this runner");
            return;
        };
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var(jack_tools::start_watch::BOUND_MS_ENV, "1000");

        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        lazy.watch_start(&slow_ctx(&scratch, said, None));
        let began = std::time::Instant::now();
        let err = lazy
            .tool("mcp__squire__list_sessions")
            .await
            .err()
            .expect("a floor that never answers must still end the call");
        let elapsed = began.elapsed();
        assert!(
            err.contains("did not finish starting within 1s"),
            "the floor wait sits under the same bound: {err}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "the floor must not hold the thread past the bound; took {elapsed:?}"
        );
        std::env::remove_var(jack_tools::start_watch::BOUND_MS_ENV);
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// Point 1: ctrl+k / Esc ends the wait, and says so in its own words rather than as a timeout.
    #[tokio::test]
    async fn ctrl_k_ends_the_wait_with_its_own_sentence() {
        let Some((scratch, env)) = slow_sandbox("cancel", true, false) else {
            eprintln!("SKIP (#1057): no node on this runner");
            return;
        };
        let lazy = std::sync::Arc::new(Lazy::new(squire()).with_env(env));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopper = {
            let flag = flag.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync> = {
            let flag = flag.clone();
            std::sync::Arc::new(move || flag.load(std::sync::atomic::Ordering::SeqCst))
        };
        lazy.watch_start(&slow_ctx(&scratch, said, Some(cancelled)));

        let began = std::time::Instant::now();
        let err = lazy
            .tool("mcp__squire__list_sessions")
            .await
            .err()
            .expect("a cancelled wait must end the call");
        let elapsed = began.elapsed();
        stopper.join().ok();
        assert!(
            err.contains("stopped starting because the turn was cancelled"),
            "a stopped start must say it was stopped: {err}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "the wait must end soon after the key; took {elapsed:?}"
        );
        std::fs::remove_dir_all(&scratch).ok();
    }

    /// Point 2, the row TURNED ROUND: for the lead's own words the real stage-1 ranker offers no
    /// `mcp__squire__` tool at all, and for browser words it does.
    ///
    /// The first attempt got this backwards. It made `list_sessions` reachable for "helper" by
    /// appending "Jack's own helper sessions: agent, task, helper" — so a lead asking for its
    /// helpers was handed a roster of BROWSER sessions and spent a call learning that. The tool is
    /// reachable for browser words; the helper words belong to `find_agents` and the task board.
    ///
    /// Measured against the real ranker over a pool that also holds ordinary tools, because the
    /// noise rule is what a one-server pool cannot show.
    #[test]
    fn plain_words_do_not_offer_a_browser_tool_and_browser_words_do() {
        use jack_tools::{DeferredTool, Relevance, TokenOverlap};
        let mut pool: Vec<DeferredTool> = squire()
            .defs
            .iter()
            .map(|def| DeferredTool::from_parts(&def.name, &def.description, &def.input_schema))
            .collect();
        for other in [
            ("Bash", "Run a shell command in the project."),
            ("Read", "Read a file from disk."),
            ("Edit", "Replace a string in a file."),
            ("Grep", "Search files for a pattern."),
            ("WebSearch", "Search the web and read the results."),
            ("TaskOutput", "Read a background task's output."),
        ] {
            pool.push(DeferredTool::from_parts(other.0, other.1, &Value::Null));
        }
        let top_five = |query: &str| -> Vec<String> {
            TokenOverlap
                .rank(query, &pool)
                .unwrap_or_default()
                .iter()
                .take(5)
                .map(|(idx, _)| pool[*idx].name.clone())
                .collect()
        };

        for query in ["task", "agent", "helper", "my helpers", "sage task board"] {
            let top = top_five(query);
            assert!(
                !top.iter().any(|name| name.starts_with("mcp__squire__")),
                "`{query}` is not a browser question, so no browser tool may be offered; top five: \
                 {top:?}"
            );
        }

        for query in ["browser session", "open a web page", "phone"] {
            let top = top_five(query);
            assert!(
                top.iter().any(|name| name.starts_with("mcp__squire__")),
                "`{query}` names a browser or a phone, so the tool must be offered; top five: \
                 {top:?}"
            );
        }

        // Named outright, a tool is still reachable with no browser word in the query.
        let by_name = top_five("mcp__squire__list_sessions");
        assert_eq!(
            by_name.first().map(String::as_str),
            Some("mcp__squire__list_sessions"),
            "a named tool must not be filtered away; top five: {by_name:?}"
        );
    }

    /// Point 4, the wrong choice: `list_sessions` was called on a job with no browser because its
    /// own text says "Appium sessions" and never the word browser. The wrapper now leads every tool
    /// of this server with the word, so `find_tools` can reach it for "browser".
    ///
    /// It is the MANIFEST the lead is offered before any connection, so the assertion runs on the
    /// descriptors exactly as they are handed over.
    #[test]
    fn every_offered_tool_leads_with_the_browser_word() {
        let builtin = squire();
        let sessions = builtin
            .defs
            .iter()
            .find(|def| def.name == "mcp__squire__list_sessions")
            .expect("the recorded tool is in the shipped roster");
        assert!(
            sessions.description.starts_with("Browser: "),
            "the tool that was wrongly called must say what it needs: {}",
            sessions.description
        );
        assert!(
            sessions.description.contains("Appium sessions"),
            "the server's own words stay, only prefixed: {}",
            sessions.description
        );
        // #1057 point 1: and it says what it is NOT. The first tail claimed these were "Jack's own
        // helper sessions", so a lead looking for its helpers read a browser roster.
        assert!(
            sessions.description.contains("not Jack's own helpers"),
            "a session tool must say which session it means: {}",
            sessions.description
        );
        for def in &builtin.defs {
            assert!(
                def.description.starts_with("Browser: "),
                "{} is offered unmarked, so `find_tools` cannot find it by the word: {}",
                def.name,
                def.description
            );
        }
        // Idempotent: a re-wrapped description is not prefixed twice, and the session tail is not
        // appended twice either.
        assert_eq!(
            browser_prefixed("x", browser_prefixed("x", "List tabs.".to_string())),
            "Browser: List tabs."
        );
        let session_name = "mcp__squire__list_sessions";
        let once = browser_prefixed(session_name, "List all sessions.".to_string());
        assert_eq!(browser_prefixed(session_name, once.clone()), once);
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
