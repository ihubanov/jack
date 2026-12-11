//! Build script for `jack-tui` (#687, #700): forward the BUILD STAMP and the DERIVED VERSION to
//! the compiled crate.
//!
//! `jack --version`, the `stream-json` init frame and the release artifact must name the build they
//! came from.
//!
//! WHY A BUILD SCRIPT rather than `option_env!` alone: cargo does **not** include `option_env!`
//! values in its fingerprint, so a cached `target/` would happily keep an EARLIER commit's stamp on
//! a binary built from a later tree — a confident WRONG sha, which is the one outcome the issue
//! forbids. `rerun-if-env-changed` is what makes the cache correct; `cargo:rustc-env` is what hands
//! the value to `env!`/`option_env!` in this crate.
//!
//! Each name is forwarded ONLY when it is set and non-empty. An absent one stays absent, so the
//! crate reads `None` and reports `unknown` instead of a fabricated value.
//!
//! ## The version (#700)
//!
//! The version is DERIVED here from `git describe --tags --match 'v*.*.0' --long`: `MAJOR.MINOR`
//! from the tag, `PATCH` from the commit count since it. That is what stops every build calling
//! itself `0.2.0` because a manifest literal says so.
//!
//! The derivation is the SAME code `cargo test` exercises: this file `include!`s
//! `src/version_from_tag.rs` rather than carrying a second parser that could drift.
//!
//! When git cannot answer (a source tree unpacked without git, or a clone whose tags were never
//! fetched) this script does NOT invent a number — it forwards nothing, and the crate reports
//! `unknown` rather than a stale `0.2.0`. The RELEASE path (`scripts/release.sh`) is the one that must
//! FAIL LOUDLY, and it does: it derives the tag itself and exits non-zero when the tag is missing,
//! so a shipped artifact can never come from an un-tagged tree.

use std::env;
use std::path::Path;
use std::process::Command;

// The version parser, shared verbatim with the crate (#700). One implementation, so the value the
// build bakes in and the value the unit tests check cannot disagree.
#[path = "src/version_from_tag.rs"]
mod version_from_tag;

/// The three BUILD STAMP names (#687). Kept in one place so the `rerun-if-env-changed` set and
/// the forwarded set can never drift apart.
///
/// `JACK_BUILD_VERSION` (#700) is deliberately NOT in this list. It is forwarded only after the
/// `is_derived` check below; re-forwarding it from a blind loop would put a malformed value
/// (`0.2.0-beta`, `unknown`) into the binary and print it as a version — the confidently-wrong
/// value this module exists to prevent.
const VARS: [&str; 3] = ["JACK_BUILD_COMMIT", "JACK_BUILD_DATE", "JACK_BUILD_DIRTY"];

/// The repository's git directory, as git itself resolves it. `None` outside a repo.
///
/// Used only to name `rerun-if-changed` paths, so a tag fetched later still re-runs this script.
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

/// `git describe --tags --match 'v*.*.0' --long`, run from the package directory (a git
/// subdirectory resolves to the repo). `None` when git is absent, the tree is not a repo, or no
/// `vX.Y.0` tag is reachable — exactly the cases where we must NOT guess.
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

/// The `VERSION` file at the repository root (#138), the build's VERSION INPUT.
///
/// Walk up rather than assume a cwd: `scripts/release.sh` runs with cwd at the root, but a
/// `cargo build` runs this script from `crates/jack-tui`, and the file is a ROOT file (that is
/// where the publish export puts it, beside `Cargo.toml`). Bounded at the repo — no infinite walk.
fn version_file_path() -> std::path::PathBuf {
    let mut dir = env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    loop {
        let candidate = dir.join("VERSION");
        if candidate.is_file() {
            return candidate;
        }
        // The root is the directory carrying `Cargo.toml` AND the workspace `[workspace]` manifest
        // is the same file; stop rather than climbing out of the checkout.
        if dir.join("Cargo.toml").is_file() && dir.join(".git").exists() {
            return candidate;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return candidate,
        }
    }
}

