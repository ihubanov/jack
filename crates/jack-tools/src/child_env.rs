//! #385: keep secret-bearing variables out of tool and MCP child environments.
//!
//! A tool child — `Bash`, `Monitor`, `WatchOutput`, an MCP stdio server — inherits the session's
//! environment wholesale, so `JACK_API_KEY`, `JACK_EMBED_API_KEY`, `SAGE_AGENT_KEY` and friends
//! reach a shell command, a watched script, or a third-party MCP server that has no business
//! seeing them, and the model can read them straight out of the child's own output.
//!
//! The rule is **strip by variable NAME, inherit the rest**: every variable in the parent
//! environment whose name is secret-bearing ([`is_secret_bearing`]) is removed from the `Command`
//! before it spawns. Nothing else about the inherited environment changes — `PATH`, `HOME`,
//! `TMPDIR`, `SSH_AUTH_SOCK` and the rest survive, so a child that worked before still works.
//! Only the CHILD is affected: `Command::env_remove` records an exec-time removal for that child
//! and never touches the parent's own environment.
//!
//! ## The operator's allow-list
//!
//! A workflow that genuinely needs one of those variables in a child sets
//! `JACK_CHILD_ENV_ALLOW=NAME,NAME2` — a comma-separated list of variable NAMES the child keeps.
//! The list is consulted by exact name; it never widens the matcher for any other variable.
//!
//! ## Shared vocabulary
//!
//! The segment markers below overlap with the ones `crates/jack-core/src/redact.rs` uses to
//! recognise a secret-bearing environment variable in tool output (`ENV_SECRET_MARKERS`), so a
//! variable scrubbed here is generally one the redactor would otherwise have to mask there. The
//! two vocabularies are NOT identical: `ENV_SECRET_MARKERS` matches `KEY` with `name.contains`,
//! while this matcher reaches key-shaped names through its prefix, suffix and `_KEY_ID` rules
//! instead (see [`SEGMENT_MARKERS`]). `jack-tools` does not depend on `jack-core` (the seam is
//! acyclic), so the list is mirrored, not imported.

use std::collections::BTreeSet;
use std::process::Command;

/// The operator's allow-list: a comma-separated list of variable NAMES a child keeps.
///
/// Read from the Jack process's own environment at spawn time. Unset (or empty) means no
/// exceptions — every secret-bearing name is stripped.
pub const CHILD_ENV_ALLOW: &str = "JACK_CHILD_ENV_ALLOW";

/// The `_`-segment markers that make an ALL-CAPS identifier a secret-bearing variable.
///
/// These are the shared markers with `jack_core::redact::ENV_SECRET_MARKERS` (`SECRET`, `TOKEN`,
/// `PASSWORD`, `PASSWD`, `CREDENTIAL`, `APIKEY`). The two lists intentionally differ:
/// `ENV_SECRET_MARKERS` also carries `KEY` and matches with `name.contains(m)` (`redact.rs`), so
/// it catches `FOO_KEYBOARD`; here `KEY` is handled separately — by the `JACK_*KEY*` / `SAGE_*KEY*`
/// prefix rule, the `*_KEY` / `*_API_KEY` suffix rule, and the `_KEY_ID` rule below — rather than
/// as a bare segment, which would also catch `FOO_KEYBOARD`.
const SEGMENT_MARKERS: &[&str] = &[
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "APIKEY",
];

