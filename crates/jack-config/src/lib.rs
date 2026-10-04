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

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
}
