//! #501 A witness: a `run_in_background` child leaves a `--debug` START line and an END line
//! naming its spawn id, so the log can prove the child ran and that its report arrived.
//!
//! ## The reported symptom
//!
//! A Tier 1 acceptance pass dispatched two `run_in_background` children, both delivered real
//! reports recorded `terminal=True` in `…reports.ndjson`, and the 576-line `--debug` log held NO
//! `subagent-end` line for either and no start line at all. From the log alone, "the reports never
//! arrived" was the correct reading — a log that actively misleads on a graded capability (#501).
//!
//! The reason is the path split: `run_child_for_report` (the FOREGROUND path,
//! `crates/jack-core/src/agents.rs`) is what logs `subagent-end`; a `run_in_background` spec goes
//! `spawn_background` → `BackgroundDispatcher::dispatch`, and the shipped dispatcher
//! (`crates/jack-cli/src/subagents.rs`, `RuntimeDispatcher`) had no debug call whatsoever.
//!
//! ## What this pins
//!
//! Two lines, grepped for by prefix, both emitted on the dispatcher path:
//!
//! - `subagent-bg-start spawn_id=… label=… kind=… agent_type=…` — emitted at DISPATCH, so a child
//!   whose task is dropped before it runs still left the half the lead was told about.
//! - `subagent-bg-end spawn_id=… label=… kind=… agent_type=… outcome=ok|error cancelled=… report_chars=…`
//!   — emitted at the JOIN, before the report is deposited, carrying the same `spawn_id`.
//!
//! The two must name the SAME id: that is what makes the pair a lifecycle rather than two
//! unrelated rows, and it is the id the completion notification and `SubagentStop` use.
//!
//! ## Why the shipped binary and not a unit test
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS. `crates/jack-cli/src/deferred.rs`
//! already installs a capture sink for the `lib` test binary, so a second install there would fail
//! and a test reading that sink would see another test's lines. Driving `CARGO_BIN_EXE_jack` with
//! `--debug-file` gives this test its OWN process and its own file — and it is the surface the
//! field report was grading, so the witness is on the real path.
//!
//! ## What must NOT appear
//!
//! Neither line carries the child's prompt or its report body: a task prompt can hold a credential
//! and a report can hold a whole file (#501's own constraint on the tool-call line). Both use a
//! distinctive token so the negative is a real grep, not a claim.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The child's task prompt. Must never reach the debug file — the line names the spawn, not the
/// work. Distinctive enough that a substring hit is unambiguous.
const CHILD_PROMPT_TOKEN: &str = "PROMPT-501-DO-NOT-LOG";
/// The child's report body. Same rule: the END line counts characters, it does not quote them.
const CHILD_REPORT_TOKEN: &str = "REPORT-501-DO-NOT-LOG";
const FIRST_ANSWER: &str = "FIRST-501: dispatched, I will report back.";
const RELAY_ANSWER: &str = "RELAYED-501: the child is done.";

