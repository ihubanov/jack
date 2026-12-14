//! #660: the headless stream carries a `tool_result` frame for every `tool_use` it emitted, and the
//! terminal frame says how many calls a run left unanswered.
//!
//! Before this change the vocabulary had a block type for an outbound tool CALL and none for the
//! RESULT, so a captured run recorded that a command was asked for and never what came back — a
//! hand-check of 20 failed benchmark trials found no tool result in any of them, which is why a
//! run's failed commands could not be counted from a capture at all.
//!
//! Each arm asserts one thing the frame exists to make readable:
//!
//! 1. **A failing and a succeeding call both carry their result.** Two calls in one turn produce two
//!    result frames, each joined to its call by `tool_use_id`, with `is_error` true and false
//!    respectively — so "how many commands failed" is countable, which is the whole point.
//! 2. **An oversized result is bounded and says how large it was.** A 10 000-byte result is cut to
//!    head+tail with an elision marker naming the elided byte count; `output_truncated` is true and
//!    `output_bytes` is the TRUE size, so a cut result is visible as one rather than looking whole.
//!
//! The gateway is the same loopback stub the other `-p` tests use: the first request is answered with
//! a vendored SSE fixture, every later request with the closing message. Nothing here reads the
//! reference tree; the fixtures are Jack-shaped recordings of this test's own scripted provider.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Two `Bash` calls in one assistant turn: `tool-fail-660` runs `echo boom >&2; exit 3`, then
/// `tool-ok-660` runs `echo fine`.
const TWO_CALLS: &str = include_str!("fixtures/660/two-bash-calls.sse");

/// One `Bash` call whose output is 10 000 bytes — larger than the frame's head+tail bound, so the
/// bounding path is exercised rather than assumed.
const OVERSIZED: &str = include_str!("fixtures/660/oversized-bash.sse");

/// One `Bash` call that runs `sleep 30` — long enough that the run can be stopped while the call is
/// still outstanding, which is the state the unanswered count exists to describe.
const SLOW: &str = include_str!("fixtures/660/slow-bash.sse");

/// The closing assistant turn, for every request after the first.
const DONE: &str = include_str!("fixtures/660/done.sse");

/// The frame's own elision marker, duplicated deliberately: a test that imported the constant would
/// pass even if the constant were emptied, and this string is the frame's promise to a reader.
const ELISION: &str = "bytes elided";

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

/// A judge answer. The judge parses the body as JSON, so `{}` is a well-formed empty verdict.
const JUDGE_JSON: &str = "{}";

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A loopback gateway: the first request is answered with `first`, every later one with `DONE`.
fn serve(first: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        let served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let first = first.clone();
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. `n == 0` is the one-shot first turn; a judge taking it would
                // hand the arm under test to the judge. Answer it as JSON and take no index.
                if common::is_judge_request(&text) {
                    respond(&mut sock, JUDGE_JSON);
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                let reply = if n == 0 { first.as_str() } else { DONE };
                respond(&mut sock, reply);
            });
        }
    });
    format!("http://{addr}")
}

/// A per-test scratch config home, removed when the test ends — on the panic path too, so a failing
/// or killed test leaves no directory behind (#644: nothing of ours accumulates on the root disk).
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
    let home = std::env::temp_dir().join(format!(
        "jack-toolres-660-{}-{label}-{seq}",
        std::process::id()
    ));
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

/// Drive one scripted `stream-json` run whose first model turn is `first`, and return its stdout.
fn drive(label: &str, first: &str) -> String {
    let home = scratch_home(label);
    let base_url = serve(first.to_string());
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "run the probe",
            "--output-format",
            "stream-json",
            "--session-id",
            "66066066-6606-4660-8660-660660660660",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-660",
            "--max-turns",
            "4",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // This scripted stub has no judge, so the gate's shipped default would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(&home.path)
        .output()
        .expect("run the scripted session");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        !stdout.trim().is_empty(),
        "the run streamed nothing. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn frames(stdout: &str) -> Vec<serde_json::Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter(|v| v.get("type").and_then(serde_json::Value::as_str).is_some())
        .collect()
}

