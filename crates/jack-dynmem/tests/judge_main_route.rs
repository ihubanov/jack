//! #278: the judge on the **main route** — a gateway, not a judge service.
//!
//! # The reported failure
//!
//! `class=none outcome=unreachable ms=7` on 18 of 21 stop-axis calls, while the main model's TTFB
//! was 2382 ms. Seven milliseconds is less than a round trip, so nothing was on the wire: the judge
//! was addressed at the loopback default on a box whose only reachable endpoint is its gateway.
//!
//! # What these tests pin
//!
//! The two halves that make the main route real, on a loopback stub that behaves like the gateway
//! and not like `hunch serve`:
//!
//! 1. the request goes to `/v1/messages` and carries a **Messages** body — message, forced
//!    `tool_choice` — not the judge service's `{context, checks}` object, which a gateway accepts
//!    with a 200 and then answers nothing useful to;
//! 2. the verdict is read back out of the `tool_use` block, so a stub that answers the forced tool
//!    yields a verdict and one that answers prose does not.
//!
//! Loopback only — no model, no network, no `hunch.pyz`.

#![cfg(feature = "live-transport")]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;

use jack_dynmem::{
    JudgeConfig, JudgeMode, JudgeProvision, JudgeTransport, SessionJudge, YesNoCheck,
};

const TIMEOUT_MS: u64 = 1_000;

fn one_check() -> BTreeMap<String, YesNoCheck> {
    let mut checks = BTreeMap::new();
    checks.insert(
        "pin".to_string(),
        YesNoCheck::new("is this a pin?", "a pin", "not"),
    );
    checks
}

/// The fields these cases do not vary.
fn base_cfg() -> JudgeConfig {
    JudgeConfig {
        url: String::new(),
        model: None,
        api_key: None,
        mode: JudgeMode::Http,
        mode_explicit: false,
        configured: false,
        main_route: false,
    }
}

/// A config on the **main route**: the URL is a gateway, `main_route` is what the gate now sets.
///
/// `mode_explicit: true` is load-bearing, exactly as in `judge_loopback.rs`: on a machine that ships
/// `jack-hunch`, an unnamed mode selects the library transport and the gateway stub would never be
/// called. It does not weaken the test — resolution sets `main_route` from a base URL with no judge
/// URL, and that is what the unit tests in `judge.rs` grade.
fn main_route_cfg(port: u16) -> JudgeConfig {
    JudgeConfig {
        url: format!("http://127.0.0.1:{port}"),
        model: Some("stub-model".to_string()),
        mode: JudgeMode::Http,
        mode_explicit: true,
        configured: true,
        main_route: true,
        ..base_cfg()
    }
}

fn read_request(stream: &TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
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
    Some((request_line, String::from_utf8(body).ok()?))
}

/// Serve one connection the way a gateway would, capturing what it was sent.
///
/// `tool` selects the reply shape: the forced `tool_use` the contract wants, or prose only (the
/// unusable case).
fn serve(stream: &mut TcpStream, tool: bool, seen: mpsc::Sender<(String, String)>) {
    let Some((line, body)) = read_request(stream) else {
        return;
    };
    // Parsed before the send would move it: the request body is the fixture here, and the reply is
    // built from it.
    let request: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let _ = seen.send((line, body));

    let payload = if tool {
        let mut input = serde_json::Map::new();
        // Echo the schema's required ids, so the reply answers the actual checks.
        if let Some(required) = request["tools"][0]["input_schema"]["required"].as_array() {
            for id in required.iter().filter_map(|v| v.as_str()) {
                input.insert(id.to_string(), serde_json::json!(0.85));
            }
        }
        serde_json::json!({
            "type": "message",
            "content": [{ "type": "tool_use", "name": "answer_checks", "input": input }],
        })
    } else {
        serde_json::json!({
            "type": "message",
            "content": [{ "type": "text", "text": "Sure, yes." }],
        })
    }
    .to_string();

    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn spawn_gateway(tool: bool) -> (u16, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback gateway");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let seen = tx.clone();
            std::thread::spawn(move || serve(&mut stream, tool, seen));
        }
    });
    (port, rx)
}

fn transport(cfg: JudgeConfig) -> std::sync::Arc<dyn JudgeTransport> {
    SessionJudge::resolve(cfg, JudgeProvision::default(), None, None).transport()
}

/// The request is a Messages call to `/v1/messages` with a forced tool — and its verdict comes back.
#[test]
fn the_main_route_posts_messages_and_reads_the_forced_tool() {
    let (port, seen) = spawn_gateway(true);
    let transport = transport(main_route_cfg(port));
    let verdict = transport.judge(
        &serde_json::json!({ "turn": "x" }),
        &one_check(),
        None,
        TIMEOUT_MS,
    );

    let (line, body) = seen
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the gateway was called");
    assert!(
        line.contains("/v1/messages"),
        "the main route is the Messages path, not /v1/judge: {line}"
    );
    let sent: serde_json::Value = serde_json::from_str(&body).expect("a json body");
    assert_eq!(sent["model"], "stub-model", "the model is named: {body}");
    assert_eq!(sent["tool_choice"]["type"], "tool", "the verdict is forced");
    assert_eq!(sent["messages"][0]["role"], "user");
    assert!(
        sent.get("checks").is_none(),
        "a judge-service shape would be a 200 with no results: {body}"
    );

    assert_eq!(
        verdict.and_then(|m| m.get("pin").copied()),
        Some(0.85),
        "the forced tool's answer is read back"
    );
}

/// A reply with prose but no `tool_use` is unusable — fail-open, not a fabricated verdict.
#[test]
fn a_prose_only_reply_fails_open() {
    let (port, _seen) = spawn_gateway(false);
    let transport = transport(main_route_cfg(port));
    let verdict = transport.judge(&serde_json::json!({}), &one_check(), None, TIMEOUT_MS);
    assert_eq!(verdict, None);
}
