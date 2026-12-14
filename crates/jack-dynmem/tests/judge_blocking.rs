//! **The regression for #566**: a judgement that parks in a blocking syscall must not wedge the
//! caller.
//!
//! # The defect this pins
//!
//! [`judge_yes_no`](jack_dynmem::judge) is `async`, but its body performed **blocking file I/O**:
//! the #455 request capture (`judge_capture::append` — `metadata`, `open`, `write_all`, all under a
//! process-wide `Mutex`) ran inside the future, before the request was sent. A task parked in a
//! blocking syscall is not awaiting, so **no tokio timer can fire** while it is there: neither the
//! `reqwest` client's own `.timeout(...)` nor any `tokio::time::timeout` is reachable. On the
//! pristine code the HTTP judge was driven as `rt.block_on(judge_yes_no(...))`, so the **caller
//! itself** parked — and with no caller-side bound either, the turn never came back. That is the
//! issue's whole shape: the reply sits unread *and* the deadline never fires.
//!
//! # Why a FIFO
//!
//! The blocking call has to be **deterministic**, not a slow-disk race. Opening a FIFO for writing
//! with no reader blocks in `open(2)` indefinitely — the sharpest instance of "blocking I/O inside
//! the async runtime", the class of stall a timer cannot bound. The request is therefore never
//! sent; what is measured is purely whether the **caller** is bounded.
//!
//! # What is asserted, and why not `None`
//!
//! Only that the call **returns promptly**. It is tempting to assert `None` (failed open), but that
//! would be wrong for the fixed code: once the capture runs on a blocking pool thread, the FIFO
//! stall no longer blocks the request, so the healthy loopback judge answers and the verdict is
//! `Some`. The regression is "does not hang", which discriminates cleanly — pristine blows the
//! watchdog, fixed returns in well under a second either way.
//!
//! This file is its own test binary and mutates process-global `JACK_JUDGE_CAPTURE`, so it must be
//! run serially (`--test-threads=1`); CI does exactly that.

#![cfg(feature = "live-transport")]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use jack_dynmem::{JudgeConfig, JudgeMode, JudgeProvision, SessionJudge, YesNoCheck};

/// The budget handed to the judgement.
const TIMEOUT_MS: u64 = 1_000;
/// Wall-clock bound the watchdog enforces. A wedged implementation blows this.
const WATCHDOG: Duration = Duration::from_secs(10);
/// The bound a *correct* implementation must comfortably beat, whatever it returns.
const BOUNDED: Duration = Duration::from_secs(3);

fn one_check() -> BTreeMap<String, YesNoCheck> {
    let mut checks = BTreeMap::new();
    checks.insert(
        "pin".to_string(),
        YesNoCheck::new(
            "does this turn define the objective?",
            "a topic",
            "a restatement",
        ),
    );
    checks
}

fn http_cfg(port: u16) -> JudgeConfig {
    JudgeConfig {
        url: format!("http://127.0.0.1:{port}"),
        model: None,
        api_key: None,
        mode: JudgeMode::Http,
        mode_explicit: true,
        configured: true,
        main_route: false,
    }
}

/// A loopback judge that answers every requested check.
fn spawn_judge() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback judge");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || {
                let Ok(reader_stream) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(reader_stream);
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line.trim_end().is_empty() {
                        break;
                    }
                    if let Some(rest) = line
                        .to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(str::to_string)
                    {
                        content_length = rest.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                let payload = serde_json::json!({
                    "model": "loopback-stub",
                    "results": { "pin": { "p_yes": 0.9 } },
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    port
}

/// A fresh scratch dir for the FIFO / capture file.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack-566-fifo-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Create a FIFO at `path`. `false` when `mkfifo(1)` is unavailable, so the case skips rather than
/// reporting a false pass on a machine without it.
fn mkfifo(path: &PathBuf) -> bool {
    Command::new("mkfifo")
        .arg(path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Run `f` on its own thread, failing with a named bound instead of hanging the suite.
fn with_watchdog<T: Send + 'static>(
    what: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(WATCHDOG).unwrap_or_else(|_| {
        panic!(
            "{what}: still running after {WATCHDOG:?} — a blocking call inside the judge future \
             hung the caller, which no tokio timer can bound"
        )
    })
}

/// **The regression.** With the #455 capture pointed at a FIFO (so `append` would block in
/// `open(2)` forever), the caller must still come back.
#[test]
fn a_judge_whose_capture_sink_blocks_still_returns() {
    let dir = scratch("blocked");
    let fifo = dir.join("capture.fifo");
    if !mkfifo(&fifo) {
        eprintln!("SKIP: mkfifo(1) unavailable — cannot create a blocking capture sink");
        return;
    }
    // `JACK_JUDGE_CAPTURE` alone activates the capture, and it outranks the debug default, so the
    // blocking sink is definitely the one used.
    std::env::set_var("JACK_JUDGE_CAPTURE", &fifo);

    let port = spawn_judge();
    let transport =
        SessionJudge::resolve(http_cfg(port), JudgeProvision::default(), None, None).transport();

    let started = std::time::Instant::now();
    let verdict = with_watchdog("blocking capture sink", move || {
        transport.judge(
            &serde_json::json!({ "turn": "x" }),
            &one_check(),
            None,
            TIMEOUT_MS,
        )
    });
    let elapsed = started.elapsed();

    std::env::remove_var("JACK_JUDGE_CAPTURE");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        elapsed < BOUNDED,
        "a judgement whose capture sink blocks took {elapsed:?}, over the {BOUNDED:?} bound: \
         blocking I/O is still running inside the async runtime ({verdict:?})"
    );
}

/// Control: with the capture on an ordinary writable file the call still answers, so the case above
/// is attributable to the blocking sink.
///
/// This asserts only that the **judge call** is unaffected. It deliberately does not assert on the
/// capture file's contents: the writer is process-global, and if this test runs after the blocked
/// one its writer thread is still parked in the FIFO, so a record queued here would never land. The
/// actual write is covered by `judge_capture`'s own unit test.
#[test]
fn a_normal_capture_sink_leaves_the_healthy_path_intact() {
    let dir = scratch("normal");
    let file = dir.join("capture.jsonl");
    std::env::set_var("JACK_JUDGE_CAPTURE", &file);

    let port = spawn_judge();
    let transport =
        SessionJudge::resolve(http_cfg(port), JudgeProvision::default(), None, None).transport();
    let verdict = with_watchdog("healthy judge with capture on", move || {
        transport.judge(
            &serde_json::json!({ "turn": "x" }),
            &one_check(),
            None,
            TIMEOUT_MS,
        )
    })
    .expect("a healthy judge answers");
    assert_eq!(verdict.get("pin").copied(), Some(0.9));

    std::env::remove_var("JACK_JUDGE_CAPTURE");
    let _ = std::fs::remove_dir_all(&dir);
}