fn of_type<'a>(all: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    all.iter()
        .filter(|f| f.get("type").and_then(serde_json::Value::as_str) == Some(kind))
        .collect()
}

fn str_field<'a>(frame: &'a serde_json::Value, key: &str) -> &'a str {
    frame
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("frame has no string `{key}`: {frame}"))
}

#[test]
fn a_failing_and_a_succeeding_call_both_carry_their_result() {
    let stdout = drive("both", TWO_CALLS);
    let all = frames(&stdout);

    // Both calls were emitted as `tool_use` blocks, so a result frame is owed for each.
    let results = of_type(&all, "tool_result");
    assert_eq!(
        results.len(),
        2,
        "two tool calls must produce two result frames. Frames were:\n{stdout}"
    );

    let by_id = |id: &str| -> &serde_json::Value {
        results
            .iter()
            .find(|f| str_field(f, "tool_use_id") == id)
            .unwrap_or_else(|| panic!("no result frame joined to `{id}`:\n{stdout}"))
    };

    let failed = by_id("tool-fail-660");
    assert_eq!(
        failed.get("is_error").and_then(serde_json::Value::as_bool),
        Some(true),
        "the `exit 3` call must be marked as an error: {failed}"
    );
    let failed_text = str_field(failed, "output");
    assert!(
        failed_text.contains("Exit code 3"),
        "the failing result must carry the exit status the tool reported: {failed_text:?}"
    );
    assert!(
        failed_text.contains("boom"),
        "the failing result must carry the command's own stderr, not only the code: {failed_text:?}"
    );

    let ok = by_id("tool-ok-660");
    assert_eq!(
        ok.get("is_error").and_then(serde_json::Value::as_bool),
        Some(false),
        "the `echo fine` call must not be marked as an error: {ok}"
    );
    assert!(
        str_field(ok, "output").contains("fine"),
        "the succeeding result must carry its stdout: {ok}"
    );

    // Every call was answered, so the terminal frame must SAY so rather than omit the key.
    let terminal = of_type(&all, "result");
    let terminal = terminal
        .last()
        .expect("the run must end with a terminal frame");
    assert_eq!(
        terminal
            .get("unanswered_calls")
            .and_then(serde_json::Value::as_u64),
        Some(0),
        "a run that answered every call reports 0, present rather than absent: {terminal}"
    );
}

#[test]
fn an_oversized_result_is_bounded_and_says_how_large_it_was() {
    let stdout = drive("big", OVERSIZED);
    let all = frames(&stdout);
    let results = of_type(&all, "tool_result");
    assert_eq!(results.len(), 1, "one call, one result. Frames:\n{stdout}");
    let big = results[0];

    let true_bytes = big
        .get("output_bytes")
        .and_then(serde_json::Value::as_u64)
        .expect("the frame must carry the TRUE byte size");
    assert_eq!(
        true_bytes, 10_000,
        "`head -c 10000` produced 10 000 bytes, so the reported size must be the true one, \
         not the bounded one: {big}"
    );

    assert_eq!(
        big.get("output_truncated")
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "a 10 000-byte result is over the head+tail bound, so it must be marked as cut: {big}"
    );

    let output = str_field(big, "output");
    assert!(
        output.contains(ELISION),
        "a cut result must say so inline, with the elided byte count: {output:?}"
    );
    assert!(
        (output.len() as u64) < true_bytes,
        "the bounded text must be shorter than the true size: {} vs {true_bytes}",
        output.len()
    );
}

