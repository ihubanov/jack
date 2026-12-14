//! #383 clause 3: a background child's **finished** report survives a process restart.
//!
//! The window this witnesses is the one the transcript cannot cover: the child completed and its
//! report was deposited on the notification channel, then the process ended **before the lead's
//! next turn could fold it**. Today that report dies with the process and the resumed lead is told
//! the teammate "will not report" although the work is done.
//!
//! Both arms here drive the SHIPPED binary twice, in two separate processes, over one scratch
//! config home — no in-memory history is fabricated:
//!
//! 1. **Process 1** (`--print`, a real `Agent` tool call with `run_in_background`): the child's
//!    reply is delayed so it necessarily finishes after the dispatch turn, and the lead's RELAY
//!    request (the first one that would fold the report) is answered `HTTP 400` — a non-transient
//!    failure, so the run ends without ever persisting the folded report. That is exactly the gap:
//!    the transcript recorded the spawn, the report was deposited, and the process ended.
//! 2. **Process 2** (`--resume <id>`, a fresh gateway): the FIRST request it makes is the witness.
//!    - **arm A**: the report log is on disk → the request carries the child's report token and
//!      does NOT carry the "will not report" note.
//!    - **arm B (control)**: the report log is deleted before the restart → the same request
//!      carries the note and no report token. This is today's behaviour, and it is what makes
//!      arm A's assertion mean something.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

/// The child's own answer. Its token is the report the resumed lead must be able to read.
const CHILD_REPORT: &str = "CHILD-383-REPORT: the lexer drops empty input.";
/// The dispatch turn's answer: the lead acknowledges the spawn and the child runs on.
const FIRST_ANSWER: &str = "FIRST-383: the helper is running, I will report back.";
/// The opener of the #253 resume note — the text arm B must carry instead of the report.
const TEAMS_ENDED_OPENER: &str = "will not report";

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
        "description": "find the lexer bug",
        "prompt": "Find why the lexer drops empty input.",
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

/// A loopback gateway that replays scripted SSE and records the **lead** request bodies in order.
///
/// `fail_relay_at`: when set, the lead request with that index is answered `HTTP 400` instead of a
/// turn — a non-transient provider failure, which is how the first process is made to end while a
/// finished report is still unfolded (the #383 window, reproduced without killing anything).
fn serve_gateway(
    child_model: &'static str,
    child_delay: Duration,
    fail_relay_at: Option<usize>,
    spawn_first: bool,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #674: a spawn that NAMES a model makes the session fetch `GET /v1/models` before
                // spawning, so it can refuse a model this endpoint does not serve. That request
                // carries no body, so it matches no child route below and would be recorded as a
                // LEAD request and answered with the dispatch turn — shifting every later answer
                // by one, which is exactly the report this test is about losing. Answer it as the
                // JSON list it asks for and leave the log untouched: it is not a model turn, so no
                // assertion should count it.
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({
                        "data": [{ "id": "stub-lead-383" }, { "id": child_model }]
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
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let model = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or_default();
                // #838: the sufficiency judge consults this stub's own base URL, and
                // `JACK_VERIFY_GATE=0` does not stop the consult — only the verdict's effect.
                // Answer it and leave the log untouched, for the same reason `GET /v1/models` is
                // excused above: the routes below are chosen by the recorded row's INDEX, so a
                // judge body recorded as a row shifts `fail_relay_at` onto the consult and leaves
                // `rows[0]` (what the resume arm asserts on) as the consult rather than the model's
                // first request.
                //
                // A judge body is JSON with a `checks` payload and no `model`; a model turn is SSE
                // carrying `messages`. That shape test alone is not enough since #278: the judge
                // rides the main route as an ordinary `POST /v1/messages` carrying its own
                // `messages`, so it passed as a model turn and took a row. The forced
                // `answer_checks` tool in the whole request is the discriminator; the `/v1/judge`
                // arm keeps an explicitly configured judge URL.
                if text.contains("answer_checks") || text.contains("/v1/judge") {
                    let verdict = "{}";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{verdict}",
                        verdict.len()
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if model == child_model {
                    // The delay is the point: the child must finish AFTER the dispatch turn, so
                    // its report can only be folded by the relay turn.
                    std::thread::sleep(child_delay);
                    respond(&mut sock, "text/event-stream", &text_turn(CHILD_REPORT));
                    return;
                }
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push(body.clone());
                    rows.len() - 1
                };
                if Some(index) == fail_relay_at {
                    respond(
                        &mut sock,
                        "application/json",
                        "{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\
                         \"message\":\"383: the relay turn is not allowed to answer\"}}",
                    );
                    return;
                }
                let sse = match index {
                    0 if spawn_first => agent_background_turn(child_model),
                    _ => text_turn(FIRST_ANSWER),
                };
                respond(&mut sock, "text/event-stream", &sse);
            });
        }
    });
    (format!("http://{addr}"), leads)
}

