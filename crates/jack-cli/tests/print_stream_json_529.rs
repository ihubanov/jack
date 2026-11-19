//! #529 acceptance — the plain `-p` stream-json path emits the documented FRAME GROUP, not one
//! `result` line.
//!
//! The defect: `jack -p --output-format stream-json --verbose "say OK"` printed ONE line, the
//! `result` record, exactly like `--output-format json`. A consumer reading the stream to learn
//! `tools`/`model`/`slash_commands` from `system`/`init`, or to observe the `assistant` frame, got
//! neither — and because a lone `result` is still valid JSONL, the truncation was invisible.
//!
//! The contract is Jack's own, documented twice:
//!
//! * `docs/spec/tui/stream-json.md` §2/§3 — one JSON object per line, `system`/`init` →
//!   `assistant` → `result`/`success`;
//! * `conformance/fixtures/tui/stream-json.jsonl` — the capture of that 3-line sequence (read-only
//!   here; this test never edits a capture).
//!
//! The held-session path (`--input-format stream-json`) already emitted the group; this pins the
//! PLAIN `-p` path to the same sequence, through the same emitter. The provider is a loopback
//! scripted gateway, so the suite needs no egress and no live model.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Serve one scripted text answer on every connection until the test process exits.
fn serve_one_answer(reply: &str) -> String {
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
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A scratch config home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate (the same opt-in path the shipped binary gives a user).
///
/// Unique per CALL, not per process: both tests in this binary run concurrently, so a
/// process-keyed directory let one test's `remove_dir_all` pull the ground out from under the
/// other's live child, which then died with `session: No such file or directory` (#605). The
/// label separates the tests and the counter separates two calls even from the same label.
///
/// The prune is for a leftover, not for a live peer: a run that panics before its cleanup leaves
/// its directory behind, and a recycled pid plus the same label and counter could name it again —
/// so the reused name starts empty instead of inheriting a stale trust record and session file.
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("jack-print-stream-529-{}-{label}-{seq}", std::process::id());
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
fn plain_print_stream_json_emits_the_documented_frame_group() {
    let base_url = serve_one_answer("OK");
    let home = scratch_home("group");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "say OK",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "99999999-9999-4999-8999-999999999999",
            "--model",
            "stub-529",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-529")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print --output-format stream-json");

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&home);
    assert!(out.status.success(), "jack failed: stderr={stderr}");

    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    // THE discriminator: before #529 this was 1 (the `result` line alone). Asserting the COUNT
    // first makes the truncation legible instead of letting the per-frame checks below pass on a
    // stream that merely happens to end with `result`.
    assert_eq!(
        lines.len(),
        3,
        "a plain `-p --output-format stream-json` run must emit the documented 3-line group \
         (`docs/spec/tui/stream-json.md` §2/§3) — system/init, assistant, result. Got:\n{stdout}"
    );

    let frames: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("line is not JSON ({e}): {l}")))
        .collect();
    let types: Vec<&str> = frames
        .iter()
        .map(|f| f["type"].as_str().unwrap_or("<missing>"))
        .collect();
    assert_eq!(
        types,
        vec!["system", "assistant", "result"],
        "the frame ORDER is the contract (`stream-json.jsonl`): system/init leads, result is \
         terminal. Got: {stdout}"
    );

    // 1. `system`/`init` — the preamble a consumer reads to learn the session's capabilities.
    let init = &frames[0];
    assert_eq!(
        init["subtype"], "init",
        "the system frame is the init preamble"
    );
    assert!(
        init["tools"].is_array(),
        "init must carry the advertised tool list: {init}"
    );
    assert_eq!(
        init["session_id"], "99999999-9999-4999-8999-999999999999",
        "init carries the session id the other frames repeat: {init}"
    );

    // 2. `assistant` — the model turn's content-block array.
    let assistant = &frames[1];
    assert_eq!(
        assistant["message"]["role"], "assistant",
        "the assistant frame carries a message: {assistant}"
    );
    assert_eq!(
        assistant["message"]["content"][0]["text"], "OK",
        "the assistant frame carries the turn's text: {assistant}"
    );

    // 3. `result`/`success` — the terminal summary, echoing the same text.
    let result = &frames[2];
    assert_eq!(result["subtype"], "success", "a real answer is a success");
    assert_eq!(
        result["is_error"].as_bool(),
        Some(false),
        "a success is not an error: {result}"
    );
    assert_eq!(
        result["result"], "OK",
        "result echoes the final assistant text: {result}"
    );
    assert_eq!(
        result["session_id"], init["session_id"],
        "all three frames name the same session"
    );
}

