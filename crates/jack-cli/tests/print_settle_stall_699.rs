//! #699 note 3 acceptance: the `-p` settle must not hang on a silent background shell either.
//!
//! #699/#703 fixed the HELD driver: `relay_background` (turn.rs:2100) now acts on the
//! `shell-silent` flag the stall watcher had already raised. The `-p` driver (`run_turn`) has the
//! same unbounded wait one function away. Its end-of-run loop parks on `prep.relay_wake`
//! (turn.rs:1672-1749) while `prep.tasks.running() > 0`, and `tasks.running()` counts a `Stalled`
//! entry as live (`TaskStatus::is_live` = Running | Stalled | Settled). Nothing in that loop reads
//! a deadline: `JACK_BACKGROUND_WAIT_SECS` is consulted only inside `relay_background`, and the
//! note-2 hard cap bounds the held settle, not this one. So a background shell that prints nothing
//! and never exits holds `-p` open forever once its answer turn is done.
//!
//! This is the shape the TB4 trials hit (result on the wire, settle parked for hours), so the RED
//! is the same: a turn whose result frame reached stdout, then a process that never exits. The
//! command prints nothing and never ends, so it can only ever be `shell-silent`.
//!
//! A live build is required for any turn to run at all — the gate its #306/#431/#529/#699
//! neighbours use.
#![cfg(feature = "live-transport")]

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The dispatch turn's own answer, distinct from anything a relay would produce, so the result
/// frame on stdout proves the ANSWER turn completed before the settle was entered.
const FIRST_ANSWER: &str = "FIRST-699-PRINT: started in the background, I will report back.";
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

/// Serve the scripted gateway on loopback: request 0 asks for the background shell, request 1
/// answers the dispatch turn. A relay turn cannot happen here — the shell never reports — so any
/// further request answers with the same text.
fn serve_gateway() -> String {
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
                    rows.push(body);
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
    format!("http://{addr}")
}

/// A scratch config home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate. Unique per call (label + counter) so a leftover directory can never be
/// reused by a later run.
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("jack-print-settle-699-{}-{label}-{seq}", std::process::id());
    let home = std::env::temp_dir().join(name);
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
fn a_stalled_background_shell_does_not_hold_the_print_settle_open() {
    let base_url = serve_gateway();
    let home = scratch_home("stall");

    // stdout/stderr go to FILES, not pipes: the background `sleep` inherits the child's fds, and a
    // pipe would then make `wait_with_output` block on a writer that never closes — the very hang
    // this test exists to catch, moved one layer up.
    let out_path = home.join("stdout.log");
    let err_path = home.join("stderr.log");
    let dbg_path = home.join("debug.log");
    let out_file = std::fs::File::create(&out_path).expect("create stdout log");
    let err_file = std::fs::File::create(&err_path).expect("create stderr log");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "start a long running job in the background and report back",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-699-print",
            "--debug-file",
        ])
        .arg(&dbg_path)
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The stall budget is an operator knob; 1 s makes the watcher raise `shell-silent` promptly
        // instead of after the 300 s default. `JACK_BACKGROUND_WAIT_SECS` is DELIBERATELY UNSET:
        // this test is the `-p` driver's STALL arm, so the only thing that may end the settle here
        // is the watcher's verdict — the `-p` park ALSO reads a deadline now (`background_wait()`
        // and `settle_cap()`, turn.rs:1723-1725), and with the opt-in unset the effective bound is
        // the 300 s cap, far above this test's ceiling. The `-p` HARD-CAP arm is the separate
        // `print_settle_cap_699.rs`.
        .env("JACK_STALL_SECS", "1")
        .env("JACK_TTFB_SECS", "1")
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack --print --output-format stream-json");

    // #699 note 3: the `-p` settle must be bounded by acting on the stall signal, not by an outer
    // timeout. The ceiling sits far above the 1 s stall budget plus a build machine's slack, and
    // far below the unbounded hang this test must refuse to pass as `ok`.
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
                "the `-p` settle never ended: a `shell-silent` background shell held the process \
                 for {:?} (#699 note 3). stderr: {stderr}",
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
        "the settle took {elapsed:?}; it must end on the stall flag, not on a timeout (#699 note \
         3). stderr: {stderr}"
    );
    // The answer turn completed and its terminal frame reached the stream before the settle was
    // entered — the reported shape (the turn is done, only the settle hangs). Parsed rather than
    // grepped so the JSON escaping of the frame cannot hide it.
    //
    // The frame's PRESENCE is the proof, not its `result` text: a background-shell turn\'s stop gate
    // ends it `watcher_waiting` with no second model call, so the terminal frame this scripted stub
    // produces carries an empty `result`. `#678` writes that frame (turn.rs:1633-1645) before the
    // park, which is exactly the ordering this assertion is about.
    let result_frame = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|frame| frame["type"] == "result");
    assert!(
        result_frame.is_some(),
        "the terminal result frame never reached stdout, so this proves nothing about the settle \
         (#699 note 3). stdout: {stdout}\nstderr: {stderr}"
    );
    // ...and the background shell really was dispatched by this run: the tool_result naming the
    // background id is what makes the parked task the one this test is about.
    assert!(
        stdout.contains("Command running in background"),
        "the background shell was never dispatched, so this proves nothing about the settle \
         (#699 note 3). stdout: {stdout}\nstderr: {stderr}"
    );
    // The same moment read from the debug sink: `result-write` closes the terminal frame write the
    // loop performs before it parks (turn.rs:1633-1645).
    assert!(
        debug.contains("stage=result-write ms="),
        "the run never framed its answer before settling, so this proves nothing about the settle \
         (#699 note 3). debug: {debug}\nstdout: {stdout}\nstderr: {stderr}"
    );
    // Acting on the stall signal is a dropped report, so it must never read as success — the same
    // R5 contract the held settle's stall arm and its opt-in bound keep.
    assert_eq!(
        status.code(),
        Some(1),
        "a `-p` settle abandoned on a stalled shell must exit 1, not 0 (#699 note 3). \
         stdout: {stdout}\nstderr: {stderr}"
    );
    // The watcher's own verdict and the settle's action must both be legible in the trace.
    assert!(
        stderr.contains("cause=shell-silent"),
        "the stall watcher never flagged the shell `shell-silent`, so the settle could not have \
         acted on it (#699 note 3). stderr: {stderr}"
    );
    assert!(
        stderr.contains("was not relayed"),
        "the settle abandoned silently instead of saying the report was not relayed (#699 note 3). \
         stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
}
