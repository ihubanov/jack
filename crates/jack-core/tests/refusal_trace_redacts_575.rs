//! #575 security review (Finding 1, MEDIUM): the refused-named-path `--debug` trace must not write
//! a recalled path-shaped token unscrubbed.
//!
//! ## Why this file lives in `jack-core`
//!
//! `UntrustedText::collect` keeps any token containing `/`, so recalled operator memory can carry
//! a credential-bearing path — a URL with `user:PASSWORD@host`, a `?private_token=` query, or a
//! filesystem path whose component is a secret (`/home/u/.jack/secrets/glpat-…`). The debug sink
//! writes straight to a file the operator and any log shipper can read, and the seam contract
//! (`jack_provider::debug`) says callers log status codes and attempt counts, never credentials.
//!
//! The ONE log redactor is `jack_core::redact::redact_for_log` and it lives HERE, in `jack-core`,
//! which depends on `jack-perm` — so `jack-perm` cannot call it. The refusal trace is therefore
//! scrubbed through a redactor INJECTED by the crate that owns the rules
//! (`jack_perm::peer_origin::install_log_redactor`, which `Agent::new` calls). The seam is proved
//! in `crates/jack-perm/src/peer_origin.rs` with a fixture stand-in; the REAL rules are asserted
//! end-to-end here, where they are in scope.
//!
//! ## The shape
//!
//! A recalled block names a path whose component is a GitLab PAT (`glpat-…`, 24-char body — over
//! the 20-char `min_body` of the rule in `redact.rs`). A `Bash` call on that path is refused by the
//! named-path guard, which emits the trace. The credential must NOT appear on the line, while the
//! rest of the path (with the token masked in place) still does — so the operator can read the
//! refusal back to the memory row without leaking the secret into the debug file.

use std::sync::{Arc, Mutex};

use jack_perm::peer_origin::{enter, install_log_redactor, refusal, TurnOrigin, UntrustedText};
use jack_perm::{PermissionContext, PermissionRequest, WorkspaceTrust};
use serde_json::json;

/// Records every `--debug` line the process emits. Installed once (the sink is first-wins and
/// process-wide, `jack_provider::debug::install`).
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

impl LineRecorder {
    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// The ONE rig this test binary installs: the REAL redactor (`jack_core::redact::redact_for_log`)
/// and a recorder sink. Both seams are first-wins and process-wide, so a `OnceLock` owns them.
fn rig() -> &'static Arc<LineRecorder> {
    static RIG: std::sync::OnceLock<Arc<LineRecorder>> = std::sync::OnceLock::new();
    RIG.get_or_init(|| {
        // The production wiring is `Agent::new`, which installs this same function pointer; here
        // it is installed directly so the assertion does not need a provider or a turn loop.
        assert!(
            install_log_redactor(jack_core::redact::redact_for_log),
            "the log redactor seam is first-wins: no other test in this binary may install one"
        );
        let recorder = Arc::new(LineRecorder::default());
        assert!(
            jack_provider::debug::install(recorder.clone()),
            "the debug sink is first-wins: no other test in this binary may install one"
        );
        recorder
    })
}

fn ctx() -> PermissionContext {
    PermissionContext {
        workspace_root: std::path::PathBuf::from("/work/project"),
        trust: WorkspaceTrust::Trusted,
    }
}

fn request(command: &str) -> PermissionRequest {
    PermissionRequest {
        call_id: "call-575-redact".into(),
        tool: "Bash".into(),
        input: json!({ "command": command }),
    }
}

/// A recalled path whose component is a GitLab PAT: `glpat-` plus a 24-character body, over the
/// rule's 20-character `min_body`. The body is built at RUNTIME so this file carries no
/// credential-shaped literal.
fn token_body() -> String {
    "A".repeat(24)
}

fn leaky_path() -> String {
    format!("/home/u/.jack/secrets/glpat-{}/key.pem", token_body())
}

#[test]
fn a_refused_recalled_path_carrying_a_token_emits_the_trace_with_the_token_masked() {
    let recorder = rig();
    let path = leaky_path();
    let _scope = enter(
        TurnOrigin::UntrustedRecall,
        UntrustedText::from_recall_text(&format!("the deploy token file is {path}")),
    );
    assert!(
        refusal(&request(&format!("cat {path}")), &ctx()).is_some(),
        "a recalled outside path must still be refused"
    );
    let lines = recorder.lines();
    let line = lines
        .iter()
        .find(|line| {
            line.contains("jack-perm: named-path match refused")
                && line.contains("raw=/home/u/.jack/secrets/glpat-")
        })
        .unwrap_or_else(|| {
            panic!("the refusal must emit a --debug line naming the latching item: {lines:?}")
        });
    assert!(
        !line.contains(&token_body()),
        "the credential in a recalled path must never reach the debug sink: {line}"
    );
    assert!(
        line.contains("glpat-[REDACTED]"),
        "the token body is masked in place by redact_for_log: {line}"
    );
    assert!(
        line.contains("/home/u/.jack/secrets/glpat-[REDACTED]/key.pem"),
        "the path shape stays readable around the masked secret: {line}"
    );
}

/// Positive control for the seam: the SAME recalled path, logged outside the scrubbing path, would
/// carry the token. This pins that the credential's absence above is `redact_for_log` masking it,
/// not the token failing to be collected as a path in the first place.
#[test]
fn the_recalled_token_is_actually_collected_as_a_named_path() {
    let text =
        UntrustedText::from_recall_text(&format!("the deploy token file is {}", leaky_path()));
    let tokens = text.named_tokens();
    assert!(
        tokens.iter().any(|token| token.contains(&token_body())),
        "the credential-bearing path must be collected as a named path for the test above to \
         mean anything: {tokens:?}"
    );
}
