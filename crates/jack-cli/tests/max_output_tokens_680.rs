//! #680 Lever A: the output token cap is **declarable**, and an undeclared one is untouched.
//!
//! WHY THIS EXISTS. `max_tokens` was the fixed `32_000` the pinned gateway capture records. That is
//! right for the model it was captured on and wrong for any model that needs more room to think or
//! less room to spend, and there was no way to say either without editing a shipped constant. It is
//! also the only bound on the three runaway calls measured on #680: each spent the whole cap on
//! hidden reasoning and returned **zero** text blocks, which is 8.3% of the corpus's output tokens
//! in 0.23% of its calls.
//!
//! WHAT THIS PROVES, through the SHIPPED binary against a scripted provider:
//!
//!   1. `JACK_MAX_OUTPUT_TOKENS` set ⇒ the request carries that number;
//!   2. unset ⇒ the request carries today's `32_000`, so a deployment that says nothing is
//!      byte-for-byte unchanged (the escape hatch's whole safety property);
//!   3. a capped-empty reply still takes the EXISTING output-cap retry path — the retry is asked
//!      for more room rather than the same room, which is the #599 fix this lever must not break.
//!
//! The scripted turns are INLINED rather than read from `conformance/`: `ops/publish-exclude.txt`
//! prunes that tree from the export, so a test that read the fixture from there would not compile
//! in the export (the #725 publish-gate failure).
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The cap an undeclared deployment keeps — `AgentConfig::DEFAULT_MAX_TOKENS`.
const SHIPPED_DEFAULT: u64 = 32_000;
/// Where the one cap retry stops: the shipped default doubled.
const RETRY_RAISED: u64 = 64_000;

/// An ordinary closing turn: one text block, `end_turn`.
fn text_turn() -> String {
    "event: message_start\n\
     data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":100,\"output_tokens\":0}}}\n\n\
     event: content_block_start\n\
     data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\"index\":0}\n\n\
     event: content_block_delta\n\
     data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"the answer\"},\"index\":0}\n\n\
     event: content_block_stop\n\
     data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
     event: message_delta\n\
     data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":100,\"output_tokens\":3,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}\n\n\
     event: message_stop\n\
     data: {\"type\":\"message_stop\"}\n\n"
        .to_string()
}

/// The #313 live shape: the cap landed inside hidden reasoning, so the turn carries thinking and a
/// `max_tokens` stop with **no** content blocks. Thinking is display-only, never turn content, so
/// the loop sees an empty capped turn and must retry it.
fn capped_empty_turn() -> String {
    "event: message_start\n\
     data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":100,\"output_tokens\":0}}}\n\n\
     event: content_block_start\n\
     data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"},\"index\":0}\n\n\
     event: content_block_delta\n\
     data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"weighing the options\"},\"index\":0}\n\n\
     event: content_block_stop\n\
     data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
     event: message_delta\n\
     data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\",\"stop_sequence\":null},\"usage\":{\"input_tokens\":100,\"output_tokens\":32000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}\n\n\
     event: message_stop\n\
     data: {\"type\":\"message_stop\"}\n\n"
        .to_string()
}