/// Whether `name` is a secret-bearing environment variable name (#385).
///
/// Matched shapes:
///
/// - `JACK_*KEY*` and `SAGE_*KEY*` — `JACK_API_KEY`, `JACK_EMBED_API_KEY`, `JACK_JUDGE_API_KEY`,
///   `JACK_UPDATE_SIGNING_KEY`, `SAGE_AGENT_KEY`, `SAGE_HMAC_KEY`;
/// - any name ending in `_API_KEY` or `_KEY` — `DEEPSEEK_API_KEY`, `AWS_SECRET_ACCESS_KEY`,
///   `HUNCH_BACKEND_KEY`;
/// - any name ending in `_KEY_ID` or `_CREDENTIALS` — `AWS_ACCESS_KEY_ID`,
///   `GOOGLE_APPLICATION_CREDENTIALS`. A bare `KEY` segment is NOT matched (`FOO_KEYBOARD` stays),
///   so these two shapes need their own suffixes: the access-key id ends in `_ID`, and the Google
///   credentials name is plural so it is not a `_`-delimited `CREDENTIAL` segment;
/// - any name with a secret MARKER as an `_`-delimited segment — `GH_TOKEN`, `GITLAB_TOKEN`,
///   `AWS_SECRET_ACCESS_KEY`, `JACK_TOKEN_LEDGER`;
/// - the concatenated `PASSWORD`/`PASSWD` suffixes — `PGPASSWORD`, `DB_PASSWORD`;
/// - any `HERDR_*` name that names an auth secret (`HERDR_AUTH_TOKEN`, `HERDR_SECRET`, …).
///
/// Deliberately NOT matched: `PATH`, `HOME`, `TMPDIR`, `TMP`, `SSH_AUTH_SOCK`, `XDG_RUNTIME_DIR`,
/// `JACK_MAX_OUTPUT_TOKENS` (the segment is `TOKENS`, not `TOKEN`), `FOO_KEYBOARD` — a child needs
/// the first group and none of them is a credential, and `FOO_KEYBOARD` is the false positive a
/// bare `KEY` segment match would create.
#[must_use]
pub fn is_secret_bearing(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let named = |allowed: &[&str]| allowed.iter().any(|n| upper == *n);

    // The two names the issue calls out explicitly, kept as literals even though the prefix and
    // suffix rules below already reach them — a reader looking for them should find them.
    if named(&["SAGE_AGENT_KEY", "JACK_UPDATE_SIGNING_KEY"]) {
        return true;
    }
    // `JACK_*KEY*` / `SAGE_*KEY*`: every key this install owns, however it is spelled.
    if (upper.starts_with("JACK_") || upper.starts_with("SAGE_")) && upper.contains("KEY") {
        return true;
    }
    // `*_API_KEY` / `*_KEY`: the provider and credential-key suffixes (`DEEPSEEK_API_KEY`,
    // `AWS_SECRET_ACCESS_KEY`, `HUNCH_BACKEND_KEY`).
    if upper.ends_with("_API_KEY") || upper.ends_with("_KEY") {
        return true;
    }
    // `*_KEY_ID` / `*_CREDENTIALS` — the shapes whose segment is not `KEY` or `CREDENTIAL`:
    // `AWS_ACCESS_KEY_ID` ends in `_ID`, and `GOOGLE_APPLICATION_CREDENTIALS` is plural so it is
    // not an `_`-delimited segment. Neither is reachable from a bare `KEY` segment rule, which
    // would also catch `FOO_KEYBOARD`.
    if upper.ends_with("_KEY_ID") || upper.ends_with("_CREDENTIALS") {
        return true;
    }
    // A marker as its own `_`-delimited segment: `GH_TOKEN`, `MY_SECRET`, `DB_PASSWORD`.
    if upper
        .split('_')
        .any(|segment| SEGMENT_MARKERS.contains(&segment))
    {
        return true;
    }
    // The concatenated suffixes, which have no `_` before them (`PGPASSWORD`, `PGPASSWD`).
    if upper.ends_with("PASSWORD") || upper.ends_with("PASSWD") {
        return true;
    }
    // herdr's auth secret, whatever it is named: the prefix carries the vendor, the name carries
    // the credential word. A herdr name without one of those words — `HERDR_PANE_ID`,
    // `HERDR_BIN_PATH` — is NOT matched here and is KEPT in the child, which is what the tool
    // children want: they need the pane and binary paths and neither is a credential.
    if upper.starts_with("HERDR_")
        && (upper.contains("AUTH")
            || upper.contains("TOKEN")
            || upper.contains("SECRET")
            || upper.contains("KEY")
            || upper.contains("PASSWORD"))
    {
        return true;
    }
    false
}

/// The operator's allow-listed variable names, parsed from the raw value of
/// [`CHILD_ENV_ALLOW`]: comma-separated, trimmed, empties dropped, exact names.
fn allow_list(raw: Option<&str>) -> BTreeSet<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// The child-environment names from `names` that must be removed: every secret-bearing name that
/// the operator has not allow-listed.
///
/// Pure, so the decision can be unit-tested without spawning anything. `allow` holds exact names.
fn stripped_names(
    names: impl IntoIterator<Item = String>,
    allow: &BTreeSet<String>,
) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| is_secret_bearing(name) && !allow.contains(name))
        .collect()
}

/// The inherited variable NAMES a child must NOT see (#385).
///
/// Every secret-bearing name in this process's environment that the operator has not allow-listed
/// through [`CHILD_ENV_ALLOW`]. Read once per spawn, so a session that exports the allow-list sees
/// the exception and one that does not strips everything.
///
/// Returned as names rather than applied here so a spawn site whose `Command` type is not
/// `std::process::Command` — `jack-mcp` spawns through `tokio::process::Command` — can apply the
/// same decision without a second matcher.
#[must_use]
pub fn child_env_scrub_names() -> Vec<String> {
    let allow = allow_list(std::env::var(CHILD_ENV_ALLOW).ok().as_deref());
    let inherited = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    stripped_names(inherited, &allow)
}

