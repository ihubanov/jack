//! #306 headless acceptance. The two headless surfaces are witnessed separately:
//!
//! - `-p` (the single-turn driver): the run does not exit while a background child is still
//!   working, and the printed answer is the relay turn's, not the dispatch turn's. After the
//!   #306 split this path is the core lane's loop, so the assertions here are the headless
//!   witness for it.
//! - `--input-format stream-json` (the held driver): a finished report is relayed in its OWN turn
//!   between stdin turns, and that relay request carries both the folded report and the shared
//!   relay instruction (the instruction is appended as a meta message, and the fold merges the
//!   report into it — so the two travel together).
//! - R5, the opt-in bound: `JACK_BACKGROUND_WAIT_SECS` is the ONLY way a headless run may drop a
//!   report, and when it fires the run must exit 1 with
//!   `error: background work was still running after N s; its report was not relayed`.
//!   The fail-path test drives a child that NEVER reports (its gateway request is held open), so
//!   the deadline is the only thing that can end the run — a late-but-successful child would let
//!   an ordinary completion stand in for the bound firing. Unset means unbounded, which the
//!   stream-json relay test exercises implicitly (it never sets the knob).
//!
//! The discriminating evidence is at the gateway, not in the transcript: a run must make a THIRD
//! lead request after the dispatch turn, and that request's body must carry the child's report.
//! A build without the relay loop ends after the second lead call — the child's work would
//! silently vanish with the process.
//!
//! The provider is a local mock gateway (`TcpListener` replaying scripted SSE), and the child's
//! reply is DELAYED so it necessarily finishes after the dispatch turn — otherwise a fast child
//! would be swept up by the dispatch turn itself and prove nothing about the wait.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHILD_REPORT: &str = "CHILD-306-REPORT: the parser drops empty input at the lexer.";
/// The first turn's own answer. Deliberately a DIFFERENT token from the relay's: if the run
/// prints turn one and exits, `RELAYED-306` is absent and the `-p` witness fails.
const FIRST_ANSWER: &str = "FIRST-306: it is running, I will report back.";
const RELAY_ANSWER: &str = "RELAYED-306: the child says the lexer drops empty input.";
/// The opener of `jack_core::BACKGROUND_RELAY_PROMPT` — the shared relay instruction. The prompt
/// is quoted here rather than imported so the assertion reads as the wire text the model sees.
const RELAY_INSTRUCTION_OPENER: &str = "A background teammate has finished";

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

