//! #640 stage 3: the actuator's thinking mode is a per-RUN setting, proved on the SHIPPED binary.
//!
//! Before this, the mode could only come from `JACK_THINKING` — a *process* environment fact, so an
//! A/B whose arms differed in the actuator's reasoning needed two processes even though the arms were
//! otherwise identical runs of one binary. The `thinking` settings key makes the arm a property of the
//! **run**: the harness points the same binary at a different settings file.
//!
//! ## What is measured, and why it is not a proxy
//!
//! The measurement is the `thinking` field in the JSON body the CLI actually sends to the gateway.
//! That is the whole point of the stage — a resolved-but-unused value would leave every arm
//! byte-identical while looking configured, which is precisely the class of defect the architect's
//! note found in item 1. So each claim reads the wire, not a log line:
//!
//! * a settings file naming a mode **does** put that mode on the wire;
//! * the same binary with **no** settings key emits no `thinking` field at all — the pre-existing
//!   wire, byte for byte, which is what keeps every existing invocation unchanged;
//! * `JACK_THINKING` still answers when no settings key is configured (the escape hatch survives);
//! * the settings key **wins** over a conflicting `JACK_THINKING` (the precedence that makes an arm
//!   selectable per run rather than per process).
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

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

/// A loopback gateway that records every request body and ends the run on the first turn.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                // #838: the sufficiency judge consults this stub's own base URL. Answer and do NOT
                // record it — every assertion here reads `bodies.first()`, the run's FIRST request,
                // and a judge body recorded first would be read as that request. It carries no
                // `thinking` field at all (the consult is not a model turn), so the parse below
                // would report the setting as absent no matter what the run actually sent.
                //
                // A judge body is JSON with a `checks` payload; a model turn carries `messages`.
                // That shape test alone is not enough since #278: the judge rides the main route as
                // an ordinary `POST /v1/messages` carrying its own `messages`, so it passed as a
                // model turn and was recorded first. The forced `answer_checks` tool in the whole
                // request is the discriminator; the `/v1/judge` arm keeps a configured judge URL.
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
                log.lock().unwrap().push(body);
                respond(&mut sock, &sse_text("640-STAGE3-ACK"));
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-thinking-640-{}-{label}", std::process::id()));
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

/// Write the `thinking` settings key into the PROJECT layer (`<cwd>/.jack/settings.json`).
fn write_project_setting(home: &Path, mode: &str) {
    let dir = home.join(".jack");
    std::fs::create_dir_all(&dir).expect("project settings dir");
    std::fs::write(
        dir.join("settings.json"),
        format!("{{\"thinking\":{}}}", serde_json::to_string(mode).unwrap()),
    )
    .expect("write project settings");
}

/// The `thinking` value on the first request the run sent, if the body carries one.
fn thinking_on_wire(bodies: &[String]) -> Option<String> {
    let first = bodies.first().expect("the run made at least one request");
    let value: serde_json::Value = serde_json::from_str(first).expect("the body is JSON");
    value
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Drive one `--print` run and return the captured request bodies plus stderr.
///
/// `setting` writes the project `thinking` key; `env` sets `JACK_THINKING`. Both are optional, so a
/// cell can hold one, the other, both (to test precedence), or neither.
fn drive(label: &str, setting: Option<&str>, env: Option<&str>) -> (Vec<String>, String) {
    let home = scratch_home(label);
    if let Some(mode) = setting {
        write_project_setting(&home, mode);
    }
    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "640: stage 3 thinking setting",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-640-s3",
            "--max-turns",
            "2",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home);
    match env {
        Some(value) => {
            command.env("JACK_THINKING", value);
        }
        None => {
            command.env_remove("JACK_THINKING");
        }
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "{label}: the run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows, stderr)
}

/// POSITIVE: a settings file naming `disabled` puts `{"type":"disabled"}` on the wire.
///
/// This is the claim the stage exists for — the mode is chosen by the RUN, and it reaches the
/// request. On the Messages wire it rides `thinking.type`, which is the field read here.
#[test]
fn a_project_setting_puts_the_mode_on_the_wire() {
    let (rows, stderr) = drive("setting-disabled", Some("disabled"), None);
    assert_eq!(
        thinking_on_wire(&rows).as_deref(),
        Some("disabled"),
        "the `thinking` settings key must reach the request body. stderr: {stderr}"
    );
}

/// POSITIVE, the other direction: `enabled` is carried too, so the assertion above is not read off a
/// constant. A test that only ever saw one mode could pass with the field hard-coded.
#[test]
fn a_different_setting_mode_is_carried_verbatim() {
    let (rows, stderr) = drive("setting-enabled", Some("enabled"), None);
    assert_eq!(
        thinking_on_wire(&rows).as_deref(),
        Some("enabled"),
        "a different configured mode must be carried, not a default. stderr: {stderr}"
    );
}

/// NEGATIVE, the shipped default: with no settings key and no env, there is **no** `thinking` field.
///
/// This is what keeps every existing invocation byte-identical — the stage must not change a run that
/// configures nothing.
#[test]
fn no_setting_and_no_env_emits_no_thinking_field() {
    let (rows, stderr) = drive("neutral", None, None);
    assert_eq!(
        thinking_on_wire(&rows),
        None,
        "an unconfigured run must send no `thinking` field. stderr: {stderr}"
    );
}

/// The escape hatch survives: `JACK_THINKING` still answers when no settings key is configured.
///
/// Stage 3 adds a per-run override; it must not break the process-wide one that #597 shipped.
#[test]
fn the_env_escape_hatch_still_answers() {
    let (rows, stderr) = drive("env-only", None, Some("adaptive"));
    assert_eq!(
        thinking_on_wire(&rows).as_deref(),
        Some("adaptive"),
        "JACK_THINKING must still resolve when no settings key is set. stderr: {stderr}"
    );
}

/// PRECEDENCE: the settings key wins over a conflicting `JACK_THINKING`.
///
/// This is the whole mechanism of a per-run arm. If the env won, two arms of one harness mount would
/// still need two processes, which is the cost the stage removes.
#[test]
fn the_setting_wins_over_the_process_env() {
    let (rows, stderr) = drive("precedence", Some("disabled"), Some("enabled"));
    assert_eq!(
        thinking_on_wire(&rows).as_deref(),
        Some("disabled"),
        "the per-run setting must beat the process env. stderr: {stderr}"
    );
}
