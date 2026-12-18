//! #385: keep secret-bearing variables out of hook children.
//!
//! [`run_one_with_timeout`](crate::run_one_with_timeout) spawns a hook command as a child of the
//! session, and `HookOutcome::Ok { stdout }` is fed back to the model as `additionalContext` — so
//! a hook that runs `env` prints `JACK_API_KEY` / `SAGE_AGENT_KEY` straight into context. That is
//! the same leak class as a `Bash` child, and it is closed the same way: strip by variable NAME,
//! inherit the rest.
//!
//! ## Why this is a mirror, not an import
//!
//! The one definition lives in `crates/jack-tools/src/child_env.rs`. `jack-hooks` is a deliberate
//! dep-light leaf (serde/serde_json, and `libc` on unix): `jack-core`, `jack-cli` and `jack-sage`
//! all depend on it. `jack-tools` is a heavy crate (tokio dev-dep, jack-provider, glob, grep …) and
//! depends on `jack-hooks` in `[dev-dependencies]` only, so a `jack-hooks -> jack-tools` edge would
//! be both wrong and cyclic. The matcher is therefore mirrored here, **kept identical to**
//! `crates/jack-tools/src/child_env.rs`; the shared pure core both crates can reach is a
//! dep-light leaf (`jack-config`), which is where this belongs if a third consumer ever appears.
//!
//! ## Shared vocabulary
//!
//! The segment markers below overlap with the ones `crates/jack-core/src/redact.rs` uses to
//! recognise a secret-bearing environment variable in tool output (`ENV_SECRET_MARKERS`), so a
//! variable scrubbed here is generally one the redactor would otherwise have to mask there. The
//! two vocabularies are NOT identical: `ENV_SECRET_MARKERS` matches `KEY` with `name.contains`,
//! while this matcher reaches key-shaped names through its prefix, suffix and `_KEY_ID` rules
//! instead (see [`SEGMENT_MARKERS`]).

use std::collections::BTreeSet;
use std::process::Command;

/// The operator's allow-list: a comma-separated list of variable NAMES a child keeps.
///
/// Read from the Jack process's own environment at spawn time. Unset (or empty) means no
/// exceptions — every secret-bearing name is stripped.
///
/// Mirrors `CHILD_ENV_ALLOW` in `crates/jack-tools/src/child_env.rs`.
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

/// The inherited variable NAMES a hook child must NOT see (#385).
///
/// Every secret-bearing name in this process's environment that the operator has not allow-listed
/// through [`CHILD_ENV_ALLOW`]. Read once per spawn, so a session that exports the allow-list sees
/// the exception and one that does not strips everything.
#[must_use]
pub fn child_env_scrub_names() -> Vec<String> {
    let raw = std::env::var(CHILD_ENV_ALLOW).ok();
    let allow = allow_list(raw.as_deref());
    std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| is_secret_bearing(name) && !allow.contains(name))
        .collect()
}

/// Remove every secret-bearing variable from `cmd`'s child environment (#385).
///
/// Applied to the hook `Command` before `spawn` so a hook that dumps its environment cannot read
/// a session credential into its stdout — which becomes model-visible `additionalContext`.
///
/// Only the child is affected: `Command::env_remove` records an exec-time removal for that child
/// and never touches the parent's own environment.
pub fn apply_child_env_scrub(cmd: &mut Command) {
    for name in child_env_scrub_names() {
        cmd.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shapes the issue names are all matched — and the ones a child cannot work without are
    /// all left alone. Kept identical to `crates/jack-tools/src/child_env.rs`: a mirror that
    /// drifted from the definition would strip a different set here than every other child.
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
}