fn text_turn(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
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

/// One lead turn that dispatches the background child, with `run_in_background: true` — the spec
/// flag is what routes the job to the dispatcher rather than running it inline.
fn agent_background_turn(child_model: &str) -> String {
    let input = serde_json::json!({
        "description": "background probe",
        "prompt": format!("Report on the parser. {CHILD_PROMPT_TOKEN}"),
        "run_in_background": true,
        "model": child_model,
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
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

/// Serve the scripted gateway on loopback: turn 0 dispatches the child, every later lead turn is a
/// plain answer, and the child's own reply is DELAYED so it necessarily finishes after the dispatch
/// turn — otherwise the child's start and end would both land inside the lead's first turn and this
/// test could not tell the background path from the foreground one.
fn serve_gateway(child_model: &'static str, child_delay: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let leads = Arc::clone(&leads);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #674: a spawn that NAMES a model makes the session fetch `GET /v1/models` before
                // spawning, so it can refuse a model this endpoint does not serve. That request
                // carries no body, so it matches no child route and would otherwise take lead
                // index 0 — answering it with the dispatch turn and shifting every later answer by
                // one. Answer it as the JSON list it asks for and leave the counter untouched: it
                // is not a model turn, so no assertion should count it.
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({
                        "data": [{ "id": "stub-lead-501" }, { "id": child_model }]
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
                // The judge rides `JACK_BASE_URL`, so its request arrives here too, and must not
                // take a lead index: that shifts every later answer, and with the dispatch turn
                // moved off index 0 the child is never spawned at all, so this test sees no start
                // line. #278 moved the judge off `POST /v1/judge` onto the **main route** — a base
                // URL with no judge URL now means the turn's own `POST /v1/messages`, with the
                // verdict forced through an `answer_checks` tool. That shares a path with lead
                // turns, so the body's tool name, not the path, routes it. The `/v1/judge` arm
                // stays for the explicit-judge case. Answer as the JSON the judge reads its verdict
                // out of (`tool_use.input`); anything else and it waits out its whole 20 s timeout
                // and reports the reply unusable.
                if text.contains("/v1/judge") || text.contains("answer_checks") {
                    // One in-range probability per check id the request itself asked for, echoed
                    // from its forced tool schema — an id the caller cannot match reads as
                    // unusable exactly as an empty body does. Zero checks yields `{}`, i.e.
                    // `Answered(empty)`, which the loop already treats as done.
                    let ids: Vec<String> = text
                        .find("\r\n\r\n")
                        .map(|i| &text[i + 4..])
                        .unwrap_or_default()
                        .parse::<serde_json::Value>()
                        .ok()
                        .and_then(|v| {
                            v.get("tools")
                                .and_then(|t| t.get(0))
                                .and_then(|t| t.get("input_schema"))
                                .and_then(|s| s.get("required"))
                                .and_then(|r| r.as_array())
                                .cloned()
                        })
                        .map(|a| {
                            a.iter()
                                .filter_map(|id| id.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut input = serde_json::Map::new();
                    for id in ids {
                        input.insert(id, serde_json::json!(0.9));
                    }
                    let verdict = serde_json::json!({
                        "type": "message",
                        "content": [{
                            "type": "tool_use",
                            "id": "judge-501",
                            "name": "answer_checks",
                            "input": input,
                        }],
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        verdict.len(),
                        verdict
                    );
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
                let body_sse = if model == child_model {
                    std::thread::sleep(child_delay);
                    text_turn(&format!("{CHILD_REPORT_TOKEN}: it drops empty input."))
                } else {
                    let index = {
                        let mut n = leads.lock().unwrap();
                        let index = *n;
                        *n += 1;
                        index
                    };
                    if index == 0 {
                        agent_background_turn(child_model)
                    } else if index == 1 {
                        text_turn(FIRST_ANSWER)
                    } else {
                        text_turn(RELAY_ANSWER)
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
    format!("http://{addr}")
}

/// A per-test scratch config home, distinct by pid so the trust recording and the session file
/// cannot race a sibling test.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-501-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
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

#[test]
fn a_background_child_leaves_a_start_and_an_end_line_naming_its_spawn() {
    let child_model = "stub-child-501";
    let base_url = serve_gateway(child_model, Duration::from_millis(1500));
    let home = scratch_home("bg");
    let debug_path = home.join("debug.txt");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "find the parser bug and report back to me",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-501",
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: the gate's default-on fails closed on an unusable verdict, and this stub answers
        // every check with 0.9 — met, so the gate would refuse turn 0 and the child is never
        // dispatched. Switch the gate off; the judge is exercised by its own tests, not this one.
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

    let log = std::fs::read_to_string(&debug_path).expect("--debug-file wrote a log");
    let starts: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(" subagent-bg-start "))
        .collect();
    let ends: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(" subagent-bg-end "))
        .collect();
    let delivered: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(" subagent-report-delivered "))
        .collect();

    // A: the START line exists. This is the half whose absence made "the child never ran" the
    // correct reading of the log, so its absence must fail loudly and name the log.
    assert_eq!(
        starts.len(),
        1,
        "the background child left {} start line(s), expected exactly 1 (#501 A).\nlog:\n{log}",
        starts.len()
    );
    assert_eq!(
        ends.len(),
        1,
        "the background child left {} end line(s), expected exactly 1 (#501 A). A child that ran \
         and delivered a report must be provable from the log alone.\nlog:\n{log}",
        ends.len()
    );

    // The pair is ONE lifecycle: both lines name the same spawn id, and neither may be empty.
    let spawn_id = field(starts[0], "spawn_id=");
    assert!(
        !spawn_id.is_empty(),
        "start line names no spawn: {}",
        starts[0]
    );
    assert_eq!(
        field(ends[0], "spawn_id="),
        spawn_id,
        "the start and end lines name DIFFERENT spawns, so the pair is not one lifecycle.\n\
         start: {}\nend: {}",
        starts[0],
        ends[0]
    );

    // The fields the issue asked for: who the child was, and that it finished OK.
    assert!(
        starts[0].contains("kind=subagent"),
        "the start line must name the kind: {}",
        starts[0]
    );
    assert!(
        starts[0].contains("agent_type=general-purpose"),
        "the start line must name the child's agent_type: {}",
        starts[0]
    );
    assert!(
        ends[0].contains("outcome=ok"),
        "a child that delivered a report must end `outcome=ok`: {}",
        ends[0]
    );
    assert!(
        ends[0].contains("cancelled=false"),
        "an ordinary finish must not read as cancelled: {}",
        ends[0]
    );

    // The DELIVERY line: the one that says the report reached the LEAD, not merely that the child
    // finished. `subagent-bg-end` fires before `channel.notify`, so without this the field report's
    // complaint — a delivered report indistinguishable from one that never arrived — stands.
    assert_eq!(
        delivered.len(),
        1,
        "the report was delivered but left {} `subagent-report-delivered` line(s), expected \
         exactly 1 (#501 A). A folded report must be provable from the log alone.\nlog:\n{log}",
        delivered.len()
    );
    assert_eq!(
        field(delivered[0], "spawn_id="),
        spawn_id,
        "the delivered line names a DIFFERENT spawn than the start/end pair.\n\
         start:     {}\ndelivered: {}",
        starts[0],
        delivered[0]
    );
    assert!(
        delivered[0].contains("outcome=ok"),
        "the delivered line must read `outcome=ok`: {}",
        delivered[0]
    );
    assert!(
        field(delivered[0], "report_chars=")
            .parse::<usize>()
            .unwrap_or(0)
            > 0,
        "the delivered line reports no report size: {}",
        delivered[0]
    );

    // The END line reports the report's SIZE, so a delivered-but-empty report is distinguishable
    // from a real one without the log carrying the body.
    let chars = field(ends[0], "report_chars=");
    assert!(
        chars.parse::<usize>().unwrap_or(0) > 0,
        "the end line reports no report size: {}",
        ends[0]
    );

    // NEGATIVE: the child's prompt and its report body must not reach the log. Scoped to the two
    // new lines on purpose — the pre-existing `model request …` lines carry the request body by
    // design, and grading them here would fail #501 for a decision it did not make.
    for line in starts.iter().chain(ends.iter()) {
        assert!(
            !line.contains(CHILD_PROMPT_TOKEN),
            "the lifecycle line leaked the child's PROMPT: {line}"
        );
        assert!(
            !line.contains(CHILD_REPORT_TOKEN),
            "the lifecycle line leaked the child's REPORT: {line}"
        );
    }

    let _ = std::fs::remove_dir_all(&home);
}

/// The value of `key` on a debug line, up to the next space. Empty when the key is absent.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|token| token.strip_prefix(key))
        .unwrap_or("")
}
