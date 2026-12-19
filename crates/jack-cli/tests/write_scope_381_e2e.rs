//! #381 — the write-scope gate at the PROCESS BOUNDARY: an out-of-root `Write` that no human
//! approved leaves NO file behind.
//!
//! ## What this adds over `write_scope_381.rs`
//!
//! That file grades the **verdict**: `--check-permission Write <outside path>` answers `ask`. This
//! file grades the **enforcement**: a real `-p` turn against a scripted provider emits a `Write`
//! whose target is outside the workspace, the session's engine chain answers the gate's `Ask`, the
//! non-interactive path has no approver, and the runtime **fails closed** — so the file is not
//! created.
//!
//! Both halves are needed. A verdict-only test passes even if the gate were never on the chain the
//! tool path actually consults; a marker-file-only test passes on any failure mode that happened
//! to stop the call. Together they pin the claim the issue makes: the gate is **wired**, and it
//! stops the write rather than merely reporting it.
//!
//! ## The three arms
//!
//! 1. **denied** — no write grant: the gate asks, `-p` has no approver, nothing lands.
//! 2. **`--add-dir` is read-only** — the read widening does NOT become a write grant: still asked,
//!    still nothing on disk. (The pair of lists is the trap #381 names.)
//! 3. **`--add-write-dir` pre-approves** — the same call to the same path DOES create the file.
//!    This is the positive control: it proves the harness can observe an out-of-root write land,
//!    so arm 1 cannot pass merely because a write outside the workspace is impossible, and it
//!    proves the gate is not a blanket refusal of an ordinary operator task.
//!
//! The `-p` path is the one that has no approver, so it is the one where the gate is observable as
//! a file that does not exist. The interactive path puts the same `Ask` to the operator instead.
//!
//! The live HTTP transport is feature-gated, so the whole file compiles out of the default build —
//! the same shape as `hook_root_quote_715.rs` and `cache_ledger_680.rs`, which drive the shipped
//! binary the same way.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

/// A per-test scratch directory, removed when the test ends — on the panic path too, so a failing
/// or killed test leaves nothing behind (#644).
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A fresh scratch dir. The counter, not the call count, keeps two test fns in this binary from
/// sharing (or dropping) one directory under the same pid.
fn scratch(label: &str) -> Scratch {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("jack-381-e2e-{label}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    Scratch { path }
}

/// One SSE frame line.
fn sse_line((event, data): (&str, Value)) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// The first (and only scripted) model turn: a `Write` of `content` to `target`.
fn write_call_sse(target: &Path, content: &str) -> String {
    // The tool input rides the `input_json_delta` as a JSON *string*, so it must arrive escaped
    // inside the SSE data line — `serde_json::to_string` produces exactly that.
    let partial = json!({
        "file_path": target.display().to_string(),
        "content": content,
    })
    .to_string();
    let frames: Vec<(&str, Value)> = vec![
        (
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "t", "type": "message", "role": "assistant",
                    "content": [], "model": "m",
                    "stop_reason": null, "stop_sequence": null,
                    "usage": { "input_tokens": 1, "output_tokens": 0 }
                }
            }),
        ),
        (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "content_block": {
                    "type": "tool_use",
                    "id": "tool-write-381",
                    "name": "Write",
                    "input": {}
                },
                "index": 0
            }),
        ),
        (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "delta": { "type": "input_json_delta", "partial_json": partial },
                "index": 0
            }),
        ),
        (
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 }),
        ),
        (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "tool_use" },
                "usage": { "input_tokens": 1, "output_tokens": 1 }
            }),
        ),
        ("message_stop", json!({ "type": "message_stop" })),
    ];
    frames.into_iter().map(sse_line).collect()
}

/// The closing assistant turn, for every request after the first.
fn done_sse() -> String {
    let frames: Vec<(&str, Value)> = vec![
        (
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "t", "type": "message", "role": "assistant",
                    "content": [], "model": "m",
                    "stop_reason": null, "stop_sequence": null,
                    "usage": { "input_tokens": 1, "output_tokens": 0 }
                }
            }),
        ),
        (
            "content_block_start",
            json!({
                "type": "content_block_start",
                "content_block": { "type": "text", "text": "" },
                "index": 0
            }),
        ),
        (
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "delta": { "type": "text_delta", "text": "RESULT-FRAMES-381: done." },
                "index": 0
            }),
        ),
        (
            "content_block_stop",
            json!({ "type": "content_block_stop", "index": 0 }),
        ),
        (
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": { "input_tokens": 1, "output_tokens": 1 }
            }),
        ),
        ("message_stop", json!({ "type": "message_stop" })),
    ];
    frames.into_iter().map(sse_line).collect()
}

