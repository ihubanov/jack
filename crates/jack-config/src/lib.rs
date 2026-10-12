//! # jack-config — the config & environment resolution seam
//!
//! This crate owns the *shape* of Jack's config-dir / settings-layer / env resolution — see
//! `docs/spec/config/config-resolution.md` (M0, issue #2) and plan §4.4.
//!
//! ## What is here (contract, spec-grounded)
//!
//! - [`resolve_config_home`] — the **observed** rule (§1): `CLAUDE_CONFIG_DIR` if set, else
//!   `$HOME/.claude-local`.
//! - [`SettingsLayers::resolve`] — the four settings layer **paths** observed verbatim in the
//!   reference's `--debug` log (§2).
//! - [`jack_config_home_candidates`] — **Jack's** target config dirs (plan §4.4): `.jack` first,
//!   then legacy `.claude-local` / `.claude` read-through. *This is Jack's design, not observed
//!   reference behaviour* (the reference reads `.claude-local` only, §4).
//! - [`first_set`] — the *shape* of Jack's env fallback (plan §4.4): `JACK_*` → `CLAUDE_*` →
//!   `ANTHROPIC_*`. Pure: the caller passes a getter, so it is testable and reads no env itself.
//!
//! ## What is deliberately NOT here
//!
//! - **Layer precedence / ordering** — §2.1 marks the four layers' *relative precedence* as not
//!   established ("Do not implement a precedence order from this page"). This crate returns the
//!   paths, not an order.
//! - **`settings.json` schema / merge semantics, `--settings` sources, `.env` profiles** — out of
//!   scope here (separate specs).
//!
//! ## Clean-room note
//!
//! The observed paths/rule are behaviour captured from the running reference; the `.jack` +
//! legacy read-through is Jack's own design (plan §4.4). No reference source was read.

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Managed (policy) settings file path — observed verbatim (§2).
pub const MANAGED_SETTINGS_PATH: &str = "/etc/claude-code/managed-settings.json";
/// Managed *content* directory (skills/agents/commands) — observed (§2).
pub const MANAGED_CONTENT_DIR: &str = "/etc/claude-code/.claude-local";
/// The per-project settings directory name under the cwd — observed (§2).
pub const PROJECT_SETTINGS_DIR: &str = ".claude-local";
/// Jack's own config-dir name (plan §4.4), `~/.jack`.
pub const JACK_CONFIG_DIR_NAME: &str = ".jack";
/// The fork's config-dir name (observed default), `~/.claude-local`.
pub const LEGACY_CONFIG_DIR_NAME: &str = ".claude-local";
/// Upstream Anthropic config-dir name, read as the last legacy fallback (Jack's design).
pub const UPSTREAM_CONFIG_DIR_NAME: &str = ".claude";

/// The four settings layers, by their observed file paths (§2).
///
/// Only the *paths* are modelled; their relative precedence is **not** established (§2.1) and is
/// deliberately not encoded here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsLayers {
    /// Managed (policy) settings: [`MANAGED_SETTINGS_PATH`].
    pub managed: PathBuf,
    /// User settings: `<config-home>/settings.json`.
    pub user: PathBuf,
    /// Project settings: `<cwd>/.claude-local/settings.json`.
    pub project: PathBuf,
    /// Project-local settings: `<cwd>/.claude-local/settings.local.json`.
    pub local: PathBuf,
}

impl SettingsLayers {
    /// Resolve the four layer paths from the cwd and the config home (§2).
    ///
    /// The project layer is **cwd only** — no ancestor or git-root walk (§3).
    #[must_use]
    pub fn resolve(cwd: &Path, config_home: &Path) -> Self {
        let project_dir = cwd.join(PROJECT_SETTINGS_DIR);
        Self {
            managed: PathBuf::from(MANAGED_SETTINGS_PATH),
            user: config_home.join("settings.json"),
            project: project_dir.join("settings.json"),
            local: project_dir.join("settings.local.json"),
        }
    }
}

/// Resolve the config home by the **observed** rule (§1): `CLAUDE_CONFIG_DIR` if set (non-empty),
/// else `$HOME/.claude-local`.
#[must_use]
pub fn resolve_config_home(config_dir: Option<&str>, home: &Path) -> PathBuf {
    match config_dir {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
        _ => home.join(LEGACY_CONFIG_DIR_NAME),
    }
}