/// A gateway that answers the FIRST request and then holds every later one open.
///
/// #605's counterpart to [`serve_one_answer`]: the first answer lets the run reach a real turn (so
/// `system`/`init` and an `assistant` frame are produced); the held second request is what a
/// harness timeout kills during.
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
                // Hold this request open and park the thread: the run is now "still working", which
                // is the state a benchmark harness times out and kills.
                std::thread::sleep(std::time::Duration::from_secs(600));
            }
        }
    });
    format!("http://{addr}")
}

/// A gateway that accepts a request and NEVER answers, plus a flag that flips once one has ARRIVED.
///
/// [`serve_then_hang`] is wrong for the #621 arm: it answers the first request with a complete
/// `message_stop`/`end_turn`, so the agent loop has its final answer, issues no second request, and
/// the run finishes in ~37 ms. A SIGTERM sent after that lands on a process that is already
/// exiting, and the frame it then reads is the ordinary success one — which is precisely how the
/// first version of the #621 test passed its own assertions on the wrong code path.
///
/// Holding the socket with no response parks the run waiting for response HEADERS, the one state
/// only the run's own cancel token can interrupt (same shape as `print_sigint_329`'s
/// `serve_silent_gateway`). The returned flag makes the signal PROVABLY mid-flight rather than
/// merely late: it flips when a request has actually landed, so a signal is never sent blind.
fn serve_silent_gateway() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent gateway");
    let addr = listener.local_addr().expect("silent gateway addr");
    let arrived = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&arrived);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                if sock.read(&mut buf).unwrap_or(0) > 0 {
                    seen.store(true, Ordering::SeqCst);
                }
                // Never answer, never close: park with the socket held.
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            });
        }
    });
    (format!("http://{addr}"), arrived)
}

