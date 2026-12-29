//! #1024 — what a helper is told follows what its runner can do, and the LEAD must keep the
//! background routes.
//!
//! ## What this claims
//!
//! A spawned helper's runner is built without a background dispatcher, so `run_in_background` is
//! refused there. The instruction behind the refusal was the bug: the `Bash` scaffold, the sleep
//! guard and the operating discipline all sent a helper to a tool it cannot reach — and, because
//! the answer was a process-wide cell only ever set *inside* the block that builds a tool set,
//! every LATER read answered "no dispatcher" for the lead too. The lead is told its first request
//! through `--dump-tools`-time assembly, which is not that block, so the lead lost `run_in_
//! background` from its own guidance and schema.
//!
//! A later read is also a second read: two helpers built at the same instant save and restore each
//! other's "previous", so the value can stay wrong for good.
//!
//! ## Why the wire, and not the parts
//!
//! The defect lived BETWEEN the parts (each part answers correctly when handed the value; the
//! carrier was the bug), so a unit test of `reason(true)` or of `DescriptionEnv::captured(..)`
//! cannot see it. These tests read the FIRST REQUEST the shipped binary actually sends — the tool
//! array and the assembled prompt — from a loopback gateway, and the second lead request after two
//! helpers were started at the same time.
//!
//! The two spellings differ on purpose, so each arm asserts its own sentinel rather than a shared
//! one: the dispatched advice only ever appears when there is somewhere to hand the job to, and the
//! foreground sentence only ever appears when there is not.
#![cfg(feature = "live-transport")]

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// The lead's model name on the stub. A run refuses before the request without one.
const LEAD_MODEL: &str = "stub-lead-1024";

/// The advice sentence a runner WITH a dispatcher gives, and a helper must not get.
const DISPATCHED_ADVICE: &str = "You can use the `run_in_background` parameter";
/// The sentence a runner with NO dispatcher gives instead.
const FOREGROUND_ADVICE: &str = "There is no `run_in_background` parameter here";
/// The lead's watcher heading. It is also the exact split point `prompt.rs` swaps on, so its
/// presence is what tells the two disciplines apart.
const DISPATCHED_WATCHER: &str = "Pick the watcher by what the";
/// The one phrase both foreground spellings carry and neither dispatched spelling does.
const NO_DISPATCHER: &str = "There is no background dispatcher here";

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

