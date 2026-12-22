//! The **build stamp** (#687): the string that names which build is running.
//!
//! `jack --version` and the `stream-json` init frame both carry it, so a user pinning Jack can tell
//! a CI build from the `v0.2.0` tag, and from a local working-tree build — today every build says
//! `jack 0.2.0`, which is how one team discovered its UAT box still held the old tag.
//!
//! ## Where the values come from
//!
//! The build ENVIRONMENT, never the tree at run time: a binary that read git while running would
//! report the USER's checkout, not the build it is.
//!
//! | variable | value | who sets it |
//! |---|---|---|
//! | `JACK_BUILD_COMMIT` | short commit sha (7–40 hex) | `scripts/release.sh` (shipped artifact) |
//! | `JACK_BUILD_DATE` | commit date, `YYYY-MM-DD` | `scripts/release.sh` |
//! | `JACK_BUILD_DIRTY` | truthy when the build tree had uncommitted changes | `scripts/release.sh` |
//!
//! `crates/jack-tui/build.rs` forwards each of them as `cargo:rustc-env`, and re-runs when one
//! changes; without that a cached `target/` could keep an EARLIER commit's stamp on a binary built
//! from a later tree.
//!
//! ## The one rule
//!
//! **`unknown`, never a wrong sha.** A build without the variables (a plain `cargo build`, a
//! tarball unpacked without them) is not a build to guess about: a value that LOOKS like a sha but
//! names another commit is worse than no value at all, because it is the very thing the stamp
//! exists to settle. So an absent or malformed commit prints `unknown`.

/// The commit date's shape: `YYYY-MM-DD` (the issue's example form). Not parsed into a calendar
/// date — this module only needs to know it is a stamp and not a stray value.
const DATE_LEN: usize = 10;

/// A short sha is at least git's shortest useful abbreviation and at most the full object id.
const SHA_MIN: usize = 7;
const SHA_MAX: usize = 40;

/// Is this a plausible commit sha? Hex only, 7–40 characters.
///
/// This is the check behind *"never a wrong sha"*: `scripts/release.sh` passes `unknown` when git is
/// unavailable, and a hand-set `JACK_BUILD_COMMIT=HEAD` or a full ref name must not reach the wire
/// dressed up as an object id.
fn is_sha(value: &str) -> bool {
    (SHA_MIN..=SHA_MAX).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// `YYYY-MM-DD` — digits where digits belong, dashes where dashes belong.
fn is_date(value: &str) -> bool {
    value.len() == DATE_LEN
        && value.char_indices().all(|(i, c)| match i {
            4 | 7 => c == '-',
            _ => c.is_ascii_digit(),
        })
}

/// Every caller of [`build_stamp`] wants the same truthiness for the dirty flag, and `1`/`true`/
/// `yes`/`on` is the house convention for a boolean env var (see `jack-config`'s `JACK_*_KEYS`).
fn is_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Render the stamp: `jack <version> (<sha> <date>)`.
///
/// Pure — the caller passes the raw environment values — so every combination is testable without
/// building three times. Rules:
///
/// * no sha **and** no date → `jack 0.2.0 (unknown)` (the honest "this build did not say");
/// * a sha, no date → `jack 0.2.0 (c0fbd7f4d621)`;
/// * a date, no sha → `jack 0.2.0 (unknown 2026-11-24)` — the gap is named, not filled;
/// * both → `jack 0.2.0 (c0fbd7f4d621 2026-11-24)`;
/// * dirty → the sha carries git's conventional `-dirty` suffix, and a sha-less dirty build says
///   `unknown-dirty` (the tree state is still worth reporting when the commit is not).
#[must_use]
pub fn format_stamp(
    version: &str,
    commit: Option<&str>,
    date: Option<&str>,
    dirty: bool,
) -> String {
    let sha = commit
        .map(str::trim)
        .filter(|s| is_sha(s))
        .map(str::to_ascii_lowercase);
    let date = date.map(str::trim).filter(|d| is_date(d));
    let dirty = if dirty { "-dirty" } else { "" };

    match (sha, date) {
        (None, None) if dirty.is_empty() => format!("jack {version} (unknown)"),
        (None, None) => format!("jack {version} (unknown{dirty})"),
        (Some(sha), None) => format!("jack {version} ({sha}{dirty})"),
        (None, Some(date)) => format!("jack {version} (unknown{dirty} {date})"),
        (Some(sha), Some(date)) => format!("jack {version} ({sha}{dirty} {date})"),
    }
}

/// The version this binary carries (#700): the DERIVED `MAJOR.MINOR.PATCH` when the build could
/// see a `vX.Y.0` tag, else the manifest literal.
///
/// Compile-time, like the rest of the stamp — `option_env!` bakes the value `build.rs` forwarded,
/// so this names the BINARY's build rather than whatever checkout is being run.
#[must_use]
pub fn version() -> &'static str {
    // A malformed `JACK_BUILD_VERSION` is NOT trusted: `is_derived` is the same guard `build.rs`
    // applies before forwarding, so a stale or hand-set value cannot reach the wire dressed as a
    // version — the "never confidently wrong" rule this module already applies to shas.
    match option_env!("JACK_BUILD_VERSION") {
        Some(v) if crate::version_from_tag::is_derived(v.trim()) => v.trim(),
        // Only reachable when the value was rejected, so trimming here cannot mask a bad value: the
        // guard above already decided. A rejected value falls back rather than printing nonsense.
        _ => env!("CARGO_PKG_VERSION"),
    }
}

