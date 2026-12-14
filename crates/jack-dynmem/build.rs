//! Build script for `jack-dynmem` (#268): forward the DERIVED BUILD VERSION to the compiled crate.
//!
//! `migration.json`'s `migrated_by` is what decides whether a later build may retire
//! `chunks.jsonl` — `should_remove_jsonl` wants a marker from a DIFFERENT build. It used to be
//! `env!("CARGO_PKG_VERSION")`, which is the workspace literal `0.2.0` for every build, so both
//! sides were always `0.2.0` and no later build could ever retire anything (#268).
//!
//! This script does what `crates/jack-tui/build.rs` does for `jack --version` (#700) — derive
//! `MAJOR.MINOR.PATCH` from `git describe --tags --match 'v*.*.0' --long` and bake it in as
//! `JACK_BUILD_VERSION` — so the marker records the same identity the running binary prints.
//!
//! ## Why its own script instead of depending on `jack-tui`
//!
//! `jack-tui` does not dep `jack-dynmem` and dynmem is a leaf the fold cannot afford to weigh down,
//! so the parser is `include!`d from `jack-tui/src/version_from_tag.rs` — ONE implementation, three
//! carriers now (the crate's tests, that crate's build, this one), rather than a third copy that
//! could drift.
//!
//! ## The rules carried over from #700/#687
//!
//! * a `JACK_BUILD_VERSION` already in the environment wins when it passes `is_derived` — that is
//!   `scripts/release.sh` handing over a value it derived and validated;
//! * otherwise the `VERSION` file, then `git describe`, is consulted (#138: the published export
//!   has no history and no tags, and a public number that restarted at `0.2.0` would read as a
//!   downgrade);
//! * with nothing available, forward nothing — the crate falls back to the manifest literal and
//!   says so, and [`crate::migration::LEGACY_MIGRATED_BY`] makes that fallback still retire.

use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

#[path = "../jack-tui/src/version_from_tag.rs"]
mod version_from_tag;

/// The repository's git directory, as git itself resolves it. `None` outside a repo.
///
/// Only for `rerun-if-changed`: a tag fetched later on the same commit changes the derived version
/// without changing a tracked file, and a stale cached `target/` must not keep the old number.
fn git_dir() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let dir = String::from_utf8(out.stdout).ok()?;
    let dir = dir.trim();
    (!dir.is_empty()).then(|| dir.to_string())
}

/// `git describe --tags --match 'v*.*.0' --long`. `None` when git is absent, the tree is not a
/// repo, or no tag is reachable — the cases where a version must NOT be guessed.
fn git_describe() -> Option<String> {
    let out = Command::new("git")
        .args(["describe", "--tags", "--match", "v*.*.0", "--long"])
        .current_dir(Path::new("."))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// The `VERSION` file at the repository root (#138). Walk up rather than assume a cwd: a
/// `cargo build` runs this script from `crates/jack-dynmem`, and the file is a ROOT file. Bounded at
/// the checkout — no infinite walk.
fn version_file_path() -> PathBuf {
    let mut dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = dir.join("VERSION");
        if candidate.is_file() {
            return candidate;
        }
        if dir.join("Cargo.toml").is_file() && dir.join(".git").exists() {
            return candidate;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return candidate,
        }
    }
}

/// The version from the `VERSION` file, or `None` when absent or malformed.
///
/// `is_derived` is the gate rather than a hand-written check, so a stray line or comment cannot
/// become a version.
fn version_from_file() -> Option<String> {
    let raw = std::fs::read_to_string(version_file_path()).ok()?;
    let first = raw.lines().next()?.split_whitespace().next()?;
    version_from_tag::is_derived(first).then(|| first.to_string())
}

fn main() {
    if let Some(git_dir) = git_dir() {
        for name in ["HEAD", "packed-refs"] {
            println!("cargo:rerun-if-changed={git_dir}/{name}");
        }
        println!("cargo:rerun-if-changed={git_dir}/refs/tags");
    }
    println!("cargo:rerun-if-env-changed=JACK_BUILD_VERSION");
    println!("cargo:rerun-if-changed={}", version_file_path().display());

    let from_env = env::var("JACK_BUILD_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| version_from_tag::is_derived(v));
    let derived = from_env.or_else(|| {
        version_from_file().or_else(|| {
            git_describe()
                .as_deref()
                .and_then(version_from_tag::derive_version)
        })
    });
    match derived {
        Some(version) => println!("cargo:rustc-env=JACK_BUILD_VERSION={version}"),
        // Not fatal here: a plain `cargo build` cannot refuse, and the crate's fallback still
        // retires the flat store, just a start later than a stamped build would (#268). Said out
        // loud because it is the case a release operator will otherwise not notice.
        None => println!(
            "cargo:warning=jack-dynmem: no reachable vX.Y.0 tag — `migrated_by` records the \
             manifest version, so chunks.jsonl retirement waits for a STAMPED build (#268)."
        ),
    }
}
