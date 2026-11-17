//! #605 acceptance — `stream-json` frames reach a pipe WHILE the run is going, so a kill mid-run
//! loses at most the line in flight.
//!
//! The defect: in the `jack-flash-full` TB harness every timed-out trial's `agent/jack.txt` held
//! only the two startup warnings — zero stream-json events and zero `tool_use` — while every
//! completed trial's log held the whole frame group. That separation was not flakiness: `-p` wired
//! no observer at all and printed the entire group from one `emit_turn` call **after** the turn loop
//! returned, through `println!`, which block-buffers when stdout is a pipe. A run killed at its
//! timeout therefore wrote nothing, and the trials that most needed a diagnosis were exactly the
//! ones that left no record.
//!
//! This test reproduces the harness's shape: a gateway that answers the first call, then holds the
//! next one open forever (the harness's "agent is still working when the timeout fires"), the child
//! piped through a reader, and a `SIGKILL` on the child. What the reader already holds must include
//! the frames emitted BEFORE the kill — the `system`/`init` preamble first of all, which is written
//! before the loop even starts.
//!
//! Why `SIGKILL`: it cannot be caught, so it defeats any exit-time flush. If the frames are on the
//! pipe while the run is alive, the test passes; if they were only ever buffered, it fails.
#![cfg(all(feature = "live-transport", unix))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// A gateway that answers the FIRST request and then holds every later one open forever.
///
/// The first answer lets the run reach a real turn (so `system`/`init` and an `assistant` frame are
/// produced); the held second request is what a harness timeout kills during.
fn serve_then_hang(reply: &str) -> String {
    let body = format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{reply}\"}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        let mut first = true;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            if first {
                first = false;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            } else {
                // Hold this request open, and park the thread: the run is now "still working".
                std::thread::sleep(Duration::from_secs(600));
            }
        }
    });
    format!("http://{addr}")
}

/// A scratch config home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate.
fn scratch_home(tag: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-kill-605-{tag}-{}", std::process::id()));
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
fn frames_reach_the_pipe_before_the_run_is_killed() {
    let base_url = serve_then_hang("working");
    let home = scratch_home("kill");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "do the thing",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "88888888-8888-4888-8888-888888888888",
            "--model",
            "stub-605",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-605")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack --print --output-format stream-json");

    let stdout = child.stdout.take().expect("child stdout");
    // Read the pipe on a thread and report each frame as it ARRIVES, so the assertion is about what
    // was on the pipe while the process lived — not about what survived an exit-time flush.
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    // Collect frames until the `system`/`init` preamble has arrived, bounded so a regression that
    // writes nothing fails instead of hanging the suite.
    let mut seen: Vec<String> = Vec::new();
    let mut saw_init = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(line) => {
                seen.push(line.clone());
                if line.contains(r#""type":"system""#) && line.contains(r#""subtype":"init""#) {
                    saw_init = true;
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // THE discrimination: kill the run the way the harness does, WITHOUT letting it exit cleanly.
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        saw_init,
        "the `system`/`init` preamble must reach a PIPED stdout while the run is still alive — a \
         killed run that writes nothing leaves the harness an empty log (#605). Frames seen: \
         {seen:?}"
    );

    // Everything already read must be complete JSON lines: a partial flush would leave a torn frame,
    // and losing "at most the line in flight" means the frames BEFORE the kill are intact.
    for line in &seen {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("a frame reached the pipe torn ({e}): {line}"));
    }

    let _ = std::fs::remove_dir_all(&home);
}