/// The commit this binary was built from, as the stamp bakes it in (#774).
///
/// The same compile-time value [`build_stamp`] renders, but on its own: the updater has to compare
/// an OFFERED `main-<sha>` against the commit that is RUNNING, and reading it out of the formatted
/// stamp string would mean re-parsing what this crate just formatted.
///
/// `None` under the [module rule] — no variable, or a value that is not an object id — so a caller
/// falls back to comparing versions rather than trusting a sha it does not have.
#[must_use]
pub fn commit() -> Option<&'static str> {
    option_env!("JACK_BUILD_COMMIT")
        .map(str::trim)
        .filter(|s| is_sha(s))
}

/// The build this binary came from, read from the values `build.rs` baked in at compile time.
///
/// Compile-time constants are the point: a run-time lookup would name whatever checkout the caller
/// happens to be in, not the binary being run.
#[must_use]
pub fn build_stamp() -> String {
    format_stamp(
        version(),
        option_env!("JACK_BUILD_COMMIT"),
        option_env!("JACK_BUILD_DATE"),
        option_env!("JACK_BUILD_DIRTY").is_some_and(is_truthy),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped-artifact shape from the issue: `jack 0.2.0 (c0fbd7f4d621 2026-11-24)`.
    #[test]
    fn a_full_stamp_names_commit_and_date() {
        assert_eq!(
            format_stamp("0.2.0", Some("c0fbd7f4d621"), Some("2026-11-24"), false),
            "jack 0.2.0 (c0fbd7f4d621 2026-11-24)"
        );
    }

    /// A build with NO variables — a plain `cargo build`, or a tarball unpacked without them —
    /// prints `unknown` rather than a plausible-looking guess. This is the issue's central
    /// requirement, and it is asserted for the absent case, not only described in a comment.
    #[test]
    fn a_build_without_the_variables_prints_unknown() {
        assert_eq!(
            format_stamp("0.2.0", None, None, false),
            "jack 0.2.0 (unknown)"
        );
    }

    /// "Never a wrong sha": a value that is not an object id is NOT printed as one. These are the
    /// shapes a builder could plausibly hand us by mistake. A SHORT sha is deliberately absent here
    /// — 7 hex chars is git's minimum abbreviation and is ACCEPTED (see the test below); the
    /// rejects are the non-hex and out-of-range shapes.
    #[test]
    fn a_malformed_commit_is_unknown_not_a_wrong_sha() {
        // Built rather than written out: a hand-typed 41-character literal is exactly the kind of
        // thing that gets miscounted, and a 40-character one would be a VALID sha and pass for the
        // wrong reason.
        let too_long = "a".repeat(41);
        for bad in [
            "unknown",
            "HEAD",
            "main",
            "",
            "   ",
            "c0fbd7f4d621xyz",
            too_long.as_str(),
        ] {
            let out = format_stamp("0.2.0", Some(bad), Some("2026-11-24"), false);
            assert!(
                out.starts_with("jack 0.2.0 (unknown ") || out == "jack 0.2.0 (unknown)",
                "{bad:?} was reported as a sha: {out}"
            );
        }
    }

    /// A short 7-char sha is legal (git's minimum abbreviation) and is passed through lowercased.
    #[test]
    fn a_short_sha_is_accepted_and_lowercased() {
        assert_eq!(
            format_stamp("0.2.0", Some("C0FBD7F"), Some("2026-11-24"), false),
            "jack 0.2.0 (c0fbd7f 2026-11-24)"
        );
    }

    /// A dirty build says so — a stamp of a working tree is not a stamp of the commit it names.
    #[test]
    fn a_dirty_build_says_so() {
        assert_eq!(
            format_stamp("0.2.0", Some("c0fbd7f4d621"), Some("2026-11-24"), true),
            "jack 0.2.0 (c0fbd7f4d621-dirty 2026-11-24)"
        );
        assert_eq!(
            format_stamp("0.2.0", None, None, true),
            "jack 0.2.0 (unknown-dirty)"
        );
    }

    /// A missing sha leaves a NAMED gap next to a real date instead of silently dropping the date
    /// or filling the gap.
    #[test]
    fn a_missing_sha_keeps_the_date() {
        assert_eq!(
            format_stamp("0.2.0", None, Some("2026-11-24"), false),
            "jack 0.2.0 (unknown 2026-11-24)"
        );
        assert_eq!(
            format_stamp("0.2.0", Some("c0fbd7f4d621"), None, false),
            "jack 0.2.0 (c0fbd7f4d621)"
        );
    }

    /// An absent date prints nothing extra — the sha alone is a complete answer.
    #[test]
    fn a_malformed_date_is_dropped_not_printed() {
        assert_eq!(
            format_stamp("0.2.0", Some("c0fbd7f4d621"), Some("24/11/2026"), false),
            "jack 0.2.0 (c0fbd7f4d621)"
        );
    }

    /// The live stamp of THIS test binary: whatever the environment baked in, it must be the
    /// documented shape — never empty, never a bare sha with no program name.
    #[test]
    fn the_live_stamp_is_the_documented_shape() {
        let stamp = build_stamp();
        assert!(
            stamp.starts_with("jack "),
            "live stamp must name the program: {stamp}"
        );
        // #700: the version is now DERIVED (a tag plus a commit count), so it no longer equals
        // the manifest literal. Assert the shape instead of the frozen string: a version field
        // that is three numeric parts, so the stamp actually names a build.
        let version = stamp
            .strip_prefix("jack ")
            .and_then(|rest| rest.split_once(' '))
            .map(|(v, _)| v)
            .unwrap_or_default();
        assert!(
            crate::version_from_tag::is_derived(version),
            "live stamp must carry a derived MAJOR.MINOR.PATCH version, got {version:?} in {stamp}"
        );
        assert!(
            stamp.ends_with(')'),
            "live stamp must close its parenthetical: {stamp}"
        );
    }
}
