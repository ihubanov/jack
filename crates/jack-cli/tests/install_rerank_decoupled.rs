//! #505 — the local reranker install is INDEPENDENT of the local embedder install.
//!
//! Observed: a fresh-prefix / fresh-HOME run with the laptop config `JACK_EMBED_LOCAL=skip`
//! (fleet host embeddings, local reranker) installed NO reranker at all — no GGUF, no engines, no
//! CUDA fetch. The reranker block was nested inside the embedder branch, so it only ran after
//! the embedder GGUF verified. Anyone on a remote embedder therefore got no GPU reranker.
//!
//! This test drives the shipped `install.sh --self-test-install-matrix` mode. Only the network
//! and device boundary is stubbed there (`fetch_engine`, `fetch_pinned_gguf`,
//! `fetch_cuda_engine`, `cuda_device_present`); the real record shapes, messages and control
//! flow run unchanged. It fails if:
//!   * embedder skipped + reranker on writes no `rerank-engine.json`/GGUF (the regression),
//!   * the embedder record is written when the embedder was skipped,
//!   * the reranker installs when it is disabled,
//!   * `JACK_RERANK_CUDA=skip` still writes a CUDA entry (or prints its size as if paid),
//!   * the laptop config no longer enables the reranker, or a bare offline install starts
//!     pulling multi-GB artifacts.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn the_reranker_installs_without_the_local_embedder() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh");
    assert!(
        Path::new(script).exists(),
        "install.sh not found at {script} — the test would pass vacuously without it"
    );

    let out = Command::new("sh")
        .arg(script)
        .arg("--self-test-install-matrix")
        .output()
        .expect("run install.sh --self-test-install-matrix");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        out.status.success(),
        "install.sh --self-test-install-matrix failed ({}):\n{stdout}{stderr}",
        out.status
    );
    // Every arm is asserted on the output, so a self-test that silently stopped checking one
    // arm cannot leave this green.
    for want in [
        "install-matrix-self-test: OK",
        "embedder local + reranker on installs the embed record",
        "embedder local + reranker on installs the rerank record",
        "reranker on puts the CUDA engine first",
        "embedder skipped + reranker on installs NO embed record",
        "embedder skipped + reranker on installs the rerank record",
        "embedder skipped + reranker on installs the rerank GGUF",
        "embedder skipped + reranker on installs a shared engine",
        "the skipped-embedder arm says the reranker installed",
        "embedder local + reranker off installs the embed record",
        "embedder local + reranker off installs NO rerank record",
        "CUDA opt-out writes no CUDA engine entry",
        "CUDA opt-out keeps the Vulkan engine",
        "CUDA opt-out prints no CUDA size",
        "JACK_EMBED_LOCAL=skip (the laptop case) enables the reranker",
        "a bare offline install skips the reranker",
        "an offline --from source enables the reranker",
        "JACK_RERANK=skip overrides a network install",
        "JACK_RERANK=fetch enables an offline install",
    ] {
        assert!(
            stdout.contains(want),
            "missing self-test line {want:?} — one arm did not run:\n{stdout}{stderr}"
        );
    }
}
