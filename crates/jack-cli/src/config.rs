//! `jack config profile` — install and inspect a bundled settings profile (#88).
//!
//! ## Why
//!
//! `docs/recommended-settings.md` is the configuration the maintainers run every day, and it was
//! only ever a page. Copying it by hand is the drift this repo has already been bitten by: the doc
//! and the env file were two hand-maintained lists. The profile is therefore **generated** (by
//! `ops/feature-switches-gen.py`, from the rows tagged `recommended` in `ops/feature-switches.tsv`)
//! and shipped in the bundle, so the page, the file and the code cannot disagree — the switches
//! gate diffs the file, and the docs gate diffs the page's values against it.
//!
//! ## What a profile is and is not
//!
//! A profile sets the `JACK_*` FEATURE SWITCHES. It deliberately does not set the endpoint
//! variables (`JACK_BASE_URL`, `JACK_MODEL`, the embedder trio): those are host-specific — a model
//! id, a vector width — so a profile that carried them would install a URL that is wrong
//! everywhere. They stay hand-written, and the doc keeps them in its endpoint section.
//!
//! ## Where it installs
//!
//! Into `features.env` in the config home (`$XDG_CONFIG_HOME/jack`, else `~/.config/jack`), which
//! the launcher sources in the environment it hands the binary. The operator's own `env` file is
//! never touched: `features.env` holds the profile, `env` holds the endpoints, and a later
//! `jack config profile` may rewrite the first without disturbing the second.
//!
//! `JACK_PROFILE` is written into the same file, so `jack vitals` can NAME the active profile
//! instead of inferring one, and a switch that differs from it is visible as a row.

use std::path::{Path, PathBuf};

// A one-crate error type would be a new dependency for two failure modes (an operator typo and an
// IO error), both of which print as a single line; `String` carries them without the crate.
type Result<T> = std::result::Result<T, String>;

/// The profiles the bundle carries. One today; the list is why `config profile <name>` can refuse
/// an unknown name by naming the alternatives.
pub(crate) const PROFILES: &[&str] = &["full"];

/// The env var naming the active profile. Written by [`write`], read by the `settings-profile`
/// vitals row and by [`active`].
pub(crate) const PROFILE_ENV: &str = "JACK_PROFILE";

/// The bundled `full` profile, embedded so a run does not depend on the install layout.
const FULL: &str = include_str!("../../../profiles/full.env");

/// `features.env` is the file a profile installs into, and the one the launcher sources.
pub(crate) const PROFILE_FILE: &str = "features.env";

/// The bundled text for `name`, if the bundle carries it.
pub(crate) fn text(name: &str) -> Option<&'static str> {
    match name {
        "full" => Some(FULL),
        _ => None,
    }
}

/// The `export KEY=VALUE` pairs a profile sets, in file order.
///
/// Parsed rather than tabulated so the file is the single source: a hand-kept `&[(&str, &str)]`
/// beside it would be a third list to keep in step.
#[must_use]
pub(crate) fn pairs(text: &str) -> Vec<(&str, &str)> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("export "))
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect()
}

/// The profile the environment says is active, if any.
pub(crate) fn active() -> Option<String> {
    std::env::var(PROFILE_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Write `name` into `config_home/features.env`, stamping the profile name into it.
///
/// The stamped line is the profile's own name, so the active profile survives a reboot while every
/// value above it stays the generator's.
pub(crate) fn write(config_home: &Path, name: &str) -> Result<PathBuf> {
    let text = match text(name) {
        Some(text) => text,
        None => {
            return Err(format!(
                "no profile named `{name}` — the bundle carries: {}",
                PROFILES.join(", ")
            ))
        }
    };
    std::fs::create_dir_all(config_home).map_err(|e| e.to_string())?;
    let path = config_home.join(PROFILE_FILE);
    let body = format!(
        "{text}\n# The profile this file was installed from. `jack vitals` reads this to name it:\n\
         # a switch that differs from it is reported there (`settings-profile`).\n\
         export {PROFILE_ENV}={name}\n"
    );
    std::fs::write(&path, body).map_err(|e| e.to_string())?;
    // Readable by the operator only, like the `env` file the install guides create: the pairs hold
    // no secrets today, and a profile that later gains one must not start world-readable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// The typed `profile` subcommands.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum ProfileCommand {
    /// Show the active profile and the file it lives in
    Show,
}

/// `jack config profile [<name>|show]` — install a profile, or report the active one.
pub(crate) fn run(name: Option<&str>, config_home: &Path) -> Result<()> {
    match name {
        None | Some("show") => {
            let path = config_home.join(PROFILE_FILE);
            match active() {
                Some(active) => {
                    println!("profile: {active}");
                    println!("file:    {}", path.display());
                    println!("\nSwitches that differ from `{active}` are listed by `jack vitals`.");
                }
                None => {
                    println!("profile: none installed");
                    println!("install one with: jack config profile full");
                }
            }
            Ok(())
        }
        Some(name) => {
            let path = write(config_home, name)?;
            println!("profile `{name}` installed to {}", path.display());
            println!(
                "It is sourced from your login profile; start a new session to pick it up, and run \
                 `jack vitals` to see any switch that differs."
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bundled profile parses into pairs, and carries no endpoint variable — the property that
    /// makes a shipped profile usable on a host it has never seen.
    #[test]
    fn the_bundled_profile_is_switches_only() {
        let pairs = pairs(FULL);
        assert!(!pairs.is_empty(), "the profile sets nothing");
        for (key, value) in &pairs {
            assert!(key.starts_with("JACK_"), "`{key}` is not a Jack switch");
            assert!(!value.is_empty(), "`{key}` has an empty value");
            assert!(
                !matches!(
                    *key,
                    "JACK_BASE_URL" | "JACK_MODEL" | "JACK_EMBED_URL" | "JACK_EMBED_MODEL"
                ),
                "`{key}` is host-specific and must not ship in a profile"
            );
        }
    }

    #[test]
    fn an_unknown_profile_names_the_alternatives() {
        let home = std::env::temp_dir().join("jack-profile-unknown");
        let err = write(&home, "nope").expect_err("unknown profile must be refused");
        assert!(err.to_string().contains("full"), "{err}");
    }

    #[test]
    fn writing_stamps_the_active_profile_and_verifies_by_reading_it_back() {
        let home = std::env::temp_dir().join(format!("jack-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let path = write(&home, "full").expect("write");
        let written = std::fs::read_to_string(&path).expect("read back");
        assert!(written.contains(&format!("export {PROFILE_ENV}=full")));
        // The values survive the stamp: every pair of the bundle is still present.
        for (key, value) in pairs(FULL) {
            assert!(
                written.contains(&format!("export {key}={value}")),
                "{key} lost"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "the profile file must be operator-only"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
