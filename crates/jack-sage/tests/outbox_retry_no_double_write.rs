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

use jack_sage::{HttpSageConfig, HttpSageTransport};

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

/// One HTTP/1.1 JSON answer.
fn http_json(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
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

fn spawn_node(present_in_store: bool) -> Node {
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
                    http_json(r#"{"status":"committed","memory_id":"mem-dup"}"#)
                } else if path == jack_sage::EMBED_PATH {
                    http_json(r#"{"embedding":[0.1,0.2,0.3]}"#)
                } else if path == jack_sage::HYBRID_PATH || path == jack_sage::QUERY_PATH {
                    queries_seen.lock().unwrap().push(body.clone());
                    let committed_lane = body
                        .get("status_filter")
                        .and_then(serde_json::Value::as_str)
                        == Some(jack_sage::OBSERVED_STATUS_FILTER);
                    if present_in_store && committed_lane {
                        http_json(
                            &serde_json::json!({
                                "results": [{
                                    "memory_id": "mem-dup",
                                    "content": FACT,
                                    "memory_type": "fact",
                                    "status": jack_sage::OBSERVED_STATUS_FILTER,
                                    "confidence_score": 0.9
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

/// #561 finding 1 — THE RED. The record is already in the store; the retry must find it by
/// content and retire the spooled copy, NOT post the identical body a second time (there is no
/// idempotency key for non-task memory, so a re-post is a second copy).
#[test]
fn a_spooled_retry_must_read_back_by_content_instead_of_posting_a_second_copy() {
    let node = spawn_node(true);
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
    let node = spawn_node(false);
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
