//! #621 acceptance — a SIGTERM-killed **held** session still writes its stream-json frames to a
//! FILE, and still writes the terminal `result` frame.
//!
//! Two distinct defects produced the Mac's `agent/jack.txt` of 3,268 bytes of startup stderr and
//! ZERO frames:
//!
//! 1. **The frames never existed.** The Terminal-Bench adapter drives the binary with
//!    `--input-format stream-json` (`bench/tbench2-adapter/jack_agent.py`), which `main` routes to
//!    the HELD driver, not `-p`. The held driver passed NO [`TurnObserver`] to the agent and printed
//!    the whole frame group from a single emit **after** the turn returned — so a session killed
//!    mid-turn had written nothing at all, not even the `system`/`init` preamble.
//! 2. **Nothing flushed.** Confirmed separately and NOT the cause of (1): `emit_line` already does
//!    `write_all` + newline + `flush()` per frame, and Rust's `Stdout` is a `LineWriter`. A plain
//!    `-p` run redirected to a FILE already had its `init` frame on disk before any signal.
//!
//! So the hypothesis this ticket opened with — "block-buffered on a pipe/file, never flushed" — is
//! falsified for `-p`, and the held path's silence was structural. This test pins the behaviour the
//! ticket actually requires, in the shape it was reported: **stdout redirected to a real FILE**, a
//! signal delivered **mid-turn**, and the file then read back for `init` + a turn frame + `result`.
//!
//! It discriminates: on the pre-fix tree the held driver wrote no frames at all, so every
//! assertion below fails. The gateway answers the first request with a captured tool round (which
//! yields `init` and a `tool_use` frame) and then PARKS every later request, so the run is provably
//! still working when the signal lands — a run that has already finished would prove nothing.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A captured tool-use round: the model asks for `TodoWrite` and stops on `tool_use`.
///
/// Reusing the capture keeps this test about the DRIVER (when frames are written), not about
/// framing a synthetic response — and the tool round is what gives the run a real turn to be
/// mid-way through, with an `assistant`/`tool_use` frame already on disk.
const TOOL_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-tool-turn.sse");

/// Answer the FIRST request with [`TOOL_TURN`], then park every later one with the socket held open.
///
/// The parking is the mid-turn witness: after the tool round comes back the loop issues a SECOND
/// request, and a gateway that never answers it leaves the run blocked there — the exact state a
/// harness deadline interrupts. A gateway that answered everything would let the session finish in
/// microseconds and the signal would race an already-exiting process.
fn serve_tool_then_hang() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let parked = Arc::new(AtomicBool::new(false));
    let parked_seen = Arc::clone(&parked);
    std::thread::spawn(move || {
        let mut first = true;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives here
            // too. It must not consume the one-shot `first`: it would take `TOOL_TURN` and leave the
            // real model request to be parked forever, so the session writes no frame and the signal
            // finds a run that never acted. Answer it as JSON and leave `first` alone.
            if common::is_judge_request(&String::from_utf8_lossy(&request)) {
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
                let _ = sock.flush();
                continue;
            }
            if first {
                first = false;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    TOOL_TURN.len(),
                    TOOL_TURN
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            } else {
                // The run is now waiting on this request. Announce it, then hold the socket.
                parked_seen.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_secs(600));
            }
        }
    });
    (format!("http://{addr}"), parked)
}

/// A per-call scratch config home with trust recorded, so the run reaches the turn instead of
/// stopping at the workspace gate. Unique per call: the tests in a binary run concurrently and a
/// shared directory would let one cleanup pull the ground out from under a live child (#605).
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-held-sigterm-621-{}-{label}-{seq}",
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

/// The frames in `path`, split into `(json, raw)` pairs. A torn line is a failure, not a skip:
/// "flushed as produced" means the frames on disk are complete, not truncated mid-write.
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

