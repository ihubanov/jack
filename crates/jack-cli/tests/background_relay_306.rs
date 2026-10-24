//! #306 headless acceptance: a `-p` run does not exit while a background child is still working,
//! and the finished report is relayed in its OWN lead turn before the answer is printed.
//!
//! The discriminating evidence is at the gateway, not in the transcript: the run must make a THIRD
//! lead request after the dispatch turn, and that request's body must carry the child's report.
//! A build without the relay loop ends after the second lead call and prints "reported back" —
//! the child's work would silently vanish with the process.
//!
//! The provider is a local mock gateway (`TcpListener` replaying scripted SSE), and the child's
//! reply is DELAYED so it necessarily finishes after the dispatch turn — otherwise a fast child
//! would be swept up by the dispatch turn itself and prove nothing about the wait.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHILD_REPORT: &str = "CHILD-306-REPORT: the parser drops empty input at the lexer.";
const DISPATCH_ANSWER: &str = "DISPATCHED-306: it is running, I will report back.";
const RELAY_ANSWER: &str = "RELAYED-306: the child says the lexer drops empty input.";

fn text_turn(reply: &str) -> String {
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

fn agent_background_turn(child_model: &str) -> String {
    let input = serde_json::json!({
        "description": "find the parser bug",
        "prompt": "Find why the parser drops empty input.",
        "run_in_background": true,
        "model": child_model,
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"agent-a\",\"name\":\"Agent\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        // The request is complete once the body reached its declared length.
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                break;
            }
        } else {
            break;
        }
    }
    buf
}

/// Serve the scripted gateway on loopback. Returns (base URL, lead request bodies in order).
fn serve_gateway(child_model: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // One thread per connection: the delayed child must not block the lead's requests —
            // otherwise the delay would serialise the run and the wait under test never happens.
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let model = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or_default();
                let body_sse = if model == child_model {
                    // Late enough that the dispatch turn is certainly over: the relay must come from
                    // the run-end wait, never from the dispatch turn's own loop.
                    std::thread::sleep(Duration::from_millis(2000));
                    text_turn(CHILD_REPORT)
                } else {
                    let index = {
                        let mut rows = log.lock().unwrap();
                        rows.push(body.clone());
                        rows.len() - 1
                    };
                    match index {
                        0 => agent_background_turn(child_model),
                        1 => text_turn(DISPATCH_ANSWER),
                        _ => text_turn(RELAY_ANSWER),
                    }
                };
                let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_sse.len(),
                body_sse
            );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), leads)
}

#[test]
fn headless_run_waits_for_the_background_child_and_relays_its_report() {
    let child_model = "stub-child-306";
    let (base_url, leads) = serve_gateway(child_model);
    let home = std::env::temp_dir().join(format!("jack-relay-306-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");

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
            "find the parser bug and report back to me",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-306",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_BACKGROUND_WAIT_SECS", "30")
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print");

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );

    // Text output prints the LAST turn's answer: the relay's, not the dispatch turn's.
    assert!(
        stdout.contains("RELAYED-306"),
        "the printed answer is the dispatch turn's, so the background report was never relayed \
         (#306). stdout={stdout}\nstderr: {stderr}"
    );

    let rows = leads.lock().unwrap().clone();
    assert!(
        rows.len() >= 3,
        "the run made {} lead request(s); a relay turn needs a third (#306). stderr: {stderr}",
        rows.len()
    );
    assert!(
        rows[2].contains("CHILD-306-REPORT"),
        "the third lead request does not carry the folded child report, so the relay turn did not \
         receive the work it was started for (#306). request: {}",
        rows[2]
    );
    assert!(
        rows[2].contains("A background teammate has finished"),
        "the relay turn was not seeded with the shared relay instruction (#306): {}",
        rows[2]
    );

    let _ = std::fs::remove_dir_all(&home);
}
