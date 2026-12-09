//! #386 — the installer must REWRITE (or refuse) a stale `embed-engine.json` on reinstall.
//!
//! Observed: reinstalling over a prefix whose record was written by an older installer (paths
//! starting `../../lib/...`) printed "already present — skipping" and left the record untouched.
//! The runtime resolves record paths relative to the prefix, so both local embedder tiers failed
//! and Jack silently fell to the remote embedder.
//!
//! This test drives the shipped `install.sh --self-test-embed-record` mode — the SAME code path
//! the real installer uses for the validity check and the always-write — so the fix is graded in
//! CI without a bundle, a network, or a node. It fails if the validator accepts the stale shape,
//! fails to reject an absolute/escaping path, or fails to replace the stale record on rewrite.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn install_rewrites_a_stale_embed_record() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh");
    assert!(
        Path::new(script).exists(),
        "install.sh not found at {script} — the test would pass vacuously without it"
    );

    let out = Command::new("sh")
        .arg(script)
        .arg("--self-test-embed-record")
        .output()
        .expect("run install.sh --self-test-embed-record");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        out.status.success(),
        "install.sh --self-test-embed-record failed ({}):\n{stdout}{stderr}",
        out.status
    );
    // Every arm is asserted on the output, so a self-test that silently stopped checking one
    // shape cannot leave this green: the stale shape MUST be rejected and the rewrite MUST land.
    for want in [
        "install-self-test: OK",
        "the reranker record with a CUDA engine first (ok)",
        "the observed ../../ stale record (bad)",
        "an absolute path (bad)",
        "a path that does not exist (bad)",
        "an empty record (bad)",
        "reinstall replaced the stale record",
    ] {
        assert!(
            stdout.contains(want),
            "missing self-test line {want:?} — one arm did not run:\n{stdout}{stderr}"
        );
    }
}