/// The version from the `VERSION` file, or `None` when it is absent or malformed (#138).
///
/// The published tree is a fresh single-root export with no history and no tags, so `git describe`
/// can only answer nothing there. The sync writes the internal derived number into this file, so
/// the public build's numbering CONTINUES the internal one (`0.2.30xx`) instead of restarting at
/// `0.2.0` and comparing as a downgrade.
///
/// `is_derived` is the gate, not a hand-written test: only the exact shape a compiled version may
/// have gets through, so a stray line or a comment cannot become a version.
fn version_from_file() -> Option<String> {
    let raw = std::fs::read_to_string(version_file_path()).ok()?;
    let first = raw.lines().next()?.split_whitespace().next()?;
    version_from_tag::is_derived(first).then(|| first.to_string())
}

fn main() {
    // A newly-fetched tag on the SAME commit changes the derived version without changing any
    // tracked file, so name git's OWN ref files — resolved through git, because `.git` may be a
    // FILE (a worktree or submodule), and a literal `.git/HEAD` relative to the package dir would
    // name a path that does not exist.
    if let Some(git_dir) = git_dir() {
        for name in ["HEAD", "packed-refs"] {
            println!("cargo:rerun-if-changed={git_dir}/{name}");
        }
        println!("cargo:rerun-if-changed={git_dir}/refs/tags");
    }
    println!("cargo:rerun-if-env-changed=JACK_BUILD_VERSION");
    // #138: the VERSION file is a build INPUT exactly as a tag is, so name it and re-run when it
    // appears or changes — otherwise a cached `target/` keeps the previous tree's number.
    println!("cargo:rerun-if-changed={}", version_file_path().display());

    // A well-formed `JACK_BUILD_VERSION` in the environment wins: that is how `scripts/release.sh`
    // hands over the number it already derived and validated. Otherwise derive it here. If neither
    // is available, forward nothing — the crate prints `unknown`, never a stale `0.2.0`.
    let from_env = env::var("JACK_BUILD_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| version_from_tag::is_derived(v));
    let derived = from_env.or_else(|| {
        // The VERSION FILE before `git describe` (#138). The published tree is a fresh single-root
        // export with no history and therefore no tags, so describe can only answer nothing there;
        // the sync writes the internal number into this file so the public numbering CONTINUES
        // instead of restarting at 0.2.0 and reading as a downgrade.
        version_from_file().or_else(|| {
            git_describe()
                .as_deref()
                .and_then(version_from_tag::derive_version)
        })
    });
    match derived {
        Some(version) => println!("cargo:rustc-env=JACK_BUILD_VERSION={version}"),
        // NEVER SILENT (#700). A build with no reachable `vX.Y.0` tag falls back to the manifest
        // literal, and the issue's rule is that this must not happen QUIETLY: the same binary would
        // call itself `0.2.0` forever. The release path refuses outright (scripts/release.sh under
        // JACK_REQUIRE_DERIVED_VERSION); a plain `cargo build` cannot refuse, so it says so.
        //
        // The remedy names the CHECKOUT INPUTS, not `GIT_DEPTH`: that is a GitLab variable and
        // GitHub Actions never reads it, so telling a CI operator to set it alone changes nothing.
        // `fetch-depth: 0` brings the history the PATCH count is taken from, `fetch-tags: true`
        // the tag NAMES, and tags without the history are the silently-wrong case (#700).
        None => println!(
            "cargo:warning=jack: no reachable vX.Y.0 tag — this build reports the manifest \
             version, not a derived one (#700). On GitHub Actions set BOTH checkout inputs on \
             the job's actions/checkout step: 'fetch-depth: 0' and 'fetch-tags: true'."
        ),
    }

    for name in VARS {
        println!("cargo:rerun-if-env-changed={name}");
        // JACK_BUILD_VERSION was already forwarded above; re-forwarding it here is a no-op and
        // keeps this loop the one list of names that must stay in step with `rerun-if-env-changed`.
        if let Ok(value) = env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                println!("cargo:rustc-env={name}={value}");
            }
        }
    }
}
