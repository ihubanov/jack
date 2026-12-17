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

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The task. It names an explicit end-state URL, which is what `TaskStatement::from_text`
/// recognises and what arm `unproved-on` then fails to reach. The port is passed in rather than
/// fixed: a hard `8080` passes on a machine where something happens to hold that port and fails on
/// a CI runner where nothing does, which is exactly how this test first went red.
fn task_text(port: u16) -> String {
    format!("Serve http://localhost:{port}/hello.html and verify it is up.")
}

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

/// An end-state endpoint that is really UP on an ephemeral port: it answers every request with 200
/// and the file body, so the run's `curl` succeeds. The listener is owned by the thread, so it stays
/// bound for the rest of the test; the port is returned for the task text and the curl.
fn end_state_up() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the end-state endpoint");
    let port = listener.local_addr().expect("end-state addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let body = "hello\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    port
}

/// A port that is really DOWN: bound to learn an ephemeral number, then closed again, so a curl to it
/// fails at once. Handing `end_state_up` and this the same task shape is what makes `unproved-on` a
/// real "never reached" arm rather than a wrong-string arm.
fn end_state_down() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve a closed port");
    let port = listener.local_addr().expect("reserved addr").port();
    drop(listener);
    port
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
    // #455: wait for the REAL condition — the whole request (headers plus the Content-Length body)
    // is in hand before anything classifies it.
    //
    // The race this closes: a read that returns only part of the headers has no `\r\n\r\n` yet, and
    // the loop used to `break` on that, so `serve()` classified a truncated buffer. A judge request
    // (`POST /v1/messages` with `tool_choice.name == "answer_checks"`) truncated before its body
    // then read as a main-loop turn, consumed one of the scripted replies, and left the `Agent`
    // dispatch's request unanswered — `DONE_TEXT`, no dispatch, no answer.
    //
    // `JACK696_SPLIT_READ` is the test-only switch that forces that ordering on demand: it delivers
    // the request in 16-byte segments, standing in for a kernel that hands the stub a partial
    // header segment. Armed, the pre-fix loop failed on demand at the "dispatch must be answered"
    // assert; unarmed it is the ordinary 4096-byte read.
    let seg = if std::env::var_os("JACK696_SPLIT_READ").is_some() {
        16
    } else {
        4096
    };
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; seg];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
        let need = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if buf.len() >= sep + 4 + need {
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
                // #838: the judge rides this stub's own base URL when no judge URL is named, so
                // its POST arrives here too. Answer it as JSON and leave the counter alone — a
                // judge body would consume a scripted turn and shift every later arm.
                //
                // #364: the bare `answer_checks` substring is not enough — the phase-4 `hunch`
                // self-knowledge row carries `"main_route_tool": "answer_checks"` and is inlined
                // into any prompt with a subject word, so a lead turn now contains the literal.
                // The judge is the request that FORCES the tool through `tool_choice`.
                if common::is_judge_request(&text) {
                    let r = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(r.as_bytes());
                    let _ = sock.flush();
                    return;
                }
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
/// the two switch-on arms. `task_port` is what the TASK names — the same in every arm — so
/// `unproved-on` reaches a real endpoint on the wrong port rather than a made-up one.
/// `JACK_VERIFY_SKIP_VERIFIED` is removed explicitly on the off arm so an ambient harness value
/// cannot switch it on.
fn drive(label: &str, switch_on: bool, task_port: u16, curl_port: u16) -> (String, usize, String) {
    let home = scratch_home(label);
    let target = home.path.join("hello.html");
    let (base_url, bodies) = serve(session(&target.to_string_lossy(), curl_port));
    let debug = home.path.join("jack-debug.txt");
    let task = task_text(task_port);

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            &task,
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
    // #76 promoted the switch, so `env_remove` is no longer the off arm — it would leave the
    // promoted default ON and make the control arm a second treatment. Set it explicitly.
    if switch_on {
        command.env("JACK_VERIFY_SKIP_VERIFIED", "1");
    } else {
        command.env("JACK_VERIFY_SKIP_VERIFIED", "0");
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
    // One real endpoint, up for the whole test; the task names it and both arms curl it, so the
    // criterion is reached in both and the SWITCH is the only thing that differs.
    let port = end_state_up();
    let (on_out, on_requests, on_log) = drive("proved-on", true, port, port);
    let (off_out, off_requests, _off_log) = drive("proved-off", false, port, port);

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
    // The safety arm. The switch is ON, the task names `up`, but the run curls `down` — a port that
    // is really closed. So `unexercised_end_state` still finds the criterion unproved and a verifier
    // is owed. Both ports are ephemeral: nothing here depends on the runner having 8080 free.
    let up = end_state_up();
    let down = end_state_down();
    let (out, requests, log) = drive("unproved-on", true, up, down);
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
