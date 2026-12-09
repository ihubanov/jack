//! The per-main-build version (#700): `MAJOR.MINOR` from the latest `vX.Y.0` tag, `PATCH` from
//! the number of commits since it.
//!
//! ## The bug this closes
//!
//! Jack's version was stuck at `0.2.0` because it was the `[workspace.package].version` literal,
//! moved only when someone remembered to move it. Main took 2,500+ commits past the `v0.2.0` tag
//! and every one of them still called itself `jack 0.2.0`; only the trailing build stamp (#687)
//! told two builds apart. The number a user reads should move by itself.
//!
//! ## The rule
//!
//! The version is DERIVED at build time, never bumped by hand:
//!
//! ```text
//! git describe --tags --match 'v*.*.0' --long   ->  v0.2.0-1752-ga541fd3ad
//!                                                   tag    count  sha
//! version                                       ->  0.2.1752
//! ```
//!
//! * `MAJOR.MINOR` come from the tag, so a milestone release stays a DELIBERATE act: the
//!   supervisor tags `v0.3.0` and `PATCH` restarts at 0.
//! * `PATCH` is the commit count since that tag, so every main build is a distinct, monotonically
//!   increasing version with no manual step to forget.
//!
//! Only tags of the form `vX.Y.0` count. A `v0.2.1` tag is ignored on purpose: `PATCH` belongs to
//! the commit count, and a hand-cut patch tag would fight it.
//!
//! ## One implementation, two carriers
//!
//! ONE file, two carriers: the crate compiles it (so its tests run with `cargo test`) and
//! `build.rs` pulls in the SAME file via `#[path] mod` (so the value the build bakes in is produced
//! by the same code, not a second parser that drifts). Nothing here touches the environment or the filesystem: [`derive_version`] turns a
//! `git describe` line into a version and returns `None` for anything else, and the CALLERS decide
//! what a missing tag means. In `build.rs` and `scripts/release.sh` that answer is "fail loudly", not
//! "print 0.2.0" — the silent fallback is the exact defect #700 exists to remove.

/// Derive the version from a `git describe --tags --match 'v*.*.0' --long` line.
///
/// `v0.2.0-1752-ga541fd3ad` → `Some("0.2.1752")`: `MAJOR.MINOR` from the tag, `PATCH` from the
/// commit count since it (the issue's `jack 0.2.2516` shape).
///
/// Returns [`None`] for anything that is not a `vX.Y.0` describe line — no tag, a tag whose patch
/// is not `0`, a non-numeric count, a non-hex sha, or trailing junk. An unparseable line is a
/// reason to REPORT the problem, never to guess a version: a number that looks derived but is not
/// is worse than none at all, because it is the thing a user pins.
///
/// A bare `v0.2.0` (no `-<count>-g<sha>` tail) is accepted as `0.2.0`. `--long` always emits the
/// long form, so this only covers a caller that asked for the short one; the count of a bare tag
/// is zero by definition.
#[must_use]
pub fn derive_version(describe: &str) -> Option<String> {
    // `--long` never emits `-dirty` (that is `--dirty`'s suffix), but a caller may; the tree state
    // is the build stamp's job (#687), not the version's.
    let line = describe.lines().next()?.trim();
    let line = line.strip_suffix("-dirty").unwrap_or(line);

    // Split the `-<count>-g<sha>` tail off the tag. `rsplit_once` from the RIGHT because the count
    // is the field nearest the sha; a tag may itself contain a dash.
    let (tag, count) = match line.rsplit_once("-g") {
        Some((head, sha)) => {
            if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            // A count is present for every `--long` answer; a caller that asked for the
            // short form gets `v1.0.0-gabc1234`, whose count is zero by definition.
            match head.rsplit_once('-') {
                Some((tag, count)) => (tag, Some(count)),
                None => (head, None),
            }
        }
        None => (line, None),
    };

    // Only `vX.Y.0` tags are version tags. `.0` is what keeps a milestone release deliberate.
    let rest = tag.strip_prefix('v')?;
    let mut fields = rest.split('.');
    let major = fields.next()?;
    let minor = fields.next()?;
    let patch = fields.next()?;
    if fields.next().is_some() || patch != "0" {
        return None;
    }
    for field in [major, minor] {
        if !is_number(field) {
            return None;
        }
    }

    let count = match count {
        Some(count) if is_number(count) => count,
        Some(_) => return None,
        None => "0",
    };

    Some(format!("{major}.{minor}.{count}"))
}

