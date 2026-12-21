//! #561 finding 1 — a spooled retry must NOT create a second copy of the record.
//!
//! A non-task SAGE memory submit carries **no idempotency key**
//! (`crates/jack-sage/src/submit_class.rs`), so a write whose answer was lost (a read timeout
//! after the node had ALREADY committed it — the exact #556 shape) cannot be re-posted safely:
//! the retry sends the identical body again and the node commits a second copy. The retry must
//! therefore **read back by content first** and retire the spooled record when the record is
//! already in the store, instead of resubmitting it.
//!
//! These tests drive the real drain (`HttpSageTransport::drain_outbox_now`) against a std-only
//! TCP mock node, so the assertion is about the wire and not about a helper.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jack_sage::{HttpSageConfig, HttpSageTransport, SageTransport};

/// The fact the node committed before its answer was lost to the read timeout.
const FACT: &str = "the fact the node committed before its answer was lost";

/// A fresh outbox directory per test, so nothing is shared between tests.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-sage-561-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// One HTTP/1.1 JSON answer with an explicit status line.
fn http_answer(status_line: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
}

/// One HTTP/1.1 JSON answer.
fn http_json(body: &str) -> String {
    http_answer("200 OK", body)
}

/// Read one whole request — the head up to the blank line plus exactly `Content-Length` bytes.
fn read_full_request(sock: &mut TcpStream) -> String {
    let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut want: Option<usize> = None;
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if want.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]);
                let len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                want = Some(pos + 4 + len);
            }
        }
        if let Some(total) = want {
            if buf.len() >= total {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// The path of a recorded request (`POST /v1/memory/submit HTTP/1.1` -> that path).
fn request_path(raw: &str) -> String {
    raw.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_string()
}

/// The JSON body of a recorded request.
fn request_body(raw: &str) -> serde_json::Value {
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or_default();
    serde_json::from_str(body).unwrap_or(serde_json::Value::Null)
}

/// A mock node that answers the whole write/read-back surface. `present_in_store` says whether
/// the record is ALREADY committed — the state a read timeout leaves behind when the node had
/// taken the write before its answer was lost.
struct Node {
    endpoint: String,
    /// Every content the node was asked to SUBMIT (i.e. every copy it would commit).
    submits: Arc<Mutex<Vec<String>>>,
    /// Every read-back query the node was asked, so a test can prove the skip came from a check.
    queries: Arc<Mutex<Vec<serde_json::Value>>>,
}

/// What the mock node should answer, so one harvester covers the read-back cases (B2) and the
/// refusal cases (B3) without rewriting the harness.
#[derive(Clone)]
struct NodeSpec {
    /// `created_at` of the content-matching record the store holds, or `None` for an empty store.
    stored_created_at: Option<String>,
    /// The status line and JSON body a SUBMIT answers (defaults to a committed 200).
    submit_answer: (&'static str, &'static str),
}

impl Default for NodeSpec {
    fn default() -> Self {
        Self {
            stored_created_at: None,
            submit_answer: ("200 OK", r#"{"status":"committed","memory_id":"mem-dup"}"#),
        }
    }
}

/// Seconds since the Unix epoch as an RFC 3339 `Z` timestamp, so a test can hand the mock a
/// `created_at` built from the same clock the spool filename uses.
fn rfc3339_from_epoch(secs: i64) -> String {
    fn civil_from_days(days: i64) -> (i64, i64, i64) {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (if m <= 2 { y + 1 } else { y }, m, d)
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// The current time as an RFC 3339 `Z` timestamp.
fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    rfc3339_from_epoch(secs)
}

fn spawn_node(spec: NodeSpec) -> Node {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let submits = Arc::new(Mutex::new(Vec::new()));
    let queries = Arc::new(Mutex::new(Vec::new()));
    let submits_seen = Arc::clone(&submits);
    let queries_seen = Arc::clone(&queries);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { return };
            let submits_seen = Arc::clone(&submits_seen);
            let queries_seen = Arc::clone(&queries_seen);
            let spec = spec.clone();
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let path = request_path(&raw);
                let body = request_body(&raw);
                let answer = if path == jack_sage::SUBMIT_PATH {
                    submits_seen.lock().unwrap().push(
                        body.get("content")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    );
                    http_answer(spec.submit_answer.0, spec.submit_answer.1)
                } else if path == jack_sage::EMBED_PATH {
                    http_json(r#"{"embedding":[0.1,0.2,0.3]}"#)
                } else if path == jack_sage::HYBRID_PATH || path == jack_sage::QUERY_PATH {
                    queries_seen.lock().unwrap().push(body.clone());
                    let committed_lane = body
                        .get("status_filter")
                        .and_then(serde_json::Value::as_str)
                        == Some(jack_sage::OBSERVED_STATUS_FILTER);
                    if let Some(created_at) = spec.stored_created_at.as_deref() {
                        if committed_lane {
                            http_json(
                                &serde_json::json!({
                                    "results": [{
                                        "memory_id": "mem-dup",
                                        "content": FACT,
                                        "memory_type": "fact",
                                        "status": jack_sage::OBSERVED_STATUS_FILTER,
                                        "confidence_score": 0.9,
                                        "created_at": created_at
                                    }],
                                    "total_count": 1,
                                    "filtered": {}
                                })
                                .to_string(),
                            )
                        } else {
                            http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
                        }
                    } else {
                        http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
                    }
                } else {
                    http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
                };
                let _ = sock.write_all(answer.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    Node {
        endpoint: format!("http://127.0.0.1:{}", addr.port()),
        submits,
        queries,
    }
}

fn config(endpoint: &str, outbox: &Path) -> HttpSageConfig {
    HttpSageConfig {
        endpoint: endpoint.to_string(),
        embed_endpoint: endpoint.to_string(),
        embed_model: "test-embed-model".into(),
        embedder_configured: false,
        agent_seed: vec![7u8; 32],
        embedding_provider: "openai-compatible:test:3".into(),
        min_confidence: 0.7,
        top_k: 5,
        provider: "jack".into(),
        domain_tag: None,
        commit_on_remember: false,
        verify_write: false,
        replaces: false,
        evidence: false,
        federation: jack_sage::RecallScope::Local,
        write_audit_path: None,
        embed_api_key: None,
        recall_timeout: std::time::Duration::from_secs(5),
        commit_timeout: std::time::Duration::from_secs(5),
        outbox_path: Some(outbox.to_path_buf()),
    }
}

/// Spool the submit body a slow commit left behind (the exact body the wire carried).
///
/// `spool_unconfirmed` is the #556 slow-node path's helper: the node was handed this submit and
/// its answer was lost, so the drain knows it may already hold the record.
fn spool_the_lost_write(dir: &Path) {
    let body = serde_json::json!({
        "content": FACT,
        "domain_tag": "facts",
        "confidence_score": 0.9,
        "memory_type": "fact",
        "provider": "jack",
    });
    let bytes = serde_json::to_vec(&body).unwrap();
    assert!(
        jack_sage::outbox::spool_unconfirmed(dir, "sage_remember", &bytes).is_some(),
        "the record must spool"
    );
}

/// #711 — THE RED. On exit a held submit must spool to the outbox AT ONCE instead of sleeping
/// through the held-retry schedule first (`HELD_RETRY_BACKOFF_SECS` = 2+4+6 s + jitter per
/// submit), which is what made a `ctrl+d` exit hang for minutes.
#[test]
fn an_exiting_transport_spools_a_held_submit_without_the_retry_sleeps() {
    let node = spawn_node(NodeSpec {
        stored_created_at: None,
        submit_answer: (
            "503 Service Unavailable",
            r#"{"title":"Signing key temporarily held","detail":"the fence is up"}"#,
        ),
    });
    let dir = scratch("held-exit");
    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
    transport.begin_exit();

    let request = jack_sage::RememberRequest::new(FACT);
    let started = std::time::Instant::now();
    let answer = transport.commit_remember(&request);
    let elapsed = started.elapsed();

    assert!(
        answer.is_err(),
        "#711: a held write at exit is a refusal, not a success"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "#711: an exiting transport must spool at once, not sleep through the held-retry schedule \
         (2+4+6 s + jitter); the submit took {elapsed:?}"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        1,
        "#711: the held write must be in the outbox for the next session"
    );
}

/// #711, the control: while the process is NOT exiting, the same held node still costs the
/// retry schedule — the bound comes from the exit flag, not from a shortened schedule.
#[test]
fn a_running_transport_still_waits_the_held_retry_schedule() {
    let node = spawn_node(NodeSpec {
        stored_created_at: None,
        submit_answer: (
            "503 Service Unavailable",
            r#"{"title":"Signing key temporarily held","detail":"the fence is up"}"#,
        ),
    });
    let dir = scratch("held-running");
    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();

    let request = jack_sage::RememberRequest::new(FACT);
    let started = std::time::Instant::now();
    let answer = transport.commit_remember(&request);
    let elapsed = started.elapsed();

    assert!(answer.is_err(), "a held write is a refusal");
    assert!(
        elapsed >= std::time::Duration::from_secs(2),
        "#711: a running transport must keep its held-retry schedule (first backoff 2 s); took \
         {elapsed:?}"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        1,
        "the held write still spools after the schedule is exhausted"
    );
}

/// #561 finding 1 — THE RED. The record is already in the store; the retry must find it by
/// content and retire the spooled copy, NOT post the identical body a second time (there is no
/// idempotency key for non-task memory, so a re-post is a second copy).
#[test]
fn a_spooled_retry_must_read_back_by_content_instead_of_posting_a_second_copy() {
    // The store holds the record the timed-out attempt wrote: a `created_at` at the spool time,
    // which is the state a read timeout leaves behind.
    let node = spawn_node(NodeSpec {
        stored_created_at: Some(now_rfc3339()),
        ..NodeSpec::default()
    });
    let dir = scratch("present");
    spool_the_lost_write(&dir);

    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
    transport.drain_outbox_now();

    let submits = node.submits.lock().unwrap().clone();
    let queries = node.queries.lock().unwrap().clone();
    assert!(
        submits.is_empty(),
        "#561 finding 1: the record was ALREADY committed, so a retry that re-posts the identical \
         body creates a second copy (non-task memory has no idempotency key). The drain must \
         read back by content first and retire the record. Submits the node saw: {submits:?}"
    );
    assert!(
        !queries.is_empty(),
        "the skip must come from a content read-back, not from dropping the record blind"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        0,
        "the record is already in the store, so the spooled copy is retired"
    );
}

/// #561 finding 1, the control: when the read-back finds NOTHING, the record really was lost and
/// the retry must still submit it and clear the queue — the fix must not turn into "never retry".
#[test]
fn a_spooled_retry_still_submits_when_the_read_back_finds_nothing() {
    let node = spawn_node(NodeSpec::default());
    let dir = scratch("absent");
    spool_the_lost_write(&dir);

    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
    transport.drain_outbox_now();

    let submits = node.submits.lock().unwrap().clone();
    assert_eq!(
        submits,
        vec![FACT.to_string()],
        "the record is not in the store, so the retry is the only way it lands"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        0,
        "a delivered record leaves the queue"
    );
}

/// Seconds since the Unix epoch right now.
fn now_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// How many records the dead-letter directory holds.
fn dead_lettered(dir: &Path) -> usize {
    std::fs::read_dir(dir.join(jack_sage::outbox::DEAD_LETTER_DIR_NAME))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                .count()
        })
        .unwrap_or(0)
}

/// #561 finding B2 (security's re-review) — THE RED. The store already holds the same TEXT from an
/// earlier turn: a re-stated fact, or the same text recorded in another domain. A read-back that
/// matches on `content` alone sees it, retires the spooled write, and the queued fact is never
/// submitted — silently lost.
///
/// Security's prescription: retire only when a same-content record exists with
/// `created_at >= spool_time - skew`. The record here predates the spool, so it is NOT this write:
/// the drain must submit.
#[test]
fn a_spooled_retry_must_not_retire_against_an_older_identical_record() {
    // A record the store already held long before this write was queued (an earlier turn).
    let older = rfc3339_from_epoch(now_epoch_seconds() - 86_400);
    let node = spawn_node(NodeSpec {
        stored_created_at: Some(older.clone()),
        ..NodeSpec::default()
    });
    let dir = scratch("older-identical");
    spool_the_lost_write(&dir);

    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
    transport.drain_outbox_now();

    let submits = node.submits.lock().unwrap().clone();
    assert_eq!(
        submits,
        vec![FACT.to_string()],
        "#561 B2: a same-content record with created_at {older} predates the spool, so it is a \
         DIFFERENT record (a re-stated fact, or the same text in another domain). The drain must \
         not retire the queued write against it — it must SUBMIT. Submits the node saw: {submits:?}"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        0,
        "after the submit lands the queue is empty"
    );
}

/// #561 finding B2, the positive control: a same-content record created AT the spool time IS the
/// write the timed-out attempt left behind, so it still retires the spooled copy (no second copy).
/// Without this the B2 fix could pass by never retiring anything.
#[test]
fn a_spooled_retry_still_retires_against_a_record_created_at_the_spool_time() {
    let node = spawn_node(NodeSpec {
        stored_created_at: Some(now_rfc3339()),
        ..NodeSpec::default()
    });
    let dir = scratch("fresh-identical");
    spool_the_lost_write(&dir);

    let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
    transport.drain_outbox_now();

    let submits = node.submits.lock().unwrap().clone();
    assert!(
        submits.is_empty(),
        "#561 B2: a same-content record created at the spool time IS this write, so the drain \
         must retire rather than double-write. Submits the node saw: {submits:?}"
    );
    assert_eq!(
        jack_sage::outbox::count(&dir),
        0,
        "the record is already in the store, so the spooled copy is retired"
    );
}

/// #561 finding B3 (security's re-review) — THE RED. A restarting or throttling node answers a
/// plain 502 / 503-without-fence / 504, or 429 / 408. Today the drain dead-letters every
/// `SubmitClass::Fail`, so the write is killed permanently instead of retried. The record must
/// STAY SPOOLED.
#[test]
fn a_transient_5xx_or_throttle_must_keep_the_record_spooled() {
    for (label, status_line, body) in [
        (
            "a plain 502",
            "502 Bad Gateway",
            r#"{"detail":"bad gateway"}"#,
        ),
        (
            "a 503 without the fence body",
            "503 Service Unavailable",
            r#"{"detail":"restarting"}"#,
        ),
        (
            "a 504",
            "504 Gateway Timeout",
            r#"{"detail":"gateway timeout"}"#,
        ),
        (
            "a 429",
            "429 Too Many Requests",
            r#"{"detail":"slow down"}"#,
        ),
        (
            "a 408",
            "408 Request Timeout",
            r#"{"detail":"request timeout"}"#,
        ),
    ] {
        let node = spawn_node(NodeSpec {
            stored_created_at: None,
            submit_answer: (status_line, body),
        });
        let dir = scratch("transient");
        spool_the_lost_write(&dir);

        let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
        transport.drain_outbox_now();

        let pending = jack_sage::outbox::count(&dir);
        assert_eq!(
            pending, 1,
            "#561 B3: {label} is a moment of node state, not a refusal of this body — the record \
             must stay spooled for the backoff, not be dead-lettered. Records left on disk: {pending}"
        );
        let dead_count = dead_lettered(&dir);
        assert_eq!(
            dead_count, 0,
            "#561 B3: {label} must NOT dead-letter the record (dead-letter dir holds {dead_count})"
        );
    }
}

/// #561 finding B3, the control: a genuine 4xx refusal (400, and 403 missing_write_grant) cannot
/// succeed on a retry, so the record IS dead-lettered and stops churning the retrier.
#[test]
fn a_definite_4xx_refusal_is_dead_lettered() {
    for (label, status_line, body) in [
        ("a 400", "400 Bad Request", r#"{"detail":"bad request"}"#),
        (
            "a 403 missing_write_grant",
            "403 Forbidden",
            r#"{"reason_code":"missing_write_grant","detail":"no write grant"}"#,
        ),
    ] {
        let node = spawn_node(NodeSpec {
            stored_created_at: None,
            submit_answer: (status_line, body),
        });
        let dir = scratch("refusal");
        spool_the_lost_write(&dir);

        let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
        transport.drain_outbox_now();

        let pending = jack_sage::outbox::count(&dir);
        assert_eq!(
            pending, 0,
            "#561 B3: {label} is a definite refusal of this body, so the record must leave the \
             queue rather than churn the retrier forever"
        );
        let dead_count = dead_lettered(&dir);
        assert_eq!(
            dead_count, 1,
            "#561 B3: {label} must dead-letter the record so an operator can see it was given up on"
        );
    }
}

/// #561 finding B3 (security's re-review at `ae4cde825`) — THE RED. The signing-key fence is
/// `SubmitClass::Held`, which is safe to resend identically (the fence is checked before anything
/// is signed or sent). It is answered 503 by the node, but the same fenced body has been observed
/// arriving as a **409** through a transport in front of it (`submit_class.rs` records this).
///
/// The predicate keyed on the raw status, so `is_definite_refusal(409, Held)` fell through to the
/// 4xx arm and the record was dead-lettered with a "permanently refused" notice — though the
/// drain's own comment says a Held fence stays spooled. The class must be checked first.
#[test]
fn a_held_fence_at_409_must_keep_the_record_spooled() {
    for (label, status_line) in [
        ("a fence at 409", "409 Conflict"),
        ("a fence at 503", "503 Service Unavailable"),
    ] {
        let node = spawn_node(NodeSpec {
            stored_created_at: None,
            submit_answer: (
                status_line,
                r#"{"title":"Signing key temporarily held","detail":"the fence is up"}"#,
            ),
        });
        let dir = scratch("fence409");
        spool_the_lost_write(&dir);

        let transport = HttpSageTransport::new(config(&node.endpoint, &dir)).unwrap();
        transport.drain_outbox_now();

        let pending = jack_sage::outbox::count(&dir);
        assert_eq!(
            pending, 1,
            "#561 B3: {label} is a Held fence, not a refusal of this body — the record must stay \
             spooled for the next drain, not be dead-lettered. Records left on disk: {pending}"
        );
        let dead_count = dead_lettered(&dir);
        assert_eq!(
            dead_count, 0,
            "#561 B3: {label} must NOT dead-letter the record (dead-letter dir holds {dead_count})"
        );
    }
}
