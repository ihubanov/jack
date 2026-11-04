//! #467 acceptance: a `Monitor` armed in `-p` HOLDS the run open until the watch ends.
//!
//! Before #467 the `-p` end-of-run wait was `reports.is_empty() || tasks.running() > 0` and the
//! monitor sink deliberately registered nothing on the task registry, so that predicate was false
//! the instant the turn settled: the process exited and killed the script it had just promised to
//! watch. The tool result said "You will be woken with its output as it prints, and once more when
//! it exits" while nothing existed that could wake anyone — the false promise #381 was split on.
//!
//! The discriminating evidence is at the gateway, not in the transcript: a run must make a THIRD
//! lead request, and that request must carry the shell output (proving the run outlived the held
//! script) and say how the watch ended (proving the terminal event was relayed, not just the
//! window). A run that exits early cannot produce that request at all, and its shell output is
//! absent because the process died with the script.
//!
//! A default build has no live provider transport, so the shipped binary refuses before it can
//! reach a turn; the behaviour under test exists only in a live build. Gated the same way its #306
//! and #431 counterparts are (`background_relay_306.rs`, `background_shell_431.rs`).
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// What the monitored script prints. The relayed report must carry it.
const SHELL_OUTPUT: &str = "MONITOR-DONE-467";
/// The dispatch turn's own answer, deliberately different from the relay's.
const FIRST_ANSWER: &str = "FIRST-467: watching in the background, I will report back.";
const RELAY_ANSWER: &str = "RELAYED-467: the watch ended.";
/// The script: long enough that the dispatch turn is certainly over before it exits.
///
/// The sentinel is assembled at run time (`$(printf DONE)`) so the *command text* — which every
/// request echoes back inside the `tool_use` block — does not contain it. Only the script's real
/// output does, so "the body carries `SHELL_OUTPUT`" can only mean the output was relayed.
const SCRIPT: &str = "sleep 3; echo MONITOR-$(printf DONE)-467";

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

fn monitor_turn() -> String {
    let input = serde_json::json!({
        "description": "wait for the held script",
        "command": SCRIPT,
        "timeoutSeconds": 60,
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"monitor-a\",\"name\":\"Monitor\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// The recorded lead requests, in arrival order.
type LeadLog = Arc<Mutex<Vec<String>>>;

/// Serve the scripted gateway on loopback, recording each LEAD request body in order.
fn serve_gateway() -> (String, LeadLog) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: LeadLog = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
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
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push(body.clone());
                    rows.len() - 1
                };
                let body_sse = match index {
                    0 => monitor_turn(),
                    1 => text_turn(FIRST_ANSWER),
                    _ => text_turn(RELAY_ANSWER),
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

fn scratch_home(label: &str) -> std::path::PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-monitor-467-{}-{label}", std::process::id()));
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
fn a_monitor_armed_in_print_holds_the_run_open_until_the_watch_ends() {
    let (base_url, leads) = serve_gateway();
    let home = scratch_home("single");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "wait for the held script",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-467",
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

    let rows = leads.lock().unwrap().clone();
    assert!(
        rows.len() >= 3,
        "the run made {} lead request(s), so it never reached the relay turn — the monitor did \
         not hold `-p` open (#467)\nstdout: {stdout}\nstderr: {stderr}",
        rows.len()
    );

    // The FIRST_ANSWER dispatch turn was printed (no relay had happened yet), and the run ended
    // with the relay's answer — `-p` prints the final one.
    assert!(
        stdout.contains(RELAY_ANSWER),
        "the run did not end on the relay's answer, so no monitor report was folded\n\
         stdout: {stdout}"
    );

    // The relay request carries the script's bytes: the run outlived the held script, and the
    // output was relayed rather than lost when the process exited.
    let relay_body = &rows[rows.len() - 1];
    assert!(
        relay_body.contains(SHELL_OUTPUT),
        "the relay request does not carry the script's output ({SHELL_OUTPUT}), so the run did not \
         wait for the watch\nbody: {relay_body}"
    );

    // ...and it states how the watch ENDED. A mid-stream window alone would say `output`; only the
    // terminal event says `finished`, which is the notification the tool result promised.
    assert!(
        relay_body.contains("finished"),
        "the relayed report does not state that the watch ended, so only a mid-stream window \
         reached the lead\nbody: {relay_body}"
    );
}
