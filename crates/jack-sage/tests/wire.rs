//! Offline contract tests for the observed SAGE recall wire (#108, fixture
//! `sage-recall-wire.json`): the two-step embed→query path, the request signing, the
//! client-side rename onto the §2.2 envelope, and the empty/broken/embedding error taxonomy.
//!
//! A std-only TCP mock stands in for the node so the wire framing is exercised end-to-end with
//! no network and no gateway.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use jack_sage::{
    signed_message, DomainOwnership, Enrollment, HookedSage, HttpSageConfig, HttpSageTransport,
    OwnershipAnswer, RecallOutcome, RecallRequest, SageError, SageTransport,
};

/// A scripted HTTP response keyed by a path substring.
struct Route {
    path: &'static str,
    status: u16,
    body: &'static str,
}

fn spawn_mock(routes: Vec<Route>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for route in routes {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            handle(stream, &route);
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

/// Read one full request (head + body), honouring Content-Length so the whole body is consumed
/// before we answer (the client waits for a response and we must not reply mid-request).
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

fn handle(mut stream: TcpStream, route: &Route) {
    let buf = read_request(&mut stream);
    let req_head = String::from_utf8_lossy(&buf);
    assert!(
        req_head.contains(route.path),
        "mock expected `{}` but saw `{}`",
        route.path,
        req_head.lines().next().unwrap_or("")
    );
    let body = route.body.as_bytes().to_vec();
    let response = format!(
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        route.status,
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

/// One captured request, asserted on the TEST thread. A panic inside a mock's handler thread
/// does NOT fail the test, so a signature assertion must travel back here rather than live there.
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

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn config(endpoint: String) -> HttpSageConfig {
    HttpSageConfig {
        endpoint: endpoint.clone(),
        embed_endpoint: endpoint,
        embed_model: "test-embed-model".into(),
        // The default mock speaks the observed node path (`/v1/embed`); the dedicated OpenAI
        // path is opted into explicitly by `with_embedder(_, true)`.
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
        // #475: no embedder key in the fixture — the mock endpoint needs none.
        embed_api_key: None,
        recall_timeout: std::time::Duration::from_secs(60),
        commit_timeout: std::time::Duration::from_secs(60),
        // #125: no outbox I/O in this fixture.
        outbox_path: None,
    }
}

const EMBED_OK: &str = r#"{"embedding":[0.1,0.2,0.3],"len":3}"#;

fn record_json() -> &'static str {
    r#"{"memory_id":"11111111-1111-1111-1111-111111111111",
        "submitting_agent":"aa","content":"jack-m7-gate-deadbeef the full value",
        "content_hash":"cc","memory_type":"fact","domain_tag":"jack-dev",
        "confidence_score":0.91,"initial_confidence":0.8,"corroboration_count":0,
        "challenge_count":0,"evidence_counts_available":true,"classification":0,
        "status":"committed","created_at":"2026-10-05T00:00:00Z",
        "committed_at":"2026-10-05T00:01:00Z","source_kind":"local_native"}"#
}

fn call(t: &HttpSageTransport, query: &str) -> Result<serde_json::Value, SageError> {
    let input = serde_json::to_value(RecallRequest::new(query)).unwrap();
    t.call("sage_recall", &input)
}

#[test]
fn signed_message_reproduces_the_captured_embed_request() {
    // Payload captured in sage-recall-wire.log (056): the scheme must reproduce these exact bytes.
    let msg = signed_message(
        "POST",
        "/v1/embed",
        br#"{"text":"jack"}"#,
        1_791_184_709,
        &hex("81602b8556f4e5e4"),
    );
    assert_eq!(
        msg_hex(&msg),
        "2201ced3cab3104dbe35a7f7d931d8f7e0d047cc31f55c6f0b552749135699a7000000006ac34f4581602b8556f4e5e4"
    );
}

#[test]
fn recall_round_trips_and_renames_the_wire_shape() {
    let endpoint = spawn_mock(vec![
        Route { path: "/v1/embed", status: 200, body: EMBED_OK },
        // #436 S1b: hybrid is the default recall lane; this mock asserts the path it receives.
        Route {
            path: "/v1/memory/hybrid",
            status: 200,
            body: r#"{"results":[RECORD],"total_count":1,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#
                .replace("RECORD", record_json())
                .leak(),
        },
    ]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    let value = call(&t, "jack-m7-gate-").unwrap();
    let envelope: jack_sage::RecallEnvelope = serde_json::from_value(value).unwrap();
    // The rename: wire `memory_type`/`domain_tag`/`confidence_score` → §2.2 `type`/`domain`/`confidence`.
    assert_eq!(envelope.memories.len(), 1);
    let r = &envelope.memories[0];
    assert_eq!(r.memory_type, "fact");
    assert_eq!(r.domain, "jack-dev");
    assert_eq!(r.confidence, 0.91);
    // `initial_confidence`/`committed_at` are dropped; `foreign`/`trust` are synthesised.
    assert!(!r.foreign);
    assert!(r.trust.is_empty());
    let outcome = RecallOutcome::from_envelope(envelope);
    assert!(outcome.has_data());
    assert_eq!(outcome.sentinel(), Some(jack_sage::MEMORY_SENTINEL));
    assert!(outcome
        .render()
        .contains("jack-m7-gate-deadbeef the full value"));
}

#[test]
fn empty_store_is_ok_empty_not_broken() {
    let endpoint = spawn_mock(vec![
        Route {
            path: "/v1/embed",
            status: 200,
            body: EMBED_OK,
        },
        Route {
            path: "/v1/memory/hybrid",
            status: 200,
            body: r#"{"results":[],"total_count":0,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
        },
    ]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    let envelope: jack_sage::RecallEnvelope =
        serde_json::from_value(call(&t, "nothing").unwrap()).unwrap();
    let outcome = RecallOutcome::from_envelope(envelope);
    assert_eq!(outcome.status(), jack_sage::RecallStatus::Empty);
    assert!(outcome.sentinel().is_none());
}

#[test]
fn withheld_is_data_not_empty_and_gets_a_synthesised_filter_note() {
    let endpoint = spawn_mock(vec![
        Route {
            path: "/v1/embed",
            status: 200,
            body: EMBED_OK,
        },
        Route {
            path: "/v1/memory/hybrid",
            status: 200,
            body: r#"{"results":[],"total_count":0,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":1853}}"#,
        },
    ]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    let envelope: jack_sage::RecallEnvelope =
        serde_json::from_value(call(&t, "nothing").unwrap()).unwrap();
    assert_eq!(envelope.hidden_by_confidence_floor, 1853);
    assert_eq!(envelope.confidence_floor, 0.7);
    assert!(envelope
        .filter_note
        .as_deref()
        .unwrap()
        .contains("1853 candidate(s)"));
    // Synthesised client-side fields name the lane recall actually ran (#364/#436): the shared
    // helper wires no dedicated embedder and the mock's `/v1/embed` carries no stamp, so the
    // recall lane ran — the hybrid route is the default since #436 S1b — `hybrid`, not degraded.
    // The stamp pairing itself is proven in `the_embed_stamp_decides_the_reported_mode`.
    assert_eq!(envelope.recall_mode, "hybrid");
    assert!(!envelope.semantic_degraded);
    assert_eq!(
        RecallOutcome::from_envelope(envelope).status(),
        jack_sage::RecallStatus::Withheld
    );
}

/// #364, superseding #226's inference: the envelope's mode fields name the lane recall actually
/// ran, and the lane is decided by the node's own `embedding_provider` stamp — not by whether a
/// *dedicated* embedder happens to be configured. A `hash` stamp runs the text lane and must
/// report `keyword_only`/degraded; a semantic space (here the dedicated-embedder path) keeps the
/// recall lane and must report `hybrid`/not degraded since #436 S1b. Proven by driving the real
/// transport both ways, so the pairing can fail in either direction.
#[test]
fn the_embed_stamp_decides_the_reported_mode() {
    // A config whose only difference between the two runs is which embedder path it takes.
    fn with_embedder(endpoint: String, configured: bool) -> HttpSageConfig {
        let mut c = config(endpoint.clone());
        c.embedder_configured = configured;
        if configured {
            // A dedicated embedder is the full OpenAI endpoint, not the node's `/v1/embed`.
            c.embed_endpoint = format!("{endpoint}/v1/embeddings");
            c.embed_model = "gte-Qwen2-1.5B-instruct".into();
        }
        c
    }
    // A node that answers both steps, so the recall completes and we observe the *mode* fields.
    fn node(configured: bool) -> String {
        if configured {
            spawn_mock(vec![
                Route {
                    path: "/v1/embeddings",
                    status: 200,
                    body: r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#,
                },
                Route {
                    path: "/v1/memory/hybrid",
                    status: 200,
                    body: r#"{"results":[],"total_count":0,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
                },
            ])
        } else {
            // A fresh node's own embedder stamps the non-semantic `hash` space, so recall must
            // take the text lane to answer at all.
            spawn_mock(vec![
                Route {
                    path: "/v1/embed",
                    status: 200,
                    body: r#"{"embedding":[0.1,0.2,0.3],"dim":3,"embedding_provider":"hash"}"#,
                },
                Route {
                    path: "/v1/memory/search",
                    status: 200,
                    body: r#"{"results":[],"total_count":0,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
                },
            ])
        }
    }
    let envelope_for = |configured: bool| -> jack_sage::RecallEnvelope {
        let transport =
            HttpSageTransport::new(with_embedder(node(configured), configured)).unwrap();
        serde_json::from_value(call(&transport, "q").unwrap()).unwrap()
    };

    let keyword = envelope_for(false);
    assert!(
        keyword.semantic_degraded,
        "a hash-stamped node must report semantic_degraded=true"
    );
    assert_eq!(keyword.recall_mode, "keyword_only");
    // #603: the lane flag above is NOT a failure signal. This node ANSWERED — it simply answered
    // on the text lane — so `query_failed` must stay false and the empty answer must read as a
    // healthy empty store. The bundle-session smoke runs exactly this node (no embedder), and
    // keying the DEGRADED wording on `semantic_degraded` made it fail arm 4 by claiming a healthy
    // empty recall said "NOTHING about what the store holds".
    assert!(
        !keyword.query_failed,
        "a hash-lane answer ran the query, so it must NOT report query_failed"
    );
    let rendered = RecallOutcome::from_envelope(keyword).render();
    assert!(
        !rendered.contains("DEGRADED"),
        "a healthy hash-lane empty recall must not be worded as degraded: {rendered:?}"
    );
    assert!(
        rendered.contains("no memories matched this query"),
        "it must say the store has no such record: {rendered:?}"
    );

    let semantic = envelope_for(true);
    assert!(
        !semantic.semantic_degraded,
        "a configured embedder must NOT report degradation"
    );
    assert_eq!(semantic.recall_mode, "hybrid");
}

#[test]
fn embed_endpoint_error_is_named_as_the_embedding_dependency() {
    let endpoint = spawn_mock(vec![Route {
        path: "/v1/embed",
        status: 503,
        body: r#"{"detail":"embedding backend down"}"#,
    }]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    let err = call(&t, "anything").unwrap_err();
    assert!(err.is_embedding_unavailable(), "got {err:?}");
    let text = err.to_string();
    assert!(text.contains("embedding service unavailable"), "{text}");
    assert!(
        text.contains("SAGE_EMBEDDING_BASE_URL") || text.contains("JACK_EMBED_URL"),
        "{text}"
    );
    assert!(
        !err.is_transport(),
        "embedding down must not masquerade as node-down"
    );
}

#[test]
fn node_unreachable_is_a_transport_error_naming_sage() {
    // Bind then drop to get a definitely-closed port.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let t = HttpSageTransport::new(config(format!("http://127.0.0.1:{port}"))).unwrap();
    let err = call(&t, "anything").unwrap_err();
    assert!(err.is_transport(), "got {err:?}");
    assert!(err.to_string().contains("SAGE node unreachable"), "{err}");
}

/// #344: with a PREFIXED endpoint the signature must cover the path the request line actually
/// names. The pre-existing containment assertion cannot fail — `config()` uses a bare origin, so
/// the signed suffix and the requested path are the same string.
///
/// Fail-capable both ways: the positive arm reds against the old `submit_once` (which signed
/// `/v1/memory/submit` while requesting `/sage/v1/memory/submit`), and the second arm asserts the
/// suffix-only construction does NOT verify, so re-introducing the bug cannot pass silently.
#[test]
fn a_prefixed_endpoint_signs_exactly_the_path_it_requests() {
    let (origin, rx) = spawn_capturing_mock(200, r#"{"memory_id":"m"}"#);
    let mut cfg = config(format!("{origin}/sage"));
    cfg.commit_on_remember = true;
    let t = HttpSageTransport::new(cfg).unwrap();
    let input = serde_json::json!({"content": "jack-344 prefix", "domain": "jack-dev"});
    t.call("sage_remember", &input).unwrap();

    let captured = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("mock should have seen the submit");
    let request_line = captured.head.lines().next().unwrap_or("").to_string();
    assert_eq!(
        request_line, "POST /sage/v1/memory/submit HTTP/1.1",
        "the request must carry the prefixed path"
    );

    let header = |name: &str| -> String {
        captured
            .head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
            .unwrap_or_else(|| panic!("request is missing the {name} header"))
    };
    let agent = header("X-Agent-Id");
    let timestamp: i64 = header("X-Timestamp").parse().unwrap();
    let nonce = hex(&header("X-Nonce"));
    let signature = header("X-Signature");
    let requested = "/sage/v1/memory/submit";

    assert!(
        verifies(
            &agent,
            &signed_message("POST", requested, &captured.body, timestamp, &nonce),
            &signature
        ),
        "#344: the signature must cover the exact requested path {requested}"
    );
    assert!(
        !verifies(
            &agent,
            &signed_message(
                "POST",
                "/v1/memory/submit",
                &captured.body,
                timestamp,
                &nonce
            ),
            &signature
        ),
        "#344 revert arm: the pre-fix suffix-only path must not verify"
    );
}

/// #345: a failed semantic query degrades the recall — an empty envelope that SAYS it is degraded,
/// carrying the node's reason — instead of aborting the tool call.
///
/// The config here HAS an embedder, so a successful recall reports `hybrid` and
/// `semantic_degraded=false`; these assertions therefore cannot pass on the happy path (they red
/// against a harness that never reaches the degraded branch, because the call errors instead).
/// Since #436 S1b the default lane is hybrid, so BOTH lanes are scripted to fail — the fall-open
/// must be exhausted before the degraded envelope is the honest answer.
#[test]
fn a_failed_query_degrades_the_recall_instead_of_aborting() {
    for status in [500u16, 403] {
        let endpoint = spawn_mock(vec![
            Route {
                path: "/v1/embeddings",
                status: 200,
                body: r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#,
            },
            Route {
                path: "/v1/memory/hybrid",
                status,
                body: r#"{"title":"Query failed","detail":"node said no"}"#,
            },
            Route {
                path: "/v1/memory/query",
                status,
                body: r#"{"title":"Query failed","detail":"node said no"}"#,
            },
        ]);
        let mut cfg = config(endpoint.clone());
        cfg.embedder_configured = true;
        cfg.embed_endpoint = format!("{endpoint}/v1/embeddings");
        let t = HttpSageTransport::new(cfg).unwrap();
        let value = call(&t, "anything")
            .unwrap_or_else(|err| panic!("HTTP {status} query must degrade, not abort: {err:?}"));
        let envelope: jack_sage::RecallEnvelope = serde_json::from_value(value).unwrap();
        assert!(
            envelope.semantic_degraded,
            "the degraded marker must be SET and RETURNED (HTTP {status})"
        );
        // #603: the failure signal is `query_failed`, not the lane flag — this arm is the ONLY
        // site that sets it, and it is what the DEGRADED wording keys on.
        assert!(
            envelope.query_failed,
            "a query that never ran must report query_failed (HTTP {status})"
        );
        assert_eq!(envelope.recall_mode, "keyword_only");
        assert!(envelope.memories.is_empty());
        assert_eq!(envelope.total_count, 0);
        let note = envelope.filter_note.as_deref().unwrap_or("");
        assert!(
            note.contains("query failed"),
            "the failure must be carried in the returned envelope: {note:?}"
        );
    }
}

/// #603: a degraded recall must never render as a healthy empty store.
///
/// The incident: the managed node dies while a dedicated embedder is still alive, so the embed step
/// succeeds and the query degrades (`wire.rs`'s `#345` arm). The result is `RecallOutcome::Empty`
/// with `semantic_degraded: true` and the node's reason in `filter_note`. Before this change BOTH
/// hook surfaces rendered it as the healthy empty string — `render_warm` bypassed `render` and
/// printed [`RECENT_MEMORIES_NONE`], and `dispatch` injected nothing at all because `has_data()` is
/// false — so the two states were byte-identical in the turn. This drives the REAL transport against
/// the mock node, so the emitted text (not a hand-built envelope) is what is asserted.
///
/// `spawn_mock` serves exactly ONE connection per route, and each hook surface makes its own
/// embed+query round trip, so every surface below gets its OWN mock via these two helpers.
fn degrading_transport() -> HttpSageTransport {
    let endpoint = spawn_mock(vec![
        Route {
            path: "/v1/embeddings",
            status: 200,
            body: r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#,
        },
        Route {
            path: "/v1/memory/hybrid",
            status: 500,
            body: r#"{"title":"Query failed","detail":"node said no"}"#,
        },
        Route {
            path: "/v1/memory/query",
            status: 500,
            body: r#"{"title":"Query failed","detail":"node said no"}"#,
        },
    ]);
    let mut cfg = config(endpoint.clone());
    // A dedicated embedder, so the embed SUCCEEDS and the failure is the query's — the silent shape.
    cfg.embedder_configured = true;
    cfg.embed_endpoint = format!("{endpoint}/v1/embeddings");
    HttpSageTransport::new(cfg).unwrap()
}

fn empty_store_transport() -> HttpSageTransport {
    let endpoint = spawn_mock(vec![
        Route {
            path: "/v1/embeddings",
            status: 200,
            body: r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#,
        },
        Route {
            path: "/v1/memory/hybrid",
            status: 200,
            body: r#"{"results":[],"total_count":0,"filtered":{"by":["confidence_floor"],"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
        },
    ]);
    let mut cfg = config(endpoint.clone());
    cfg.embedder_configured = true;
    cfg.embed_endpoint = format!("{endpoint}/v1/embeddings");
    HttpSageTransport::new(cfg).unwrap()
}

#[test]
fn a_degraded_recall_is_visible_in_the_hook_context_and_never_renders_as_empty() {
    // The embedder is alive and the query fails: the degraded arm, not an error.
    let outcome = RecallOutcome::from_envelope(
        serde_json::from_value(
            call(&degrading_transport(), "degraded probe").expect("the query must degrade"),
        )
        .expect("the degraded arm returns an envelope"),
    );
    assert_eq!(
        outcome.status(),
        jack_sage::RecallStatus::Empty,
        "a degraded answer carries no rows, so it classifies Empty -- which is exactly why \
         Empty alone cannot decide the wording"
    );
    assert!(!outcome.has_data());
    let reason = outcome
        .degradation_note()
        .expect("the node's degradation reason must be readable off the outcome")
        .to_string();
    assert!(
        reason.contains("query failed"),
        "the node's failure text must be carried: {reason:?}"
    );

    // The SessionStart context: DEGRADED with the reason, never the healthy empty line.
    let ctx = HookedSage::new(degrading_transport())
        .session_start("degraded probe")
        .unwrap();
    assert!(
        ctx.contains(&reason),
        "the session-start context must carry the node's reason: {ctx:?}"
    );
    assert!(
        ctx.contains(jack_sage::RECENT_MEMORIES_DEGRADED),
        "the session-start context must be marked DEGRADED: {ctx:?}"
    );
    assert!(
        !ctx.contains(jack_sage::RECENT_MEMORIES_NONE),
        "a degraded recall must NOT be worded as an empty store: {ctx:?}"
    );

    // The mid-turn hook: a warning string, not silence. `has_data()` is false here, so before this
    // change the whole arm returned `None` -- no context and no warning.
    let injected = HookedSage::new(degrading_transport())
        .dispatch(
            "UserPromptSubmit",
            &serde_json::json!({"prompt": "degraded probe"}),
        )
        .unwrap()
        .expect("a degraded mid-turn recall must inject a warning, not nothing");
    assert!(
        injected.contains(&reason),
        "the mid-turn warning must carry the node's reason: {injected:?}"
    );
    assert!(
        injected.contains("DEGRADED"),
        "the mid-turn warning must be marked DEGRADED: {injected:?}"
    );
    assert!(
        !injected.contains(jack_sage::RECENT_MEMORIES_NONE),
        "the mid-turn warning must not claim the store returned none: {injected:?}"
    );
}

/// The control for the test above: a HEALTHY empty store still says so, on both surfaces. Without
/// this, "always print DEGRADED" would pass — and the honest empty answer is the behaviour #217
/// exists to protect.
#[test]
fn a_healthy_empty_store_still_renders_as_empty_on_both_hook_surfaces() {
    let outcome = RecallOutcome::from_envelope(
        serde_json::from_value(call(&empty_store_transport(), "empty probe").unwrap()).unwrap(),
    );
    assert!(
        outcome.degradation_note().is_none(),
        "a healthy zero-result answer carries NO degradation note -- this is the only signal that \
         an empty answer may be believed"
    );
    let ctx = HookedSage::new(empty_store_transport())
        .session_start("empty probe")
        .unwrap();
    assert!(
        ctx.contains(jack_sage::RECENT_MEMORIES_NONE),
        "a genuinely empty store must still say so: {ctx:?}"
    );
    assert!(
        !ctx.contains(jack_sage::RECENT_MEMORIES_DEGRADED),
        "a healthy empty store must NOT be worded as degraded: {ctx:?}"
    );
    assert_eq!(
        HookedSage::new(empty_store_transport())
            .dispatch(
                "UserPromptSubmit",
                &serde_json::json!({"prompt": "empty probe"})
            )
            .unwrap(),
        None,
        "a cold store still injects nothing"
    );
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn msg_hex(m: &[u8]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Goldens: the signing INPUT observed from the running reference (issue #108).
//
// These verify the RECORDED Ed25519 signatures over `signed_message(...)` with the recorded public
// key. That is non-circular: a signature that fits many canonicalisations cannot be produced by
// the canonicalisation alone — this is the observation, replayed offline.
// ---------------------------------------------------------------------------

const SIGNING_FIXTURE: &str =
    include_str!("../../../conformance/fixtures/jack/sage-signing-observed.json");

#[derive(serde::Deserialize)]
struct SigningFixture {
    vectors: Vec<SigningVector>,
}

#[derive(Clone, serde::Deserialize)]
struct SigningVector {
    id: String,
    method: String,
    path: String,
    body: String,
    nonce: String,
    timestamp: i64,
    agent_id: String,
    signature: String,
}

fn signing_vectors() -> Vec<SigningVector> {
    serde_json::from_str::<SigningFixture>(SIGNING_FIXTURE)
        .expect("signing fixture parses")
        .vectors
}

fn message_of(v: &SigningVector) -> Vec<u8> {
    signed_message(
        &v.method,
        &v.path,
        v.body.as_bytes(),
        v.timestamp,
        &hex(&v.nonce),
    )
}

/// Ed25519-verify `sig` over `msg` under the recorded public key.
fn verifies(public_key_hex: &str, msg: &[u8], sig_hex: &str) -> bool {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, hex(public_key_hex))
        .verify(msg, &hex(sig_hex))
        .is_ok()
}

#[test]
fn observed_canonicalisation_reproduces_every_recorded_signature() {
    let vectors = signing_vectors();
    assert!(vectors.len() >= 5, "need the recorded controlled pairs");
    for v in &vectors {
        assert!(
            verifies(&v.agent_id, &message_of(v), &v.signature),
            "vector {} does not verify under signed_message",
            v.id
        );
    }
}

#[test]
fn observed_message_has_the_recorded_order_and_separators() {
    // Vector 027: `POST /v1/embed` body `{"text":"jack"}`. Pins method + " " + path + "\n" + body,
    // then BE64(timestamp), then the raw nonce — exactly.
    let msg = signed_message(
        "POST",
        "/v1/embed",
        br#"{"text":"jack"}"#,
        1_791_202_641,
        &hex("9b98cfc14a864bce"),
    );
    assert_eq!(
        msg_hex(&msg),
        "2201ced3cab3104dbe35a7f7d931d8f7e0d047cc31f55c6f0b552749135699a7\
         000000006ac395519b98cfc14a864bce"
    );
    // ...and that the RECORDED signature verifies over exactly those bytes.
    let v = signing_vectors()
        .into_iter()
        .find(|v| v.id == "027")
        .unwrap();
    assert!(verifies(&v.agent_id, &msg, &v.signature));
}

#[test]
fn a_covered_field_changes_the_signature() {
    let vectors = signing_vectors();
    let get = |id: &str| vectors.iter().find(|v| v.id == id).unwrap().clone();

    // Identical method/path/body, different nonce + timestamp: signatures differ and neither
    // verifies over the other's message — so nonce and timestamp are covered.
    let a = get("062");
    let b = get("067");
    assert_eq!(
        (a.method.as_str(), a.path.as_str(), a.body.as_str()),
        (b.method.as_str(), b.path.as_str(), b.body.as_str())
    );
    assert_ne!(a.nonce, b.nonce);
    assert_ne!(a.timestamp, b.timestamp);
    assert_ne!(a.signature, b.signature);
    assert!(verifies(&a.agent_id, &message_of(&a), &a.signature));
    assert!(
        !verifies(&a.agent_id, &message_of(&b), &a.signature),
        "a signature must not verify once the nonce/timestamp are swapped"
    );

    // One-field body change (027 -> 029): signature differs, cross-verification fails -> body covered.
    let one = get("027");
    let two = get("029");
    assert_ne!(one.body, two.body);
    assert_ne!(one.signature, two.signature);
    assert!(!verifies(&one.agent_id, &message_of(&two), &one.signature));

    // Mutate each covered field individually against vector 027's recorded signature.
    let base = &one;
    let good = base.signature.clone();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "different method",
            signed_message(
                "PUT",
                &base.path,
                base.body.as_bytes(),
                base.timestamp,
                &hex(&base.nonce),
            ),
        ),
        (
            "different path",
            signed_message(
                &base.method,
                "/v1/memory/query",
                base.body.as_bytes(),
                base.timestamp,
                &hex(&base.nonce),
            ),
        ),
        (
            "one body byte changed",
            signed_message(
                &base.method,
                &base.path,
                br#"{"text":"jAck"}"#,
                base.timestamp,
                &hex(&base.nonce),
            ),
        ),
        (
            "timestamp +1",
            signed_message(
                &base.method,
                &base.path,
                base.body.as_bytes(),
                base.timestamp + 1,
                &hex(&base.nonce),
            ),
        ),
        (
            "different nonce",
            signed_message(
                &base.method,
                &base.path,
                base.body.as_bytes(),
                base.timestamp,
                &hex("0000000000000001"),
            ),
        ),
    ];
    for (what, msg) in cases {
        assert_ne!(
            msg_hex(&msg),
            msg_hex(&message_of(base)),
            "{what} must change the input"
        );
        assert!(
            !verifies(&base.agent_id, &msg, &good),
            "recorded signature must reject {what}"
        );
    }
}

#[test]
fn agent_id_is_not_part_of_the_signed_bytes() {
    // The public key appears in X-Agent-Id but NOT in the message: appending it breaks verification.
    let v = signing_vectors()
        .into_iter()
        .find(|v| v.id == "027")
        .unwrap();
    let mut with_key = message_of(&v);
    with_key.extend_from_slice(&hex(&v.agent_id));
    assert!(
        !verifies(&v.agent_id, &with_key, &v.signature),
        "X-Agent-Id must not be a signed field"
    );
}

/// #322: `POST /v1/agent/register` is how an ordinary identity becomes eligible for the board.
/// The observed success status is 202; the node converges an already-enrolled key rather than
/// rejecting it.
#[test]
fn register_agent_accepts_the_observed_202_and_a_repeat_409() {
    for (status, what) in [(202, "accepted"), (409, "already enrolled")] {
        let body: &'static str = r#"{"tx_hash":"aa","nonce":1,"committed":true,"message":"ok"}"#;
        let endpoint = spawn_mock(vec![Route {
            path: "/v1/agent/register",
            status,
            body,
        }]);
        let t = HttpSageTransport::new(config(endpoint)).unwrap();
        assert_eq!(
            t.register_agent("jack", None).unwrap(),
            Enrollment::Registered,
            "HTTP {status} ({what}) must read as enrolled, not as a failure"
        );
    }
}

/// #523: the pinned node answers a NEWLY registered principal with **201 Created** and
/// `{"status":"pending_review","approval_required":true}`. That is not admission: it must parse
/// to `PendingReview` so `enroll` can state the approval remedy instead of staying silent.
#[test]
fn register_agent_reads_the_201_pending_body_as_pending_review() {
    let body = r#"{"status":"pending_review","approval_required":true,"agent_id":"1adbefc9","message":"awaiting approval"}"#;
    let endpoint = spawn_mock(vec![Route {
        path: "/v1/agent/register",
        status: 201,
        body,
    }]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    assert_eq!(
        t.register_agent("jack", None).unwrap(),
        Enrollment::PendingReview {
            detail: body.to_string()
        },
        "a 201 pending body must NOT read as Registered"
    );
}

/// #322: the node's refusal for its genesis admin is its OWN classified outcome, not a generic
/// rejection — the remedy is identity separation, not a retry.
#[test]
fn register_agent_classifies_the_root_refusal_by_its_error_body() {
    let endpoint = spawn_mock(vec![Route {
        path: "/v1/agent/register",
        status: 403,
        body: r#"{"detail":"CEREBRUM Root cannot register or update an ordinary agent identity.","status":403,"title":"Root is not an agent","type":"https://sage.dev/errors/root-not-agent"}"#,
    }]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    assert_eq!(
        t.register_agent("jack", None).unwrap(),
        Enrollment::RootIdentity,
        "the root-not-agent 403 must be RootIdentity, never a generic rejection"
    );
}

/// #322: a 403 that is NOT the Root refusal stays distinguishable — the node's own body is
/// carried so a "pending review" can never be misfiled as Root.
#[test]
fn register_agent_keeps_a_non_root_403_as_its_own_rejection() {
    let endpoint = spawn_mock(vec![Route {
        path: "/v1/agent/register",
        status: 403,
        body: r#"{"detail":"agent enrollment is pending local review","status":403}"#,
    }]);
    let t = HttpSageTransport::new(config(endpoint)).unwrap();
    match t.register_agent("jack", None).unwrap() {
        Enrollment::Rejected { status, detail } => {
            assert_eq!(status, 403);
            assert!(
                detail.contains("pending local review"),
                "the node's own reason must be quoted, got: {detail}"
            );
        }
        other => panic!("a non-root 403 must not be classified as {other:?}"),
    }
}

// ---- #909: the companion must OWN its own memory domain -------------------------------------

/// The two seeds the repair signs with. Distinct values so the two agent ids differ and the
/// propose/reassign bodies can be told apart.
const COMPANION_SEED: [u8; 32] = [3u8; 32];
const ROOT_SEED: [u8; 32] = [9u8; 32];

fn id_of(seed: &[u8]) -> String {
    jack_sage::SageSigner::from_seed(seed)
        .unwrap()
        .agent_id()
        .to_string()
}

/// A stub that answers a scripted sequence and records every request line it saw, so a test can
/// assert how MANY requests were made (an owned domain must produce exactly one) as well as what
/// they carried. The path each route names must match, or the test fails.
struct OwnershipStub {
    endpoint: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

fn spawn_ownership_stub(routes: Vec<Route>) -> OwnershipStub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for route in routes {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let buf = read_request(&mut stream);
            let head = String::from_utf8_lossy(&buf).to_string();
            let request_line = head.lines().next().unwrap_or_default().to_string();
            assert!(
                request_line.contains(route.path),
                "stub expected `{}`, saw `{request_line}`",
                route.path
            );
            sink.lock().unwrap().push(head);
            let body = route.body.as_bytes().to_vec();
            let response = format!(
                "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                route.status,
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    OwnershipStub {
        endpoint: format!("http://127.0.0.1:{}", addr.port()),
        seen,
    }
}

impl OwnershipStub {
    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// Standard base64 decode (test side of [`jack_sage::reassign_payload`]).
fn b64_decode(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut width = 0u32;
    let mut out = Vec::new();
    for byte in text.bytes() {
        let Some(index) = ALPHABET.iter().position(|a| *a == byte) else {
            continue; // padding and whitespace
        };
        bits = (bits << 6) | index as u32;
        width += 6;
        if width >= 8 {
            width -= 8;
            out.push((bits >> width) as u8);
        }
    }
    out
}

/// The JSON body a stub recorded for the request at `index`, as a value.
fn body_of(requests: &[String], index: usize) -> serde_json::Value {
    let raw = &requests[index];
    let split = find(raw.as_bytes(), b"\r\n\r\n").expect("a request has a header terminator") + 4;
    serde_json::from_slice(&raw.as_bytes()[split..]).expect("the request body is JSON")
}

/// #909, the idempotent half: an OWNED domain costs exactly ONE request (the read) and writes
/// nothing. Without this rule every session on a healthy node would run the governance dance and
/// collide with the proposal cooldown.
#[test]
fn an_already_owned_domain_makes_no_write_at_all() {
    let stub = spawn_ownership_stub(vec![Route {
        path: "/v1/agent/me/domains/owned",
        status: 200,
        body: r#"{"domains":["jack.agents","other"],"scope":"authoritative_current_owner"}"#,
    }]);
    let outcome = jack_sage::ensure_agent_domain_owned(
        &stub.endpoint,
        "jack.agents",
        &COMPANION_SEED,
        &ROOT_SEED,
    );
    assert_eq!(outcome, DomainOwnership::AlreadyOwned);
    let requests = stub.requests();
    assert_eq!(
        requests.len(),
        1,
        "an owned domain must not be re-repaired, got {requests:?}"
    );
    assert!(
        requests[0].starts_with("GET "),
        "the one request is the read"
    );
}

/// #909, the defect itself: an UNOWNED domain is registered as Root, proposed, reassigned, and only
/// the node's own re-read makes it `Repaired` — the fact that we posted is not the proof.
#[test]
fn an_unowned_domain_is_register_propose_reassign_then_verified() {
    let (companion, root) = (id_of(&COMPANION_SEED), id_of(&ROOT_SEED));
    let stub = spawn_ownership_stub(vec![
        // 1. the ownership read says nobody owns it
        Route {
            path: "/v1/agent/me/domains/owned",
            status: 200,
            body: r#"{"domains":[],"scope":"authoritative_current_owner"}"#,
        },
        // 2. the node publishes the governance delegation pair
        Route {
            path: "/v1/agent/me",
            status: 200,
            body: r#"{"home_domain":"jack.agents","profile":"companion","validator_id":"val-1","governance_domain":"gov.chain"}"#,
        },
        // 3. the domain is created (owned by Root)
        Route {
            path: "/v1/domain/register",
            status: 201,
            body: r#"{"domain_name":"jack.agents"}"#,
        },
        // 4. the governance proposal is accepted
        Route {
            path: "/v1/governance/propose",
            status: 200,
            body: r#"{"proposal_id":"prop-1"}"#,
        },
        // 5. the reassign applies
        Route {
            path: "/v1/domain/reassign",
            status: 200,
            body: r#"{"domain":"jack.agents"}"#,
        },
        // 6. the re-read is the proof
        Route {
            path: "/v1/agent/me/domains/owned",
            status: 200,
            body: r#"{"domains":["jack.agents"],"scope":"authoritative_current_owner"}"#,
        },
    ]);
    let outcome = jack_sage::ensure_agent_domain_owned(
        &stub.endpoint,
        "jack.agents",
        &COMPANION_SEED,
        &ROOT_SEED,
    );
    assert_eq!(outcome, DomainOwnership::Repaired);
    let requests = stub.requests();
    assert_eq!(
        requests.len(),
        6,
        "the repair is exactly read/propose-pair/register/propose/reassign/verify, got {requests:?}"
    );
    // The register names the domain and is signed by Root, never by the companion.
    assert_eq!(body_of(&requests, 2)["name"], "jack.agents");
    assert!(requests[2].contains(&format!("X-Agent-Id: {root}")));
    // The proposal carries the operation, the targets, and a payload encoding BOTH owners: the new
    // owner (the companion) and the expected CURRENT one (Root), which app-v26 requires.
    let propose = body_of(&requests, 3);
    assert_eq!(propose["operation"], "domain_reassign");
    assert_eq!(propose["target_id"], "jack.agents");
    assert_eq!(propose["validator_id"], "val-1");
    assert_eq!(propose["governance_domain"], "gov.chain");
    let decoded = String::from_utf8(b64_decode(
        propose["payload"].as_str().expect("a payload string"),
    ))
    .expect("the payload is base64 of UTF-8 JSON");
    assert!(
        decoded.contains(&companion),
        "NewOwnerID is the companion: {decoded}"
    );
    assert!(
        decoded.contains(&root),
        "ExpectedOwnerID is the current owner: {decoded}"
    );
    assert!(decoded.contains(r#""OpenToShared":false"#));
    // The reassign applies that proposal against the same expected owner.
    let reassign = body_of(&requests, 4);
    assert_eq!(reassign["new_owner_id"], companion.as_str());
    assert_eq!(reassign["proposal_id"], "prop-1");
    assert_eq!(reassign["expected_owner_id"], root.as_str());
}

/// #909: a governance step that cannot complete degrades and leaves the session working, naming the
/// stage — it never aborts startup. Here the proposal is refused (the observed cooldown shape).
#[test]
fn a_refused_proposal_degrades_at_its_stage() {
    let stub = spawn_ownership_stub(vec![
        Route {
            path: "/v1/agent/me/domains/owned",
            status: 200,
            body: r#"{"domains":[]}"#,
        },
        Route {
            path: "/v1/agent/me",
            status: 200,
            body: r#"{"validator_id":"val-1","governance_domain":"gov.chain"}"#,
        },
        Route {
            path: "/v1/domain/register",
            status: 201,
            body: "{}",
        },
        Route {
            path: "/v1/governance/propose",
            status: 429,
            body: r#"{"detail":"validator proposal cooldown (~46 blocks)"}"#,
        },
    ]);
    let outcome = jack_sage::ensure_agent_domain_owned(
        &stub.endpoint,
        "jack.agents",
        &COMPANION_SEED,
        &ROOT_SEED,
    );
    match outcome {
        DomainOwnership::Degraded { stage, reason } => {
            assert_eq!(stage, "propose");
            assert!(
                reason.contains("cooldown"),
                "the node's reason is quoted: {reason}"
            );
        }
        other => panic!("a refused proposal must degrade, not {other:?}"),
    }
    assert_eq!(
        stub.requests().len(),
        4,
        "the repair stops at the refusal instead of posting a reassign"
    );
}

/// #909: without the delegation pair the proposal cannot be addressed, so the repair degrades
/// BEFORE the register (no point creating a domain nothing can then move).
#[test]
fn an_identity_without_the_governance_pair_degrades_before_registering() {
    let stub = spawn_ownership_stub(vec![
        Route {
            path: "/v1/agent/me/domains/owned",
            status: 200,
            body: r#"{"domains":[]}"#,
        },
        Route {
            path: "/v1/agent/me",
            status: 200,
            body: r#"{"home_domain":"jack.agents","profile":"companion"}"#,
        },
    ]);
    let outcome = jack_sage::ensure_agent_domain_owned(
        &stub.endpoint,
        "jack.agents",
        &COMPANION_SEED,
        &ROOT_SEED,
    );
    match outcome {
        DomainOwnership::Degraded { stage, .. } => assert_eq!(stage, "governance"),
        other => panic!("a missing delegation pair must degrade, not {other:?}"),
    }
    assert_eq!(
        stub.requests().len(),
        2,
        "no register without a proposal target"
    );
}

/// #909: the ownership classifier reads the node's list rather than trusting a status, and an
/// unreadable answer is distinct from "not owned" so the caller can tell a refusal from a gap.
#[test]
fn the_ownership_answer_is_classified_from_the_list() {
    assert_eq!(
        jack_sage::classify_owned_domains(200, r#"{"domains":["jack.agents"]}"#, "jack.agents"),
        OwnershipAnswer::Owned
    );
    assert_eq!(
        jack_sage::classify_owned_domains(200, r#"{"domains":[]}"#, "jack.agents"),
        OwnershipAnswer::NotOwned
    );
    assert!(matches!(
        jack_sage::classify_owned_domains(403, r#"{"detail":"nope"}"#, "jack.agents"),
        OwnershipAnswer::Unreadable(_)
    ));
    assert!(matches!(
        jack_sage::classify_owned_domains(200, "not json", "jack.agents"),
        OwnershipAnswer::Unreadable(_)
    ));
}
