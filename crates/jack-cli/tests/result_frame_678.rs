//! #678 acceptance (ruling A, note 34987): a held run killed **after a completed turn** carries
//! exactly ONE `result` frame — the honest one, holding that turn's answer and the RUN-level
//! counts — and no second, synthesized stop frame.
//!
//! The ruling exists because the frame used to be written only after the settle and before exit,
//! so the window between "the turn answered" and "the process parked on the next stdin frame" held
//! nothing at all: a harness that kills a parked session at its limit captured no answer. The fix
//! writes the frame INSIDE the loop, before the park. That alone would be enough to break the other
//! half — a stop arriving while parked would then find a result already on the wire and, writing
//! its own `interrupted` frame, hand a last-frame reader (the benchmark adapter reads the last
//! frame) a truncated stop in place of the answer. So the flag: a stop after a completed turn stays
//! silent.
//!
//! Two assertions, and each reds for a different defect:
//!
//! 1. **Exactly one `result` frame.** Zero means the early emit never happened (the pre-fix tree).
//!    Two means the stop arm synthesized a second one — the defect the ruling forbids.
//! 2. **The frame is the ANSWER, with measured run-level counts** — not a stop. `subtype` must be
//!    `success`; `result` must be the turn's text; `num_turns` must be at least 1 (it is the run's
//!    own total: one completed call, so `1`) and `usage.input_tokens` must be a number, not the
//!    `null` no-measurement state. A stop frame carries an EMPTY `result`, so this is what
//!    separates the two frames on the wire.
//!
//! The park is the held loop's own blocking read of the next stdin frame — no background work is
//! needed to create it, and stdin is deliberately held open, since closing it would end the run
//! cleanly and leave nothing for the signal to interrupt.
//!
//! Exit status is **143** (128+SIGTERM), the same code `-p` gives a terminated run
//! (`turn.rs::stop_exit`): a killed trial must never exit 0, which a harness reads as success.
#![cfg(unix)]
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The completed turn's answer. A token, so "the frame carries the ANSWER" is checkable rather
/// than a shape a stop frame could also satisfy.
const ANSWER: &str = "ANSWER-678: the turn finished and its result is on the wire.";

/// One ordinary text turn: no tool call, so the run completes in a single model call and parks on
/// stdin immediately afterwards — the exact state the ruling describes.
fn text_turn(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":108,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":108,\"output_tokens\":3}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// Serve [`text_turn`] on loopback for every request. A thread per connection so a second request
/// (`-p`-style follow-up, or a retry) can never be serialised behind the first.
fn serve_text_gateway() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let served = Arc::new(AtomicBool::new(false));
    let served_seen = Arc::clone(&served);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let served_seen = Arc::clone(&served_seen);
            std::thread::spawn(move || {
                let mut request = [0u8; 65536];
                let n = sock.read(&mut request).unwrap_or(0);
                // #838: the judge rides this stub's own base URL when no judge URL is named, so its
                // POST arrives here too. Answer it as JSON and leave the script cursor alone — a
                // judge body must not set the "served" flag the assertions read.
                if String::from_utf8_lossy(&request[..n]).contains("POST /v1/judge") {
                    let r = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(r.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                served_seen.store(true, Ordering::SeqCst);
                let body = text_turn(ANSWER);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), served)
}

/// A per-call scratch config home with trust recorded. Unique per call because the tests in a
/// binary run concurrently and a shared directory would let one cleanup pull the ground out from
/// under a live child (#605).
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-result-frame-678-{}-{label}-{seq}",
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
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

fn user_line(text: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] },
    })
    .to_string()
}

/// Whether a `result` frame is on disk yet, tolerating a line still being written.
///
/// Used only while POLLING, so a half-written trailing line is "not yet" rather than a failure —
/// the child is writing to this file concurrently with these reads.
fn has_result(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .any(|v| v["type"] == "result")
}

/// The frames in `path`, split into `(json, raw)` pairs.
///
/// Read only AFTER the process is gone, so a torn line here is a real defect — the frames are
/// written line-at-a-time and flushed, so a partial line means the writer was cut mid-frame, which
/// is itself the failure this test would otherwise silently tolerate.
fn frames(path: &std::path::Path) -> Vec<(serde_json::Value, String)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let value: serde_json::Value = serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("a frame on disk is torn ({e}): {l}"));
            (value, l.to_string())
        })
        .collect()
}