/// Is this a derived `MAJOR.MINOR.PATCH` version — three numeric fields and nothing else?
///
/// The build stamp uses this to decide whether to TRUST a version handed to it in the build
/// environment. A value that is not this shape (`0.2.0-beta`, `unknown`, an empty string) is not a
/// derived version, and printing it as one would be the "confidently wrong value" the stamp module
/// forbids.
#[must_use]
pub fn is_derived(value: &str) -> bool {
    // NOT trimmed: callers trim before asking (a real version field has no spaces), and accepting
    // padded input here would let `" 0.2.0 "` through as a version — the confidently-wrong value
    // this guard exists to stop.
    let mut fields = value.split('.');
    let found = [fields.next(), fields.next(), fields.next()];
    fields.next().is_none()
        && found.iter().flatten().count() == 3
        && found.iter().flatten().all(|f| is_number(f))
}

/// Decimals only, and not empty. `+`/`-`/spaces are rejected: a version field is a count.
fn is_number(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The issue's own example: `vX.Y.0` plus N commits becomes `X.Y.N`.
    #[test]
    fn a_tag_plus_n_commits_derives_the_patch() {
        assert_eq!(
            derive_version("v0.2.0-1752-ga541fd3ad").as_deref(),
            Some("0.2.1752")
        );
        assert_eq!(
            derive_version("v0.2.0-2516-ga541fd3ad").as_deref(),
            Some("0.2.2516")
        );
    }

    /// Two commits must never derive the same version — that is the whole point of the PATCH.
    #[test]
    fn two_commit_counts_never_collide() {
        let one = derive_version("v0.2.0-1-gaaaaaaa").unwrap();
        let two = derive_version("v0.2.0-2-gaaaaaaa").unwrap();
        assert_ne!(one, two, "two builds of different commits printed {one}");
        assert_eq!(one, "0.2.1");
        assert_eq!(two, "0.2.2");
    }

    /// A new milestone (0.3.0) restarts PATCH at 0, and the next commit makes it 1.
    #[test]
    fn a_new_milestone_restarts_the_patch() {
        assert_eq!(
            derive_version("v0.3.0-0-ga541fd3a").as_deref(),
            Some("0.3.0")
        );
        assert_eq!(
            derive_version("v0.3.0-1-ga541fd3a").as_deref(),
            Some("0.3.1")
        );
    }

    /// A missing or unusable tag is `None`, never a guess. These are the shapes a shallow clone,
    /// an annotated-heavy repo, or a hand-typed env var can produce.
    #[test]
    fn a_missing_or_odd_tag_is_not_a_version() {
        for bad in [
            "",
            "   ",
            "v0.2.0-1-gNOTHEX",
            "v0.2.1-7-ga541fd3a", // patch is not 0: not a milestone tag
            "v0.2.0-seven-ga541fd3a",
            "0.2.0-7-ga541fd3a", // no `v`
            "v0-7-ga541fd3a",
            "v0.2-7-ga541fd3a",
            "v0.2.0.1-7-ga541fd3a",
            "some random line",
        ] {
            assert_eq!(
                derive_version(bad),
                None,
                "{bad:?} was accepted as a version"
            );
        }
    }

    /// A bare tag is the zero-commit case, and a `-dirty` suffix does not change the number.
    #[test]
    fn a_bare_tag_and_a_dirty_suffix_both_parse() {
        assert_eq!(derive_version("v0.2.0").as_deref(), Some("0.2.0"));
        assert_eq!(
            derive_version("v0.2.0-4-ga541fd3a-dirty").as_deref(),
            Some("0.2.4")
        );
    }

    /// `is_derived` is the stamp's guard against a fabricated or malformed version.
    #[test]
    fn only_three_numeric_fields_are_a_derived_version() {
        for good in ["0.2.1752", "0.2.0", "1.0.1"] {
            assert!(is_derived(good), "{good:?} should be derived");
        }
        for bad in [
            "",
            "0.2",
            "0.2.1752.1",
            "0.2.x",
            "0.2.0-beta",
            "unknown",
            " 0.2.0 ",
            "-1.2.3",
        ] {
            assert!(!is_derived(bad), "{bad:?} should NOT be derived");
        }
    }

    /// Whatever `derive_version` produces must pass the stamp's own guard: the two halves of the
    /// contract cannot drift.
    #[test]
    fn every_derived_version_is_accepted_by_is_derived() {
        for line in ["v0.2.0-0-gabc1234", "v0.2.0-99-gdeadbee", "v1.0.0-gabc1234"] {
            let version = derive_version(line).expect(line);
            assert!(is_derived(&version), "{version} rejected its own producer");
        }
    }
}
