//! #699 note 2 acceptance (from the #703 security review): a CHATTY never-ending background shell
//! must not hold the settled turn open.
//!
//! #703's review raised the hole in the stall arm: the settle now ends on the watcher's
//! `shell-silent` flag, but a command that keeps printing — a heartbeat, a spinner, a `tail -f` —
//! never goes silent, so it evades the only bound there was. The default wait
//! (`relay_background`, `JACK_BACKGROUND_WAIT_SECS` unset) is still unbounded, the result is
//! already on the wire, the answer turn is done, and the process sits in `held-settle` until the
//! outer timeout.
//!
//! So the settle needs a HARD cap on how long it stays open once the result was written:
//!
//! * it fires even with a much longer `JACK_BACKGROUND_WAIT_SECS` set — a cap an operator opt-in
//!   can raise without limit is not a cap — and
//! * it ends the run non-zero with the drop notice (`was not relayed`), the same R5 contract the
//!   opt-in bound and the stall arm keep (`background_relay_306.rs`, `held_settle_stall_699.rs`),
//!   naming the cap it fired on.
//!
//! This test sets `JACK_SETTLE_CAP_SECS` to 10 s. It also sets `JACK_BACKGROUND_WAIT_SECS=3600` on
//! purpose: an implementation that merely lowers the default of the opt-in wait, or lets it
//! override the cap, fails here.
//!
//! **The shipped default (300 s) is NOT asserted here.** `settle_cap()` returns
//! `DEFAULT_STALL_SECS` when `JACK_SETTLE_CAP_SECS` is unset, but this test overrides the knob to
//! 10 s so the assertion runs in seconds. What an unset environment yields is pinned by the unit
//! test `the_settle_cap_defaults_to_the_stall_budget_and_falls_back_on_garbage` in
//! `crates/jack-cli/src/turn.rs`. This header used to claim an unset-wait arm that the test does
//! not drive; it does not.
//!
//! The command prints a tick every 0.2 s for three minutes. It is never silent, so the watcher
//! must never flag it `shell-silent`, and the stall arm must not be what ends the settle.
//! `JACK_STALL_SECS=3` sits BELOW the 10 s cap precisely so the chatty child has to survive a
//! whole stall budget of running without being flagged — if the watcher flagged it anyway, the
//! run would end on the stall arm with `cause=shell-silent` and no cap notice, and the controls
//! below say exactly that.
//!
//! RED without the cap: the settle waits on the 3600 s opt-in deadline (and, once the child
//! finally exits at ~180 s, would relay and exit 0), so the 90 s ceiling below kills the process
//! and the test fails — either at the ceiling or on the exit code / notice assertions.
//!
//! A live build is required for any turn to run at all, the same gate the #306/#699 neighbours use.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The dispatch turn's own answer: its presence on the wire is what "after the result is written"
/// means, and the run enters the held settle only once it has been emitted.
const FIRST_ANSWER: &str = "FIRST-699-CAP: started in the background, I will report back.";
/// A chatty shell: a tick every 0.2 s for ~180 s. It never goes quiet, so `shell-silent` can
/// never be the reason the settle ends, and it outlives the ceiling below so a settle with no cap
/// cannot end by the child finishing either.
const COMMAND: &str = "i=0; while [ $i -lt 900 ]; do i=$((i+1)); echo tick $i; sleep 0.2; done";

/// The hard cap under test, in seconds. Small so the assertion is quick; the real default is the
/// operator-facing budget the implementer picks.
const CAP_SECS: &str = "10";
/// The stall budget, deliberately BELOW the cap: the chatty child must outlive it unflagged.
const STALL_SECS: &str = "3";
/// A much longer opt-in wait: the hard cap must win over it, not the other way round.
const BACKGROUND_WAIT_SECS: &str = "3600";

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

fn bash_background_turn() -> String {
    let input = serde_json::json!({
        "command": COMMAND,
        "description": "chatty never-ending job",
        "run_in_background": true,
    })
    .to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"bash-a\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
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

/// Serve the scripted gateway on loopback: turn 0 asks for the chatty background shell, turn 1
/// answers the dispatch turn, and anything after that answers with the same text (a relay must
/// never happen here — the settle is what is under test, not the relay).
fn serve_gateway() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL; answer it as JSON and keep it
                // out of `leads` so it cannot shift the script.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push(body.clone());
                    rows.len() - 1
                };
                let body_sse = match index {
                    0 => bash_background_turn(),
                    _ => text_turn(FIRST_ANSWER),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_sse.len(),
                    body_sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), leads)
}

fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-settle-cap-699-{}-{label}",
        std::process::id()
    ));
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

/// One held-session user frame on stdin.
fn held_frame() -> Vec<u8> {
    let frame = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": "start a long running job in the background and report back" }],
        },
    })
    .to_string();
    let mut bytes = frame.into_bytes();
    bytes.push(b'\n');
    bytes
}