#[test]
fn a_run_parked_after_a_completed_turn_and_killed_writes_exactly_one_result_frame() {
    let (base_url, served) = serve_text_gateway();
    let home = scratch_home("killed");
    let log = home.join("held.jsonl");

    // stdout is a real FILE: the shape a harness sees, and the one a killed run must still leave
    // its frames in. A pipe would let a reader lose the tail when the child dies mid-write.
    let out = std::fs::File::create(&log).expect("create stdout file");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-678",
            // The peer socket is per-pid by default and the held tests share this pid; an explicit
            // per-test path keeps them from binding the same socket concurrently.
            "--messaging-socket-path",
        ])
        .arg(home.join("held-678.sock"))
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-678")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out))
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack in held stream-json mode");

    // One user turn, and stdin STAYS OPEN: the held loop parks on the next frame once this turn
    // completes, which is the state the ruling is about.
    let mut stdin = child.stdin.take().expect("child stdin");
    stdin
        .write_all(format!("{}\n", user_line("answer the question")).as_bytes())
        .expect("write the user frame");
    stdin.flush().expect("flush the user frame");

    // Wait until the model answered, then until the completed turn's `result` frame is on disk.
    // Both gates are needed: the first proves the turn ran, the second proves the frame was written
    // BEFORE the park. Signalling before the frame landed would test the mid-turn case instead.
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !served.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let answered = served.load(Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !has_result(&log) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let frame_before_kill = has_result(&log);

    // Now kill it while it is parked. The frame above was written before this point, so the run is
    // in exactly the state the ruling describes.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "kill(SIGTERM) failed");

    // Bounded wait: the held peer arm tears down and exits promptly, but a regression that wedges
    // must fail the test rather than hang the suite.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut status = None;
    while Instant::now() < deadline {
        match child.try_wait().expect("try_wait") {
            Some(s) => {
                status = Some(s);
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    if status.is_none() {
        let _ = child.kill();
    }
    // `wait()` on EVERY path, so the handle is never left a zombie (clippy::zombie_processes). A
    // child `try_wait` already reaped answers from the cached status, so this costs nothing in the
    // ordinary case and is the reaping call itself on the wedge path.
    let status = status.or_else(|| child.wait().ok());
    drop(stdin);

    let seen = frames(&log);
    let raw: Vec<&str> = seen.iter().map(|(_, r)| r.as_str()).collect();
    let _ = std::fs::remove_dir_all(&home);

    assert!(
        answered,
        "no request reached the gateway within 120s, so no turn was ever answered and the \
         parked-after-a-turn claim is unproven. Frames: {raw:?}"
    );
    assert!(
        frame_before_kill,
        "the completed turn wrote no `result` frame before the process was killed while parked — \
         the frame still waits until after the settle, so a harness that kills a parked session \
         captures no answer (#678). Frames: {raw:?}"
    );
    let status = status
        .unwrap_or_else(|| panic!("jack did not exit within 60s of SIGTERM. Frames: {raw:?}"));

    // 1. THE RULING: exactly one result frame. Zero means the early emit is missing; two means a
    //    stop frame was synthesized over a turn that had already reported.
    let results: Vec<&(serde_json::Value, String)> =
        seen.iter().filter(|(v, _)| v["type"] == "result").collect();
    assert_eq!(
        results.len(),
        1,
        "a run parked after a completed turn and killed must carry EXACTLY ONE `result` frame — \
         got {} (the ruling forbids a second stop frame; zero means the early emit is missing). \
         Frames: {raw:?}",
        results.len()
    );
    let frame = results[0];

    // 2. And it is the ANSWER frame, with the run-level counts — not a truncated stop.
    assert_eq!(
        frame.0["subtype"], "success",
        "the surviving frame must be the completed turn's success, not a stop: {}",
        frame.1
    );
    assert!(
        frame.0["result"]
            .as_str()
            .unwrap_or_default()
            .contains("ANSWER-678"),
        "the surviving frame does not carry the completed turn's answer, so the consumer scored \
         something other than what the turn produced: {}",
        frame.1
    );
    let num_turns = frame.0["num_turns"]
        .as_u64()
        .unwrap_or_else(|| panic!("the result frame must carry `num_turns`: {}", frame.1));
    assert!(
        num_turns >= 1,
        "the frame reports `num_turns: 0` for a run that completed a call — the run-level count \
         did not reach the frame: {}",
        frame.1
    );
    let usage = frame
        .0
        .get("usage")
        .unwrap_or_else(|| panic!("the result frame must carry `usage`: {}", frame.1));
    assert!(
        usage["input_tokens"].as_u64().unwrap_or(0) >= 108,
        "the frame must carry the tokens the completed call was billed for (the scripted turn \
         reports 108 input tokens), not the `null`/zero no-measurement state: {}",
        frame.1
    );

    // 3. The kill is carried by the STATUS, not by a frame. 143 = 128+SIGTERM, the code `-p` gives
    //    a terminated run; a killed trial must never exit 0.
    assert_eq!(
        status.code(),
        Some(143),
        "a SIGTERMed held run must exit 143 (128+SIGTERM), the same code `-p` gives a terminated \
         run — exit 0 would read as success. Frames: {raw:?}"
    );
}
