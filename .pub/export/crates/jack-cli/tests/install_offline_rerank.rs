//! #510 — an offline `--from` install must not skip Jack's #505 GPU reranker silently.
//!
//! Observed on the published v0.2.0: `--from <tarball>` set no `NETWORK_INSTALL`, so
//! `rerank_wanted()` returned false, the installer printed `skipping the local reranker`, and
//! recall silently used SAGE's managed sidecar on the host's shared 127.0.0.1:8082 — the exact
//! shared-sidecar hazard #505 documents.
//!
//! This test drives the shipped `install.sh --self-test-offline-rerank` mode. The REAL control
//! flow runs (`install_local_tiers` + `fetch` under OFFLINE_TIERS=1); only the pins are pointed
//! at tiny stand-in assets whose actual digests are used, so the same size/sha256 verification
//! the ONLINE path runs decides. It fails if:
//!   * a source carrying the engines + GGUF does not install `rerank-engine.json`/engines/GGUF,
//!   * a source with no CUDA engine claims one in the record,
//!   * an absent asset is silent (the 8082 fall-through must be NAMED),
//!   * a mismatched offline GGUF is accepted,
//!   * the offline tier reaches for the network.
//!
//! UNMEASURED here: a real multi-GB asset transfer and a real `--from <tarball>` end-to-end run
//! on an operator host. The tier installer and the mode gate are what CI measures; the operator's
//! rerun is the witness for the full path.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn the_offline_source_installs_the_reranker() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh");
    assert!(
        Path::new(script).exists(),
        "install.sh not found at {script} — the test would pass vacuously without it"
    );

    let out = Command::new("sh")
        .arg(script)
        .arg("--self-test-offline-rerank")
        .output()
        .expect("run install.sh --self-test-offline-rerank");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        out.status.success(),
        "install.sh --self-test-offline-rerank failed ({}):\n{stdout}{stderr}",
        out.status
    );
    // Every arm is asserted on the output, so a self-test that silently stopped checking one
    // arm cannot leave this green.
    for want in [
        "install-offline-self-test: OK",
        "source with engines + GGUF installs the record",
        "source with engines + GGUF installs the GGUF",
        "the Vulkan engine is installed from the source",
        "the CPU engine is installed from the source",
        "the record keeps the Vulkan engine",
        "the record keeps the CPU engine",
        "the record does NOT claim CUDA when the source carries none",
        "the reranker reports cuda=no",
        "the GGUF is named as coming from the offline source",
        "a missing CUDA engine leaves the placement to decide",
        "the missing CUDA engine keeps the Vulkan/CPU record",
        "the offline arm never downloads",
        "the CUDA engine is installed from the source",
        "the CUDA engine is written first",
        "the reranker reports cuda=yes",
        "a copied prefix layout installs the record",
        "a copied prefix layout installs the Vulkan engine",
        "a copied prefix layout is named as the source",
        "engines without the GGUF write NO record",
        "the missing GGUF is named",
        "the no-record consequence is named",
        "the shared SAGE sidecar is named",
        "the GGUF without engines writes NO record",
        "the missing engine archive is named",
        "the no-engine arm names the shared SAGE sidecar",
        "an empty source writes NO record",
        "an empty source says it will not fetch",
        "an empty source names the shared SAGE sidecar",
        "a mismatched offline GGUF writes NO record",
        "the mismatch is named",
        "an offline --from source enables the reranker",
    ] {
        assert!(
            stdout.contains(want),
            "missing self-test line {want:?} — one arm did not run:\n{stdout}{stderr}"
        );
    }
}
