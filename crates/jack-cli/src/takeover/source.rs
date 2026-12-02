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
            path: expand_home(dir),
            origin: RootOrigin::Override,
        });
    }
    if let Some(dir) = jack_config::env_first_set(ident::SOURCE_ROOT_KEYS) {
        return Ok(SourceRoot {
            path: expand_home(Path::new(&dir)),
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

/// Expand a leading `~`, `$HOME` or `${HOME}` in a caller-supplied path (#736 note h).
///
/// The in-session `/takeover` command has NO shell, so an operator's `--root ~/…` arrives verbatim
/// and used to fail as `source root ~/… is missing or unreadable` — an error that echoed the
/// caller's own shorthand back instead of saying where the importer looked. Only a LEADING token
/// is expanded — a `~` in the middle of a path is a legal file name — and a path with no such
/// prefix is returned untouched. When `HOME` is unset there is nothing to expand against, so the
/// path is also returned as given rather than guessed at.
#[must_use]
pub fn expand_home(path: &Path) -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => expand_with_home(path, Path::new(&home)),
        None => path.to_path_buf(),
    }
}

/// [`expand_home`] against an explicit home, so a test never has to touch the process environment.
#[must_use]
pub fn expand_with_home(path: &Path, home: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        // A non-UTF-8 path cannot start with the ASCII prefixes below, so there is nothing to do.
        return path.to_path_buf();
    };
    let rest = ["~/", "$HOME/", "${HOME}/"]
        .iter()
        .find_map(|prefix| raw.strip_prefix(*prefix))
        .or(if raw == "~" || raw == "$HOME" || raw == "${HOME}" {
            Some("")
        } else {
            None
        });
    match rest {
        Some("") => home.to_path_buf(),
        Some(tail) => home.join(tail),
        None => path.to_path_buf(),
    }
}

/// The OTHER readable default layouts under `$HOME`, excluding the one already resolved (#736 note g).
///
/// The operator runs the renamed layout while an id they were handed can sit under either, so an
/// id that is not found under the resolved root is looked for here too — and the caller names the
/// root that actually held it, because "not found" without the search list is what sent the
/// operator to the issue in the first place.
#[must_use]
pub fn other_default_roots(primary: &Path) -> Vec<SourceRoot> {
    match std::env::var_os("HOME") {
        Some(home) => other_default_roots_under(primary, Path::new(&home)),
        None => Vec::new(),
    }
}

/// [`other_default_roots`] against an explicit home, so a test never touches `HOME`.
#[must_use]
pub fn other_default_roots_under(primary: &Path, home: &Path) -> Vec<SourceRoot> {
    let mut out = Vec::new();
    for (layout, name) in [
        (DefaultLayout::Official, ident::SOURCE_CONFIG_DIR_NAMES[0]),
        (DefaultLayout::Renamed, ident::SOURCE_CONFIG_DIR_NAMES[1]),
    ] {
        let candidate = home.join(name);
        if candidate != primary && is_readable_dir(&candidate) {
            out.push(SourceRoot {
                path: candidate,
                origin: RootOrigin::Default(layout),
            });
        }
    }
    out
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

    /// #736 (h): the in-session command has no shell, so a leading `~` must be expanded here.
    ///
    /// The directory names come from `ident`, so this file names no layout itself — each is a
    /// captured literal with exactly one pinned occurrence (#558, spec §8).
    #[test]
    fn a_leading_tilde_expands_against_the_home() {
        let home = Path::new("/home/operator");
        let layout = ident::SOURCE_CONFIG_DIR_NAMES[1];
        let shorthand = format!("~/{layout}");
        assert_eq!(
            expand_with_home(Path::new(&shorthand), home),
            home.join(layout)
        );
        assert_eq!(expand_with_home(Path::new("~"), home), home);
    }

    /// The `$HOME` spelling an operator copies out of a shell is expanded the same way, with and
    /// without braces.
    #[test]
    fn a_leading_home_variable_expands() {
        let home = Path::new("/home/operator");
        let layout = ident::SOURCE_CONFIG_DIR_NAMES[1];
        for shorthand in [format!("$HOME/{layout}"), format!("${{HOME}}/{layout}")] {
            assert_eq!(
                expand_with_home(Path::new(&shorthand), home),
                home.join(layout),
                "the {shorthand} spelling must resolve like the others"
            );
        }
    }

    /// Only a LEADING token is expanded, and nothing else is rewritten: an absolute path, a
    /// relative one and a `~` in the middle all pass through untouched.
    #[test]
    fn only_a_leading_prefix_is_expanded() {
        let home = Path::new("/home/operator");
        for given in ["/srv/install", "relative/dir", "/srv/~odd"] {
            assert_eq!(expand_with_home(Path::new(given), home), Path::new(given));
        }
    }

    /// #736 (g): the other readable layout is offered as a second place to look, and the resolved
    /// one is never offered back to itself.
    #[test]
    fn the_other_layout_is_searched_after_the_resolved_one() {
        let home = Scratch::new("other-roots");
        for name in ident::SOURCE_CONFIG_DIR_NAMES {
            fs::create_dir_all(home.0.join(name)).expect("dir");
        }
        let official = home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[0]);
        let renamed = home.0.join(ident::SOURCE_CONFIG_DIR_NAMES[1]);

        let from_official = other_default_roots_under(&official, &home.0);
        assert_eq!(from_official.len(), 1);
        assert_eq!(from_official[0].path, renamed);
        assert_eq!(from_official[0].origin.label(), "the renamed layout");

        let from_renamed = other_default_roots_under(&renamed, &home.0);
        assert_eq!(from_renamed.len(), 1);
        assert_eq!(from_renamed[0].path, official);
    }
}
