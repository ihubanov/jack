//! #505 — the installer's optional CUDA reranker engine must be: opt-out-able, announced in
//! size BEFORE the download, and digest-verified with a LOUD refusal (never a silent accept).
//!
//! Drives the shipped `install.sh --self-test-rerank-cuda` mode — the same `rerank_cuda_wanted`
//! decision and `fetch_cuda_engine` checksum path the real installer uses. `fetch` and
//! `file_sha256` are stubbed inside that mode, so it needs no network, device, or artifact.
//! It fails if the opt-out is ignored, the size line is missing, or a bad digest is accepted.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn install_cuda_engine_is_opt_out_and_refuses_a_bad_digest() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh");
    assert!(
        Path::new(script).exists(),
        "install.sh not found at {script} — the test would pass vacuously without it"
    );

    let out = Command::new("sh")
        .arg(script)
        .arg("--self-test-rerank-cuda")
        .output()
        .expect("run install.sh --self-test-rerank-cuda");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        out.status.success(),
        "install.sh --self-test-rerank-cuda failed ({}):\n{stdout}{stderr}",
        out.status
    );
    // Every arm is asserted on the output, so a self-test that silently stopped checking one
    // promise cannot leave this green.
    for want in [
        "install-rerank-self-test: OK",
        "JACK_RERANK_CUDA=skip skipped the engine",
        "JACK_RERANK_CUDA=<unset> kept the engine enabled",
        "a checksum mismatch refused the engine",
        "the refusal is named, not silent",
        "the size is printed before the fetch",
    ] {
        assert!(
            stdout.contains(want),
            "missing self-test line {want:?} — one arm did not run:\n{stdout}{stderr}"
        );
    }
}
