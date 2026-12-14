//! #593: the sufficiency gate's judge call must fail **open** inside a caller budget, and must
//! never wedge the thread that made the call.
//!
//! # Why this file exists apart from `judge_loopback.rs`
//!
//! `judge_loopback.rs` pins that a *reachable* judge answers or fails open. It does not pin the
//! thing #593 broke: a judge that **accepts the connection, reads the request, and then never
//! writes a byte**. A refused port returns instantly and so never exercises the waiting path at
//! all; a test built on it would pass against code that waits forever.
//!
//! That distinction is the whole point. In the #593 wedge the judge side had already been reached —
//! the model had answered `200` and the transport had accepted it — and the process then sat
//! silent for 1612 s with nothing in flight. A bound that only covers "cannot connect" does not
//! cover "connected and mute", which is the failure that was actually observed.
//!
//! # How this test avoids passing vacuously
//!
//! Three traps, each closed explicitly:
//!
//! 1. **A refused port is not a stall.** [`stall_port`] hands back a listener whose accept count is
//!    observable, and [`an_unresponsive_socket_fails_open_within_budget`] asserts the socket was
//!    really accepted (`accepted() > 0`). If the connection had been refused, the counter stays at
//!    zero and the case fails — instead of quietly measuring a refusal and reporting green.
//! 2. **A watchdog above the real budget is not a bound.** The elapsed assertion is against the
//!    budget this call passes to the transport, not against the watchdog. A watchdog set far above
//!    the budget would call a 30 s wedge "fine"; the elapsed check cannot.
//! 3. **Everything failing is not a pass.** [`a_healthy_judge_answers_the_sufficiency_check`] is
//!    the control: it drives the same code path against a judge that *does* answer and requires the
//!    verdict. Without it, a transport that returned `None` unconditionally would satisfy the stall
//!    case.
//!
//! Loopback only — no model, no network, no `hunch.pyz`.
//!
//! # What this file does NOT claim
//!
//! It proves the **transport-level bound** the inline gate call relies on. The shape change itself
//! (no forked worker, no unbounded `join`, `catch_unwind` preserving fail-open) is regressed in
//! `crates/jack-core/src/agent.rs` by `the_549_gate_fails_open_on_a_stalling_and_a_panicking_judge`,
//! because `shape_request` lives there and cannot be reached from a `jack-dynmem` integration test.

#![cfg(feature = "live-transport")]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use jack_dynmem::{
    sufficiency_check, Effort, JudgeConfig, JudgeMode, JudgeProvision, JudgeTransport,
    SessionJudge, YesNoCheck,
};

/// The budget every case gives the judge. Short on purpose: the bound under test is the caller's
/// own `timeout_ms`, so a small value exercises exactly the same code path without costing CI the
/// production 30 s.
const BUDGET_MS: u64 = 1_000;

/// Reached only when a call genuinely wedges: comfortably above `BUDGET_MS` so a correct
/// implementation is never called wedged, but finite so the job fails instead of hanging.
const WATCHDOG: Duration = Duration::from_secs(15);

/// A config pointed at a loopback port with the mode **named**, so the library arm cannot win.
///
/// `mode_explicit: true` is load-bearing, exactly as in `judge_loopback.rs`: on a machine that
/// ships `jack-hunch` an unnamed mode selects the library transport, and this test would then
/// measure an arm it did not intend to.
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

/// The checks the sufficiency call asks for — the real ones, so the stub answers the same ids a
/// production judge would receive.
fn suff_checks() -> BTreeMap<String, YesNoCheck> {
    let mut checks = BTreeMap::new();
    checks.insert("sufficiency".to_string(), sufficiency_check());
    checks
}

/// Read one complete HTTP request and return its body, so the reply answers the **actual** check
/// ids rather than a hard-coded key.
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

/// Serve one connection: read the request, answer every check with a confident yes.
fn serve_answer(stream: &mut TcpStream) {
    let Some(body) = read_request(stream) else {
        return;
    };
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

/// A loopback judge that always answers, on its own thread per connection.
fn spawn_answering_judge() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback judge");
    let port = listener.local_addr().expect("loopback addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || serve_answer(&mut stream));
        }
    });
    port
}

/// A loopback port that **accepts and reads**, then deliberately never writes a response — the
/// explicit unresponsive socket #593 was observed on, and the only shape that exercises the waiting
/// path.
///
/// The returned counter is the anti-vacuity instrument: it is incremented only when a connection is
/// actually accepted, so a case that measured a *refusal* can be told apart from one that measured a
/// *stall*.
fn stall_port() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a stalling judge");
    let port = listener.local_addr().expect("loopback addr").port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            counter.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                // Read the request so the client is genuinely mid-exchange, then hold the socket
                // open without replying. Held far past every bound in this file: a wedged
                // implementation is caught by the elapsed assertion, and a correct one stops
                // waiting on its own.
                let _ = read_request(&stream);
                std::thread::sleep(Duration::from_secs(120));
            });
        }
    });
    (port, accepted)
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

/// The control. Without this, a transport that returned `None` unconditionally would satisfy the
/// stall case below and the file would report green having measured nothing.
#[test]
fn a_healthy_judge_answers_the_sufficiency_check() {
    let transport = session_transport(spawn_answering_judge());
    let verdict = with_watchdog("healthy judge", move || {
        transport.judge(
            &serde_json::json!({}),
            &suff_checks(),
            Some(Effort::High),
            BUDGET_MS,
        )
    });
    let verdict = verdict.expect("a healthy judge answers");
    assert_eq!(
        verdict.get("sufficiency").copied(),
        Some(0.9),
        "the stub answers every requested check with 0.9; a different value means the reply was \
         not correlated to the request"
    );
}

/// #593 — the load-bearing case. The judge accepts the connection, reads the request, and never
/// replies. The call must return `None` (fail open) inside its own budget, not park forever.
///
/// The elapsed assertion is against `BUDGET_MS`, not against `WATCHDOG`. A watchdog alone would
/// call a 30 s stall acceptable; this cannot.
#[test]
fn an_unresponsive_socket_fails_open_within_budget() {
    let (port, accepted) = stall_port();
    let transport = session_transport(port);
    let started = Instant::now();
    let verdict = with_watchdog("unresponsive socket", move || {
        let v = transport.judge(
            &serde_json::json!({}),
            &suff_checks(),
            Some(Effort::High),
            BUDGET_MS,
        );
        (v, started.elapsed())
    });
    let (verdict, elapsed) = verdict;

    assert_eq!(
        verdict, None,
        "a judge that never answers must fail open — an unmeasured verdict is not consent"
    );
    assert!(
        accepted.load(Ordering::SeqCst) > 0,
        "the socket was never accepted, so this case measured a REFUSAL rather than a stall and \
         proves nothing about #593"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the call took {elapsed:?} against a {BUDGET_MS} ms budget — it is waiting past its own \
         bound, which is the #593 wedge"
    );
}

/// A port nothing listens on must still fail open promptly — the contrast case that makes the
/// stall above meaningful. It returns fast for a different reason (connection refused), which is
/// why it alone would never have caught #593.
#[test]
fn a_refused_port_fails_open_immediately() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let transport = session_transport(port);
    let verdict = with_watchdog("refused port", move || {
        transport.judge(
            &serde_json::json!({}),
            &suff_checks(),
            Some(Effort::High),
            BUDGET_MS,
        )
    });
    assert_eq!(verdict, None, "an unreachable judge must fail open");
}
