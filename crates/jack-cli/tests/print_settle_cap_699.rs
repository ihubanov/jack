//! #699 note 3 + note 2 acceptance: the `-p` settle has a HARD cap too, not only the stall arm.
//!
//! The #703 review found the `-p` park unbounded and note 3 added the stall arm and the cap to it.
//! The follow-up review of that PR found the `-p` cap arm **unexercised**:
//! `print_settle_stall_699.rs` drives a `sleep 300` that goes `shell-silent`, so it can only ever
//! end on the stall arm, and `held_settle_cap_699.rs` drives `--input-format stream-json` (the
//! HELD driver), never reaching the `-p` park. Of the four driver×bound combinations the change
//! ships, the `-p` hard-cap cell was the one with no test — and it is the cell whose deadline was
//! re-stamped on every park re-entry, so a chatty child re-armed a full window per wake and held
//! `-p` open forever.
//!
//! This test is the missing cell: a CHATTY never-ending background shell on the `-p` driver.
//!
//! * `JACK_SETTLE_CAP_SECS` is set small (10 s) so the assertion runs in seconds; the shipped
//!   default (300 s) is pinned by the unit test `the_settle_cap_defaults_to_the_stall_budget...`
//!   in `turn.rs`, and the held driver's cap by `held_settle_cap_699.rs`.
//! * `JACK_BACKGROUND_WAIT_SECS=3600` is set ON PURPOSE: the hard cap must win over a much longer
//!   operator opt-in, and an implementation that merely lowers the opt-in's default fails here.
//! * `JACK_STALL_SECS=3` sits BELOW the 10 s cap so the chatty child has to outlive a whole stall
//!   budget unflagged: if the watcher flagged it anyway, the run would end on the stall arm with
//!   `cause=shell-silent` and no cap notice, and the controls below say exactly that.
//! * the command prints a tick every 0.2 s for ~180 s: it NEVER goes quiet, so `shell-silent` can
//!   never be the reason the settle ends, and it outlives the ceiling below so a settle with no
//!   cap cannot end because the child finished either.
//!
//! RED without the fix: the deadline is stamped inside the park on each re-entry, and each
//! `touch` on the growing log fires `relay_wake`, whose arm breaks the inner select and `continue`s
//! into a fresh full window — so the 90 s ceiling below kills the process instead of the 10 s cap
//! ending it. The fix anchors the deadline to the completed answer turn (`settle_clock` in
//! `turn.rs`), which is what makes the 10 s cap reachable at all.
//!
//! A live build is required for any turn to run at all — the gate its #306/#699 neighbours use.
#![cfg(feature = "live-transport")]

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The dispatch turn's own answer, distinct from anything a relay would produce, so the result
/// frame on stdout proves the ANSWER turn completed before the settle was entered.
const FIRST_ANSWER: &str = "FIRST-699-print-cap: started in the background, I will report back.";
/// A chatty shell: a tick every 0.2 s for ~180 s. It never goes quiet, so `shell-silent` can never
/// be the reason the settle ends, and it outlives the ceiling below so the child finishing cannot
/// end the settle either.
const COMMAND: &str = "i=0; while [ $i -lt 900 ]; do i=$((i+1)); echo tick $i; sleep 0.2; done";

/// The hard cap under test, in seconds. Small so the assertion is quick.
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

/// Serve the scripted gateway on loopback: request 0 asks for the chatty background shell, request
/// 1 answers the dispatch turn, and anything after that answers with the same text (a relay must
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
                    rows.push(body);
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

/// A scratch config home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate. Unique per call (label + counter) so a leftover directory can never be
/// reused by a later run.
fn scratch_home(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("jack-print-cap-699-{}-{label}-{seq}", std::process::id());
    let home = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&home);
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

