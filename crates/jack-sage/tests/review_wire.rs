//! Offline contract tests for the **review surface** wire (#436 S2).
//!
//! The routes and shapes are the node's own (`l33tdawg/sage@96c29752`, the pin then): the dashboard
//! review queue and decision endpoints. A std-only TCP mock stands in for the node, so the
//! request the surface really sends — method, path, body, and the operator headers — is asserted
//! on the test thread rather than inferred.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use jack_sage::{ReviewClient, ReviewDecision, SageError};

/// One captured request, asserted on the TEST thread. A panic inside a mock's handler thread does
/// NOT fail the test, so every assertion travels back here rather than living there.
struct Captured {
    head: String,
    body: Vec<u8>,
}

/// Accept exactly one connection, return its raw request to the test, answer with a fixed
/// status/body.
fn spawn_capturing_mock(
    status: u16,
    response_body: &'static str,
) -> (String, std::sync::mpsc::Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let raw = read_request(&mut stream);
        let split = find(&raw, b"\r\n\r\n").unwrap_or(raw.len());
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let body = raw.get(split + 4..).unwrap_or(&[]).to_vec();
        let _ = tx.send(Captured { head, body });
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            response_body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.write_all(response_body.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://127.0.0.1:{}", addr.port()), rx)
}

/// Read one full request (head + body), honouring Content-Length.
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    buf
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

const QUEUE_BODY: &str = r#"{
  "gate": {
    "enabled": true,
    "judge_version": "local:abc123|debias=false",
    "judges": 1,
    "evidence_judges": 1,
    "include_domains": [],
    "exempt_domains": ["machine.catalog"]
  },
  "items": [
    {
      "memory_id": "mem-1",
      "domain_tag": "jack-core",
      "memory_type": "observation",
      "content": "the child settle leaves the row on screen",
      "reason": "lasting p_yes below the acceptance bar",
      "p_yes": 0.31,
      "held_at": "2026-11-01T20:00:00Z"
    },
    {
      "memory_id": "mem-2",
      "content_unavailable": true,
      "reason": "content is locked",
      "p_yes": 0.5,
      "held_at": "2026-11-01T20:01:00Z"
    }
  ],
  "count": 2
}"#;

#[test]
fn the_review_queue_is_the_nodes_operator_route() {
    let (endpoint, rx) = spawn_capturing_mock(200, QUEUE_BODY);
    let queue = ReviewClient::new(endpoint.clone())
        .queue(5)
        .expect("the queue parses");
    let req = rx.recv().expect("one request captured");
    assert!(
        req.head
            .starts_with("GET /v1/dashboard/memory/review-queue?limit=5 "),
        "the queue route is the node's own: {}",
        req.head.lines().next().unwrap_or("")
    );
    // The operator surface on an unencrypted node is the same-machine, same-origin browser
    // shape; the Host must be the loopback authority the Origin names.
    assert!(
        req.head.contains(&format!("Origin: {endpoint}")),
        "Origin must match the request authority: {}",
        req.head
    );
    assert!(
        req.head.contains("Sec-Fetch-Site: same-origin"),
        "the node's local browser boundary wants Sec-Fetch-Site: {}",
        req.head
    );
    assert!(
        !req.head.to_ascii_lowercase().contains("x-agent-id"),
        "a signed agent is deliberately NOT an operator on these routes: {}",
        req.head
    );

    assert!(queue.gate.enabled);
    assert_eq!(queue.gate.judges, 1);
    assert_eq!(
        queue.gate.exempt_domains,
        vec!["machine.catalog".to_string()]
    );
    assert_eq!(queue.count, 2);
    assert!(queue.holds_any());
    assert!(!queue.has_more());
    assert_eq!(queue.items[0].memory_id, "mem-1");
    assert_eq!(queue.items[0].domain_tag, "jack-core");
    assert!((queue.items[0].p_yes - 0.31).abs() < f64::EPSILON);
    assert_eq!(
        queue.items[0].reason,
        "lasting p_yes below the acceptance bar"
    );
    assert!(queue.items[1].content_unavailable);
}