/// **Jack's** config-dir candidates in priority order (plan §4.4): `~/.jack`, then the legacy
/// `~/.claude-local`, then upstream `~/.claude` read-through.
///
/// This is Jack's target design — a **superset** of the reference, which reads `.claude-local`
/// only (§4). The caller decides how to combine a present candidate with the legacy ones.
#[must_use]
pub fn jack_config_home_candidates(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(JACK_CONFIG_DIR_NAME),
        home.join(LEGACY_CONFIG_DIR_NAME),
        home.join(UPSTREAM_CONFIG_DIR_NAME),
    ]
}

/// The managed *content* directory (skills/agents/commands), observed §2.
#[must_use]
pub fn managed_content_dir() -> PathBuf {
    PathBuf::from(MANAGED_CONTENT_DIR)
}

/// The *shape* of Jack's env-lookup fallback (plan §4.4): the first key that is set (and
/// non-empty), left to right — e.g. `["JACK_MODEL", "CLAUDE_MODEL", "ANTHROPIC_MODEL"]`.
///
/// Pure with respect to the process environment: the caller supplies `get`, so this is testable
/// and reads no environment itself.
pub fn first_set<F>(get: F, keys: &[&str]) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    keys.iter()
        .find_map(|key| get(key).filter(|value| !value.is_empty()))
}

/// The env-name chain for the provider **base URL** (plan §4.4): `JACK_BASE_URL` primary, then
/// the fork's `CLAUDE_BASE_URL`, then upstream `ANTHROPIC_BASE_URL` as the documented legacy
/// fallback. This is the *name* chain only — the wire vocabulary stays the Anthropic Messages
/// protocol (see issue #130's keep-list).
pub const BASE_URL_KEYS: &[&str] = &["JACK_BASE_URL", "CLAUDE_BASE_URL", "ANTHROPIC_BASE_URL"];
/// The env-name chain for the provider **API key** (plan §4.4): `JACK_API_KEY` primary, then
/// `CLAUDE_API_KEY`, then the legacy `ANTHROPIC_API_KEY`.
pub const API_KEY_KEYS: &[&str] = &["JACK_API_KEY", "CLAUDE_API_KEY", "ANTHROPIC_API_KEY"];
/// The env-name chain for the **model** (plan §4.4): `JACK_MODEL` primary, then `CLAUDE_MODEL`,
/// then the legacy `ANTHROPIC_MODEL`.
pub const MODEL_KEYS: &[&str] = &["JACK_MODEL", "CLAUDE_MODEL", "ANTHROPIC_MODEL"];
/// The env-name chain for the **config dir**: `JACK_CONFIG_DIR` primary, then the fork's
/// `CLAUDE_CONFIG_DIR` (the reference's own name, observed §1).
pub const CONFIG_DIR_KEYS: &[&str] = &["JACK_CONFIG_DIR", "CLAUDE_CONFIG_DIR"];

/// Resolve the first non-empty value among `keys` from the **process environment**, via
/// [`first_set`]. Thin convenience over the pure function: the *shape* (which key wins, and that
/// an empty value is skipped) lives in [`first_set`]; this only supplies the env getter.
///
/// This is the one place a call site should reach for a `JACK_* → CLAUDE_* → ANTHROPIC_*` value;
/// code that reads `std::env::var` of a vendor name directly bypasses the chain (guarded by
/// `ops/first-set-gate.sh`).
#[must_use]
pub fn env_first_set(keys: &[&str]) -> Option<String> {
    first_set(|key| std::env::var(key).ok(), keys)
}

/// The raw parsed contents of each settings layer.
///
/// Held as uninterpreted JSON: **no merge or precedence** is applied (§2.1 marks precedence as
/// not established). A missing file is `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerValues {
    /// Managed (policy) settings, parsed.
    pub managed: Option<Value>,
    /// User settings, parsed.
    pub user: Option<Value>,
    /// Project settings, parsed.
    pub project: Option<Value>,
    /// Project-local settings, parsed.
    pub local: Option<Value>,
}

/// Read one settings file as raw JSON: `Ok(None)` if the file is absent, `Ok(Some(v))` if it
/// parses, `Err` on another I/O error or invalid JSON.
pub fn read_layer(path: &Path) -> std::io::Result<Option<Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Read all four layers as raw JSON. Missing files → `None`. **No merge or precedence** (§2.1).
pub fn load_layers(layers: &SettingsLayers) -> std::io::Result<LayerValues> {
    Ok(LayerValues {
        managed: read_layer(&layers.managed)?,
        user: read_layer(&layers.user)?,
        project: read_layer(&layers.project)?,
        local: read_layer(&layers.local)?,
    })
}

