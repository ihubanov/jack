//! Source-root resolution and a READ-ONLY walk of the source install (spec §2, §4).
//!
//! Every function here opens files for reading only. Nothing in this module creates, renames,
//! removes or locks anything under the source root — that is the ruling's core guarantee (§4) and
//! a reviewer should be able to check it by reading this file alone.

use std::fs;
use std::path::{Path, PathBuf};

use crate::takeover::ident;

/// A resolved source root and where it came from, so `detect` can say which (§2).
#[derive(Debug, Clone)]
pub struct SourceRoot {
    /// The directory being read.
    pub path: PathBuf,
    /// How it was chosen — printed by `detect` so a caller knows whether `--root` took effect.
    pub origin: RootOrigin,
}

/// Which rule produced the source root (spec §2: `--root`, then the env override, then `$HOME`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootOrigin {
    /// `--root DIR` named it outright.
    Override,
    /// The env override (`ident::SOURCE_ROOT_KEYS`) named it.
    Env,
    /// `<home>/<SOURCE_CONFIG_DIR_NAME>` — the default.
    Default,
}

impl RootOrigin {
    /// The word `detect` prints for this origin.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Override => "--root",
            Self::Env => "env",
            Self::Default => "default",
        }
    }
}

/// Resolve the source root: `--root DIR`, else the env override, else `<home>/<source dir>` (§2).
///
/// `--root` overrides the resolved value **outright** and is the only way to point the importer at
/// a copy, a backup or a second install.
///
/// # Errors
///
/// A message naming what was missing when neither an override, an env value nor `HOME` is usable.
pub fn resolve(override_dir: Option<&Path>) -> Result<SourceRoot, String> {
    if let Some(dir) = override_dir {
        return Ok(SourceRoot {
            path: dir.to_path_buf(),
            origin: RootOrigin::Override,
        });
    }
    if let Some(dir) = jack_config::env_first_set(ident::SOURCE_ROOT_KEYS) {
        return Ok(SourceRoot {
            path: PathBuf::from(dir),
            origin: RootOrigin::Env,
        });
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set and no source root was given".to_string())?;
    Ok(SourceRoot {
        path: home.join(ident::SOURCE_CONFIG_DIR_NAME),
        origin: RootOrigin::Default,
    })
}

/// Jack's own config home: `JACK_CONFIG_DIR` else `$HOME/.jack` (§2 destination).
///
/// Reuses the ONE resolver — `jack_config::resolve_config_home` — rather than re-deriving the
/// default, so the importer and the rest of Jack cannot disagree about where "Jack's home" is.
///
/// # Errors
///
/// A message when `HOME` is unset and `JACK_CONFIG_DIR` is not given.
pub fn destination_home() -> Result<PathBuf, String> {
    if let Some(dir) = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS) {
        return Ok(jack_config::resolve_config_home(
            Some(dir.as_str()),
            Path::new(""),
        ));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set and JACK_CONFIG_DIR was not given".to_string())?;
    Ok(jack_config::resolve_config_home(None, &home))
}

/// Whether `dir` exists and is a readable directory.
#[must_use]
pub fn is_readable_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok()
}

/// Sorted entry names of `dir`, or an empty list when it is absent (spec §5.2: an empty source is
/// a finding, not a failure).
#[must_use]
pub fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    out.sort();
    out
}