/// One assistant turn that dispatches `count` FOREGROUND helpers in a single message, so the two
/// are built at the same instant — the race that used to leave the lead's answer wrong for good.
fn dispatch_turn(count: usize, child_model: &str) -> String {
    let mut blocks = String::new();
    for i in 0..count {
        let input = serde_json::json!({
            "description": format!("probe {i}"),
            "prompt": "Report one word.",
            "subagent_type": "Explore",
            "model": child_model,
        })
        .to_string();
        let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
        blocks.push_str(&format!(
            "event: content_block_start\n\
             data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"agent-{i}\",\"name\":\"Agent\",\"input\":{{}}}},\"index\":{i}}}\n\n\
             event: content_block_delta\n\
             data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":{i}}}\n\n\
             event: content_block_stop\n\
             data: {{\"type\":\"content_block_stop\",\"index\":{i}}}\n\n"
        ));
    }
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         {blocks}\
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

/// The lead's requests and the helpers' requests, in arrival order.
#[derive(Default)]
struct Seen {
    lead: Vec<String>,
    helper: Vec<String>,
}

/// Serve the scripted gateway on loopback. Lead turn 0 dispatches `helpers` foreground helpers;
/// every later lead turn is text. A helper always gets text, so a helper is built and asked
/// exactly once. Returns (base URL, what was seen).
fn serve_gateway(helpers: usize, child_model: &'static str) -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // A helper that NAMES a model makes the session list models first; that request
                // carries no model turn, so answer it as JSON and keep it off the log.
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({
                        "data": [{ "id": "stub-lead-1024" }, { "id": child_model }]
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        list.len(),
                        list
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                // The judge rides the same base URL and is not a model turn.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let model = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or_default();
                let sse = if model == child_model {
                    log.lock().unwrap().helper.push(body.clone());
                    text_turn("one word")
                } else {
                    let index = {
                        let mut seen = log.lock().unwrap();
                        seen.lead.push(body.clone());
                        seen.lead.len() - 1
                    };
                    if index == 0 {
                        dispatch_turn(helpers, child_model)
                    } else {
                        text_turn("done")
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), seen)
}

/// A per-test scratch config home, trusted, so the run reaches the gateway with no prompt.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-1024-{}-{label}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// Run one scripted session and return what reached the gateway.
fn run_session(label: &str, helpers: usize, child_model: &'static str) -> (String, String, Seen) {
    let (base_url, seen) = serve_gateway(helpers, child_model);
    let home = scratch_home(label);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "go",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            LEAD_MODEL,
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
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
    let seen = seen.lock().unwrap();
    (
        stdout,
        stderr,
        Seen {
            lead: seen.lead.clone(),
            helper: seen.helper.clone(),
        },
    )
}

/// The parsed body, its `Bash` tool definition, and its assembled prompt.
struct Request {
    body: serde_json::Value,
}

impl Request {
    fn parse(raw: &str) -> Self {
        Self {
            body: serde_json::from_str(raw).expect("a request body is JSON"),
        }
    }

    fn bash(&self) -> &serde_json::Value {
        self.body["tools"]
            .as_array()
            .expect("a request advertises tools")
            .iter()
            .find(|t| t["name"] == "Bash")
            .expect("Bash is advertised")
    }

    fn bash_description(&self) -> String {
        self.bash()["description"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn bash_schema_advertises_background(&self) -> bool {
        self.bash()["input_schema"]["properties"]
            .get("run_in_background")
            .is_some()
    }

    /// The assembled prompt. `system` is a string on some drivers and a block array on others.
    fn system_text(&self) -> String {
        match &self.body["system"] {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }
}

/// The lead's own sleep refusal, through the shipped `--check-permission` surface.
fn sleep_refusal() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--check-permission",
            "Bash",
            "--input",
            r#"{"command":"sleep 120"}"#,
        ])
        .output()
        .expect("run jack --check-permission");
    assert!(out.status.success(), "--check-permission must exit 0");
    let verdict: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("a JSON verdict");
    assert_eq!(verdict["decision"], "deny", "a bare long sleep is refused");
    verdict["reason"]
        .as_str()
        .expect("a deny carries a reason")
        .to_string()
}

/// (1) A lead session's first request keeps every background route, in the tool array and in its
/// own guidance, and its sleep refusal names `Schedule`.
#[test]
fn a_lead_first_request_keeps_the_background_routes() {
    let (stdout, stderr, seen) = run_session("lead", 0, "unused-child");
    assert!(
        !seen.lead.is_empty(),
        "the lead made no request. stdout={stdout}\nstderr: {stderr}"
    );
    let first = Request::parse(&seen.lead[0]);

    let description = first.bash_description();
    assert!(
        description.contains(DISPATCHED_ADVICE),
        "the lead's Bash description does not offer `run_in_background`, so the lead is told what \
         a helper can do (#1024). description={description}"
    );
    assert!(
        first.bash_schema_advertises_background(),
        "the lead's Bash input_schema has no `run_in_background` property (#1024)"
    );
    let system = first.system_text();
    assert!(
        system.contains(DISPATCHED_WATCHER),
        "the lead's prompt carries no watcher paragraph at all (#1024)"
    );
    assert!(
        !system.contains(NO_DISPATCHER),
        "the lead is told there is no background dispatcher here (#1024)"
    );

    let reason = sleep_refusal();
    assert!(
        reason.contains("Schedule"),
        "the lead's bare-sleep refusal does not name `Schedule`, so it reads as a dead end \
         (#1024): {reason}"
    );
}

/// (2) A helper's first request holds none of the routes it cannot reach.
#[test]
fn a_helper_first_request_drops_them() {
    let (_stdout, stderr, seen) = run_session("helper", 1, "stub-child-1024");
    assert!(
        !seen.helper.is_empty(),
        "the helper made no request. stderr: {stderr}"
    );
    let first = Request::parse(&seen.helper[0]);

    let description = first.bash_description();
    assert!(
        !description.contains(DISPATCHED_ADVICE),
        "the helper is still offered `run_in_background` (#1024). description={description}"
    );
    assert!(
        description.contains(FOREGROUND_ADVICE),
        "the helper is not told what to do instead (#1024). description={description}"
    );
    assert!(
        !first.bash_schema_advertises_background(),
        "the helper's Bash input_schema still advertises `run_in_background` (#1024)"
    );
    let system = first.system_text();
    // A child runs on its definition's prompt plus the P-22 trailer, not on the lead's
    // `# Operating discipline`, so the witness here is that the WATCHER PARAGRAPH is gone rather
    // than that a replacement sentence appeared. What to do instead is stated in the Bash
    // description, asserted above.
    assert!(
        !system.contains(DISPATCHED_WATCHER),
        "the helper still carries the lead's watcher guidance (#1024)"
    );
}

/// (3) Two helpers built at the same instant must not leave the lead's answer wrong for good: the
/// lead's second request is byte for byte what its first was.
#[test]
fn two_helpers_at_once_leave_the_lead_answer_unchanged() {
    let (_stdout, stderr, seen) = run_session("two", 2, "stub-child-1024");
    assert_eq!(
        seen.helper.len(),
        2,
        "two helpers must both have been asked. stderr: {stderr}"
    );
    assert!(
        seen.lead.len() >= 2,
        "the lead made {} request(s); the second one is the witness (#1024). stderr: {stderr}",
        seen.lead.len()
    );
    let first = Request::parse(&seen.lead[0]);
    let second = Request::parse(&seen.lead[1]);

    assert_eq!(
        first.system_text(),
        second.system_text(),
        "the lead's prompt changed after two helpers were built at the same time (#1024)"
    );
    assert_eq!(
        first.bash()["description"],
        second.bash()["description"],
        "the lead's Bash description changed after two helpers were built at the same time (#1024)"
    );
    assert_eq!(
        first.bash()["input_schema"],
        second.bash()["input_schema"],
        "the lead's Bash schema changed after two helpers were built at the same time (#1024)"
    );
    assert!(
        second.bash_description().contains(DISPATCHED_ADVICE),
        "the lead's SECOND request offers no `run_in_background` (#1024)"
    );
}