/// #605 acceptance — frames reach a PIPED stdout WHILE the run is going, so a kill mid-run loses at
/// most the line in flight.
///
/// The defect: in the `jack-flash-full` TB harness every timed-out trial's `agent/jack.txt` held
/// only the two startup warnings — zero stream-json events, zero `tool_use` — while every completed
/// trial's log held the whole frame group. All 13 timed-out trials were byte-identical (2,317
/// bytes, 9+ exactly), which is not what a lazy flush looks like: a buffer that is merely flushed
/// too late loses events *sometimes*, but this was structural. `-p` wired no observer at all and
/// printed the entire group from one `emit_turn` call **after** the turn loop returned, through
/// `println!`, which block-buffers on a pipe.
///
/// This test reproduces the harness's shape: the gateway answers once then hangs, the child's stdout
/// is piped through a reader, and the child is `SIGKILL`ed. `SIGKILL` cannot be caught, so it
/// defeats any exit-time flush: if the frames are on the pipe while the run is alive the test
/// passes; if they were only ever buffered, it fails.
#[test]
fn frames_reach_the_pipe_before_the_run_is_killed() {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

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
    // was on the pipe while the process lived, not about what survived an exit-time flush.
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    // Collect frames until the `system`/`init` preamble arrives, bounded so a regression that writes
    // nothing fails instead of hanging the suite.
    let mut seen: Vec<String> = Vec::new();
    let mut saw_init = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(line) => {
                let is_init =
                    line.contains(r#""type":"system""#) && line.contains(r#""subtype":"init""#);
                seen.push(line);
                if is_init {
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
    let _ = std::fs::remove_dir_all(&home);

    assert!(
        saw_init,
        "the `system`/`init` preamble must reach a PIPED stdout while the run is still alive — a \
         killed run that writes nothing leaves the harness an empty log (#605). Frames seen: \
         {seen:?}"
    );

    // What was read must be complete JSON: losing "at most the line in flight" means the frames
    // BEFORE the kill are intact, not torn.
    for line in &seen {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("a frame reached the pipe torn ({e}): {line}"));
    }
}

/// #621 acceptance — a **SIGTERM**-killed `-p` run still writes a terminal `result` frame, with the
/// per-run graph summary attached.
///
/// The defect: half the trials in the planner-only A/B are TIMEOUTS, and a harness timeout sends
/// `SIGTERM`. That signal belonged to the `sage_node` watcher, which detached the node and
/// re-raised, so the turn loop never unwound and `emit_result` never ran. The trial's log held the
/// `system`/`init` and `assistant` frames (#605) and then simply stopped — no `result`, therefore no
/// `graph_counts`. "The planner never fired" and "nothing reported it" were indistinguishable, which
/// is exactly what #612 set out to fix and could not, because the frame was missing rather than zero.
///
/// The discrimination here is the SIGNAL, not a clean exit: the gateway holds the first request
/// open without ever answering, so the run parks waiting for response headers — the one state only
/// the run's own cancel token can interrupt. The child is `SIGTERM`ed while provably parked there.
/// A run that dies of the signal writes no `result` line and fails this test; a run that returns
/// through the driver reports its counts and exits **143**. `SIGKILL` is deliberately NOT used — it
/// cannot be caught, so no implementation could pass, and #605's test already pins that arm.
#[cfg(unix)]
#[test]
fn a_sigtermed_run_still_reports_its_graph_counts() {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let (base_url, arrived) = serve_silent_gateway();
    let home = scratch_home("sigterm");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "do the thing",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "99999999-9999-4999-8999-999999999999",
            "--model",
            "stub-621",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-621")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack --print --output-format stream-json");

    let stdout = child.stdout.take().expect("child stdout");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    // Wait until the run is PROVABLY MID-FLIGHT: a request has reached the silent gateway, so the
    // child is parked waiting for response headers. An `assistant` frame is NOT waited for — this
    // gateway never answers, so none can arrive; the `arrived` flag is the real in-flight witness
    // and is why the signal is never sent blind (the bug that made the first version read a
    // naturally-written success frame).
    let mut seen: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !arrived.load(Ordering::SeqCst) {
        // Drain the pipe so the frames that DO arrive stay available to the assertions below, but
        // do not block on them.
        while let Ok(line) = rx.try_recv() {
            seen.push(line);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        arrived.load(Ordering::SeqCst),
        "no request reached the gateway within 60s, so the run never left startup — a signal here \
         would not prove the mid-run case. Frames seen: {seen:?}"
    );

    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "kill(SIGTERM) failed");

    // THE assertion: the terminal frame must now arrive on the pipe, AFTER the signal, while the
    // process is unwinding. A run that dies of SIGTERM produces no `result` line at all.
    let mut terminal: Option<String> = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(line) => {
                if line.contains(r#""type":"result""#) {
                    terminal = Some(line);
                    break;
                }
                seen.push(line);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().expect("wait jack");
    let _ = std::fs::remove_dir_all(&home);

    let Some(terminal) = terminal else {
        panic!(
            "a SIGTERMed `-p` run wrote no terminal `result` frame, so a timed-out trial reports no \
             `graph_counts` at all — the #621 defect. Frames seen: {seen:?}"
        );
    };
    let frame: serde_json::Value = serde_json::from_str(&terminal)
        .unwrap_or_else(|e| panic!("the terminal frame is torn ({e}): {terminal}"));

    // The summary is what the ticket is about: present, with both counts, on a KILLED run.
    let counts = frame
        .get("graph_counts")
        .unwrap_or_else(|| panic!("the terminal frame carries no `graph_counts`: {terminal}"));
    assert!(
        counts.get("planner_inferences").is_some() && counts.get("worker_runs").is_some(),
        "`graph_counts` must carry both counts (zeros included), got: {counts}"
    );

    // …and it must not read as an answer. A truncated turn is an error, never a success.
    assert_eq!(
        frame.get("subtype").and_then(|v| v.as_str()),
        Some("error"),
        "a SIGTERMed run must report an error subtype, not a verdict: {terminal}"
    );
    assert_eq!(
        frame.get("stop_reason").and_then(|v| v.as_str()),
        Some("interrupted"),
        "a SIGTERMed run must report `interrupted`: {terminal}"
    );
    // 143 = 128+SIGTERM, the conventional signal-death code, symmetric with SIGINT's 130.
    assert_eq!(
        status.code(),
        Some(143),
        "a SIGTERMed `-p` run must exit 143 (got {status:?})"
    );
}
