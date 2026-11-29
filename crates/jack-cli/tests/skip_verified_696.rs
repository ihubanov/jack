//! #696 lever 2 (2) — `JACK_VERIFY_SKIP_VERIFIED` witnessed through the SHIPPED binary.
//!
//! The spec's step analysis on #696 counted verification bursts of up to **37 rounds**: a verifier
//! re-running what the run had already run. When the task's own named end-state is already proved
//! by the run's call log, the dispatch can be answered instead of spawned.
//!
//! ## Why the safety claim holds
//!
//! The switch cannot skip a verification that has not happened. It fires only when
//! `verify::decisive_check_passed` returns a proof, and that is `None` unless `unproved_goal` is
//! `None` — i.e. every criterion the task named is `Exercise::Exercised` by a call that did NOT
//! fail, and no `surface_gaps` remain. The predicate is deliberately built from the same functions
//! the deterministic floor refuses with, read the other way, so a run it clears is a run the code
//! chain could not have blocked. Arm `unproved` below is that claim under test.
//!
//! Verb `Agent` with no `subagent_type`, or another type, is untouched: it is still a spawn.
//!
//! ## The three arms
//!
//! One scripted session, identical in all three arms but for one variable:
//!
//! 1. a `Write` (a state-changing call, so the burst is the realistic shape),
//! 2. a `Bash` `curl` that reaches the task's named end-state — the decisive check passing,
//! 3. an `Agent` dispatch of `subagent_type="verification"`,
//! 4. the final message.
//!
//! * `proved-on`  — switch on, end-state reached: the dispatch is ANSWERED, no child is spawned.
//! * `proved-off` — switch OFF (the shipped default), same run: the child IS spawned, as before.
//! * `unproved-on` — switch on, but the run never reaches the named end-state: the child IS spawned.
//!
//! A spawned child makes its own model requests, so the stub answers the first three turns from the
//! script and then a final text for everything after — whichever arm is running, and however many
//! requests the child makes, without needing to tell child from parent.
//!
//! `JACK_GRAPH=0` and `JACK_VERIFY_GATE=0` keep the request count attributable to the dispatch
//! alone: neither the planner split nor the end-turn gate may add one.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The task. It names an explicit end-state (`localhost:8080`), which is what
/// `TaskStatement::from_text` recognises and what arm `unproved-on` then fails to reach.
const TASK: &str = "Serve http://localhost:8080/hello.html and verify it is up.";

/// The port the `proved` arms curl, and the end-state the task named.
const REACHED_PORT: u16 = 8080;

/// The port the `unproved` arm curls instead: a real endpoint, just not the one the task named.
const MISSED_PORT: u16 = 9090;

/// The dispatch's own prompt, so a spawned child is a real verification and not a bare agent.
const VERIFIER_PROMPT: &str = "Verify that the task's named end-state was reached.";

/// The sentence [`crate::skip_verified_refusal`] answers with. Duplicated deliberately: a test that
/// imported the constant would pass even if the constant were emptied.
const SKIP_MARKER: &str = "No verification spawned:";

/// The final message.
const DONE_TEXT: &str = "SKIP-696B: done. The endpoint answered and the dispatch is settled.";

