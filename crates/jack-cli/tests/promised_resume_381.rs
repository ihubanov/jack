//! #381 acceptance — a promised follow-up is either real or named, never silently left hanging.
//!
//! The defect this witnesses: a turn ends by telling the user Jack will pick the work up again once
//! an outside event lands (a CI pipeline going green, another session finishing, a merge arriving).
//! Nothing in the process is armed to wake it — the next turn starts only when the user types — so
//! the promise strands them. `THE_PROMPT` already forbids the phrasing
//! (`crates/jack-core/src/prompt.rs`, "Stop, or keep watching"); this suite asserts the half an
//! instruction cannot guarantee, that the turn's own ending seam NAMES the promise.
//!
//! The discriminating evidence is on stderr, not in the answer: the reply still prints verbatim
//! (Jack never rewrites an answer), so a run that only echoes it is indistinguishable from a fixed
//! one. The `#381` notice is the witness, and it is emitted by the SAME code path in `-p`, the held
//! session and the TUI.
//!
//! Three rows, because the detector's classification is the whole design:
//!
//! * a bare CI promise → flagged;
//! * the same promise naming who resumes → NOT flagged (the honest form the overlay asks for);
//! * an ordinary answer → NOT flagged (no false positives on a normal reply).
//!
//! The mock gateway is the same shape `background_relay_306.rs` uses — a loopback `TcpListener`
//! replaying one scripted SSE turn — so this suite needs no live provider.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

/// The promise the operating-discipline overlay forbids: a first-person continuation waiting on CI.
const BARE_PROMISE: &str =
    "I've pushed the branch. CI is queued behind ten other jobs, so I will resume when CI frees \
     up and report the job rows then.";

/// The honest form: the turn says it is stopping AND names who must resume. The overlay's own
/// wording, so this must NOT be flagged — flagging it would punish the behaviour #381 asks for.
const NAMED_HANDOFF: &str =
    "I've pushed the branch and the pipeline is still running. I am stopping here; you must resume \
     this once it lands and read the feature-tui row.";

/// An ordinary answer with no continuation at all.
const PLAIN_ANSWER: &str =
    "The lexer drops empty input at the token boundary. Fixed in lexer.rs; the unit test passes.";

fn text_turn(reply: &str) -> String {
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

fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                break;
            }
        } else {
            break;
        }
    }
    buf
}

/// Serve exactly one scripted answer on loopback and return its base URL.
fn serve_one_answer(reply: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                let _ = read_full_request(&mut sock);
                let body = text_turn(reply);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

/// A per-test scratch config home with trust recorded, so the run does not stop at the workspace
/// gate before it can reach its ending seam.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-resume-381-{}-{label}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// Run one `-p` turn against a scripted answer. Returns (stdout, stderr).
fn run_one_turn(label: &str, reply: &'static str) -> (String, String) {
    let base_url = serve_one_answer(reply);
    let home = scratch_home(label);
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "push it and tell me when CI is green",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-381",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&home);
    (stdout, stderr)
}

/// The marker the ending seam emits. Grepped rather than matched whole so the assertion survives a
/// reworded sentence while still failing if the notice disappears.
const NOTICE: &str = "promising to continue later";

#[test]
fn a_bare_ci_promise_is_named_at_the_turns_ending_seam() {
    let (stdout, stderr) = run_one_turn("bare", BARE_PROMISE);

    // The answer is STILL the answer: Jack reports the promise, it does not rewrite or suppress it.
    assert!(
        stdout.contains("I will resume when CI frees up"),
        "the reply must print verbatim — the fix is a notice, not a rewrite. stdout={stdout}"
    );
    assert!(
        stderr.contains(NOTICE),
        "a turn that ends promising to resume when CI frees up was not named at its ending seam \
         (#381), so the promise passes as an ordinary answer and the user waits for a follow-up \
         nothing will trigger. stderr={stderr}"
    );
    assert!(
        stderr.contains("#381"),
        "the notice must name its issue so whoever inherits the row can find the rule: {stderr}"
    );
    assert!(
        stderr.contains("waits for an outside event"),
        "the promise names CI, so the notice must say it waits on an event: {stderr}"
    );
}

#[test]
fn a_promise_that_names_who_resumes_is_not_flagged() {
    let (stdout, stderr) = run_one_turn("named", NAMED_HANDOFF);

    assert!(
        stdout.contains("I am stopping here"),
        "the honest answer must print: stdout={stdout}"
    );
    // The negative control: this is the form the overlay asks for. If the detector flagged it, the
    // check would be punishing the correct behaviour and the test would be worse than no test.
    assert!(
        !stderr.contains(NOTICE),
        "a reply that plainly says it is stopping AND names who must resume is the honest form the \
         operating discipline asks for, so it must NOT be flagged (#381). stderr={stderr}"
    );
}

#[test]
fn an_ordinary_answer_raises_no_false_positive() {
    let (stdout, stderr) = run_one_turn("plain", PLAIN_ANSWER);

    assert!(
        stdout.contains("The lexer drops empty input"),
        "the ordinary answer must print: stdout={stdout}"
    );
    assert!(
        !stderr.contains(NOTICE),
        "an answer with no promised continuation must not be flagged, or the notice becomes noise \
         the reader learns to skip (#381). stderr={stderr}"
    );
}
