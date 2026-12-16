//! End-to-end record step (issue #103): a `jack -p` turn whose mock model calls the observed
//! `remember_fact` tool, reproducing the M7 gate's record step (its `grep -qi staged`).
//!
//! The mock gateway serves a **tool_use** turn naming `remember_fact` on the first request and a
//! captured **text** turn (`end_turn`) on the second, so the transcript must show the tool result
//! carrying the observed staging note (`fixtures/remember-fact.json`). This proves the
//! session path advertises AND dispatches the SAGE record tool — not merely `--invoke-tool`.
//!
//! The live HTTP transport is feature-gated, so the whole file compiles out of the default build.
#![cfg(feature = "live-transport")]

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const TEXT_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

/// One SSE turn in which the model calls `remember_fact {fact: …}` (the observed tool name and
/// input field; `fixtures/tools/tools.json`).
fn remember_fact_turn(fact: &str) -> String {
    let input = serde_json::json!({ "fact": fact }).to_string();
    let events = [
        (
            "message_start",
            serde_json::json!({
                "type": "message_start",
                "message": {"id": "msg-1", "type": "message", "role": "assistant", "content": [],
                            "model": "test-model", "stop_reason": null, "stop_sequence": null,
                            "usage": {"input_tokens": 1, "output_tokens": 0}}
            }),
        ),
        (
            "content_block_start",
            serde_json::json!({
                "type": "content_block_start",
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "remember_fact", "input": {}},
                "index": 0
            }),
        ),
        (
            "content_block_delta",
            serde_json::json!({
                "type": "content_block_delta",
                "delta": {"type": "input_json_delta", "partial_json": input},
                "index": 0
            }),
        ),
        (
            "content_block_stop",
            serde_json::json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            serde_json::json!({
                "type": "message_delta",
                "delta": {"stop_reason": "tool_use"},
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }),
        ),
        ("message_stop", serde_json::json!({"type": "message_stop"})),
    ];
    let mut out = String::new();
    for (name, event) in events {
        out.push_str(&format!("event: {name}\n"));
        out.push_str(&format!("data: {event}\n\n"));
    }
    out
}

/// Serve the `remember_fact` tool turn on the first request, then the captured text turn on every
/// later one. Returns the `http://host:port` base URL. A real TCP round-trip, no egress.
fn serve(fact: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let first = Arc::new(remember_fact_turn(fact));
    let calls = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
            // Drain the request (headers + body) so the client is never RST mid-write.
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            loop {
                match sock.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(header_end) = find_subslice(&buf, b"\r\n\r\n") {
                            let len = content_length(&buf[..header_end]).unwrap_or(0);
                            if buf.len() >= header_end + 4 + len {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            // #838: the session judge rides this same base URL, so its request arrives here too. It
            // must be answered apart from the script — JSON, and NO `calls` increment — or it eats
            // the scripted tool turn and the model is handed the text arm on request one.
            // #278 moved it from `POST /v1/judge` onto the MAIN route: with no judge URL named the
            // request is an ordinary `POST /v1/messages` with the verdict forced through an
            // `answer_checks` tool, so the path no longer identifies it and the tool name does.
            // #364: the bare `answer_checks` substring is not enough — the phase-4 `hunch`
            // self-knowledge row carries `"main_route_tool": "answer_checks"` and is inlined into
            // any prompt with a subject word, so a lead turn now contains the literal. The judge
            // is the request that FORCES the tool through `tool_choice`.
            if common::is_judge_request(String::from_utf8_lossy(&buf)) {
                let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                continue;
            }
            let body = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                first.as_str()
            } else {
                TEXT_TURN
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(headers: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(headers);
    text.lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|rest| rest.trim().parse().ok())
        })
        .flatten()
}

#[test]
fn a_turn_calling_remember_fact_feeds_back_the_staging_result() {
    let fact = "jack m7 record-step probe";
    let base_url = serve(fact);
    let home = std::env::temp_dir().join(format!("jack-sage-turn-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");

    // #188: opt in exactly as a user does — a fresh temp dir is NOT trusted and the trust gate
    // refuses a `-p` session there by design. Record it with the config home at this test's scratch.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "--output-format",
            "json",
            "--model",
            "test-model",
            &format!("Use the remember_fact tool to record exactly: \"{fact}\""),
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "test-model")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .output()
        .expect("run jack");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "jack exited {:?}: {stderr}",
        out.status
    );

    let transcript: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("json transcript: {e}\n{stdout}"));
    let messages = transcript["messages"].as_array().expect("messages");

    // The session advertised and ran the observed record tool.
    let tool_uses: Vec<&serde_json::Value> = messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter_map(|b| b.get("ToolUse"))
        .collect();
    assert!(
        tool_uses.iter().any(|t| t["name"] == "remember_fact"),
        "the model's remember_fact call was not dispatched:\n{stdout}"
    );

    // The tool result carries the observed staging note — the M7 gate's `grep -qi staged`.
    let result = messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find_map(|b| b.get("ToolResult"))
        .expect("a tool_result");
    assert_eq!(result["is_error"], false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("Staged (grounding: none)"),
        "expected the observed staging result, got: {}",
        result["content"]
    );

    let _ = std::fs::remove_dir_all(&home);
}
