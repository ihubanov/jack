//! #822: serve the incident's `400` from a real socket and prove the call survives it.
//!
//! The defect was a WIRE behaviour, not a parsing one: the Qwen4 endpoint validates
//! `reasoning_effort` and answers 400 to the numeric chat-template value Jack used to send. A unit
//! test on the encoded body cannot show that the adapter keeps the run alive, so this binds a real
//! loopback listener, speaks HTTP/1.1 to it, and fails exactly as the backend does — 400 whenever a
//! raw NUMBER reaches it, 200 for an enum string.
//!
//! Self-hosting (port 0) so it runs unattended in CI with no out-of-band server to start.

use jack_provider::Origin;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use jack_provider::{
    CallOptions, ContentBlock, Message, OpenAiCompat, Provider, ProviderError, Request, Role,
    Sampling, Transport, WireRequest,
};

/// The Qwen4 rejection, verbatim from the incident.
const QWEN_400: &str = "{\"error\":{\"message\":\"unsupported reasoning_effort value: 25, \
                        expected one of ('xhigh','high','low','off')\",\"type\":\"BadRequestError\"}}";

/// A one-shot loopback server. Every request body it saw is kept so a test can assert on the wire.
struct Stub {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback stub");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { break };
                let Some(body) = read_request(&mut sock) else {
                    continue;
                };
                sinked(&sink, &body);
                respond(&mut sock, &body);
            }
        });
        Self { port, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn bodies(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn sinked(seen: &Arc<Mutex<Vec<String>>>, body: &str) {
    seen.lock().unwrap().push(body.to_string());
}

/// Read one HTTP message: headers, then `Content-Length` bytes of body.
fn read_request(sock: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    let head_end = loop {
        let n = sock.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0);
    let mut body = raw[head_end + 4..].to_vec();
    while body.len() < length {
        let n = sock.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    Some(String::from_utf8_lossy(&body).to_string())
}

/// `400` when a bare number rides the effort, `200` otherwise — the backend's own rule.
fn respond(sock: &mut TcpStream, body: &str) {
    let numeric =
        body.contains("\"reasoning_effort\":25") || body.contains("\"reasoning_effort\":7");
    let (status, payload) = if numeric {
        ("400 Bad Request", QWEN_400)
    } else {
        (
            "200 OK",
            "{\"id\":\"x\",\"object\":\"chat.completion\",\"choices\":[{\"index\":0,\
             \"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}",
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// The loopback transport the adapter sends through.
struct Loopback;

impl Transport for Loopback {
    fn send(&self, request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        let rest = request
            .url
            .strip_prefix("http://")
            .expect("loopback url is http");
        let (authority, path) = rest
            .split_once('/')
            .map_or((rest, "/".to_string()), |(a, p)| (a, format!("/{p}")));
        let mut sock = TcpStream::connect(authority)
            .map_err(|error| ProviderError::Transport(format!("connect {authority}: {error}")))?;
        let mut head = format!(
            "{} {path} HTTP/1.1\r\nHost: {authority}\r\n",
            request.method
        );
        for (name, value) in &request.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            request.body.len()
        ));
        sock.write_all(head.as_bytes())
            .and_then(|()| sock.write_all(request.body.as_bytes()))
            .and_then(|()| sock.flush())
            .map_err(|error| ProviderError::Transport(error.to_string()))?;
        let mut raw = Vec::new();
        sock.read_to_end(&mut raw)
            .map_err(|error| ProviderError::Transport(error.to_string()))?;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| ProviderError::Transport("no header terminator".into()))?;
        let head_text = String::from_utf8_lossy(&raw[..split]).to_string();
        let body = raw[split + 4..].to_vec();
        let status: u16 = head_text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        if !(200..300).contains(&status) {
            return Err(ProviderError::Transport(format!(
                "HTTP {status}: {}",
                String::from_utf8_lossy(&body)
            )));
        }
        Ok(Box::new(std::io::Cursor::new(body)))
    }
}

fn request(effort: Option<&'static str>) -> (Request, CallOptions) {
    let req = Request {
        model: "Qwen4-35B-A3B-uncensored".into(),
        system: None,
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "hi".into() }],
            is_meta: false,
            origin: Origin::Operator,
        }],
        tools: vec![],
        max_tokens: 32,
        stream: false,
        effort: effort.map(str::to_string),
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    };
    let opts = CallOptions {
        thinking: None,
        effort,
        ..CallOptions::NONE
    };
    (req, opts)
}

/// The think-policy path: a per-call effort on a Qwen-family model must go out as the enum string,
/// and the incident's 400 must not survive the call.
#[test]
fn a_qwen_policy_effort_reaches_a_serving_endpoint_and_is_accepted() {
    let stub = Stub::start();
    let adapter = OpenAiCompat::with_transport(stub.url(), Box::new(Loopback));
    assert!(
        adapter.accepts_effort(),
        "a Qwen model must be willing to take an effort hint at all"
    );
    let (req, opts) = request(Some("low"));
    let _stream = adapter
        .stream_with(req, opts)
        .expect("the Qwen endpoint accepts the enum string for `low`");
    let bodies = stub.bodies();
    assert_eq!(bodies.len(), 1, "one request");
    assert!(
        bodies[0].contains("\"reasoning_effort\":\"low\""),
        "the hint must be the STRING `low`, not a number: {}",
        bodies[0]
    );
}

/// The `#808` run-wide override path, which reaches the body from `Sampling` rather than the level.
#[test]
fn a_qwen_override_effort_reaches_a_serving_endpoint_and_is_accepted() {
    let stub = Stub::start();
    let sampling = Sampling {
        reasoning_effort: Some("high".into()),
        ..Sampling::NONE
    };
    let adapter =
        OpenAiCompat::with_transport(stub.url(), Box::new(Loopback)).with_sampling(Some(sampling));
    let (req, _) = request(None);
    let _stream = adapter
        .stream(req)
        .expect("the Qwen endpoint accepts the override as an enum string");
    let bodies = stub.bodies();
    assert_eq!(bodies.len(), 1, "one request");
    assert!(
        !bodies[0].contains("\"reasoning_effort\":25"),
        "no numeric hint may reach Qwen: {}",
        bodies[0]
    );
    assert!(
        bodies[0].contains("\"reasoning_effort\":\"high\""),
        "the override must state its own level: {}",
        bodies[0]
    );
}