#[cfg(unix)]
#[test]
fn a_sigtermed_held_session_writes_its_frames_and_terminal_result_to_a_file() {
    let (base_url, parked) = serve_tool_then_hang();
    let home = scratch_home("sigterm");
    let log = home.join("held.jsonl");

    // stdout is a real FILE — the shape the Mac reported, and the one a block-buffered writer
    // would lose. A pipe would let `tee` mask a missing flush; a file cannot.
    let out = std::fs::File::create(&log).expect("create stdout file");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "77777777-7777-4777-8777-777777777777",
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
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out))
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack in held stream-json mode");

    // One user turn, and stdin STAYS OPEN: a held session ends when its stdin closes, so closing it
    // here would end the run cleanly and leave nothing for the signal to interrupt.
    let mut stdin = child.stdin.take().expect("child stdin");
    stdin
        .write_all(format!("{}\n", user_line("do the thing")).as_bytes())
        .expect("write the user frame");
    stdin.flush().expect("flush the user frame");

    // Wait until the run has actually taken the turn and parked on its SECOND request. Only then is
    // a signal proof of the mid-turn case; sending it during startup would test nothing.
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !parked.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let reached_turn = parked.load(Ordering::SeqCst);

    // Signal mid-turn regardless, so a run that never reached the gateway still produces evidence.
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
        reached_turn,
        "no second request reached the gateway within 120s, so the run never got past startup and \
         the mid-turn claim is unproven. Frames on disk: {raw:?}"
    );
    assert!(
        status.is_some(),
        "jack did not exit within 60s of SIGTERM. Frames on disk: {raw:?}"
    );

    // 1. The preamble. Before the fix the held driver wrote nothing at all, so this is the first
    //    thing a killed session's log lacked — and the reason a consumer could not even name it.
    let init = seen
        .iter()
        .find(|(v, _)| v["type"] == "system" && v["subtype"] == "init")
        .unwrap_or_else(|| {
            panic!(
                "a SIGTERMed held session wrote no system/init frame, so its log names nothing — \
                 the #621 defect. Frames on disk: {raw:?}"
            )
        });
    assert_eq!(
        init.0["session_id"], "77777777-7777-4777-8777-777777777777",
        "init carries the session id the other frames repeat: {}",
        init.1
    );

    // 2. At least one TURN frame — written while the run was still working, not after it ended.
    //    The tool round guarantees an `assistant`/`tool_use` block exists.
    let turn_frames: Vec<&(serde_json::Value, String)> = seen
        .iter()
        .filter(|(v, _)| v["type"] == "assistant" || v["type"] == "user")
        .collect();
    assert!(
        !turn_frames.is_empty(),
        "a SIGTERMed held session wrote no turn frame (assistant/tool_use) before the signal, so \
         its log shows the session started and nothing else. Frames on disk: {raw:?}"
    );

    // 3. The terminal frame, flushed before exit. This is what !1629 gave `-p` and what the held
    //    signal arm owed: without it a timed-out trial reports no `graph_counts` at all.
    let terminal = seen
        .iter()
        .find(|(v, _)| v["type"] == "result")
        .unwrap_or_else(|| {
            panic!(
                "a SIGTERMed held session wrote no terminal `result` frame, so a timed-out trial \
                 reports no graph_counts — the #621 defect. Frames on disk: {raw:?}"
            )
        });
    assert!(
        terminal.0.get("graph_counts").is_some(),
        "the terminal frame of a killed run must still carry `graph_counts` (zeros included): {}",
        terminal.1
    );
    assert_eq!(
        terminal.0["subtype"], "error",
        "a truncated held turn is an error, never a verdict: {}",
        terminal.1
    );
    assert_eq!(
        terminal.0["stop_reason"], "interrupted",
        "a SIGTERMed held session must report `interrupted`: {}",
        terminal.1
    );

    // #669: the terminal frame of a killed run reports the turns it ACTUALLY spent, not a flat
    // zero. This test's gateway answers the first request with a real tool round before parking,
    // so exactly one model call has completed when the signal lands — a frame reporting
    // `num_turns: 0` is reporting a count the run had already earned, which is the defect: a
    // benchmark trial that ran 100+ turns was recorded as having run none.
    let killed_turns = terminal.0["num_turns"]
        .as_u64()
        .unwrap_or_else(|| panic!("a killed run must carry `num_turns`: {}", terminal.1));
    assert!(
        killed_turns >= 1,
        "a killed run that completed a turn must report it, not `num_turns: 0` — the loop's \
         completed call was not carried into the frame: {}",
        terminal.1
    );
    // And the tokens that call was billed for. The frame does NOT carry `calls` on the wire: it
    // gates the counts on `measured()` (`crates/jack-tui/src/stream_json.rs:875-889`), so "nothing
    // was measured" shows up as `null` and a real measurement shows up as a NUMBER. That makes
    // `input_tokens == null` the no-measurement state this run must NOT report, and a numeric
    // value the proof that the loop's total reached the frame.
    let killed_usage = terminal
        .0
        .get("usage")
        .unwrap_or_else(|| panic!("a killed run must carry the `usage` key: {}", terminal.1));
    assert!(
        !killed_usage["input_tokens"].is_null(),
        "a killed run whose first call completed must report its measured tokens, not the \
         `null` no-measurement state: {}",
        terminal.1
    );
    assert!(
        killed_usage["input_tokens"].as_u64().unwrap_or(0) >= 108,
        "the killed frame must carry the tokens the completed call was billed for (the captured \
         round reports 108 input tokens): {}",
        terminal.1
    );

    // The terminal frame is LAST: a `result` followed by more frames would mean the emitter ran
    // before the run was actually finished writing.
    assert_eq!(
        seen.last().map(|(v, _)| v["type"].clone()),
        Some(serde_json::json!("result")),
        "the terminal frame must be the last frame on disk. Frames: {raw:?}"
    );
}
