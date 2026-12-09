//! #696 item 2 — `JACK_JUDGE_DEADLINE_MS` witnessed through the SHIPPED binary.
//!
//! The defect is the judge tail: on the operator's block the worst turn spent **34 s** inside
//! judgements. Each per-call budget is generous on purpose (the language guard's own is 10 s), and
//! none was ever a ceiling for the turn, so a busy judge is waited out in full for a verdict that
//! only steers. Armed, a judged site clamps its budget to the cap and an expired call fails open
//! exactly as a timed-out one already does: no verdict, no redo, the answer stands.
//!
//! The gate is the only difference between the arms, over the same sleepy judge:
//!
//!  * **Control** (switch unset): the guard waits the judge out. The turn takes about [`JUDGE_LAG`].
//!  * **Treatment** (`JACK_JUDGE_DEADLINE_MS=1200`): the cap cuts the call, the guard reads the
//!    expiry as `Unavailable`, and the turn finishes far sooner — and the expiry is NAMED on the
//!    dynmem sink, so a capped session is visible rather than merely faster.
//!
//! ## Why the reply is written the way it is
//!
//! The guard asks the judge only when the reply is not wholly in the user's own scripts
//! ([`same_script`]) and its DOMINANT script IS one the user uses (`dominant_is_foreign` being
//! false). So the prompt is English, the reply is English prose, and the reply carries **one
//! Cyrillic word**: the reply's scripts are not a subset of the user's, so the free skip does not
//! fire, while the dominant script is still Latin, so the deterministic catch does not fire either.
//! Exactly one judge call reaches the wire, on the reply path — the tail the switch exists for.
//!
//! `JACK_GRAPH=0` and `JACK_VERIFY_GATE=0` keep that call attributable to the guard alone: neither
//! the planner split nor the verification gate may add one.
//!
//! Real socket, no external egress, no model. `live-transport` is required for the provider.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the judge stub holds a call before answering. Comfortably longer than the cap so the two
/// arms cannot be separated by scheduler noise, and short enough to keep the control arm quick.
const JUDGE_LAG: Duration = Duration::from_secs(6);

/// The cap the treatment arm sets. Well under [`JUDGE_LAG`], well over the rest of the turn.
const CAP_MS: u64 = 1_200;

/// The operator's prompt: English, and the baseline the guard compares the reply against.
const PROMPT: &str = "Report the status of the deploy.";

/// The reply: English prose with one Cyrillic word, so the reply's script set is not the user's and
/// the free `same_script` skip does not fire. The dominant script is still Latin, so the
/// deterministic #710 catch does not fire either — the JUDGE is what decides.
const REPLY: &str = "DEPLOY-696: the rollout is done, откат still pending.";

/// A fresh scratch directory per run.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-696b-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// An SSE body carrying one assistant text turn.
fn text_sse(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// A provider stub: answers the one reply, and counts the requests it served.
fn provider() -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind provider stub");
    let addr = listener.local_addr().expect("provider addr");
    let served: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
    let counter = Arc::clone(&served);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                let _ = read_request_body(&mut sock);
                *counter.lock().expect("request counter") += 1;
                let sse = text_sse(REPLY);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), served)
}

/// A judge stub that holds every call [`JUDGE_LAG`], then answers a calibrated `p_yes` of 0.1 (so a
/// late verdict reads "no drift" — the reply is kept either way).
fn sleepy_judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                let _ = read_request_body(&mut sock);
                std::thread::sleep(JUDGE_LAG);
                let body = b"{\"results\":{\"reply_language_mismatch\":{\"p_yes\":0.1}}}".to_vec();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.write_all(&body);
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

