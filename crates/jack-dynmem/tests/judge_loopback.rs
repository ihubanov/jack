//! Contract tests: a **reachable** judge must either answer or fail open, never wedge (#566).
//!
//! # The reported failure
//!
//! From the issue: with a judge reachable a turn stalled just after
//! `jack-sage-decisions: refresh records via hybrid`, `ss -tnp` showed the judge's whole response
//! unread in the socket receive queue, and `DEFAULT_JUDGE_TIMEOUT_MS` (20 s) never fired.
//!
//! # What actually causes it (measured, see `judge_blocking.rs` for the regression)
//!
//! `judge_yes_no` is `async` but its body did **blocking file I/O**: the #455 request capture
//! (`judge_capture::append` — `metadata`, `open`, `write`) ran inside the future, and a task parked
//! in a syscall never polls. So no tokio timer could fire — not the client's `.timeout(...)`, and
//! certainly not a `tokio::time::timeout` — which is both symptoms at once: the reply is never read
//! *and* the deadline is never reached.
//!
//! Two further facts made it unbounded: `DEFAULT_JUDGE_TIMEOUT_MS` is wired to **nothing** on this
//! path (its only references are the definition, a re-export, and a doc comment), and
//! `LiveTransport::judge` had no caller-side bound at all.
//!
//! # What these tests are, and are not
//!
//! These are **contract** tests: each passes before and after the fix, and they exist so a contract
//! is pinned from the failing side too (an unreachable judge must not return a verdict). They are
//! NOT the regression — the regression is `judge_blocking.rs`, whose blocking sink hangs the
//! unfixed code.
//!
//! An earlier draft of this file claimed a *starvation* mechanism (concurrent `block_on` callers
//! serializing on a current-thread runtime) and asserted a wall-clock bound. Measurement falsified
//! it and the case was removed rather than kept as decoration: on the pristine current-thread
//! runtime, 5 callers each on a 1000 ms budget all completed together in **1.0038 s**.
//!
//! Loopback only — no model, no network, no `hunch.pyz`.

#![cfg(feature = "live-transport")]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use jack_dynmem::{
    JudgeConfig, JudgeMode, JudgeProvision, JudgeTransport, SessionJudge, YesNoCheck,
};

/// The budget every case gives the judge call. Short, so a failure is caught in seconds.
const TIMEOUT_MS: u64 = 1_000;
/// Wall-clock bound the watchdog enforces: comfortably above `TIMEOUT_MS` so a *correct*
/// implementation is never mistaken for a wedged one, but far below "forever".
const WATCHDOG: Duration = Duration::from_secs(10);

/// How the loopback judge behaves for one connection.
#[derive(Clone, Copy)]
enum Reply {
    /// Answer every requested check with a confident yes — the healthy path.
    Verdict,
    /// Read the request, then say nothing, holding the socket open.
    Silence,
}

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

/// A config pointed at a loopback port, with the mode **named** so the library arm cannot win.
///
/// `mode_explicit: true` is load-bearing: on a machine that ships `jack-hunch`, an unnamed mode
/// selects the library transport, and these tests would then measure the wrong arm.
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

/// Read one complete HTTP request and return its body, so the reply can answer the **actual** check
/// ids instead of a hard-coded key.
fn read_request(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed
            .to_ascii_lowercase()
            .strip_prefix("content-length:")
            .map(str::to_string)
        {
            content_length = rest.trim().parse().ok()?;
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

/// Serve one connection. The socket stays open after the reply, which is what the real
/// `hunch serve` does (HTTP/1.1 keep-alive).
fn serve(stream: &mut TcpStream, reply: Reply) {
    let Some(body) = read_request(stream) else {
        return;
    };
    if matches!(reply, Reply::Silence) {
        // Hold far past the watchdog: a wedged implementation is caught by the bound, and a correct
        // one gives up on its own.
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let request: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let mut results = serde_json::Map::new();
    if let Some(checks) = request.get("checks").and_then(serde_json::Value::as_object) {
        for id in checks.keys() {
            results.insert(id.clone(), serde_json::json!({ "p_yes": 0.9 }));
        }
    }
    let payload = serde_json::json!({ "model": "loopback-stub", "results": results }).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Start a loopback judge and return the port it listens on. Each connection is handled on its own
/// thread, so a concurrent case does not serialize behind a single accept.
fn spawn_judge(reply: Reply) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback judge");
    let port = listener.local_addr().expect("loopback addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || serve(&mut stream, reply));
        }
    });
    port
}

/// The session's shared transport for a loopback judge — the same object the thread tier, the
/// sufficiency gate, dispatch and the replaces judge all share.
fn session_transport(port: u16) -> Arc<dyn JudgeTransport> {
    SessionJudge::resolve(http_cfg(port), JudgeProvision::default(), None, None).transport()
}

/// Run `f` on its own thread and fail with a named bound if it does not come back in time.
///
/// Deliberately not `tokio::time::timeout`: the failure being tested is a call that never returns,
/// and a timer that is never polled cannot rescue the test.
fn with_watchdog<T: Send + 'static>(
    what: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(WATCHDOG)
        .unwrap_or_else(|_| panic!("{what}: still running after {WATCHDOG:?} — the call wedged"))
}

/// The happy path: one call through the shared transport returns the parsed verdict.
#[test]
fn a_healthy_loopback_judge_returns_the_verdict() {
    let transport = session_transport(spawn_judge(Reply::Verdict));
    let verdict = with_watchdog("healthy judge", move || {
        transport.judge(
            &serde_json::json!({ "turn": "x" }),
            &one_check(),
            None,
            TIMEOUT_MS,
        )
    });
    let verdict = verdict.expect("a healthy judge answers");
    assert_eq!(verdict.get("pin").copied(), Some(0.9));
}

/// A port nothing listens on is refused immediately and fails open.
#[test]
fn a_refused_port_yields_none_promptly() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let transport = session_transport(port);
    let verdict = with_watchdog("refused port", move || {
        transport.judge(&serde_json::json!({}), &one_check(), None, TIMEOUT_MS)
    });
    assert_eq!(verdict, None, "an unreachable judge must fail open");
}

/// A judge that accepts the request but never answers must yield a bounded `None` — the contract
/// that keeps a reachable-but-mute judge from costing a turn.
#[test]
fn an_unanswering_judge_fails_open_within_the_bound() {
    let transport = session_transport(spawn_judge(Reply::Silence));
    let started = std::time::Instant::now();
    let verdict = with_watchdog("unanswering judge", move || {
        transport.judge(&serde_json::json!({}), &one_check(), None, TIMEOUT_MS)
    });
    assert_eq!(verdict, None, "a silent judge must fail open, not stall");
    // The caller's own budget, not a timer inside the runtime: that is the bound under test.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a silent judge took {:?}, far past its {TIMEOUT_MS} ms budget",
        started.elapsed()
    );
}