fn respond(sock: &mut std::net::TcpStream, content_type: &str, body: &str) {
    let status = if content_type == "application/json" {
        "HTTP/1.1 400 Bad Request"
    } else {
        "HTTP/1.1 200 OK"
    };
    let response = format!(
        "{status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A per-test scratch config home, trusted once so the turn is not refused by the workspace gate.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-report-383-{}-{label}", std::process::id()));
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

/// Every `<id>.reports.ndjson` under the scratch home's project dirs.
fn report_logs(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let projects = home.join("projects");
    let Ok(dirs) = std::fs::read_dir(&projects) else {
        return found;
    };
    for entry in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".reports.ndjson"))
            {
                found.push(path);
            }
        }
    }
    found
}

/// Process 1: a real spawn whose child completes, then a relay turn that cannot answer. The
/// session id it writes is the one the second process resumes.
///
/// Exits non-zero on purpose: the relay turn's provider failure is what ends the process with the
/// finished report still unfolded — the state #383 is about. A successful exit would mean the
/// report was folded AND persisted, which would make the second process's assertion vacuous.
fn run_the_gap(home: &Path, session_id: &str) {
    let child_model = "stub-child-383";
    let (base_url, _leads) = serve_gateway(child_model, Duration::from_millis(1500), Some(2), true);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "spawn a helper to find the lexer bug",
            "--session-id",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-383",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: these scripted stubs have no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "the relay turn was scripted to fail; a success means the report was folded and \
         persisted, so the restart would prove nothing. stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("error: provider"),
        "expected the scripted provider failure to end the run. stderr: {stderr}"
    );
}

/// Process 2: resume the session and return the FIRST lead request body it sends.
fn resume_and_capture_first_request(home: &Path, session_id: &str) -> String {
    let (base_url, leads) = serve_gateway("stub-child-383", Duration::ZERO, None, false);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "what did the helper find?",
            "--resume",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-383",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: these scripted stubs have no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print --resume");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let rows = leads.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "the resumed run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    rows[0].clone()
}

#[test]
fn a_finished_report_is_read_by_the_resumed_lead() {
    let home = scratch_home("arm-a");
    let session_id = "11111111-1111-4111-8111-111111111111";
    run_the_gap(&home, session_id);

    // The child finished, so its report is on this session's durable log — that file IS the fix's
    // write half, witnessed before the restart.
    let logs = report_logs(&home);
    assert_eq!(logs.len(), 1, "one session log per session: {logs:?}");
    let log_text = std::fs::read_to_string(&logs[0]).expect("read the report log");
    assert!(
        log_text.contains(CHILD_REPORT),
        "the finished report was never persisted; log: {log_text}"
    );

    let first = resume_and_capture_first_request(&home, session_id);
    assert!(
        first.contains(CHILD_REPORT),
        "the resumed lead's first request does not carry the finished report — it was lost with \
         the previous process. request: {first}"
    );
    assert!(
        !first.contains(TEAMS_ENDED_OPENER),
        "the report is present, so the same request must not also call the teammate lost. \
         request: {first}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn without_the_log_the_resumed_lead_is_still_told_will_not_report() {
    // The control arm: the identical two-process run, with the durable log removed before the
    // restart. This is today's behaviour, and it is what makes arm A's assertion discriminating —
    // both arms end with the same transcript; only the log differs.
    let home = scratch_home("arm-b");
    let session_id = "22222222-2222-4222-8222-222222222222";
    run_the_gap(&home, session_id);

    for log in report_logs(&home) {
        std::fs::remove_file(&log).expect("remove the report log");
    }

    let first = resume_and_capture_first_request(&home, session_id);
    assert!(
        first.contains(TEAMS_ENDED_OPENER),
        "without the log the resumed lead must be told the teammate will not report. \
         request: {first}"
    );
    assert!(
        !first.contains(CHILD_REPORT),
        "and the lost report must not appear from nowhere. request: {first}"
    );
    let _ = std::fs::remove_dir_all(&home);
}