/// Serve the scripted gateway on loopback. `child_delay` is how long the child's reply takes —
/// long enough that the dispatch turn is certainly over, so a relay can only come from the
/// run-end wait. `None` means the child NEVER reports: its request is held open for the life of
/// the test, so the only way the run can end is the opt-in wait bound firing.
/// Returns (base URL, lead request bodies in order).
fn serve_gateway(
    child_model: &'static str,
    child_delay: Option<Duration>,
) -> (String, Arc<Mutex<Vec<String>>>) {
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
                // #674: a spawn that NAMES a model makes the session fetch `GET /v1/models` before
                // spawning, so it can refuse a model this endpoint does not serve. That request
                // carries no body and is not a model turn: answering it as a JSON list keeps the
                // scripted lead turns on the script. Letting it fall through would consume turn 0
                // (the Agent dispatch) and shift every later answer by one.
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({
                        "data": [{ "id": "stub-lead-306" }, { "id": child_model }]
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
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
                // here too. Same rule as `/v1/models` above — answer it as the JSON it expects and
                // keep it off both the lead script and the `leads` log, which the tests INDEX
                // (`rows[2]`), so a judge body in the log would displace the row under test.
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
                let body_sse = if model == child_model {
                    match child_delay {
                        Some(delay) => {
                            std::thread::sleep(delay);
                            text_turn(CHILD_REPORT)
                        }
                        // A child that NEVER reports. Holding `sock` open (this thread sleeps) is
                        // the point: the request stays in flight, so the run cannot end by being
                        // told the child finished — only the opt-in bound can end it.
                        None => loop {
                            std::thread::sleep(Duration::from_secs(60));
                        },
                    }
                } else {
                    let index = {
                        let mut rows = log.lock().unwrap();
                        rows.push(body.clone());
                        rows.len() - 1
                    };
                    match index {
                        0 => agent_background_turn(child_model),
                        1 => text_turn(FIRST_ANSWER),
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

/// A per-test scratch config home. Distinct per test because the tests share one process id and
/// the trust recording plus the session file must not race.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-relay-306-{}-{label}", std::process::id()));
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

/// One held-session user frame on stdin.
fn held_frame() -> Vec<u8> {
    let frame = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": "find the parser bug and report back to me" }],
        },
    })
    .to_string();
    let mut bytes = frame.into_bytes();
    bytes.push(b'\n');
    bytes
}

#[test]
fn single_turn_run_waits_for_the_background_child_and_relays_its_report() {
    let child_model = "stub-child-306";
    let (base_url, leads) = serve_gateway(child_model, Some(Duration::from_millis(2000)));
    let home = scratch_home("single");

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
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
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

    // Text output prints the LAST turn's answer: the relay's, not the first turn's. The two
    // answers carry different tokens on purpose, so a run that prints turn one and exits leaves
    // `RELAYED-306` absent here.
    assert!(
        stdout.contains("RELAYED-306"),
        "the printed answer is the first turn's (`FIRST-306`), so the background report was never \
         relayed (#306). stdout={stdout}\nstderr: {stderr}"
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
    // The relay-instruction assert lives on the stream-json test below: this surface is the core
    // lane's loop after the #306 split, and that loop seeds its relay from the fold's own report
    // marker rather than appending `BACKGROUND_RELAY_PROMPT`.

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn held_stream_json_run_relays_a_report_between_turns() {
    let child_model = "stub-child-306";
    let (base_url, leads) = serve_gateway(child_model, Some(Duration::from_millis(2000)));
    let home = scratch_home("held");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-306",
            // The peer socket is per-pid by default, and the held tests share this process's pid;
            // an explicit per-test path keeps them from binding the same socket concurrently.
            "--messaging-socket-path",
        ])
        .arg(home.join("held-ok.sock"))
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // Deliberately NO `JACK_BACKGROUND_WAIT_SECS`: the default wait is unbounded, and the
        // child finishes on its own, so the wait must end because every report was relayed.
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack --input-format stream-json");

    {
        let stdin = child.stdin.as_mut().expect("held stdin");
        stdin.write_all(&held_frame()).expect("write frame");
    }
    // EOF ends the held session once the turn's background work has been settled.
    drop(child.stdin.take());

    let out = child.wait_with_output().expect("wait for held jack");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "held run exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert!(
        stderr.contains("relaying a background result"),
        "the held run never announced a relay turn (#306). stdout: {stdout}\nstderr: {stderr}"
    );
    // The relay turn's answer is emitted as a later turn on the stream.
    assert!(
        stdout.contains("RELAYED-306"),
        "the held run never emitted the relay turn's answer, so the report was dropped (#306). \
         stdout={stdout}\nstderr: {stderr}"
    );

    let rows = leads.lock().unwrap().clone();
    assert!(
        rows.len() >= 3,
        "the held run made {} lead request(s); a relay turn needs a third (#306). stderr: {stderr}",
        rows.len()
    );
    assert!(
        rows[2].contains("CHILD-306-REPORT"),
        "the relay turn does not carry the folded child report (#306): {}",
        rows[2]
    );
    assert!(
        rows[2].contains(RELAY_INSTRUCTION_OPENER),
        "the relay turn was not seeded with the shared relay instruction (#306): {}",
        rows[2]
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn an_opted_in_wait_bound_that_fires_exits_non_zero_and_says_the_report_was_not_relayed() {
    let child_model = "stub-child-306";
    // The child NEVER reports: its request is held open, so the opt-in bound is the only thing
    // that can end the run. A child that merely finishes late would let an unrelated completion
    // stand in for the deadline and prove nothing about the bound firing.
    let (base_url, leads) = serve_gateway(child_model, None);
    let home = scratch_home("bound");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-306",
            "--messaging-socket-path",
        ])
        .arg(home.join("held-bound.sock"))
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_BACKGROUND_WAIT_SECS", "1")
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack with an opted-in wait bound");

    {
        let stdin = child.stdin.as_mut().expect("held stdin");
        stdin.write_all(&held_frame()).expect("write frame");
    }
    drop(child.stdin.take());

    // #317/#582: the bound fires at 1 s, so a prompt run ends in a few seconds. Measuring it here
    // is what keeps a teardown wedge from passing as `ok`: at c2db9fd3 this same target took
    // 600.19 s because nothing cancelled the in-flight model request, and this test could not see
    // the difference (it asserted the exit code and the line, not the clock). The ceiling sits
    // far above real latency and far below the 600 s wedge so that CI load cannot flake it.
    const PROMPT_CEILING: Duration = Duration::from_secs(60);
    let started = Instant::now();
    let out = child.wait_with_output().expect("wait for bounded jack");
    let elapsed = started.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        elapsed < PROMPT_CEILING,
        "the run took {elapsed:?} to end after a 1 s bound fired; a prompt exit is expected and \
         ~600 s means teardown waited out the model request deadline instead of cancelling it \
         (#317/#582). stderr: {stderr}"
    );
    // R5: dropping a report can only be an opt-in, and it must never read as success. The contract
    // a driver keys on is the EXIT CODE and the REASON STRING, so assert both literally rather
    // than "non-zero" plus a substring — a run that failed for some other reason must not pass.
    assert_eq!(
        out.status.code(),
        Some(1),
        "the bounded run must exit 1 after dropping the report (#306 R5). \
         stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains(
            "error: background work was still running after 1 s; its report was not relayed"
        ),
        "the run did not print the bound's contract line (#306 R5). stderr: {stderr}"
    );
    // The bound fired before the child could report, so no relay turn was attempted.
    let rows = leads.lock().unwrap().clone();
    assert_eq!(
        rows.len(),
        2,
        "the bound fired but a relay turn still happened: {}",
        rows.len()
    );

    let _ = std::fs::remove_dir_all(&home);
}