/// Remove every secret-bearing variable from `cmd`'s child environment (#385).
///
/// A sibling of `crate::bash::apply_scratch_tmpdir` and the other per-child env helpers: it is
/// applied to a `Command` before `spawn`, at every tool and MCP spawn site, so the tools that
/// start a process cannot disagree about what a child inherits.
///
/// The allow-list is read from [`CHILD_ENV_ALLOW`] inside [`child_env_scrub_names`].
///
/// Only the child is affected. `Command::env_remove` names a variable to drop from the command's
/// own environment block; the parent process keeps its value, so the session continues to work.
pub fn apply_child_env_scrub(cmd: &mut Command) {
    for name in child_env_scrub_names() {
        cmd.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shapes the issue names are all matched — and the ones a child cannot work without are
    /// all left alone. Both halves in one table, because a matcher that strips too much breaks
    /// every child and a test asserting only the misses would let it pass.
    #[test]
    fn the_matcher_names_the_secret_bearing_variables_and_leaves_the_rest() {
        for secret in [
            "JACK_API_KEY",
            "JACK_EMBED_API_KEY",
            "JACK_JUDGE_API_KEY",
            "JACK_RERANK_API_KEY",
            "JACK_UPDATE_SIGNING_KEY",
            "SAGE_AGENT_KEY",
            "SAGE_HMAC_KEY",
            "DEEPSEEK_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GITLAB_TOKEN",
            "GH_TOKEN",
            "PGPASSWORD",
            "DB_PASSWORD",
            "SERVICE_ACCOUNT_CREDENTIAL",
            "HUNCH_BACKEND_KEY",
            "HERDR_AUTH_TOKEN",
            "HERDR_SECRET",
            "HERDR_API_KEY",
        ] {
            assert!(is_secret_bearing(secret), "{secret} must be stripped");
        }
        for keep in [
            "PATH",
            "HOME",
            "TMPDIR",
            "TMP",
            "TERM",
            "SHELL",
            "USER",
            "SSH_AUTH_SOCK",
            "XDG_RUNTIME_DIR",
            // #811: the private display refuses a client with no cookie and the browser is given the
            // cookie path here. It names an auth *file*, not a credential, so it must survive the
            // scrub — the X server enforces the secrecy, not the variable's absence.
            "XAUTHORITY",
            // `TOKENS`, not `TOKEN`: a segment match on the plural would strip a budget setting.
            "JACK_MAX_OUTPUT_TOKENS",
            "JACK_CHILD_ENV_ALLOW",
            // `KEY` is not a bare segment marker: a `_KEYBOARD` suffix must survive, which is why
            // the matcher uses the `*_KEY` / `*_KEY_ID` suffixes instead of a `KEY` segment.
            "FOO_KEYBOARD",
            // herdr names that carry no credential word are kept, not stripped.
            "HERDR_PANE_ID",
            "HERDR_BIN_PATH",
        ] {
            assert!(
                !is_secret_bearing(keep),
                "{keep} must stay in the child's environment"
            );
        }
    }

    /// `JACK_CHILD_ENV_ALLOW=NAME,NAME2` parses to exact names, and an unset or empty list means
    /// "no exceptions".
    #[test]
    fn the_allow_list_parses_comma_separated_names() {
        let allow = allow_list(Some(" JACK_API_KEY , SAGE_AGENT_KEY ,,"));
        assert_eq!(
            allow,
            ["JACK_API_KEY", "SAGE_AGENT_KEY"]
                .into_iter()
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
        );
        assert!(allow_list(None).is_empty());
        assert!(allow_list(Some("   ")).is_empty());
    }

    /// The allow-list lets a NAMED variable through and no other: the exception is exact, not a
    /// widening of the matcher.
    #[test]
    fn the_allow_list_lets_only_the_named_variable_through() {
        let inherited = [
            "JACK_API_KEY",
            "SAGE_AGENT_KEY",
            "JACK_EMBED_API_KEY",
            "PATH",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        let allow = allow_list(Some("JACK_API_KEY"));
        let stripped = stripped_names(inherited, &allow);
        assert_eq!(stripped, ["SAGE_AGENT_KEY", "JACK_EMBED_API_KEY"]);
    }
}
