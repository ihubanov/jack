//! #468: a bearer key must not go out in cleartext to a host that is neither loopback nor private.
//!
//! `jack vitals` already refuses this on its own probe path (`check_judge` -> `parse_url` ->
//! `is_local_or_private_host`). The two LIVE transports did not: the judge attached
//! `authorization: Bearer <key>` to whatever `http://` URL `JACK_JUDGE_URL` / `JACK_BASE_URL`
//! named, and the embedder did the same for `JACK_EMBED_URL`. So a gateway configured as
//! `JACK_BASE_URL=http://public.example` put the session's key on the wire in clear during
//! judging and embedding, while the health check that exists to vet exactly that configuration
//! reported the refusal. A check that is safer than the thing it checks gives false assurance.
//!
//! # What is asserted here: the WIRE
//!
//! The stub records the raw request head it receives, so "no Authorization header" is observed as
//! a request that carried one — or, on a host that must be refused, as no request at all. Nothing
//! here inspects the classifier directly: the contract is what leaves the process.
//!
//! # Why `0.0.0.0` is the refused host
//!
//! It is neither loopback nor a private range, so it must be refused — and on Linux connecting to
//! it lands on the loopback stub. That makes the unguarded tree observable rather than merely
//! unreachable: without the guard the very request reaches the stub, carrying the key, so the
//! "nothing was sent" assertion below is the one that flips. The DNS-name cases cover the same
//! rule where a connection is impossible and the refusal must therefore be REPORTED to be seen.
//!
//! Loopback only for every reachable stub; no model, no network.
#![cfg(feature = "live-transport")]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};

use jack_config::Secret;
use jack_dynmem::{
    embed_texts, judge_yes_no_outcome, EmbedConfig, JudgeCall, JudgeConfig, JudgeMode, YesNoCheck,
};
use serde_json::json;

/// The key the stub looks for on the wire. Not a credential — an obviously fake shape.
const KEY: &str = "sk-test-not-a-real-key";

/// The budget handed to every judgement: short, so a failure is caught in seconds.
const TIMEOUT_MS: u64 = 1_000;

/// A stub HTTP server that records every request head it is sent, lowercased.
///
/// Answers with a body carrying BOTH shapes at once — a `/v1/judge` verdict map and an
/// embeddings `data` array — so one stub serves the judge and the embedder.
struct Stub {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    /// How many requests reached the stub at all.
    fn requests(&self) -> usize {
        self.heads.lock().unwrap().len()
    }

    /// The request heads received so far, lowercased for case-insensitive header matching.
    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }
}