/// Run one `-p` turn, returning (stdout, stderr, request count, wall, dynmem debug log).
fn run_once(name: &str, cap: Option<&str>) -> (String, String, usize, Duration, String) {
    let (base_url, served) = provider();
    let judge_url = sleepy_judge();
    let home = scratch(name);
    let debug = home.join("dynmem.log");

    // A fresh scratch dir is untrusted by design (#188); record it the way a user does.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args(["-p", PROMPT, "--model", "witness-model"])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_MODEL", "witness-model")
        // A stubbed gateway needs a credential-shaped value but never checks it.
        .env("JACK_API_KEY", "sk-696b-witness")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The trust recorded above is per-DIRECTORY, so the turn must run from it too. Without this
        // the child inherits the harness's cwd (the crate dir), which is untrusted, and jack refuses
        // to start a session before reaching any provider or judge.
        .current_dir(&home)
        .env("JACK_JUDGE_URL", &judge_url)
        .env("JACK_JUDGE_MODE", "http")
        .env("JACK_DYN_MEM_DEBUG_FILE", &debug)
        // Keep the judge-call count attributable to the one site the switch covers.
        .env("JACK_GRAPH", "0")
        .env("JACK_VERIFY_GATE", "0");
    match cap {
        Some(ms) => command.env("JACK_JUDGE_DEADLINE_MS", ms),
        // Explicitly cleared, so an ambient harness value cannot switch the control arm on.
        None => command.env_remove("JACK_JUDGE_DEADLINE_MS"),
    };

    let started = Instant::now();
    let out = command.output().expect("run jack -p");
    let wall = started.elapsed();
    let requests = *served.lock().expect("request counter");
    let log = std::fs::read_to_string(&debug).unwrap_or_default();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        requests,
        wall,
        log,
    )
}

/// Arm A: uncapped, the turn is held for the judge. Arm B: capped, it is not, and the expiry is
/// named. Both show the SAME reply — the cap never costs the answer.
#[test]
fn a_capped_judge_call_does_not_hold_the_turn_and_is_named() {
    let cap = CAP_MS.to_string();
    let (slow_stdout, slow_stderr, slow_requests, slow_wall, slow_log) = run_once("control", None);
    let (fast_stdout, fast_stderr, fast_requests, fast_wall, fast_log) =
        run_once("capped", Some(&cap));

    // Both arms really asked the judge once: without that the timing difference proves nothing.
    assert_eq!(
        slow_requests, 1,
        "control must reach the guard's judge call. stdout: {slow_stdout:?} stderr: {slow_stderr:?}"
    );
    assert_eq!(
        fast_requests, 1,
        "the capped arm still sends its one turn. stdout: {fast_stdout:?} stderr: {fast_stderr:?}"
    );

    // The answer is kept on BOTH arms — an expired judgement is fail-open, not a lost reply.
    assert!(
        slow_stdout.contains("DEPLOY-696"),
        "control shows the reply. stdout: {slow_stdout:?} stderr: {slow_stderr:?}"
    );
    assert!(
        fast_stdout.contains("DEPLOY-696"),
        "#696: a capped judge must not cost the answer. stdout: {fast_stdout:?} stderr: {fast_stderr:?}"
    );

    // The clock. The control arm was held for the judge's lag; the capped arm was not.
    assert!(
        slow_wall >= JUDGE_LAG,
        "control should have waited the judge out ({slow_wall:?} against a {JUDGE_LAG:?} judge)"
    );
    assert!(
        fast_wall + Duration::from_millis(CAP_MS) < slow_wall,
        "#696: the cap must cut the wait — capped {fast_wall:?} vs control {slow_wall:?}"
    );

    // And the expiry is in the log, so a capped session is visible rather than only faster.
    assert!(
        fast_log.contains("judge-deadline: site=language"),
        "#696: the expiry must be named on the sink. log: {fast_log:?}"
    );
    assert!(
        !slow_log.contains("judge-deadline:"),
        "the control arm writes no expiry line. log: {slow_log:?}"
    );
}

/// Read one whole HTTP request off the socket and return its BODY.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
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
                return buf[sep + 4..sep + 4 + need].to_vec();
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// The byte offset of `needle` in `hay`, or `None`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}
