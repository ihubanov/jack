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
//! # Why the 45 of 47 left nothing — from code, not from inference
//!
//! The adapter drives `jack --print --input-format stream-json --output-format stream-json`
//! (`bench/tbench2-adapter/jack_agent.py:245`). That combination does NOT reach `run_turn`: the
//! `--input-format stream-json` arm returns first, at `crates/jack-cli/src/main.rs:1875`, into
//! `turn::run_held` (`turn.rs:1318`). Before #621 that path wired **no** observer and wrote the
//! entire frame group from a single `emit_turn` call *after the turn loop returned* — the history is
//! stated at `turn.rs:1405-1410` and `turn.rs:3170-3180`. So a trial killed mid-turn had never
//! written a frame: the `system`/`init` preamble included. It was not the pipe: `emit_line` flushes
//! every line (`turn.rs:3043-3049`), and the adapter's `2>&1 | stdbuf -oL tee`
//! (`jack_agent.py:271`) only forwards what it is given. The frames did not exist to be buffered.
//!
//! This is also why the exit-stage lines are emitted on BOTH drivers: the benchmark's path is
//! `run_held`, so the `held-*` stages were added there rather than only in `run_turn`.
//!
//! # So this test is a GUARD, not a fix
//!
//! #605 (the `-p` observer, `63f110b5c`) and #621 (the held path streaming, `turn.rs:1405`) are
//! already ancestors of `main`, so the producing-early behaviour is current. This test does not
//! claim to introduce it — it pins it against regression, and it pins the **debug log** half that
//! the #661 stage lines depend on: a debug line is flushed per record
//! (`jack-provider/src/debug.rs`), so the lines exist on disk after a kill that runs no destructor.
//!
//! # What this test does NOT assert
//!
//! It does not assert a terminal `result` frame. A SIGKILLed process owes no epilogue, and claiming
//! one would be asserting something the kill cannot produce. The claim is only the one #661 needs:
//! the **tail of the run as it went** survives the kill.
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
            let read = sock.read(&mut request).unwrap_or(0);
            // #838: the judge borrows this arm's own base URL. It is answered and does NOT take the
            // `first` slot, or the model would be parked for 600s on its opening call and never
            // reach the tool round this test kills the run inside of.
            //
            // #278: the judge rides the main route as an ordinary `POST /v1/messages` carrying its
            // own body, so the request LINE alone no longer identifies it — the whole raw request is
            // passed (`head` is the buffer, not just the line) or the `answer_checks` half of the
            // helper is unreachable. A lead prompt does not carry the forced tool name.
            let head = String::from_utf8_lossy(&request[..read]).to_string();
            let is_judge = common::is_judge_request(&head);
            if is_judge {
                let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            } else if first {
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
    // #661: the debug log is the OTHER half of the tail. It is opened per record and flushed
    // (`jack-provider/src/debug.rs`, "flush per record"), so a line written before the kill must be
    // on disk after it — a SIGKILL runs no `Drop` that could flush it later.
    let debug_log = home.join("debug-661.txt");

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
            // #661 item 1: turn the debug log on, so the stage/transport lines are under test too.
            "--debug-file",
            debug_log.to_str().expect("debug path is utf-8"),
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
    // `wait()` on both paths, which is what clippy's `zombie_processes` asks for: a `try_wait`
    // that returned `Some` has already reaped the child, but the lint only reads the calls. When
    // the loop timed out the child is still alive, so kill it first — `wait()` would block.
    let status = match status {
        Some(s) => {
            let _ = child.wait();
            s
        }
        None => {
            let _ = child.kill();
            child.wait().expect("wait after kill")
        }
    };
    drop(stdin);

    let seen = frames(&log);
    let raw: Vec<&str> = seen.iter().map(|(_, r)| r.as_str()).collect();
    // Read the debug log BEFORE the scratch home is removed: these are the lines that must have
    // reached the disk before the kill.
    let debug_text = std::fs::read_to_string(&debug_log).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&home);

    assert!(
        reached_turn,
        "no second request reached the gateway within 120s, so the run never got past startup and \
         the mid-turn claim is unproven. Frames on disk: {raw:?}"
    );
    // (`status` is bound above; the bound stays so a wedged run reads as a clear failure.)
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

    // 4. #661 item 1: the DEBUG LOG, with the debug file on. A SIGKILL ran no destructor, so any
    //    line below is on disk because the sink wrote and flushed it per record at the moment it
    //    was emitted. This is the half the old test never checked, and without it the stage lines
    //    this MR adds are unproven: they would be asserted only where the process exited cleanly.
    assert!(
        !debug_text.trim().is_empty(),
        "the run was given --debug-file {} but the file is empty after a SIGKILL, so no diagnostic \
         line reached the disk before the kill. Pre-kill stream frames: {raw:?}",
        debug_log.display()
    );
    // The transport's own per-request line (#292). The scripted stub answered one request with a
    // tool call, so a completed request is a fact the run had already established before the kill.
    assert!(
        debug_text.contains("model request status=200"),
        "the debug log carries no completed-request line, so the log on disk does not describe the \
         turn the kill interrupted. Debug log: {debug_text:?}"
    );
    // A torn debug line would mean the sink was buffering, which is exactly what the per-record
    // flush exists to prevent. Every non-empty line must be a complete record.
    for line in debug_text.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            !line.trim_end().ends_with("status="),
            "a debug line on disk looks truncated mid-record: {line:?}"
        );
    }

    // 5. MR review item 3 (note 34806): the lines asserted above are OLDER than this MR — the
    //    transport's `model request status=200` (#292) and the turn-start witness (#473) both
    //    predate it — so a run of this test against a build WITHOUT the new held-path
    //    instrumentation passed. These two assertions are the ones that fail there.
    //
    //    (a) The held driver's START marker: a line this MR adds at `run_held`'s model run. After
    //    the SIGKILL it must be present and must have NO closing `jack-exit: stage=
    //    held-run-with-return` line — the kill landed inside the step, which is precisely the fact
    //    a start marker without a close is meant to record. (If the close were present the kill
    //    would have landed after the run returned, and this test would be proving the wrong thing.)
    assert!(
        debug_text.contains("stage=held-run-with-return-start started=1"),
        "the debug log carries no held-run start marker, so this MR's held-path instrumentation \
         never ran on the driver the benchmark uses. Debug log: {debug_text:?}"
    );
    assert!(
        !debug_text.contains("stage=held-run-with-return ms="),
        "the held run reported a CLOSE after a SIGKILL, which cannot happen unless the kill landed \
         after the model run returned — the mid-turn claim is then unproven. Debug log: \
         {debug_text:?}"
    );
    //    (b) The per-round line: the run must say WHICH round it died in. The stub answers the
    //    first request with a tool call and parks on the second, so the round in flight at the kill
    //    is 2. Round 1 proves the line exists; round 2 proves it is written BEFORE the request is
    //    issued rather than after it returns (a line written afterwards could never name 2 here).
    assert!(
        debug_text.contains("jack-round: n=1 "),
        "the debug log carries no per-round line for the first request. Debug log: {debug_text:?}"
    );
    assert!(
        debug_text.contains("jack-round: n=2 "),
        "the killed run does not name the round it died in: the round line is missing or is \
         written after the request returns. Debug log: {debug_text:?}"
    );
    assert!(
        !debug_text.contains("jack-round: n=3 "),
        "a third round was named, so the run got past the request the kill was meant to interrupt \
         and this is not the mid-turn case. Debug log: {debug_text:?}"
    );
}
