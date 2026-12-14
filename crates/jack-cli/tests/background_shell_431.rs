//! #431 acceptance: a `run_in_background` **shell job** is dispatched, supervised, and relayed.
//!
//! Before #431 the `Bash` schema accepted `run_in_background` and the tool ignored it: the call
//! blocked for the command's whole duration, the tool description's "you'll be notified when it
//! finishes" was false, and a finished command never woke an idle lead. This test pins the fixed
//! behaviour at the surface the gap was reported on — the headless `-p` driver, which waits for
//! background work after its turn ends.
//!
//! The discriminating evidence is at the gateway, not in the transcript: a run must make a THIRD
//! lead request after the dispatch turn, and that request must carry the job's output tail. The
//! second request proves the tool returned before the command finished (the dispatch turn ends
//! while `sleep 3` is still running); the third proves the completion was relayed as its own turn.
//
// A default build has no live provider transport, so the shipped binary refuses before it can
// reach a turn; the behaviour under test exists only in a live build. Gated the same way its #306
// counterpart (`background_relay_306.rs`) is.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the background command prints. The relayed report must carry it.
const SHELL_OUTPUT: &str = "SHELL-DONE-431";
/// The dispatch turn's own answer, deliberately different from the relay's.
const FIRST_ANSWER: &str = "FIRST-431: started in the background, I will report back.";
const RELAY_ANSWER: &str = "RELAYED-431: the background command finished.";
/// The command: long enough that the dispatch turn is certainly over before it exits.
///
/// The sentinel is assembled at run time (`$(printf DONE)`) so the *command text* — which every
/// request echoes back inside the `tool_use` block — does not contain it. Only the job's real
/// output does, so "the body carries `SHELL_OUTPUT`" can only mean the output was relayed.
const COMMAND: &str = "sleep 3; echo SHELL-$(printf DONE)-431";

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

fn bash_background_turn() -> String {
    let input = serde_json::json!({
        "command": COMMAND,
        "description": "slow job",
        "run_in_background": true,
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"bash-a\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// The recorded lead requests, in arrival order, each with the instant it reached the server.
type LeadLog = Arc<Mutex<Vec<(String, Duration)>>>;

/// Serve the scripted gateway on loopback, recording each LEAD request body in order together
/// with the instant it arrived (relative to the server's start).
fn serve_gateway() -> (String, LeadLog) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: LeadLog = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
    let started = Instant::now();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
                // here too. Answer it as JSON and keep it out of `leads` entirely: that log is both
                // the script's index (`0` is the dispatch turn) and what the assertion scans, so a
                // judge row would shift the script AND look like a lead request that carried no work.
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
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push((body.clone(), started.elapsed()));
                    rows.len() - 1
                };
                let body_sse = match index {
                    0 => bash_background_turn(),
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
    let home = std::env::temp_dir().join(format!("jack-shell-431-{}-{label}", std::process::id()));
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
fn a_background_shell_job_is_dispatched_and_its_completion_is_relayed() {
    let (base_url, leads) = serve_gateway();
    let home = scratch_home("single");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "start the slow job in the background and report back",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-431",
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

    // The printed answer is the relay turn's, not the dispatch turn's.
    assert!(
        stdout.contains("RELAYED-431"),
        "the printed answer is the dispatch turn's (`FIRST-431`), so the shell job's completion \
         was never relayed (#431). stdout={stdout}\nstderr: {stderr}"
    );

    let rows = leads.lock().unwrap().clone();
    assert!(
        rows.len() >= 3,
        "the run made {} lead request(s); a relay turn needs a third (#431). stderr: {stderr}",
        rows.len()
    );
    // The dispatch turn must NOT have waited for the command: the second lead request has to
    // arrive well before `sleep 3` ends. A run that ignored `run_in_background` would still make
    // this request — but only after the command returned.
    let dispatch_gap = rows[1].1.saturating_sub(rows[0].1);
    assert!(
        dispatch_gap < Duration::from_millis(2500),
        "the dispatch turn took {dispatch_gap:?}, so the Bash call blocked on the command instead \
         of backgrounding it (#431)"
    );
    // The marker must exist ONLY in the job's real output. Every request echoes the `tool_use`
    // block, so a command that spells the sentinel would make the DISPATCH request satisfy the
    // predicate below — the first body carrying the marker would be the wrong one, and the
    // attribution check would then grade the dispatch turn. Measured here, not just argued in
    // the constant's comment.
    assert!(
        !COMMAND.contains(SHELL_OUTPUT),
        "the command text spells the sentinel, so the dispatch request — which echoes the \
         tool_use input — matches the relay predicate (#431): {COMMAND}"
    );
    // The relay's request carries the job's own output tail. The marker recurs in every request
    // after the output enters the transcript, so `find` is not a selection unless both ends are
    // pinned: nothing before the output exists can carry it (the command-text assert above, and
    // the timing bound: rows[1] was sent before `sleep 3` could print), and the body it lands in
    // is the THIRD lead request — the turn the scripted gateway answers with `RELAY_ANSWER`.
    // Index 2 is what the script makes it: reply 0 dispatches, reply 1 is the dispatch turn's
    // answer, reply 2 is the relay, so a run with fewer or reordered requests cannot satisfy this.
    let relay_index = rows
        .iter()
        .position(|(body, _)| body.contains(SHELL_OUTPUT))
        .unwrap_or_else(|| {
            panic!(
                "no lead request carried `{SHELL_OUTPUT}`, so the job's output never reached the \
                 lead (#431). bodies: {:?}",
                rows.iter().map(|(body, _)| body.len()).collect::<Vec<_>>()
            )
        });
    assert_eq!(
        relay_index, 2,
        "the marker first appears in lead request {relay_index}, not the relay turn (index 2, the \
         request the third scripted reply answers); an earlier body can only be an echo of the \
         output, and a later one means a request was made before the wake (#431)"
    );
    let relay = &rows[relay_index];
    assert!(
        relay.0.contains("[background shell"),
        "the relayed report is not attributed to a shell job (#431): {}",
        relay.0
    );

    let _ = std::fs::remove_dir_all(&home);
}
