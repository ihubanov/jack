//! #680: the prefix-cache breakdown reaches the LEDGER and the RESULT FRAME.
//!
//! WHY THIS EXISTS. On the operator's gateway the prefix cache works — the same prompt sent twice
//! reports a large `cached` share the second time. Jack recorded none of it: `cached_tokens` was
//! `null` in all 110,997 ledger records, and `prompt_tokens` never exceeded 127, so a warm turn
//! looked like a 100-token call. The measurement that found this is on #680; this test pins the fix
//! so it cannot silently regress.
//!
//! THE DEFECT, EXACTLY. The default (Messages) adapter reads `usage` from the `message_delta`
//! frame, where `input_tokens` is the UNCACHED REMAINDER and the cache counts sit beside it:
//!
//! ```text
//! message_start -> {"input_tokens": 26850}                                    <- the TOTAL
//! message_delta -> {"input_tokens": 24290, "cache_read_input_tokens": 2560}   <- the SPLIT
//! ```
//!
//! `24290 + 2560 = 26850`. The adapter reported 24290 as the prompt size and hardcoded both cache
//! fields to `None`. The identity holds in every captured provider fixture (6/6) and on the live
//! gateway, which is why the fix sums rather than trusting one frame.
//!
//! WHAT THIS PROVES. A real headless run through the SHIPPED binary, against a scripted provider
//! that replays exactly that split, must record:
//!
//!   * `prompt_tokens == 26850` in the ledger — the TOTAL, not the 24290 remainder;
//!   * `cached_tokens == 2560` in the ledger — the breakdown, not `null`;
//!   * `cache_read_input_tokens == 2560` on the result frame's usage.
//!
//! THE FIXTURE IS INLINED. `ops/publish-exclude.txt` prunes `conformance/` from the exported tree,
//! so a test that READ the fixture from there could not compile in the export (the #725 publish-gate
//! failure). The bytes below are the `message_start`/`message_delta` usage objects of
//! `conformance/fixtures/provider/sse-text-turn.sse`, restated.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// The uncached remainder, as `message_delta` states it.
const REMAINDER: u64 = 24_290;
/// The cached share, as `message_delta` states it.
const CACHED: u64 = 2_560;
/// What `message_start` states, and what the sum must equal.
const TOTAL: u64 = 26_850;

/// One ordinary text turn whose usage carries the cache split — the exact shape the gateway sends
/// on a warm prompt. The `message_start` total and the `message_delta` split are both present, so
/// the decoder is free to use whichever it trusts; the test asserts the one correct answer.
fn cached_text_turn() -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":{TOTAL},\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"ok\"}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":{REMAINDER},\"output_tokens\":3,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":{CACHED}}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// Serve the cached turn for every request on loopback.
fn serve_cached_gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted gateway");
    let addr = listener.local_addr().expect("scripted gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                // Drain the request so the client can finish sending before the reply.
                let raw = read_request_body(&mut sock);
                let text = String::from_utf8_lossy(&raw);
                if text.contains("POST /v1/judge") {
                    let r = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(r.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = cached_text_turn();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

/// Read one whole HTTP request (head + `Content-Length` body) off the socket, so the client is not
/// left mid-write when the reply goes back.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return buf[sep + 4..sep + 4 + need].to_vec();
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A per-test scratch config home, removed on drop (and so on the panic path) — a failing or killed
/// test leaves no directory behind (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-680cache-{}-{label}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    ScratchHome { path: home }
}

/// One headless run against the cached gateway. Returns the run output plus the ledger lines.
fn run_once(label: &str, session: &str) -> (std::process::Output, Vec<String>) {
    let home = scratch_home(label);
    let base_url = serve_cached_gateway();

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "read the rig note",
            "--output-format",
            "stream-json",
            "--session-id",
            session,
            "--permission-mode",
            "bypassPermissions",
            "--max-turns",
            "4",
            "--model",
            "stub-680",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The scripted provider has no judge, so the shipped gate default would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        // The ledger is default-ON; an operator's own `JACK_TOKEN_LEDGER=0` would turn off the very
        // sink this test reads, so it must not leak in and fail the test for the wrong reason.
        .env_remove("JACK_TOKEN_LEDGER")
        .env_remove("JACK_SAGE_URL")
        .env_remove("JACK_EMBED_URL")
        .current_dir(&home.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the scripted session");

    // Never hang the suite on a wedged child.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        match child.try_wait().expect("poll the scripted session") {
            Some(_) => break,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    let out = child.wait_with_output().expect("collect the run output");

    let ledger = home.path.join("ledger").join(format!("{session}.jsonl"));
    let text = std::fs::read_to_string(&ledger).unwrap_or_default();
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    (out, lines)
}

#[cfg(unix)]
#[test]
fn the_ledger_records_the_cached_share_and_the_true_prompt_tokens() {
    let (out, lines) = run_once("ledger", "68000000-6800-4680-8680-680680680680");

    assert!(
        !lines.is_empty(),
        "no ledger was written at all, so nothing can be measured. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    let rows: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("each ledger line is one JSON object"))
        .collect();
    let row = rows.first().expect("at least one ledger row");

    // 1. THE TOTAL. The defect reported the 24290 remainder here.
    assert_eq!(
        row["prompt_tokens"].as_u64(),
        Some(TOTAL),
        "the ledger must record the TOTAL prompt (message_start's {TOTAL}), not the \
         message_delta remainder ({REMAINDER}); row: {row}"
    );
    assert_ne!(
        row["prompt_tokens"].as_u64(),
        Some(REMAINDER),
        "the ledger recorded the uncached remainder as the prompt size — this is exactly the \
         #680 defect: {row}"
    );

    // 2. THE BREAKDOWN. The defect recorded `null` on every record.
    assert_eq!(
        row["cached_tokens"].as_u64(),
        Some(CACHED),
        "the ledger must record the cached share ({CACHED}), not null; row: {row}"
    );

    // 3. THE IDENTITY, on the recorded row: the cache is INSIDE the total, never added to it.
    let cached = row["cached_tokens"].as_u64().unwrap_or(0);
    assert!(
        cached <= row["prompt_tokens"].as_u64().unwrap_or(0),
        "cached_tokens ({cached}) must be a BREAKDOWN of prompt_tokens, never exceed it — an \
         adapter that added them would roughly double a warm turn's cost: {row}"
    );
}

#[cfg(unix)]
#[test]
fn the_result_frame_carries_the_cache_breakdown() {
    let (out, _lines) = run_once("frame", "68000000-6800-4680-8680-680680680681");
    let stdout = String::from_utf8_lossy(&out.stdout);

    // The result frame is the LAST `result` object on the stream.
    let result = stdout
        .lines()
        .rfind(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        })
        .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .unwrap_or_else(|| {
            panic!(
                "no `result` frame on stdout, so the run's usage cannot be read.\nstatus: {:?}\n\
                 stdout: {stdout}\nstderr: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )
        });

    let usage = result
        .get("usage")
        .unwrap_or_else(|| panic!("the result frame must carry `usage`: {result}"));

    assert_eq!(
        usage["cache_read_input_tokens"].as_u64(),
        Some(CACHED),
        "the result frame must carry the cached share ({CACHED}) as a breakdown of \
         input_tokens, not drop it on this path while the ledger keeps it: {result}"
    );
    assert_eq!(
        usage["input_tokens"].as_u64(),
        Some(TOTAL),
        "the result frame's input_tokens must be the TOTAL ({TOTAL}), not the remainder \
         ({REMAINDER}): {result}"
    );
}
