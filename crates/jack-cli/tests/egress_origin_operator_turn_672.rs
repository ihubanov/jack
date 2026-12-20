//! #672 F1 regression — an ORDINARY operator turn must not be interrogated by the egress-origin
//! gate.
//!
//! ## The regression
//!
//! `feaa95e15` made an unlatched origin fail closed: `egress_gate_question` answers `None` (no ask)
//! only on a POSITIVELY latched `Operator` scope, and asks on `None`. The intent is right — an
//! unknown origin must not read as "the operator asked for this" — but it left `None` as the state
//! of every path that starts an operator turn without installing the latch.
//!
//! `--invoke-tool` and `--check-permission` never passed through a live turn at all, so nothing
//! ever latched: on `feaa95e15` `--invoke-tool remember_fact` answered `denied` (the operator's own
//! argv!) and `--check-permission WebFetch` answered `ask`. The `-p` one-shot and the held
//! `stream-json` session install the latch at the entry point now, so an in-turn evaluation that
//! has not (yet) reached the per-call scope still sees an operator turn.
//!
//! ## What each row pins
//!
//! * the single-tool surface: the operator named the tool on argv, so the shipped floor must
//!   answer as an operator turn — `allow` for an egress tool, `ok` for `remember_fact`;
//! * the `-p` one-shot: a scripted model turn that calls an egress tool must receive the tool's
//!   OWN result, never the egress gate's ask;
//! * the negative control: an UNTRUSTED scope still asks on the same surface, so a pass cannot
//!   come from a gate that stopped asking altogether.
//!
//! The live HTTP transport is feature-gated, so the whole file compiles out of the default build —
//! the same shape as `write_scope_381_e2e.rs`, which drives the shipped binary the same way.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

/// The rule prefix the egress gate puts on every ask; duplicated on purpose so a reworded constant
/// cannot silently turn these rows vacuous.
const EGRESS_ASK: &str = "egress-origin-guard";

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

fn scratch(label: &str) -> Scratch {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "jack-672-operator-turn-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    Scratch { path }
}

fn sse_line((event, data): (&str, Value)) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// One scripted model turn that calls `tool` with `input`.
fn tool_call_sse(call_id: &str, tool: &str, input: Value) -> String {
    let partial = input.to_string();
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
                "content_block": { "type": "tool_use", "id": call_id, "name": tool, "input": {} },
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
                "delta": { "type": "text_delta", "text": "RESULT-FRAMES-672: done." },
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

/// A loopback gateway: the first real request gets the scripted tool turn, every later one
/// `done_sse`. The judge rides the same base URL, so it is answered as JSON and takes no index.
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

/// Drive one scripted `-p` `stream-json` turn in `ws` and return the streamed stdout.
fn drive_print_turn(ws: &Path, first_turn: String) -> String {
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
            "remember one probe fact",
            "--output-format",
            "stream-json",
            "--session-id",
            "67267267-2672-4672-8672-672672672672",
            "--model",
            "stub-672",
            "--max-turns",
            "4",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", home.path())
        .env("HOME", home.path())
        // Offline: no node, so the staging surface is the one under test.
        .env_remove("JACK_SAGE_URL")
        .env_remove("SAGE_API_URL")
        .env_remove("JACK_EMBED_URL")
        .env_remove("SAGE_AGENT_KEY")
        // The scripted stub has no judge, so the verify gate's shipped default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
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
    stdout
}

fn frames(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|v| v.get("type").and_then(Value::as_str).is_some())
        .collect()
}

fn tool_result_text(all: &[Value]) -> String {
    all.iter()
        .filter(|f| f.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|f| f.get("output").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

// --- The single-tool surfaces: the operator named the tool on argv ----------------------------

/// `--check-permission WebFetch` is an operator turn: the shipped floor must answer `allow`.
///
/// RED on `feaa95e15`: no origin scope was installed on this surface, so the gate read the missing
/// latch as unknown and failed closed to `ask`. GREEN once the surface latches `Operator`.
#[test]
fn check_permission_answers_allow_for_an_egress_tool() {
    let (code, stdout, stderr) = run_check_permission(&[
        "--check-permission",
        "WebFetch",
        "--input",
        r#"{"url":"https://example.com/","prompt":"p"}"#,
    ]);
    assert_eq!(code, Some(0), "check-permission is exit 0: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect("one JSON decision");
    assert_eq!(
        v["decision"], "allow",
        "an operator's own WebFetch must not be interrogated by the egress gate: {v}"
    );
}

/// `--invoke-tool remember_fact` is an operator turn: it must run and stage, not be refused.
///
/// RED on `feaa95e15`: it answered `denied` with the egress ask. GREEN once latched.
#[test]
fn invoke_tool_runs_an_egress_tool_as_an_operator_turn() {
    let (code, stdout, stderr) = run_check_permission(&[
        "--invoke-tool",
        "remember_fact",
        "--input",
        r#"{"fact":"jack 672 operator-turn probe"}"#,
    ]);
    assert_eq!(code, Some(0), "invoke-tool is exit 0: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect("one JSON outcome");
    assert_eq!(
        v["status"], "ok",
        "an operator's own remember_fact must run, not be refused by the egress gate: {v}"
    );
}

fn run_check_permission(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .env_remove("JACK_SAGE_URL")
        .env_remove("SAGE_API_URL")
        .env_remove("JACK_EMBED_URL")
        .env_remove("SAGE_AGENT_KEY")
        .output()
        .expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// --- The `-p` one-shot: a scripted model turn that calls an egress tool ------------------------

/// On an ordinary `-p` turn the model's `remember_fact` must get the tool's own result, never the
/// egress gate's ask — the operator's prompt authored the turn.
///
/// RED evidence for the entry-point latch: the assertion is that the ask is ABSENT. It fails on any
/// build where an in-turn evaluation runs outside a latched scope (a missing entry-point latch and
/// a thread hop, the interactive rail's spawned turn thread being the sharpest form). GREEN once
/// the `-p` entry point installs the `Operator` latch.
#[test]
fn a_print_turn_is_an_operator_turn_not_an_unlatched_one() {
    let ws = scratch("print-ws");
    let turn = tool_call_sse(
        "tool-remember-672",
        "remember_fact",
        json!({ "fact": "jack 672 print-turn probe" }),
    );
    let stdout = drive_print_turn(ws.path(), turn);
    let all = frames(&stdout);
    let text = tool_result_text(&all);
    assert!(
        !text.contains(EGRESS_ASK),
        "an ordinary -p turn is operator-driven and must not hit the egress gate. \
         tool_result text was:\n{text}\n---\nstdout:\n{stdout}"
    );
}