#[test]
fn a_chatty_background_shell_is_ended_by_the_hard_settle_cap() {
    let (base_url, _leads) = serve_gateway();
    let home = scratch_home("cap");

    // stdout/stderr go to FILES, not pipes: the background loop inherits the child's fds, and a
    // pipe would then make `wait_with_output` block on a writer that never closes — the very hang
    // this test exists to catch, moved one layer up.
    let out_path = home.join("stdout.log");
    let err_path = home.join("stderr.log");
    let dbg_path = home.join("debug.log");
    let out_file = std::fs::File::create(&out_path).expect("create stdout log");
    let err_file = std::fs::File::create(&err_path).expect("create stderr log");

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-699-cap",
            "--messaging-socket-path",
        ])
        .arg(home.join("held-699-cap.sock"))
        .arg("--debug-file")
        .arg(&dbg_path)
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The hard cap: it must end the settle even though a much longer opt-in wait is set, and
        // it must fire because the child was CHATTY (never flagged `shell-silent`), not because
        // the stall arm touched it.
        .env("JACK_SETTLE_CAP_SECS", CAP_SECS)
        .env("JACK_BACKGROUND_WAIT_SECS", BACKGROUND_WAIT_SECS)
        .env("JACK_STALL_SECS", STALL_SECS)
        .env("JACK_TTFB_SECS", STALL_SECS)
        .current_dir(&home)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack --input-format stream-json");

    {
        let stdin = child.stdin.as_mut().expect("held stdin");
        stdin.write_all(&held_frame()).expect("write frame");
    }
    // EOF ends the held session once the turn's background work has been settled.
    drop(child.stdin.take());

    // #699 note 2: the settle must be bounded by the hard cap, not by the 3600 s opt-in deadline
    // and not by the child finally exiting at ~180 s. The ceiling sits far above the 10 s cap plus
    // a build machine's slack, and far below either way the run could end without a cap.
    const SETTLE_CEILING: Duration = Duration::from_secs(90);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll jack") {
            break status;
        }
        if started.elapsed() >= SETTLE_CEILING {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
            panic!(
                "the held settle never ended: a chatty background shell evaded `shell-silent` \
                 and held the process for {:?} with no hard cap (#699 note 2). stderr: {stderr}",
                started.elapsed()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let elapsed = started.elapsed();
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let debug = std::fs::read_to_string(&dbg_path).unwrap_or_default();

    assert!(
        elapsed < SETTLE_CEILING,
        "the settle took {elapsed:?}; it must end on the hard cap, not on a timeout (#699 note 2). \
         stderr: {stderr}"
    );
    // The ceiling only proves the process is gone; these say it went away for the RIGHT reason.
    assert!(
        debug.contains("held-settle-start"),
        "the run never entered the held settle, so this proves nothing about it (#699 note 2). \
         debug: {debug}\nstdout: {stdout}\nstderr: {stderr}"
    );
    // The settle waited for the chatty child until the cap, rather than ending at once for some
    // unrelated reason: a child that never goes quiet must NOT end it earlier than the cap.
    assert!(
        elapsed >= Duration::from_secs(8),
        "the settle ended after {elapsed:?}, before the 10 s hard cap could have fired — something \
         other than the cap ended it (#699 note 2). stderr: {stderr}\ndebug: {debug}"
    );
    // Control: the silence signal must NOT have fired. A chatty child outlives `JACK_STALL_SECS=3`
    // untouched; if the watcher flagged it, this run ended on the #703 stall arm and proves
    // nothing about the hard cap.
    assert!(
        !stderr.contains("cause=shell-silent"),
        "the chatty shell was flagged `shell-silent`, so the run ended on the stall arm and not \
         on the hard cap (#699 note 2). stderr: {stderr}"
    );
    // Control: the opt-in wait was 3600 s, so its deadline cannot be what ended the settle. A cap
    // that `JACK_BACKGROUND_WAIT_SECS` overrides is not a hard cap.
    assert!(
        !stderr.contains(&format!("after {BACKGROUND_WAIT_SECS} s")),
        "the settle was ended by the opt-in JACK_BACKGROUND_WAIT_SECS deadline, not by the hard \
         cap (#699 note 2). stderr: {stderr}"
    );
    // Acting on the cap is a dropped report, so it must never read as success — the same R5
    // contract the opt-in bound and the stall arm keep.
    assert_eq!(
        status.code(),
        Some(1),
        "a settle abandoned on the hard cap must exit 1, not 0 (#699 note 2). \
         stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("was not relayed"),
        "the settle abandoned silently instead of saying the report was not relayed (#699 note 2). \
         stderr: {stderr}"
    );
    assert!(
        stderr.to_lowercase().contains("cap"),
        "the settle's notice must name the hard cap it fired on, so the drop is legible in the \
         trace (#699 note 2). stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
}
