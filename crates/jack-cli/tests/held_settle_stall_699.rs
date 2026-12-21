//! #699 acceptance: a held-stdin turn whose background shell never ends must not hang the settle.
//!
//! Seen in the TB4 rerun on 0.2.4730: the agent's turn finished and its result was on the wire,
//! then Jack sat in `held-settle` for 5.5 h on a background shell that would never end. The stall
//! watcher had flagged it `cause=shell-silent` at 311 s and nothing acted on it, because
//! `relay_background` waits on `tasks.running() > 0`, a stalled shell is still live, and the only
//! bound was the opt-in `JACK_BACKGROUND_WAIT_SECS`.
//!
//! So this test deliberately does NOT set `JACK_BACKGROUND_WAIT_SECS`: the default wait is
//! unbounded, and the only thing that can end it is acting on the stall signal the watcher already
//! raised. The command prints nothing and never exits, so it can only ever be shell-silent.
//!
//! A live build is required for any turn to run at all, the same gate the #306/#431 neighbours use.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The dispatch turn's own answer, distinct from any relay answer so the transcript proves the
/// result made it to the wire before the settle was entered.
const FIRST_ANSWER: &str = "FIRST-699: started in the background, I will report back.";
/// A shell that never prints and never exits: nothing it does can end the settle on its own.
const COMMAND: &str = "sleep 300";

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
        "description": "never-ending job",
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

/// Serve the scripted gateway on loopback: turn 0 asks for the background shell, turn 1 answers
/// the dispatch turn, and anything after that answers with the same text (so a run that somehow
/// relayed something is not what is under test here).
fn serve_gateway() -> (String, Arc<Mutex<Vec<String>>>) {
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
                // #838: the judge rides the session's own base URL; answer it as JSON and keep it
                // out of `leads` so it cannot shift the script.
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
                    rows.push(body.clone());
                    rows.len() - 1
                };
                let body_sse = match index {
                    0 => bash_background_turn(),
                    _ => text_turn(FIRST_ANSWER),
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
    let home = std::env::temp_dir().join(format!("jack-settle-699-{}-{label}", std::process::id()));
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
            "content": [{ "type": "text", "text": "start the job in the background and report back" }],
        },
    })
    .to_string();
    let mut bytes = frame.into_bytes();
    bytes.push(b'\n');
    bytes
}

#[test]
fn a_stalled_background_shell_does_not_hold_the_held_settle_open() {
    let (base_url, _leads) = serve_gateway();
    let home = scratch_home("stall");

    // stdout/stderr go to FILES, not pipes: the background `sleep` inherits the child's fds, and
    // a pipe would then make `wait_with_output` block on a writer that never closes — the very
    // hang this test exists to catch, moved one layer up.
    let out_path = home.join("stdout.log");
    let err_path = home.join("stderr.log");
    let dbg_path = home.join("debug.log");
    let out_file = std::fs::File::create(&out_path).expect("create stdout log");
    let err_file = std::fs::File::create(&err_path).expect("create stderr log");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-699",
            "--messaging-socket-path",
        ])
        .arg(home.join("held-699.sock"))
        .arg("--debug-file")
        .arg(&dbg_path)
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The stall budget is an operator knob; 1 s makes the watcher raise `shell-silent`
        // promptly instead of after the 300 s default. Deliberately NO
        // `JACK_BACKGROUND_WAIT_SECS`: the default settle wait is unbounded, and acting on the
        // stall signal is what must end it.
        .env("JACK_STALL_SECS", "1")
        .env("JACK_TTFB_SECS", "1")
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack --input-format stream-json");

    {
        let stdin = child.stdin.as_mut().expect("held stdin");
        stdin.write_all(&held_frame()).expect("write frame");
    }
    // EOF ends the held session once the turn's background work has been settled.
    drop(child.stdin.take());

    // #699: the settle must be bounded by the stall signal, not by the 8 h outer timeout. The
    // ceiling sits far above the 1 s stall budget plus a build-machine's slack, and far below the
    // hang (5.5 h seen) that this test must refuse to pass as `ok`.
    const SETTLE_CEILING: Duration = Duration::from_secs(90);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll jack") {
            break status;
        }
        if started.elapsed() >= SETTLE_CEILING {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
            panic!(
                "the held settle never ended: a `shell-silent` background shell held the process \
                 for {:?} (#699). stderr: {stderr}",
                started.elapsed()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let elapsed = started.elapsed();
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let debug = std::fs::read_to_string(&dbg_path).unwrap_or_default();

    assert!(
        elapsed < SETTLE_CEILING,
        "the settle took {elapsed:?}; it must end on the stall flag, not on a timeout (#699). \
         stderr: {stderr}"
    );
    // The result reached the wire before the settle was entered — the reported shape: the answer
    // is done, only the settle hangs. This is an `exit_stage` line, which goes to the debug sink.
    assert!(
        debug.contains("held-settle-start"),
        "the run never entered the held settle, so this proves nothing about it (#699). \
         debug: {debug}\nstdout: {stdout}\nstderr: {stderr}"
    );
    // Acting on the stall signal is a dropped report, so it must never read as success — the same
    // R5 contract the opt-in bound keeps (`background_relay_306.rs`).
    assert_eq!(
        status.code(),
        Some(1),
        "a settle abandoned on a stalled shell must exit 1, not 0 (#699). \
         stdout: {stdout}\nstderr: {stderr}"
    );
    // The watcher's own verdict and the settle's action must both be legible in the trace.
    assert!(
        stderr.contains("cause=shell-silent"),
        "the stall watcher never flagged the shell `shell-silent`, so the settle could not have \
         acted on it (#699). stderr: {stderr}"
    );
    assert!(
        stderr.contains("was not relayed"),
        "the settle abandoned silently instead of saying the report was not relayed (#699). \
         stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
}