#[test]
fn a_chatty_background_shell_is_ended_by_the_print_hard_settle_cap() {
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
            "--print",
            "start a long running job in the background and report back",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-699-print-cap",
            "--debug-file",
        ])
        .arg(&dbg_path)
        .env("JACK_BASE_URL", &base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The hard cap: it must end the `-p` settle even though a much longer opt-in wait is set,
        // and it must fire because the child was CHATTY (never flagged `shell-silent`).
        .env("JACK_SETTLE_CAP_SECS", CAP_SECS)
        .env("JACK_BACKGROUND_WAIT_SECS", BACKGROUND_WAIT_SECS)
        .env("JACK_STALL_SECS", STALL_SECS)
        .env("JACK_TTFB_SECS", STALL_SECS)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn jack --print --output-format stream-json");

    // The ceiling sits far above the 10 s cap plus a build machine's slack, and far below either
    // way the run could end without a cap (the 3600 s opt-in, or the child's ~180 s run).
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
                "the `-p` settle never ended: a chatty background shell held the process for {:?} \
                 with no hard cap (#699 note 3 + note 2). stderr: {stderr}",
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
        "the settle took {elapsed:?}; it must end on the hard cap, not on a timeout (#699 note 3). \
         stderr: {stderr}"
    );
    // The ceiling only proves the process is gone; these say it went away for the RIGHT reason.
    assert!(
        stdout.contains("Command running in background"),
        "the background shell was never dispatched, so this proves nothing about the settle \
         (#699 note 3). stdout: {stdout}\nstderr: {stderr}"
    );
    // The answer turn completed and its terminal frame reached the stream before the settle was
    // entered — the reported shape (the turn is done, only the settle hangs).
    let result_frame = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|frame| frame["type"] == "result");
    assert!(
        result_frame.is_some(),
        "the terminal result frame never reached stdout, so this proves nothing about the settle \
         (#699 note 3). stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        debug.contains("stage=result-write ms="),
        "the run never framed its answer before settling, so this proves nothing about the settle \
         (#699 note 3). debug: {debug}\nstdout: {stdout}\nstderr: {stderr}"
    );
    // The settle waited for the chatty child until the cap, rather than ending at once for some
    // unrelated reason: a child that never goes quiet must NOT end it earlier than the cap.
    assert!(
        elapsed >= Duration::from_secs(8),
        "the settle ended after {elapsed:?}, before the 10 s hard cap could have fired — something \
         other than the cap ended it (#699 note 3). stderr: {stderr}\ndebug: {debug}"
    );
    // Control: the silence signal must NOT have fired. A chatty child outlives `JACK_STALL_SECS=3`
    // untouched; if the watcher flagged it, this run ended on the #703 stall arm and proves
    // nothing about the hard cap.
    assert!(
        !stderr.contains("cause=shell-silent"),
        "the chatty shell was flagged `shell-silent`, so the run ended on the stall arm and not \
         on the hard cap (#699 note 3). stderr: {stderr}"
    );
    // Control: the opt-in wait was 3600 s, so its deadline cannot be what ended the settle. A cap
    // that `JACK_BACKGROUND_WAIT_SECS` overrides is not a hard cap.
    assert!(
        !stderr.contains(&format!("after {BACKGROUND_WAIT_SECS} s")),
        "the settle was ended by the opt-in JACK_BACKGROUND_WAIT_SECS deadline, not by the hard \
         cap (#699 note 3). stderr: {stderr}"
    );
    // Acting on the cap is a dropped report, so it must never read as success — the same R5
    // contract the opt-in bound and the stall arm keep.
    assert_eq!(
        status.code(),
        Some(1),
        "a `-p` settle abandoned on the hard cap must exit 1, not 0 (#699 note 3). \
         stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("was not relayed"),
        "the settle abandoned silently instead of saying the report was not relayed (#699 note 3). \
         stderr: {stderr}"
    );
    assert!(
        stderr.to_lowercase().contains("cap"),
        "the settle's notice must name the hard cap it fired on, so the drop is legible in the \
         trace (#699 note 3). stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&home);
}