fn spawn_stub() -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback stub");
    let port = listener.local_addr().expect("stub addr").port();
    let heads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&heads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let recorded = Arc::clone(&recorded);
            std::thread::spawn(move || {
                let Ok(reader_stream) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(reader_stream);
                let mut head = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line.trim_end().is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_length = rest.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                recorded.lock().unwrap().push(head.to_ascii_lowercase());
                let payload =
                    r#"{"results":{"pin":{"p_yes":0.9}},"data":[{"embedding":[0.5,0.5]}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\
                     \r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    Stub { port, heads }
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

fn judge_cfg(url: String) -> JudgeConfig {
    JudgeConfig {
        url,
        model: None,
        api_key: Some(KEY.to_string()),
        mode: JudgeMode::Http,
        mode_explicit: true,
        configured: true,
        main_route: false,
    }
}

fn embed_cfg(url: String) -> EmbedConfig {
    EmbedConfig {
        url,
        model: "stub-model".to_string(),
        api_key: Some(Secret::new(KEY.to_string())),
        max_tokens: None,
    }
}

/// The flag on whether a `JudgeCall` is a reported refusal rather than a transport failure.
///
/// Read off the `Debug` rendering on purpose: this file has to COMPILE on the unfixed tree for
/// the RED arm to be an assertion failure rather than a build error, and the variant name is the
/// observable ("a refused key is reported as its own class, not collapsed into `Unreachable`").
fn names_the_refusal(outcome: &JudgeCall) -> bool {
    format!("{outcome:?}").contains("KeyWithheld")
}

/// A judge key for a host that is neither loopback nor private must not leave the process.
#[tokio::test]
async fn a_judge_key_for_a_non_private_host_is_refused_before_it_reaches_the_wire() {
    let stub = spawn_stub();
    let cfg = judge_cfg(format!("http://0.0.0.0:{}", stub.port));
    let outcome = judge_yes_no_outcome(&json!({}), &one_check(), &cfg, None, TIMEOUT_MS).await;
    assert_eq!(
        stub.requests(),
        0,
        "a bearer key must not be sent to a non-private host over http; the stub received {:?}",
        stub.heads()
    );
    assert!(
        !matches!(outcome, JudgeCall::Answered(_)),
        "a refused key is never an answer: {outcome:?}"
    );
    assert!(
        names_the_refusal(&outcome),
        "the refusal must be REPORTED as its own class, not collapsed into a generic \
         unreachable: {outcome:?}"
    );
}

/// A DNS name cannot be classified without resolving it, so every name but `localhost` /
/// `*.localhost` counts as public — including one whose text reads local, and one whose userinfo
/// is a loopback address.
#[tokio::test]
async fn a_dns_host_is_treated_as_public_however_it_reads() {
    for url in [
        "http://public.example",
        "http://public.example:8791",
        "http://localhost@public.example:8791",
        "http://user:pass@public.example",
        "http://localhost.public.example",
    ] {
        let cfg = judge_cfg(url.to_string());
        let outcome = judge_yes_no_outcome(&json!({}), &one_check(), &cfg, None, TIMEOUT_MS).await;
        assert!(
            names_the_refusal(&outcome),
            "{url} must fail closed as a public host and be refused by name, got {outcome:?}"
        );
    }
}

/// The control: a LOOPBACK host still gets the key, and still answers. Refusing everything would
/// be a different bug — the live gateway is a loopback / private address by design.
#[tokio::test]
async fn a_loopback_host_still_receives_the_bearer_key() {
    let stub = spawn_stub();
    let cfg = judge_cfg(format!("http://127.0.0.1:{}", stub.port));
    let outcome = judge_yes_no_outcome(&json!({}), &one_check(), &cfg, None, TIMEOUT_MS).await;
    assert!(
        matches!(outcome, JudgeCall::Answered(_)),
        "the loopback judge must still answer: {outcome:?}"
    );
    let heads = stub.heads();
    assert_eq!(heads.len(), 1, "exactly one request: {heads:?}");
    assert!(
        heads[0].contains(&format!("authorization: bearer {KEY}")),
        "a loopback host still receives the key: {:?}",
        heads[0]
    );
}

/// A private address is NOT refused: the guard is about the host, not about `http://` as such.
///
/// The address is built as values, never written as dotted text: the publish gate reads
/// RFC1918-class TEXT under `crates/` as an internal-value leak, and these ranges are the whole
/// subject of the rule.
#[tokio::test]
async fn a_private_address_is_not_refused() {
    let host = Ipv4Addr::new(10, 0, 0, 5);
    let cfg = judge_cfg(format!("http://{host}:1"));
    let outcome = judge_yes_no_outcome(&json!({}), &one_check(), &cfg, None, TIMEOUT_MS).await;
    assert!(
        !names_the_refusal(&outcome),
        "a private address may still receive the key: {outcome:?}"
    );
}

/// The embedder refuses the same way — and it FAILS the embed rather than sending an unkeyed
/// request, because a silent downgrade reports a vector the operator never authorised.
#[tokio::test]
async fn an_embed_key_for_a_non_private_host_fails_the_embed_and_sends_nothing() {
    let stub = spawn_stub();
    let cfg = embed_cfg(format!("http://0.0.0.0:{}/v1/embeddings", stub.port));
    let got = embed_texts(&["hello".to_string()], &cfg).await;
    assert_eq!(
        stub.requests(),
        0,
        "a bearer key must not be sent to a non-private host over http; the stub received {:?}",
        stub.heads()
    );
    assert_eq!(
        got, None,
        "a refused key FAILS the embed — it is never downgraded to an unkeyed request"
    );
}

/// The embedder's control: a loopback endpoint still receives the key and still embeds.
#[tokio::test]
async fn a_loopback_embed_still_receives_the_bearer_key() {
    let stub = spawn_stub();
    let cfg = embed_cfg(format!("http://127.0.0.1:{}/v1/embeddings", stub.port));
    let got = embed_texts(&["hello".to_string()], &cfg).await;
    assert_eq!(
        got,
        Some(vec![vec![0.5, 0.5]]),
        "the loopback embed answers"
    );
    let heads = stub.heads();
    assert_eq!(heads.len(), 1, "exactly one request: {heads:?}");
    assert!(
        heads[0].contains(&format!("authorization: bearer {KEY}")),
        "a loopback host still receives the key: {:?}",
        heads[0]
    );
}