fn sse_text(reply: &str) -> String {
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

/// One TOOL round: `name` called with `input`, ending `tool_use`.
fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// The scripted session: the `Write`, the `curl` that may or may not prove the task, and the
/// dispatch. Arm `unproved-on` differs only in `curl_port`.
fn session(write_to: &str, curl_port: u16) -> Vec<String> {
    vec![
        tool_turn(
            "w-696b",
            "Write",
            serde_json::json!({
                "file_path": write_to,
                "content": "hello\n",
            }),
        ),
        tool_turn(
            "c-696b",
            "Bash",
            serde_json::json!({
                "command": format!("curl -sS http://localhost:{curl_port}/hello.html"),
                "description": "reach the named end-state",
            }),
        ),
        tool_turn(
            "a-696b",
            "Agent",
            serde_json::json!({
                "description": "verify the end-state",
                "prompt": VERIFIER_PROMPT,
                "subagent_type": "verification",
            }),
        ),
    ]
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

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A loopback gateway that serves `script` in order and then a final text for every later request —
/// so a spawned child, which makes requests of its own, never desyncs the arms. Returns the base URL
/// and the request bodies it saw.
fn serve(script: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    let script = Arc::new(script);
    std::thread::spawn(move || {
        let served = Arc::new(Mutex::new(0usize));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let script = Arc::clone(&script);
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().expect("request log").push(body);
                let mut n = served.lock().expect("request counter");
                let reply = script.get(*n).cloned();
                *n += 1;
                drop(n);
                let reply = reply.unwrap_or_else(|| sse_text(DONE_TEXT));
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch home, trusted once and removed on drop (including the panic path).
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
        "jack-skip-696b-{}-{label}-{seq}",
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

/// Drive one scripted run, returning (stdout, request count, debug log).
///
/// `switch_on` is the ONLY variable between the `proved` arms; `curl_port` is the only one between
/// the two switch-on arms. `JACK_VERIFY_SKIP_VERIFIED` is removed explicitly on the off arm so an
/// ambient harness value cannot switch it on.
fn drive(label: &str, switch_on: bool, curl_port: u16) -> (String, usize, String) {
    let home = scratch_home(label);
    let target = home.path.join("hello.html");
    let (base_url, bodies) = serve(session(&target.to_string_lossy(), curl_port));
    let debug = home.path.join("jack-debug.txt");

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            TASK,
            "--output-format",
            "json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-skip-696b",
            "--max-turns",
            "8",
        ])
        .args(["--debug-file", &debug.to_string_lossy()])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The trust recorded above is per-DIRECTORY, so the turn must run from it too. Without this
        // the child inherits the harness's cwd (the crate dir), which is untrusted, and jack
        // refuses to start a session before reaching any provider.
        .current_dir(&home.path)
        // Keep the two always-on turn systems out of the request count.
        .env("JACK_GRAPH", "0")
        .env("JACK_VERIFY_GATE", "0");
    if switch_on {
        command.env("JACK_VERIFY_SKIP_VERIFIED", "1");
    } else {
        command.env_remove("JACK_VERIFY_SKIP_VERIFIED");
    }

    let out = command.output().expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let requests = bodies.lock().expect("request log").len();
    let log = std::fs::read_to_string(&debug).unwrap_or_default();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (stdout, requests, log)
}

/// The ONE `result` record a `--output-format json` run writes.
fn terminal(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("the json output is not one record ({err}):\n{stdout}"))
}

/// Every `ToolResult` text in the transcript — where the dispatch's answer lands.
fn tool_result_text(record: &serde_json::Value) -> String {
    let mut all = String::new();
    let messages = record
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .expect("the json record carries a messages array");
    for message in messages {
        let Some(blocks) = message.get("content").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for block in blocks {
            if let Some(result) = block.get("ToolResult") {
                if let Some(content) = result.get("content").and_then(serde_json::Value::as_str) {
                    all.push_str(content);
                    all.push('\n');
                }
            }
        }
    }
    all
}

#[test]
fn a_proved_burst_skips_the_verifier_only_with_the_switch_on() {
    let (on_out, on_requests, on_log) = drive("proved-on", true, REACHED_PORT);
    let (off_out, off_requests, _off_log) = drive("proved-off", false, REACHED_PORT);

    let (on_end, off_end) = (terminal(&on_out), terminal(&off_out));

    // ARM `proved-on`: the dispatch is answered, and says which call proved it.
    let on_answer = tool_result_text(&on_end);
    assert!(
        on_answer.contains(SKIP_MARKER),
        "#696: with the switch on and the check passed, the dispatch must be answered:\n{on_answer}"
    );
    assert!(
        on_answer.contains("#1"),
        "the answer must name the call that proved the end-state:\n{on_answer}"
    );
    assert!(
        on_log.contains("skip-verified: dispatch answered without spawning"),
        "#696: the skip must be visible on the debug sink:\n{on_log}"
    );

    // ARM `proved-off`: the same run, spawns as before. The default must be unchanged.
    let off_answer = tool_result_text(&off_end);
    assert!(
        !off_answer.contains(SKIP_MARKER),
        "#696: with the switch OFF the same run must still spawn:\n{off_answer}"
    );

    // The request count is the spawn, measured rather than inferred from the text: the skipped arm
    // stops at the script's four turns, and the spawning arm serves at least one child request on
    // top. Without this the marker alone could come from a dispatch that ran and merely claimed it
    // had not.
    assert_eq!(
        on_requests, 4,
        "the skipped arm must make exactly the script's four requests (write, curl, dispatch, \
         final), so no child reached the wire. stderr run:\n{on_out}"
    );
    assert!(
        off_requests > on_requests,
        "the spawning arm must serve the child's own request(s) on top of the script: off \
         {off_requests} vs on {on_requests}"
    );

    // Neither arm loses the turn.
    for (label, out) in [("on", &on_out), ("off", &off_out)] {
        assert!(
            out.contains("SKIP-696B") || terminal(out).get("subtype").is_some(),
            "the {label} arm must finish its run:\n{out}"
        );
    }
}

#[test]
fn a_burst_that_never_reached_the_named_end_state_still_spawns_with_the_switch_on() {
    // The safety arm. The switch is ON, but the run curls the wrong port, so `unexercised_end_state`
    // still finds the criterion `Unattempted`: nothing has been proved and a verifier is owed.
    let (out, requests, log) = drive("unproved-on", true, MISSED_PORT);
    let end = terminal(&out);
    let answer = tool_result_text(&end);

    assert!(
        !answer.contains(SKIP_MARKER),
        "#696: an unreached end-state must still spawn even with the switch on:\n{answer}"
    );
    assert!(
        !log.contains("skip-verified: dispatch answered"),
        "nothing was proved, so no skip may be logged:\n{log}"
    );
    assert!(
        requests > 4,
        "the child must have reached the wire: {requests} requests"
    );
}