/// #660, the arm that matters most: a run stopped from OUTSIDE, mid-call.
///
/// The scripted call is `sleep 30`, so the tool is provably still running when the signal lands.
/// What the frame owes a reader is the OUTSTANDING count — the number of calls on the wire that no
/// result came back for — and that is asserted here against the frames themselves rather than an
/// assumed number, because what the count *should* be depends on whether the stop reached the tool.
///
/// Measured, not assumed: a SIGTERM interrupts the child shell too, so bash returns an error result
/// and the call IS answered (`unanswered_calls: 0`). A harness `SIGKILL` reaches nothing and leaves
/// the call outstanding. Asserting `1` here would encode a guess about which of those happened;
/// asserting "the field is present and equals calls-minus-results as the stream shows them" is the
/// property that holds for both, and it is the one the ticket asks for.
///
/// SIGTERM is what a harness timeout sends (the `timeout` wrapper, a killed pane), so this drives
/// the frame through the seam that occurs in practice rather than a test-only path.
#[cfg(unix)]
#[test]
fn an_interrupted_run_reports_the_call_it_left_unanswered() {
    let home = scratch_home("interrupted");
    let base_url = serve(SLOW.to_string());

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "run the probe",
            "--output-format",
            "stream-json",
            "--session-id",
            "66066066-6606-4660-8660-660660660661",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-660",
            "--max-turns",
            "4",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(&home.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jack --print --output-format stream-json");

    let stdout = child.stdout.take().expect("child stdout");
    // Read on a thread so the signal is sent on what has ACTUALLY reached the pipe, not on a sleep
    // that guesses at it. Every line is kept: the terminal frame is written on the way out.
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut kept = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            kept.push(line.clone());
            if tx.send(line).is_err() {
                break;
            }
        }
        kept
    });

    // Signal once the CALL is on the wire. The observer emits the `tool_use` frame as the call is
    // assembled, BEFORE the tool runs, so a frame seen here means the tool is executing.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut all = Vec::new();
    let mut saw_call = false;
    while !saw_call {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("the run never emitted a tool_use frame; frames so far:\n{all:#?}");
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.contains("tool_use") && line.contains("sleep 30") {
                    saw_call = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                panic!("the run ended before it emitted a tool_use frame; frames:\n{all:#?}");
            }
        }
    }

    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "kill(SIGTERM) failed");

    // Drain the rest, then collect everything the reader kept (it has the pre-signal lines too).
    while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
    let status = child.wait().expect("wait for the stopped run");
    all = reader.join().expect("stdout reader thread");

    let parsed: Vec<serde_json::Value> = all
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter(|v| v.get("type").and_then(serde_json::Value::as_str).is_some())
        .collect();

    assert_eq!(
        status.code(),
        Some(143),
        "a SIGTERMed run exits 143 (128+SIGTERM), got {status:?}; frames:\n{all:#?}"
    );

    let terminal = of_type(&parsed, "result");
    let terminal = terminal.last().unwrap_or_else(|| {
        panic!("a stopped run still writes a terminal frame; frames:\n{all:#?}")
    });

    assert_eq!(
        str_field(terminal, "stop_reason"),
        "interrupted",
        "the frame must name the interruption: {terminal}"
    );
    // The property the ticket promises: the count is on the frame and it AGREES with the frames
    // that went out. Counted from the stream rather than assumed, so this holds whether the stop
    // reached the tool (bash answers with an interrupt error, `0` outstanding) or did not (the call
    // is left hanging, `1`).
    let calls_out = parsed
        .iter()
        .filter(|f| f.get("type").and_then(serde_json::Value::as_str) == Some("assistant"))
        .filter(|f| {
            f.pointer("/message/content")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|b| {
                        b.get("type").and_then(serde_json::Value::as_str) == Some("tool_use")
                    })
                })
        })
        .count() as u64;
    let results_back = of_type(&parsed, "tool_result").len() as u64;
    assert!(
        calls_out >= 1,
        "the probe call must be on the wire for this arm to mean anything; frames:\n{all:#?}"
    );
    assert_eq!(
        terminal
            .get("unanswered_calls")
            .and_then(serde_json::Value::as_u64),
        Some(calls_out.saturating_sub(results_back)),
        "unanswered_calls must equal the calls that went out minus the results that came back \
         ({calls_out} call(s), {results_back} result(s)): {terminal}"
    );
}