/// A scripted gateway that answers the *n*th request with `script[min(n, len-1)]` and keeps every
/// request body it saw, so the test can read the `max_tokens` Jack actually put on the wire.
struct Scripted {
    base_url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn start(script: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted gateway");
        let addr = listener.local_addr().expect("scripted gateway addr");
        let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        // `Arc` so the per-connection threads (which must be `'static`) can read the script while
        // the index is only decided once the path is known.
        let script = Arc::new(script);
        std::thread::spawn(move || {
            let n = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { break };
                let seen = Arc::clone(&seen);
                let n = Arc::clone(&n);
                let script = Arc::clone(&script);
                std::thread::spawn(move || {
                    let raw = read_full_request(&mut sock);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                    // arrives here too. It must neither take a scripted turn nor be RECORDED:
                    // `max_tokens()` parses every recorded body and asserts it carries a cap, and
                    // a judge body carries none — that assertion is what reported the judge as a
                    // model turn "missing max_tokens". Answer it as JSON and return early.
                    if text.contains("/v1/judge") {
                        let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                        let _ = sock.write_all(response.as_bytes());
                        let _ = sock.flush();
                        return;
                    }
                    let body =
                        script[n.fetch_add(1, Ordering::SeqCst).min(script.len() - 1)].clone();
                    if let Some(i) = text.find("\r\n\r\n") {
                        seen.lock().expect("bodies").push(text[i + 4..].to_string());
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            bodies,
        }
    }

    /// Every `max_tokens` seen, in request order.
    fn max_tokens(&self) -> Vec<u64> {
        self.bodies
            .lock()
            .expect("bodies")
            .iter()
            .map(|body| {
                let value: serde_json::Value =
                    serde_json::from_str(body).expect("each request body is JSON");
                value["max_tokens"]
                    .as_u64()
                    .unwrap_or_else(|| panic!("the request must carry max_tokens: {value}"))
            })
            .collect()
    }
}

/// Read one whole HTTP request (head + `Content-Length` body) off the socket, keeping the head so
/// the caller can see the path — needed to spot the judge, whose body carries no `max_tokens`.
fn read_full_request(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return buf[..sep + 4 + need].to_vec();
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A per-test scratch config home under the target directory, removed on drop (so a failing or
/// killed test leaves nothing behind, #644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("jack-680cap-{}-{label}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    ScratchHome { path: home }
}

/// One headless run against `scripted`, declaring `cap` when given and leaving the variable out
/// entirely when not — the two arms of the switch.
fn run_once(label: &str, gateway: &Scripted, cap: Option<&str>) -> std::process::Output {
    let home = scratch_home(label);

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command.args([
        "--print",
        "what changed?",
        "--output-format",
        "stream-json",
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "4",
        "--model",
        "stub-680",
    ]);
    command
        .env("JACK_BASE_URL", &gateway.base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The scripted provider has no judge, so the shipped gate default would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env_remove("JACK_SAGE_URL")
        .env_remove("JACK_EMBED_URL")
        .current_dir(&home.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    match cap {
        Some(value) => command.env("JACK_MAX_OUTPUT_TOKENS", value),
        // An operator's own value must not leak into the "unset" arm or the test proves nothing.
        None => command.env_remove("JACK_MAX_OUTPUT_TOKENS"),
    };

    let mut child = command.spawn().expect("spawn the scripted session");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        match child.try_wait().expect("poll the scripted session") {
            Some(_) => break,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    child.wait_with_output().expect("collect the run output")
}

#[cfg(unix)]
#[test]
fn a_declared_cap_rides_the_request() {
    let gateway = Scripted::start(vec![text_turn()]);
    let out = run_once("declared", &gateway, Some("24576"));
    let caps = gateway.max_tokens();
    assert!(
        !caps.is_empty(),
        "the run made no request at all, so nothing was measured.\nstatus: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        caps[0], 24_576,
        "JACK_MAX_OUTPUT_TOKENS=24576 must be the max_tokens on the wire, not the shipped \
         default; saw {caps:?}"
    );
    assert!(
        caps.iter().all(|cap| *cap == 24_576),
        "a declared cap is a deployment fact and every call of the run carries it; saw {caps:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_undeclared_cap_keeps_the_shipped_default() {
    let gateway = Scripted::start(vec![text_turn()]);
    let out = run_once("undeclared", &gateway, None);
    let caps = gateway.max_tokens();
    assert!(
        !caps.is_empty(),
        "the run made no request at all, so nothing was measured.\nstatus: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        caps[0], SHIPPED_DEFAULT,
        "an undeclared cap must be byte-for-byte today's behaviour ({SHIPPED_DEFAULT}); saw \
         {caps:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_capped_empty_reply_still_takes_the_retry_and_asks_for_more_room() {
    // First reply: the cap landed inside hidden reasoning, no text blocks. Second: an ordinary
    // closing turn, which is what the retry must be able to reach.
    let gateway = Scripted::start(vec![capped_empty_turn(), text_turn()]);
    let out = run_once("retry", &gateway, None);
    let caps = gateway.max_tokens();
    assert!(
        caps.len() >= 2,
        "an empty capped turn must take the #313 retry — expected a second request, saw \
         {caps:?}\nstatus: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    // The retry is located by SHAPE, not by index: the assertion is "some call asked for more
    // room right after a call that had only the shipped cap", which is exactly the #599 fix.
    let raised_at = match caps.iter().position(|cap| *cap == RETRY_RAISED) {
        Some(index) => index,
        None => panic!("no call was retried with a raised budget ({RETRY_RAISED}); saw {caps:?}"),
    };
    assert!(
        raised_at > 0,
        "the raised call must FOLLOW the capped one, never lead it; saw {caps:?}"
    );
    assert_eq!(
        caps[raised_at - 1],
        SHIPPED_DEFAULT,
        "the call the retry answers must carry the resolved cap ({SHIPPED_DEFAULT}) — anything \
         else means the raise did not answer a capped call; saw {caps:?}"
    );
    assert_eq!(
        caps[1], RETRY_RAISED,
        "exactly ONE retry: a second raise would be an unbounded spend the ceiling exists to \
         prevent (#313 follow-up); saw {caps:?}"
    );
}
