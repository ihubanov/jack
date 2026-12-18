//! #385: the two mirrored env-name matchers must agree on every name.
//!
//! `crates/jack-hooks/src/child_env.rs` carries a copy of `is_secret_bearing` that says it is
//! "kept identical to" `crates/jack-tools/src/child_env.rs`. Nothing pinned the two copies to each
//! other: either could drift and every existing test would still pass, because each crate's own
//! unit table only checks that crate's copy against itself.
//!
//! This is the pin. `jack-tools` already dev-depends on `jack-hooks`, so both matchers are visible
//! in one test crate here. One name list goes through BOTH, and the expected classification of each
//! name is asserted as well — so "the two agree" cannot be satisfied vacuously by two matchers that
//! both return `false` on everything (or `true` on everything).
//!
//! Run: `cargo test -p jack-tools --test child_env_matcher_parity`

/// `(name, is_secret_bearing)` — the classification is derived from the two `is_secret_bearing`
/// doc comments (the matched shapes, and the "deliberately NOT matched" list), not from one copy's
/// behaviour.
const NAMES: [(&str, bool); 27] = [
    // `JACK_*KEY*` / `SAGE_*KEY*` prefix rule, plus the two literal names.
    ("JACK_API_KEY", true),
    ("JACK_EMBED_API_KEY", true),
    ("JACK_UPDATE_SIGNING_KEY", true),
    ("SAGE_AGENT_KEY", true),
    ("SAGE_HMAC_KEY", true),
    // The `*_KEY` / `*_API_KEY` suffix rule.
    ("DEEPSEEK_API_KEY", true),
    ("AWS_SECRET_ACCESS_KEY", true),
    // The `_KEY_ID` / `_CREDENTIALS` suffixes: no `_KEY` suffix and no `_`-delimited `CREDENTIAL`.
    ("AWS_ACCESS_KEY_ID", true),
    ("GOOGLE_APPLICATION_CREDENTIALS", true),
    // A secret marker as its own `_`-delimited segment.
    ("GH_TOKEN", true),
    ("GITLAB_TOKEN", true),
    ("JACK_TOKEN_LEDGER", true),
    ("SERVICE_ACCOUNT_CREDENTIAL", true),
    // The concatenated `PASSWORD` / `PASSWD` suffixes.
    ("PGPASSWORD", true),
    ("DB_PASSWORD", true),
    // The `HERDR_*` auth-secret rule, and the herdr names it deliberately leaves alone.
    ("HERDR_AUTH_TOKEN", true),
    ("HERDR_SECRET", true),
    ("HERDR_PANE_ID", false),
    ("HERDR_BIN_PATH", false),
    // Documented NON-matches: a child needs these, and none is a credential.
    ("PATH", false),
    ("HOME", false),
    ("TMPDIR", false),
    ("TMP", false),
    ("SSH_AUTH_SOCK", false),
    ("XDG_RUNTIME_DIR", false),
    // Documented NON-matches: the segment is `TOKENS`, not `TOKEN`, and `KEY` is not a bare
    // segment marker, so a `_KEYBOARD` suffix must survive.
    ("JACK_MAX_OUTPUT_TOKENS", false),
    ("FOO_KEYBOARD", false),
];

/// The two copies of the matcher answer identically on every name in [`NAMES`].
#[test]
fn the_hooks_and_tools_matchers_agree_on_every_name() {
    let mut disagreements = Vec::new();
    for (name, _) in NAMES {
        let hooks = jack_hooks::child_env::is_secret_bearing(name);
        let tools = jack_tools::child_env::is_secret_bearing(name);
        if hooks != tools {
            disagreements.push(format!(
                "{name}: jack-hooks -> {hooks}, jack-tools -> {tools}"
            ));
        }
    }
    assert!(
        disagreements.is_empty(),
        "the mirrored matchers disagree (crates/jack-hooks/src/child_env.rs vs \
         crates/jack-tools/src/child_env.rs):\n{}",
        disagreements.join("\n")
    );
}

/// The agreement claim above is not vacuous: every name in [`NAMES`] is classified as the doc
/// comments say, so two matchers that both returned `false` (or both `true`) everywhere would fail
/// here.
#[test]
fn every_name_is_classified_as_the_doc_comments_say() {
    for (name, expected) in NAMES {
        assert_eq!(
            jack_tools::child_env::is_secret_bearing(name),
            expected,
            "jack-tools misclassifies {name}"
        );
        assert_eq!(
            jack_hooks::child_env::is_secret_bearing(name),
            expected,
            "jack-hooks misclassifies {name}"
        );
    }
}
