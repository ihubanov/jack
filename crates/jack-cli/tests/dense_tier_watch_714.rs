//! #714 — the dense tier's own counters reachable from a real run, and absent when the switch is
//! off.
//!
//! The defect the split exists for: `StoreRecall::dense_summary()` had no caller, so an armed
//! `JACK_TRANSCRIPT_DENSE` tier could run a whole session inert and nothing said so. The vitals
//! in-session watch now carries the tier's counters (`dense_tier_engaged` in `vitals.rs`), and this
//! file pins the half of that contract a unit test cannot: the `jack-transcript-dense:` line really
//! is what a live run produces, with every field name the watch parses.
//!
//! Why a spawned binary and not a unit test: the counters live in a process-local handle, so the
//! only honest way to see them is to run the shipped binary. The assertions are on the STABLE PREFIX
//! and the FIELD NAMES, never on live numbers — the numbers move with the embedder, the retry timing
//! and the scripted turn, so pinning them would pin noise.
//!
//! Both arms matter and each is its own test:
//!
//! 1. **Switch on** — the line exists, carries the prefix and all seven counters. This is the arm
//!    that would have failed before the issue: nothing anywhere wrote this line.
//! 2. **Switch off** — the line is ABSENT. The contract is that a switched-off tier is told by the
//!    line's absence, so a run that emitted a row of zeroes would be claiming a tier nobody armed.
//!
//! The turn is driven through `--debug-file`, the operator's own switch for capturing this class of
//! line, rather than by scraping stderr: `jack_provider::debug::log` is the channel the row uses.
//!
//! `live-transport` is required, because without it `-p` has no provider at all and compiles the
//! whole file out — a vacuous green that would pass against a file it never built.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

/// The stable prefix the watch and the session-exit line share.
const PREFIX: &str = "jack-transcript-dense:";

/// Every counter field the line must carry, and that `dense_line()` in `vitals.rs` spells. Listed
/// here rather than imported so a rename on either side is a test failure, which is the point.
const FIELDS: [&str; 8] = [
    "looks=",
    "hits=",
    "refreshes=",
    "failures=",
    "backfills=",
    "hybrid_recalls=",
    "bm25_fallbacks=",
    "embeds=",
];

/// A fresh scratch dir per run, so the two arms can see neither each other's home nor debug file.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-714-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A one-shot SSE provider that answers a plain text turn and ends it.
///
/// One round only: the test is about the EXIT line, so the run has to reach the session end and
/// nothing else needs to happen. A scripted tool round would only slow it down.
fn text_provider() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the scripted provider");
    let addr = listener.local_addr().expect("provider addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 65536];
            let _ = sock.read(&mut buf);
            // A plain literal: nothing in the body is interpolated, and single braces are what the
            // JSON needs once `format!` stops collapsing `{{`.
            let sse = "event: message_start\n\
                 data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n\
                 event: content_block_start\n\
                 data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\"index\":0}\n\n\
                 event: content_block_delta\n\
                 data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"},\"index\":0}\n\n\
                 event: content_block_stop\n\
                 data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                 event: message_delta\n\
                 data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n\n\
                 event: message_stop\n\
                 data: {\"type\":\"message_stop\"}\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// Run one `-p` turn and return the debug file it wrote.
///
/// `dense` decides the switch: `true` sets `JACK_TRANSCRIPT_DENSE` and an embedder, `false` removes
/// both. The embedder is a **dead loopback port** on purpose — `TranscriptDense::from_env` builds a
/// tier from the CONFIG alone and never probes reachability, so a dead port still arms the tier and
/// the line still appears, with refresh failures the test deliberately does not assert on.
fn run_once(name: &str, dense: bool) -> String {
    let home = scratch(name);
    let base_url = text_provider();
    let debug_path = home.join("debug.txt");

    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "-p",
            "hello",
            "--model",
            "stub-714",
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The scripted provider has no judge, so the shipped gate default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        // No SAGE node: this is the in-memory store, not what a node remembered.
        .env_remove("JACK_SAGE_URL");

    if dense {
        command
            .env("JACK_TRANSCRIPT_DENSE", "1")
            .env("JACK_EMBED_URL", "http://127.0.0.1:1/v1/embeddings")
            .env("JACK_EMBED_MODEL", "stub-embed-714")
            .env_remove("JACK_EMBED_API_KEY");
    } else {
        command
            // An explicit 0, not `env_remove`: #76 promoted the tier to default-ON, so an absent
            // switch is now the ARMED lane and the disarmed arm would report counters it never
            // armed the tier for.
            .env("JACK_TRANSCRIPT_DENSE", "0")
            .env_remove("JACK_EMBED_URL")
            .env_remove("JACK_EMBED_MODEL")
            .env_remove("JACK_EMBED_API_KEY");
    }

    let out = command.current_dir(&home).output().expect("run jack -p");
    assert!(
        out.status.success(),
        "the turn must complete so the session-end line is reached; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let body = std::fs::read_to_string(&debug_path).expect("the debug file was written");
    let _ = std::fs::remove_dir_all(&home);
    body
}

/// The `jack-transcript-dense:` lines in a debug log, with the `[DEBUG]` decoration left alone.
fn dense_lines(body: &str) -> Vec<&str> {
    body.lines().filter(|line| line.contains(PREFIX)).collect()
}

/// With the switch on, the run reports the counters — prefix and every field, exactly once.
#[test]
fn an_armed_tier_reports_its_counters_once() {
    let body = run_once("on", true);

    let lines = dense_lines(&body);
    assert!(
        !lines.is_empty(),
        "no `{PREFIX}` line was written with JACK_TRANSCRIPT_DENSE=1, so an armed tier is still \
         silent. The debug log was:\n{body}"
    );
    // Once per session: the exit site can be reached twice, so a repeated line is the bug the
    // `DenseExitLine` guard exists to prevent and this asserts.
    assert_eq!(
        lines.len(),
        1,
        "the dense line must be emitted once per session, got {}:\n{body}",
        lines.len()
    );

    let line = lines[0];
    for field in FIELDS {
        assert!(
            line.contains(field),
            "`{field}` is missing from the line, so the vitals watch parses a shape the run does \
             not carry: {line}"
        );
    }
    // The counters themselves are left unpinned (they move with the embedder and the retry
    // timing); the count is what the watch keys on, so only its presence is required.
    assert!(
        line.contains("hybrid_recalls="),
        "the distinguishing read-half counter is absent: {line}"
    );
}

/// With the switch off, no dense line at all — a switched-off tier is told by the absence.
#[test]
fn a_disarmed_tier_writes_no_line() {
    let body = run_once("off", false);

    let lines = dense_lines(&body);
    assert!(
        lines.is_empty(),
        "JACK_TRANSCRIPT_DENSE was removed, yet a `{PREFIX}` line was written — a row of zeroes \
         there would claim a tier nobody armed: {lines:?}\nfull log:\n{body}"
    );
}