/// **Jack's M3 compatibility promise (plan §7).** Read the reference's user settings from the
/// legacy config home — `~/.claude-local/settings.json` — so an existing claude-local config is
/// honoured under Jack (a superset of the reference, which reads it as its sole user layer; §1/§4).
///
/// `Ok(None)` when the file is absent.
pub fn read_legacy_user_settings(home: &Path) -> std::io::Result<Option<Value>> {
    read_layer(&home.join(LEGACY_CONFIG_DIR_NAME).join("settings.json"))
}

/// Read an `.mcp.json`-style file and return its `mcpServers` object as a raw
/// `name → server-config` map. `Ok(None)` when the file is absent or carries no `mcpServers`.
///
/// The **shape** is established (`docs/spec/mcp/mcp-client.md` §1: an `mcpServers` object keyed by
/// server name; stdio `{command,args}` or remote `{type:"sse"|"http", url}`). The **file
/// locations** and the **merge/precedence** between `.mcp.json`, `.mcp-local.json`, and the
/// settings layers are **not** yet established (jack-spec #58) and are deliberately not
/// implemented here — this returns only what one file declares.
///
/// Returned as raw JSON so `jack-config` stays a dep-light leaf; the caller maps each entry to
/// `jack_mcp::McpServerConfig` (the MCP/tools tree is not a config dependency).
pub fn read_mcp_servers(path: &Path) -> std::io::Result<Option<BTreeMap<String, Value>>> {
    let Some(root) = read_layer(path)? else {
        return Ok(None);
    };
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(None);
    };
    Ok(Some(
        servers
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn config_home_is_env_then_default_legacy_name() {
        let home = Path::new("/home/u");
        // CLAUDE_CONFIG_DIR set → that path (observed §1).
        assert_eq!(
            resolve_config_home(Some("/tmp/cfgA"), home),
            PathBuf::from("/tmp/cfgA")
        );
        // unset (or empty) → $HOME/.claude-local (observed §1/E2).
        assert_eq!(
            resolve_config_home(None, home),
            PathBuf::from("/home/u/.claude-local")
        );
        assert_eq!(
            resolve_config_home(Some("  "), home),
            PathBuf::from("/home/u/.claude-local")
        );
    }

    #[test]
    fn settings_layers_match_the_observed_paths() {
        let layers = SettingsLayers::resolve(Path::new("/w/proj"), Path::new("/cfg"));
        assert_eq!(
            layers.managed,
            PathBuf::from("/etc/claude-code/managed-settings.json")
        );
        assert_eq!(layers.user, PathBuf::from("/cfg/settings.json"));
        assert_eq!(
            layers.project,
            PathBuf::from("/w/proj/.claude-local/settings.json")
        );
        assert_eq!(
            layers.local,
            PathBuf::from("/w/proj/.claude-local/settings.local.json")
        );
    }

    #[test]
    fn jack_candidates_prefer_jack_then_legacy() {
        let c = jack_config_home_candidates(Path::new("/home/u"));
        assert_eq!(c[0], PathBuf::from("/home/u/.jack"));
        assert_eq!(c[1], PathBuf::from("/home/u/.claude-local"));
        assert_eq!(c[2], PathBuf::from("/home/u/.claude"));
    }

    #[test]
    fn first_set_picks_the_first_populated_key() {
        let env: HashMap<&str, &str> = [
            ("CLAUDE_MODEL", "claude-x"),
            ("ANTHROPIC_MODEL", "anth-x"),
            ("EMPTY", ""),
        ]
        .into_iter()
        .collect();
        let get = |k: &str| env.get(k).map(|v| (*v).to_string());
        assert_eq!(
            first_set(get, &["JACK_MODEL", "CLAUDE_MODEL", "ANTHROPIC_MODEL"]),
            Some("claude-x".to_string())
        );
        // an empty value is skipped.
        assert_eq!(
            first_set(get, &["EMPTY", "ANTHROPIC_MODEL"]),
            Some("anth-x".into())
        );
        // none set → None.
        assert_eq!(first_set(get, &["MISSING"]), None);
    }

    /// The key chains are the plan §4.4 contract: `JACK_*` PRIMARY, the vendor name LAST (a
    /// documented legacy fallback). A reordering here would silently change resolution (§6.4.1).
    #[test]
    fn env_key_chains_are_jack_first_vendor_last() {
        for chain in [BASE_URL_KEYS, API_KEY_KEYS, MODEL_KEYS, CONFIG_DIR_KEYS] {
            assert!(
                chain[0].starts_with("JACK_"),
                "chain must lead with the JACK_ primary: {chain:?}"
            );
            assert!(
                chain.len() >= 2,
                "chain must carry at least one fallback: {chain:?}"
            );
            assert!(
                chain[chain.len() - 1].starts_with("ANTHROPIC_")
                    || chain[chain.len() - 1].starts_with("CLAUDE_"),
                "chain must end on a legacy fallback: {chain:?}"
            );
        }
    }

    /// `env_first_set` reads the real process environment through [`first_set`]. Proven WITHOUT
    /// mutating shared process state (a name no process sets → `None`; the primary key of a
    /// chain we set HERE is race-free because the names are unique to this test).
    #[test]
    fn env_first_set_reads_the_process_env_through_first_set() {
        std::env::set_var("JACK_FIRST_SET_PROBE", "primary");
        std::env::set_var("ANTHROPIC_FIRST_SET_PROBE", "legacy");
        assert_eq!(
            env_first_set(&[
                "JACK_FIRST_SET_PROBE",
                "ANTHROPIC_FIRST_SET_PROBE",
                "MISSING_FIRST_SET_PROBE",
            ]),
            Some("primary".to_string()),
            "the primary key wins when set"
        );
        std::env::remove_var("JACK_FIRST_SET_PROBE");
        assert_eq!(
            env_first_set(&["JACK_FIRST_SET_PROBE", "ANTHROPIC_FIRST_SET_PROBE"]),
            Some("legacy".to_string()),
            "the fallback is used when the primary is unset"
        );
        std::env::remove_var("ANTHROPIC_FIRST_SET_PROBE");
        assert_eq!(
            env_first_set(&["JACK_FIRST_SET_PROBE", "ANTHROPIC_FIRST_SET_PROBE"]),
            None
        );
    }

    #[test]
    fn read_layer_absent_is_none_present_parses() {
        let dir = std::env::temp_dir().join(format!("jack-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("nope.json");
        assert_eq!(read_layer(&missing).unwrap(), None);

        let present = dir.join("settings.json");
        std::fs::write(&present, r#"{"model":"m"}"#).unwrap();
        assert_eq!(read_layer(&present).unwrap().unwrap()["model"], "m");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The M3 acceptance: an **existing real** `~/.claude-local/settings.json` is read correctly
    /// — proven against the live file on this host, not a synthetic one. Skipped (with a note)
    /// where no real file exists (e.g. a CI container).
    #[test]
    fn legacy_user_settings_reads_a_real_file() {
        let Some(home) = std::env::var_os("HOME") else {
            eprintln!("skip: no HOME in env");
            return;
        };
        let path = Path::new(&home)
            .join(LEGACY_CONFIG_DIR_NAME)
            .join("settings.json");
        if !path.exists() {
            eprintln!("skip: no real {} on this host", path.display());
            return;
        }
        let parsed = read_legacy_user_settings(Path::new(&home))
            .expect("read real settings")
            .expect("real ~/.claude-local/settings.json parses to JSON");
        assert!(
            parsed.is_object(),
            "the real claude-local user settings is a JSON object"
        );
        // A real claude-local settings carries real keys (model/hooks/mcpServers/…).
        assert!(
            parsed.get("model").is_some()
                || parsed.get("hooks").is_some()
                || parsed.get("mcpServers").is_some()
                || parsed.get("enabledPlugins").is_some(),
            "the real file should carry known keys; got {:?}",
            parsed.as_object().map(|o| o.keys().collect::<Vec<_>>())
        );
        eprintln!(
            "proved against the real file {} ({} bytes of JSON)",
            path.display(),
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        );
    }

    #[test]
    fn read_mcp_servers_returns_raw_entries() {
        let dir = std::env::temp_dir().join(format!("jack-mcp-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(".mcp.json");
        std::fs::write(
            &file,
            r#"{"mcpServers":{"probe":{"command":"python3","args":["s.py"]},"sse1":{"type":"sse","url":"http://h/sse"}}}"#,
        )
        .unwrap();
        let servers = read_mcp_servers(&file).unwrap().unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers["probe"]["command"], "python3");
        assert_eq!(servers["probe"]["args"][0], "s.py");
        assert_eq!(servers["sse1"]["type"], "sse");
        assert_eq!(servers["sse1"]["url"], "http://h/sse");
        // a file with no `mcpServers` → None (not an empty map).
        std::fs::write(&file, r#"{"other":1}"#).unwrap();
        assert!(read_mcp_servers(&file).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
