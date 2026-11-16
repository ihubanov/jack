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
    /// A default under `$HOME` (#587) — the variant carries WHICH name won, so `detect` can say
    /// "the renamed layout" rather than a bare "default" that hides the choice from the operator.
    Default(DefaultLayout),
}

/// Which of `ident::SOURCE_CONFIG_DIR_NAMES` was used for a default source root (#587).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultLayout {
    /// The official config-directory name — probed first, so an install with both keeps #558's meaning.
    Official,
    /// The renamed layout the operator actually runs.
    Renamed,
}

impl DefaultLayout {
    /// The word `detect` prints for this layout.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Official => "the official layout",
            Self::Renamed => "the renamed layout",
        }
    }
}

impl RootOrigin {
    /// The word `detect` prints for this origin.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Override => "--root",
            Self::Env => "env",
            Self::Default(layout) => layout.label(),
        }
    }
}

/// Resolve the source root: `--root DIR`, else the env override, else the first readable layout
/// under `$HOME` (§2, #587).
///
/// `--root` overrides the resolved value **outright** and is the only way to point the importer at
/// a copy, a backup or a second install.
///
/// The default arm probes `ident::SOURCE_CONFIG_DIR_NAMES` in order and takes the first that exists
/// — the official name first, so an install carrying both behaves exactly as it did before #587,
/// then the renamed layout the operator actually runs. When NEITHER exists, the FIRST name is
/// returned anyway: `detect` then reports that path as missing, which is a clearer answer than a
/// resolution error about a directory the caller never named.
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
    let (path, layout) = default_under(&home);
    Ok(SourceRoot {
        path,
        origin: RootOrigin::Default(layout),
    })
}

/// The first readable default layout under `home`, with which one it is (#587).
///
/// Split out so a test can drive it against a synthetic home without touching `HOME`, and so the
/// probe order lives in exactly one place.
#[must_use]
pub fn default_under(home: &Path) -> (PathBuf, DefaultLayout) {
    let layouts = [
        (DefaultLayout::Official, ident::SOURCE_CONFIG_DIR_NAMES[0]),
        (DefaultLayout::Renamed, ident::SOURCE_CONFIG_DIR_NAMES[1]),
    ];
    for (layout, name) in layouts {
        let candidate = home.join(name);
        if is_readable_dir(&candidate) {
            return (candidate, layout);
        }
    }
    // Neither exists: report the FIRST name so the failure names the layout that was expected.
    (
        home.join(ident::SOURCE_CONFIG_DIR_NAMES[0]),
        DefaultLayout::Official,
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch home removed on drop, so a failing assertion leaks nothing.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("jack-takeover-587-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create scratch");
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// #587: the renamed layout is found when the official name is absent — this is the operator's
    /// real install shape, and before #587 `resolve` only ever looked at the official name.
    #[test]
    fn the_default_probe_finds_the_renamed_layout() {
        let home = Scratch::new("renamed-only");
        fs::create_dir_all(home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[1])).expect("renamed dir");
        let (path, layout) = default_under(&home.0);
        assert_eq!(layout, DefaultLayout::Renamed);
        assert_eq!(path, home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[1]));
    }

    /// An install carrying BOTH keeps #558's meaning: the official name is probed first, so
    /// existing behaviour is unchanged for anyone it already worked for.
    #[test]
    fn the_official_layout_wins_when_both_exist() {
        let home = Scratch::new("both");
        for name in ident::SOURCE_CONFIG_DIR_NAMES {
            fs::create_dir_all(home.0.join(name)).expect("dir");
        }
        let (path, layout) = default_under(&home.0);
        assert_eq!(layout, DefaultLayout::Official);
        assert_eq!(path, home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[0]));
    }

    /// Neither present: the FIRST name is reported, so `detect` says which layout it expected
    /// rather than failing with a resolution error about an unnamed directory.
    #[test]
    fn an_absent_source_reports_the_expected_layout() {
        let home = Scratch::new("absent");
        let (path, layout) = default_under(&home.0);
        assert_eq!(layout, DefaultLayout::Official);
        assert_eq!(path, home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[0]));
    }

    /// `--root` still wins outright and is never probed — the operator's way to point at a copy.
    #[test]
    fn root_overrides_the_probe_entirely() {
        let dir = Scratch::new("override");
        let resolved = resolve(Some(&dir.0)).expect("--root resolves");
        assert_eq!(resolved.origin, RootOrigin::Override);
        assert_eq!(resolved.path, dir.0);
        assert_eq!(resolved.origin.label(), "--root");
    }

    /// The label names WHICH layout, not a bare "default" that hides the choice (#587).
    #[test]
    fn the_default_label_names_the_layout() {
        assert_eq!(
            RootOrigin::Default(DefaultLayout::Official).label(),
            "the official layout"
        );
        assert_eq!(
            RootOrigin::Default(DefaultLayout::Renamed).label(),
            "the renamed layout"
        );
        assert_eq!(RootOrigin::Env.label(), "env");
    }
}
