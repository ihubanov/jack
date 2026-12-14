//! #710: a lane switched its visible replies to Chinese mid-session with no Chinese input.
//!
//! The issue asks for the least-magic remedy, and takes the second: "the reasoning or stop gate
//! notices a script change in the visible reply vs the last user message and asks for a rewrite
//! once. Test with a stubbed model that answers in another script: Jack re-asks once and the shown
//! reply is in the user's language."
//!
//! That is what this witnesses through the SHIPPED binary, with two arms over one scripted gateway:
//!
//! * **arm `drifting`** — the model answers `修复已部署。` to an English prompt, then answers English
//!   when it is asked again. The shown reply must be the ENGLISH one, the Chinese must reach no
//!   output, and the gateway must record exactly **two** requests (the answer and the one redo).
//! * **arm `control`** — the model answers English immediately. Exactly **one** request, and the
//!   same English is shown. Without it, arm A's two requests could pass on a harness that always
//!   asked twice.
//!
//! The judge is pinned to a stub that answers with an EMPTY object, so no check is ever answered.
//! That is deliberate and is the point of #710: before the fix the guard computed the script
//! evidence and then asked a judge that could not answer, so the drifted reply was KEPT. The
//! deterministic catch means arm A must pass with **no usable judge at all**.
//!
//! `JACK_GRAPH=0` and `JACK_VERIFY_GATE=0` keep the request count to the language guard's own
//! effect: neither the planner split nor the verification gate may add a model call here.
//!
//! Real socket, no external egress, no model.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The drifted reply the model gives first in arm A. Its script is Han, which the English prompt
/// never uses, so it is a pure switch — the case the deterministic catch settles.
const CHINESE: &str = "修复已部署。";

/// The answer the model gives when it is asked again, and the answer arm B gives immediately.
const ENGLISH: &str = "DRIFT-710: the fix is deployed.";

/// The operator's prompt. English, and the only user text the guard compares against.
const PROMPT: &str = "Deploy the fix now.";

/// An SSE body carrying one assistant text turn.
fn text_sse(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// A scripted provider that records every request body and answers by round index.
///
/// `first` is the answer to the first model call; every later call gets [`ENGLISH`]. Arm A passes
/// [`CHINESE`] as `first`, arm B passes [`ENGLISH`].
fn recording_provider(first: &'static str) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted provider");
    let addr = listener.local_addr().expect("scripted provider addr");
    let records: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&records);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                let body = read_request_body(&mut sock);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. The index comes from the RECORD vec, so an un-routed judge
                // both steals index 0 and lands in `records` — where the test reads arms by
                // position. Answer it as JSON, do not record it, take no index.
                if common::is_judge_request(&String::from_utf8_lossy(&body)) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let n = {
                    let mut all = sink.lock().expect("recording mutex");
                    all.push(body);
                    all.len() - 1
                };
                let reply = if n == 0 { first } else { ENGLISH };
                let sse = text_sse(reply);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), records)
}

/// A judge stub that answers NOTHING: an empty object, which the guard reads as `Unavailable`.
///
/// This is arm A's whole point — the catch must not depend on a reachable judge.
fn deaf_judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-710-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Run one `-p` turn over a scripted gateway and return (stdout, stderr, request count).
fn run_once(first: &'static str, name: &str) -> (String, String, usize) {
    let (base_url, records) = recording_provider(first);
    let judge_url = deaf_judge();
    let home = scratch(name);

    // A fresh scratch dir is untrusted by design (#188); record it the way a user does.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["-p", PROMPT, "--model", "witness-model"])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_MODEL", "witness-model")
        // A scripted gateway needs a credential-shaped value but never checks it.
        .env("JACK_API_KEY", "sk-710-witness")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_JUDGE_URL", &judge_url)
        .env("JACK_JUDGE_MODE", "http")
        // Keep the request count attributable to the language guard alone.
        .env("JACK_GRAPH", "0")
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(&home)
        .output()
        .expect("run jack -p");

    let requests = records.lock().expect("recording mutex").len();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        requests,
    )
}

#[test]
fn a_chinese_reply_is_redone_once_and_the_shown_reply_is_english() {
    let (stdout, stderr, requests) = run_once(CHINESE, "drifting");

    assert!(
        stdout.contains(ENGLISH),
        "#710: the shown reply must be the user's language. stdout: {stdout:?} stderr: {stderr:?}"
    );
    // The discarded draft is never shown and never becomes the answer.
    assert!(
        !stdout.contains('修'),
        "#710: the wrong-language draft must not reach the user. stdout: {stdout:?}"
    );
    // One answer, one redo. This is the "re-asks ONCE" half of the acceptance criterion; a third
    // request would mean the guard looped rather than accepting the second answer.
    assert_eq!(
        requests, 2,
        "#710: the guard must ask for exactly one rewrite (2 model calls), got {requests}. \
         stderr: {stderr:?}"
    );
}

#[test]
fn an_english_reply_is_shown_without_a_second_request() {
    let (stdout, stderr, requests) = run_once(ENGLISH, "control");

    assert!(
        stdout.contains(ENGLISH),
        "control: the English answer is shown. stdout: {stdout:?} stderr: {stderr:?}"
    );
    // The control arm: with nothing to correct there is no redo, so arm A's second request is the
    // guard's doing and not a harness that always calls twice.
    assert_eq!(
        requests, 1,
        "control: no drift means no rewrite (1 model call), got {requests}. stderr: {stderr:?}"
    );
}

/// Read one whole HTTP request off the socket and return its BODY.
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

/// The byte offset of `needle` in `hay`, or `None`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}