#[test]
fn an_accept_posts_the_nodes_decision_contract() {
    let (endpoint, rx) = spawn_capturing_mock(
        200,
        r#"{"memory_id":"mem-1","decision":"accept","note":"applied on the next voter tick"}"#,
    );
    let receipt = ReviewClient::new(endpoint)
        .decide("mem-1", ReviewDecision::Accept, "operator says keep it")
        .expect("the decision parses");
    let req = rx.recv().expect("one request captured");
    assert!(
        req.head
            .starts_with("POST /v1/dashboard/memory/mem-1/review "),
        "the decision route is the node's own: {}",
        req.head.lines().next().unwrap_or("")
    );
    let body: serde_json::Value = serde_json::from_slice(&req.body).expect("a JSON body");
    assert_eq!(body["decision"], "accept");
    assert_eq!(body["note"], "operator says keep it");
    assert_eq!(receipt.memory_id, "mem-1");
    assert_eq!(receipt.decision, "accept");
}

#[test]
fn a_reject_sends_the_reject_word() {
    let (endpoint, rx) = spawn_capturing_mock(
        200,
        r#"{"memory_id":"mem-2","decision":"reject","note":"applied"}"#,
    );
    ReviewClient::new(endpoint)
        .decide("mem-2", ReviewDecision::Reject, "")
        .expect("the decision parses");
    let req = rx.recv().expect("one request captured");
    let body: serde_json::Value = serde_json::from_slice(&req.body).expect("a JSON body");
    assert_eq!(body["decision"], "reject");
}

/// #498: every held field is `serde(default)`, so a body that is not the queue shape would parse
/// as an empty queue and tell the operator "nothing is held". That is the false reassurance this
/// surface exists to prevent; an unexpected body is a loud malformed error instead.
#[test]
fn an_unexpected_queue_body_is_malformed_not_an_empty_queue() {
    let (endpoint, _rx) = spawn_capturing_mock(200, r#"{"ok":true}"#);
    let err = ReviewClient::new(endpoint)
        .queue(50)
        .expect_err("a body without `items` is not the node's queue");
    assert!(matches!(err, SageError::Malformed { .. }), "{err:?}");
    assert!(
        err.to_string().contains("no `items`"),
        "the reason must name the missing field: {err}"
    );
}

/// A Go nil slice serialises as `null`; that is a legitimate EMPTY page, not a malformed one.
#[test]
fn a_null_items_page_is_an_empty_queue() {
    let (endpoint, _rx) =
        spawn_capturing_mock(200, r#"{"gate":{"enabled":true},"items":null,"count":0}"#);
    let queue = ReviewClient::new(endpoint)
        .queue(50)
        .expect("null items is an empty page");
    assert!(!queue.holds_any());
}

/// #498: a continuation cursor is part of the route's contract and must reach the node
/// percent-encoded — never dropped, so a long queue can be enumerated page by page.
///
/// The cursor carries a space on purpose: it is a byte the query must escape, and unlike an
/// encoded path separator it is not an internal-URL shape (the publication scan reds those).
#[test]
fn the_queue_cursor_is_forwarded_percent_encoded() {
    let (endpoint, rx) = spawn_capturing_mock(
        200,
        r#"{"gate":{"enabled":true},"items":[],"count":0,"next_cursor":"next page"}"#,
    );
    ReviewClient::new(endpoint)
        .queue_page(5, Some("a b"))
        .expect("the page parses");
    let req = rx.recv().expect("one request captured");
    assert!(
        req.head
            .starts_with("GET /v1/dashboard/memory/review-queue?limit=5&cursor=a%20b "),
        "the cursor must be forwarded, escaped: {}",
        req.head.lines().next().unwrap_or("")
    );
}

#[test]
fn a_disabled_gate_is_reported_not_an_empty_queue() {
    let (endpoint, _rx) =
        spawn_capturing_mock(200, r#"{"gate":{"enabled":false},"items":[],"count":0}"#);
    let queue = ReviewClient::new(endpoint)
        .queue(50)
        .expect("a disabled gate is a valid answer");
    assert!(
        !queue.gate.enabled,
        "gate-off must be distinguishable from empty"
    );
    assert!(!queue.holds_any());
}

#[test]
fn an_encrypted_node_is_a_loud_rejection() {
    let (endpoint, _rx) =
        spawn_capturing_mock(401, r#"{"error":"unauthorized","login_required":true}"#);
    let err = ReviewClient::new(endpoint)
        .queue(50)
        .expect_err("an encrypted node cannot be read by Jack");
    // Match by reference: a by-value pattern would move `err` before the else block could name it.
    let SageError::Rejected { detail, .. } = &err else {
        panic!("expected Rejected, got {err:?}");
    };
    assert!(detail.contains("401"), "the status must be named: {detail}");
    assert!(
        detail.contains("encrypted"),
        "the reason must be named, not folded into an empty queue: {detail}"
    );
}
