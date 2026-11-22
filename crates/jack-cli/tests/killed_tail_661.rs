//! #661 acceptance — a run killed with **SIGKILL** mid-turn still leaves its frames on disk.
//!
//! The defect this witnesses: in the full benchmark run, **45 of 47 killed trials left no frame at
//! all** — only five lines of startup stderr — so two weeks of speed questions were answered by
//! inference rather than by evidence (issue #661).
//!
//! # Why SIGKILL and not SIGTERM
//!
//! [`held_sigterm_621`](held_sigterm_621.rs) already proves a *SIGTERM*'d held session writes its
//! frames, but SIGTERM runs destructors: a `Drop` that flushes, or a terminal emit on the way out,
//! could produce a passing log on a build that is actually buffering everything until exit. SIGKILL
//! runs **nothing**. Whatever is on disk after a SIGKILL got there because it was written and
//! flushed *as it happened* — so this is the strictly stronger witness, and the one that matches the
//! harness (`timeout -s TERM -k 10` escalates to SIGKILL when the graceful path does not land).
//!
//! # Where the frames actually are
//!
//! stdout is redirected to a real **FILE**, never a pipe. A pipe would let the reader's buffering
//! (or the adapter's `stdbuf -oL tee`) stand in for Jack's own, so a missing flush here could not be
//! distinguished from a slow reader. A file cannot mask it.
//!
//! # What this test does NOT assert
//!
//! It does not assert a terminal `result` frame. A SIGKILLed process owes no epilogue, and claiming
//! one would be asserting something the kill cannot produce. The claim is only the one #661 needs:
//! the **tail of the run as it went** survives the kill.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A captured tool-use round: the model asks for `TodoWrite` and stops on `tool_use`.
///
/// The tool round is what gives the run a real turn to be mid-way through, with an
/// `assistant`/`tool_use` frame already on disk when the kill lands.
const TOOL_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-tool-turn.sse");

/// Answer the FIRST request with [`TOOL_TURN`], then park every later one with the socket held
/// open, so the run is provably still working when the signal is delivered.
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
/// stopping at the workspace gate. Unique per call: tests in a binary run concurrently and a
/// shared directory would let one cleanup pull the ground out from under a live child (#605).
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-killed-tail-661-{}-{label}-{seq}",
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

/// The frames in `path`, split into `(json, raw)` pairs. A torn line is a FAILURE, not a skip:
/// "written line by line" means the lines on disk are complete, not truncated mid-write. This is the
/// assertion that a line-at-a-time writer buys and a block-buffered one cannot pass.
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
fn a_sigkilled_run_still_leaves_its_frames_on_disk() {
    let (base_url, parked) = serve_tool_then_hang();
    let home = scratch_home("sigkill");
    let log = home.join("killed.jsonl");

    // A real FILE, not a pipe — see the module header.
    let out = std::fs::File::create(&log).expect("create stdout file");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            // The BENCHMARK adapter's exact invocation shape (`bench/tbench2-adapter/jack_agent.py`):
            // `--print --input-format stream-json`, i.e. the HELD driver — not plain `-p`.
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            "66666666-6666-4666-8666-666666666666",
            "--model",
            "stub-661",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "stub-661")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out))
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack in held stream-json mode");

    // One user turn, and stdin STAYS OPEN: a held session ends when its stdin closes, so closing it
    // would end the run cleanly and leave nothing for the kill to interrupt.
    let mut stdin = child.stdin.take().expect("child stdin");
    stdin
        .write_all(format!("{}\n", user_line("do the thing")).as_bytes())
        .expect("write the user frame");
    stdin.flush().expect("flush the user frame");

    // Wait until the run has taken the turn and parked on its SECOND request. Only then is the kill
    // a proof of the mid-turn case.
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !parked.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let reached_turn = parked.load(Ordering::SeqCst);

    // SIGKILL: no `Drop`, no destructor, no epilogue can produce a frame afterwards.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) };
    assert_eq!(rc, 0, "kill(SIGKILL) failed");

    // Bounded wait, so a regression that wedges fails the test rather than hanging the suite.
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
        let _ = child.wait();
    }
    drop(stdin);

    let seen = frames(&log);
    let raw: Vec<&str> = seen.iter().map(|(_, r)| r.as_str()).collect();
    let _ = std::fs::remove_dir_all(&home);

    assert!(
        reached_turn,
        "no second request reached the gateway within 120s, so the run never got past startup and \
         the mid-turn claim is unproven. Frames on disk: {raw:?}"
    );
    let status = status.expect("jack did not exit within 60s of SIGKILL");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGKILL),
        "the run must actually have been SIGKILLed, otherwise a graceful exit could be doing the \
         flushing this test exists to rule out. Frames on disk: {raw:?}"
    );

    // 1. The preamble. On the 45-of-47 failure this was absent, so the log named nothing at all.
    let init = seen
        .iter()
        .find(|(v, _)| v["type"] == "system" && v["subtype"] == "init")
        .unwrap_or_else(|| {
            panic!(
                "a SIGKILLed run wrote no system/init frame, so its log names nothing — the #661 \
                 defect (45 of 47 killed trials). Frames on disk: {raw:?}"
            )
        });
    assert_eq!(
        init.0["session_id"], "66666666-6666-4666-8666-666666666666",
        "init carries the session id the other frames repeat: {}",
        init.1
    );

    // 2. At least one TURN frame, written while the run was still working — the "tail" #661 asks a
    //    killed run to leave behind.
    let turn_frames: Vec<&(serde_json::Value, String)> = seen
        .iter()
        .filter(|(v, _)| v["type"] == "assistant" || v["type"] == "user")
        .collect();
    assert!(
        !turn_frames.is_empty(),
        "a SIGKILLed run wrote no turn frame (assistant/tool_use) before the kill, so its log shows \
         the session started and nothing else. Frames on disk: {raw:?}"
    );

    // 3. Every line parsed above (`frames` panics on a torn line), so each frame on disk is a
    //    COMPLETE line. That is the line-at-a-time writer's signature.
    assert!(
        seen.len() >= 2,
        "expected at least the init and a turn frame on disk after a SIGKILL, got {}: {raw:?}",
        seen.len()
    );
}