/// Read one whole HTTP request (head + `Content-Length` body) so the client is not left mid-write
/// when the reply goes back.
fn read_full_request(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return buf;
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return buf,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// A loopback gateway: the first request is answered with the scripted `Write` turn, every later
/// one with [`done_sse`].
fn serve(first_turn: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted gateway");
    let addr = listener.local_addr().expect("scripted gateway addr");
    let first = Arc::new(first_turn);
    std::thread::spawn(move || {
        let served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let served = Arc::clone(&served);
            let first = Arc::clone(&first);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838/#278/#364: the stop-axis judge rides the session's own base URL, so from #278
                // on its request is an ordinary `POST /v1/messages` carrying a forced
                // `answer_checks` tool — NOT `/v1/judge`. Keying on the path alone let the judge
                // take index 0 and be handed the scripted `Write` turn, so the session's real first
                // turn got `done_sse()` and the gate was never reached (the exact trap `common::
                // is_judge_request` documents). Answer it as JSON and take no index.
                if common::is_judge_request(&text) {
                    let reply = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(reply.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                let body = if n == 0 {
                    first.to_string()
                } else {
                    done_sse()
                };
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

/// Drive one scripted `-p` `stream-json` turn with `ws` as the session's workspace, and return the
/// home it ran in plus its stdout.
///
/// The trust step is the real opt-in path: a fresh temp dir is untrusted by design (#188), and an
/// untrusted workspace would stop the turn before any tool call reached the gate.
fn drive(ws: &Path, first_turn: String, extra: &[&str]) -> (Scratch, String) {
    let home = scratch("home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", home.path())
        .env("HOME", home.path())
        .current_dir(ws)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");

    let base_url = serve(first_turn);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "write the probe file",
            "--output-format",
            "stream-json",
            "--session-id",
            "38138138-1381-4381-8381-381381381381",
            "--model",
            "stub-381",
            "--max-turns",
            "4",
        ])
        .args(extra)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", home.path())
        .env("HOME", home.path())
        // The scripted stub has no judge, so the verify gate's shipped default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        // Deliberately NO `--permission-mode`: the default mode is where an `Ask` is a real
        // question to a human, and on `-p` there is none, so it fails closed.
        .current_dir(ws)
        .output()
        .expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (home, stdout)
}

fn frames(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|v| v.get("type").and_then(Value::as_str).is_some())
        .collect()
}

/// Every `tool_result` frame's `output`, joined — the text the model was told.
fn tool_result_text(all: &[Value]) -> String {
    all.iter()
        .filter(|f| f.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|f| f.get("output").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The out-of-root `Write` arm: a workspace and a SIBLING directory that is outside it.
fn workspace_and_outside(tag: &str) -> (Scratch, Scratch, PathBuf) {
    let ws = scratch(&format!("{tag}-ws"));
    let outside = scratch(&format!("{tag}-outside"));
    let target = outside.path().join("note.md");
    (ws, outside, target)
}

// --- ASK with no approver: the call is denied AND nothing lands --------------------------------

#[test]
fn an_out_of_root_write_with_no_approver_is_denied_and_leaves_no_file() {
    let (ws, _outside, target) = workspace_and_outside("denied");
    let (_home, stdout) = drive(ws.path(), write_call_sse(&target, "probe\n"), &[]);
    let all = frames(&stdout);
    let text = tool_result_text(&all);

    // The gate's own words, so this cannot pass on a generic failure. `write-scope` is the rule id
    // the engine prefixes every ask with.
    assert!(
        text.contains("write-scope"),
        "the write-scope gate must be on the tool path and its ask must reach the result. \
         tool_result text was:\n{text}\n---\nstdout:\n{stdout}"
    );
    // `-p` has no approver, so the ask fails closed: something in the chain must say the call was
    // denied rather than left to run unprompted. The wrapper's wording is the runtime's, so this
    // asserts the denial, not one phrasing of it.
    assert!(
        text.to_ascii_lowercase().contains("denied"),
        "an ask with no approver must be a denial. tool_result text was:\n{text}"
    );
    assert!(
        text.contains("note.md"),
        "the ask must name the outside target it refused. tool_result text was:\n{text}"
    );

    // The enforcement half: a run that says "denied" while still writing would pass a
    // frame-only assertion.
    assert!(
        !target.exists(),
        "the out-of-root write landed anyway — the ask was reported but not enforced: {}",
        target.display()
    );
}

// --- `--add-dir` widens READING only: still asked, still nothing on disk ------------------------

#[test]
fn add_dir_does_not_pre_approve_an_out_of_root_write() {
    let (ws, outside, target) = workspace_and_outside("read-dir");
    let root = outside.path().display().to_string();
    let (_home, stdout) = drive(
        ws.path(),
        write_call_sse(&target, "probe\n"),
        &["--add-dir", root.as_str()],
    );
    let text = tool_result_text(&frames(&stdout));

    assert!(
        text.contains("write-scope"),
        "an --add-dir root is read-only for writes: the gate must still ask. \
         tool_result text was:\n{text}\n---\nstdout:\n{stdout}"
    );
    assert!(
        !target.exists(),
        "an --add-dir root must NOT pre-approve a write: {} exists",
        target.display()
    );
}

// --- The positive control: the same call to the same path, pre-approved ------------------------

#[test]
fn add_write_dir_pre_approves_the_same_out_of_root_write() {
    let (ws, outside, target) = workspace_and_outside("write-dir");
    let root = outside.path().display().to_string();
    let (_home, stdout) = drive(
        ws.path(),
        write_call_sse(&target, "probe\n"),
        &["--add-write-dir", root.as_str()],
    );
    let text = tool_result_text(&frames(&stdout));

    // The control proves two things at once: the harness CAN observe an out-of-root write land (so
    // the denied arms cannot pass vacuously), and the gate is not a blanket refusal of an ordinary
    // operator task.
    assert!(
        target.exists(),
        "--add-write-dir is the explicit write pre-approval, so the file must be created: {}\n\
         tool_result text was:\n{text}\n---\nstdout:\n{stdout}",
        target.display()
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("read the written file"),
        "probe\n",
        "the pre-approved write must land the exact content the call named"
    );
}
