//! #764 acceptance: `WatchOutput` wakes on what matters and stays quiet on what does not.
//!
//! The defect is the hand-written poll loop (`for i in $(seq 1 19); do sleep 30; grep …; done`).
//! It is blind to any failure wording the model did not predict, it burns a foreground call for the
//! whole wait, and it reports only the last line its own pattern matched. The issue's five
//! behaviours are graded here, through the shipped binary against a stub provider and a stub judge,
//! because `--invoke-tool` registers the `unwired()` tool (no registry, so every arm refuses) and
//! the behaviour under test lives in the session wiring: the registry, the judge slot, and the
//! report channel `-p` holds the run open on.
//!
//! **No `hints` are passed anywhere.** A hint is never applied as a pattern — it is only shown to
//! the judge — so a run that named one could pass a keyword gate instead of the behaviour.
//!
//! ## What makes each arm discriminating
//!
//! * The wake is graded at the gateway, not in the transcript: a wake is a *relayed report*, so the
//!   lead request that carries the `[WatchOutput …]` block cannot exist unless the verdict reached
//!   the session.
//! * The error line in [`ERROR_SCRIPT`] avoids all eight `FATAL_SIGNATURES`
//!   (`jack-tools/src/watch_output.rs:152-161`). If it carried one, the cheap tier would answer and
//!   the stub judge would never run — proving nothing about the judge.
//! * `progress` is graded on the ABSENCE of a third lead request while the stub judge is *known* to
//!   have been asked (`judge_calls >= 1`), so "never woke" cannot pass by never looking.
//! * The debounce is graded by comparing judge calls with lines printed: eighteen lines under a
//!   one-second interval must not buy eighteen judgements.
//!
//! ## Why the second lead request is held open
//!
//! `-p`'s end-of-run predicate does not count a watcher (unlike a monitor's, #467), so a run with a
//! watch and no report exits as soon as the turn settles. The look interval is seconds and the
//! scripted turn is instant, so the stub provider holds the SECOND request open for the life of the
//! watch. The park is then reached with the report already deposited.
//!
//! `JACK_VERIFY_GATE=0` keeps the verdict attributable to the watcher: the gate judges the answer,
//! and a stubbed gateway has no gate model. `JACK_GRAPH=0` removes the planner split for the same
//! reason.
//!
//! A default build has no live transport, so the binary refuses before any turn; the whole file is
//! gated like its `monitor_in_print_467` and `judge_deadline_696` siblings.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The goal the lead states in words. Every wake report quotes it, so its presence in a request
/// body is evidence that the watcher's own record reached the session.
const GOAL: &str = "the build either finishes or fails";

/// The dispatch turn's answer, deliberately different from the relay's.
const DISPATCH_ANSWER: &str = "WATCHING-764: armed, I will report back.";
/// The relay turn's answer. `-p` prints the final answer, so seeing it proves the relay ran.
const RELAY_ANSWER: &str = "RELAYED-764: the watch reported.";

/// The marker inside the error line: assembled at run time (`$(printf …)`) so the *command text* —
/// which every request echoes back inside the `tool_use` block — does not contain it. Only the
/// command's real output does, so "the report carries it" can only mean the line was read.
const ERROR_SENTINEL: &str = "WW764";

/// An error line no cheap tier knows, carrying no hint.
///
/// Checked against all eight signatures: no `traceback`, `panicked`, `out of memory`, `oom-kill`,
/// `segmentation fault`, `permission denied`, `command not found`, `no such file or directory`. The
/// `sleep` after it keeps the command alive so the exit tier cannot answer first.
///
/// The LEADING `sleep 1` matters: a command's log starts empty, and a first look on a file that is
/// already `aligned` and non-empty only records the offset without reading
/// (`WatchSource::poll`, `jack-tools/src/watch_output.rs:380`). A line printed before that look
/// would be skipped, and the arm would prove nothing.
const ERROR_SCRIPT: &str =
    "sleep 1; echo \"ERROR worker pool exhausted $(printf 'WW7''64')\"; sleep 6";

/// A command that prints nothing at all — the hang a grep loop cannot see.
const SILENT_SCRIPT: &str = "sleep 8";

/// A command that prints one line and exits cleanly.
const CLEAN_SCRIPT: &str = "sleep 1; echo 'LINK-OK-764'; exit 0";

/// The stall window for every arm that is **not** grading the stall tier itself (#857).
///
/// A run is not as long as its hold: each `[no-tool-turn]` continuation holds another `hold_ms`, and
/// under CI load those stretches overshoot. Measured on the build host under parallel full-suite
/// load plus CPU oversubscription, runs of the progress arm reached 9.5-13.1 s, and its own 8 s
/// stall then fired FIRST — the relay carried `stalled — no new output for 8s` while
/// `judge_calls >= 1` had already proved the window was looked at and judged as progress. The arm
/// then failed for a tier it is not grading. 30 s is far past any run these arms produce.
const QUIET_STALL: f64 = 30.0;

/// The look ceiling for every arm that is not grading the ceiling (#857).
///
/// The ceiling is itself a `stalled` wake, so reaching it inside the hold is the same defect. At the
/// 0.3 s interval the old `20` and `40` bought only 6 s and 12 s of looks — both inside a 9-13 s
/// run, and 12 s was reached by a loaded one. This buys ~60 s.
const ROOMY_MAX: u64 = 200;

/// Ordinary chatter: healthy, unremarkable, and never news. It must OUTLIVE the run's hold
/// (`3_000` ms), or the command's exit — which is always news — would wake the lead and the arm
/// would grade the exit tier instead of the progress tier. The tail is far past that floor on
/// purpose (#857): a loaded run could otherwise reach the exit at 21 s and grade the exit tier by
/// the slower route, since an exit outranks everything.
const PROGRESS_SCRIPT: &str = "sleep 1; echo 'PROGRESS-764 step 3 of 9'; sleep 60";

/// Eighteen ordinary lines over about 9 s — longer than the hold, so no exit ends the watch early
/// and every look is caused by the interval alone.
const TICK_SCRIPT: &str = "sleep 1; for i in $(seq 1 18); do echo tick-$i; sleep 0.5; done";
/// How many lines [`TICK_SCRIPT`] prints.
const TICK_LINES: usize = 18;

/// The opening of `jack_core::BACKGROUND_RELAY_PROMPT` — carried by a relay request and by no
/// other, so it separates a relay turn from a dispatch or continuation turn.
const RELAY_PROMPT: &str = "A background teammate has finished";

/// The wake marker every report block opens with (`report_block`, `watch_output.rs:1846`). The
/// watcher id is a process-wide counter, so the number is not predictable across tests in one
/// binary and only the prefix is pinned.
const MARKER_PREFIX: &str = "[WatchOutput watch-";

/// Whether this request has been handed a report.
///
/// Two shapes, and both are real: a wake that lands while a turn is already in flight folds the
/// report into the CONTINUATION of that turn (the `the reply announced work but made no tool call`
/// path), so the body carries the report block but not [`RELAY_PROMPT`]; a wake that lands between
/// turns gets a relay turn, which carries the prompt. The report block itself is the ground truth —
/// both tests that must NOT wake have no such body at all.
fn carried_a_report(body: &str) -> bool {
    body.contains(MARKER_PREFIX) || body.contains(RELAY_PROMPT)
}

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

/// An SSE turn issuing one `WatchOutput` `arm` call.
fn watch_turn(input: &serde_json::Value) -> String {
    let input = input.to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"watch-a\",\"name\":\"WatchOutput\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// The recorded lead request bodies, in arrival order.
type LeadLog = Arc<Mutex<Vec<String>>>;

/// Serve the scripted gateway on loopback, recording each lead request body in order.
///
/// Request 0 issues the arm. Every request whose body carries [`RELAY_PROMPT`] is a RELAY turn and
/// answers [`RELAY_ANSWER`]; `-p` prints the LAST answer, so seeing it proves a report was folded.
///
/// Every other request is the dispatch turn — or a CONTINUATION of it. It is held for `hold_ms` (so
/// the watch gets a look while a turn is still open) and then answers [`DISPATCH_ANSWER`].
///
/// Classifying by the relay prompt rather than by request index matters: a reply that announced
/// work it never started gets a continuation turn ("the reply announced work but made no tool call
/// — continuing the run"), which is a second dispatch request, NOT a relay. Counting it as one made
/// `assert_ok` pass on a run where no report ever arrived.
fn serve_gateway(input: &serde_json::Value, hold_ms: u64) -> (String, LeadLog) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let leads: LeadLog = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&leads);
    let arming = Arc::new(watch_turn(input));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let arming = Arc::clone(&arming);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let index = {
                    let mut rows = log.lock().unwrap();
                    rows.push(body.clone());
                    rows.len() - 1
                };
                let relay = body.contains(RELAY_PROMPT);
                let body_sse = match index {
                    0 => arming.as_str().to_string(),
                    _ if relay => text_turn(RELAY_ANSWER),
                    _ => {
                        std::thread::sleep(Duration::from_millis(hold_ms));
                        text_turn(DISPATCH_ANSWER)
                    }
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

/// A judge stub answering the watcher's three checks, counting the WATCHER's calls.
///
/// `attention` is the only number that varies by test: above `UNSURE_HIGH` (0.85,
/// `jack-dynmem/src/judge.rs:102`) `HunchWatchJudge` reads it as news, below it the window is
/// ordinary progress. `failed` and `done` stay low so neither can outrank it.
///
/// **Only the watcher's calls are counted.** `JACK_JUDGE_URL` points every judge site at this one
/// address, so the lead turn's own hunch judge also posts here — measured, not assumed: the silent
/// arm counts 0 watcher calls but reached this stub 3 times, and counting socket accepts reported
/// those as watcher spend. `livelock_768` hit and documented the same collision. The watcher's
/// context is the discriminator: its body alone carries `new_output`, which no other site sends.
fn serve_judge(attention: f64) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    let served: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&served);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                let request = read_full_request(&mut sock);
                if request.windows(11).any(|window| window == b"new_output\"") {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                let body = format!(
                    "{{\"results\":{{\"failed\":{{\"p_yes\":0.02}},\"done\":{{\"p_yes\":0.02}},\
                     \"attention\":{{\"p_yes\":{attention}}}}}}}"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), served)
}

fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-watch-764-{}-{label}", std::process::id()));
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

/// Run one `-p` turn against the scripted gateway, in `home`, with the given prompt.
fn run_print_stub(base_url: &str, judge_url: &str, home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "watch the build for me",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-764",
        ])
        .env("JACK_BASE_URL", base_url)
        .env("JACK_JUDGE_URL", judge_url)
        .env("JACK_JUDGE_MODE", "http")
        // #445: the gate would judge the answer, and this stub gateway has no gate model.
        .env("JACK_VERIFY_GATE", "0")
        // Keep the judge-call count attributable to the watcher alone.
        .env("JACK_GRAPH", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print")
}

/// Everything one arm produced.
struct Run {
    out: std::process::Output,
    leads: Vec<String>,
    judge_calls: usize,
    /// How long the turn actually ran. The debounce is a rate, so the bound has to be measured
    /// against real elapsed time: a fixed ceiling assumes one turn, and an announcing reply earns a
    /// continuation, which roughly doubles the window.
    elapsed: std::time::Duration,
}

/// One arm: arm a watcher on `script` through a `-p` turn and collect what it did.
///
/// The timings are arm inputs, not the 30 s / 180 s defaults, so a look happens within the held
/// second request.
#[allow(clippy::too_many_arguments)]
fn run_case(
    label: &str,
    script: &str,
    description: &str,
    interval: f64,
    stall: f64,
    max: u64,
    hold_ms: u64,
    attention: f64,
) -> Run {
    let input = serde_json::json!({
        "action": "arm",
        "goal": GOAL,
        "source": "command",
        "target": script,
        "description": description,
        "intervalSeconds": interval,
        "stallSeconds": stall,
        "max": max,
    });
    let (base_url, leads) = serve_gateway(&input, hold_ms);
    let (judge_url, served) = serve_judge(attention);
    let home = scratch_home(label);

    let started = std::time::Instant::now();
    let out = run_print_stub(&base_url, &judge_url, &home);
    let elapsed = started.elapsed();
    // The guard is dropped before `leads` goes out of scope only if the clone is bound first: as a
    // struct-literal field the `MutexGuard` temporary outlives the binding it borrows.
    let seen_leads = leads.lock().unwrap().clone();
    Run {
        out,
        leads: seen_leads,
        judge_calls: served.load(Ordering::Relaxed),
        elapsed,
    }
}

/// The lead requests that were handed a report from the watcher.
fn wake_bodies(run: &Run) -> Vec<&String> {
    run.leads
        .iter()
        .filter(|body| carried_a_report(body))
        .collect()
}

/// The bodies of the relay requests, joined — what the lead was actually shown.
fn relay_text(run: &Run) -> String {
    wake_bodies(run)
        .iter()
        .map(|body| body.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every recorded request body, for a failure message (a wrong wake is otherwise invisible).
fn dump(run: &Run) -> String {
    run.leads
        .iter()
        .enumerate()
        .map(|(i, body)| format!("--- request {i} ---\n{body}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_ok(run: &Run) {
    let stdout = String::from_utf8_lossy(&run.out.stdout);
    let stderr = String::from_utf8_lossy(&run.out.stderr);
    assert!(
        run.out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}\nleads: {}",
        run.out.status,
        run.leads.len()
    );
    assert!(
        !wake_bodies(run).is_empty(),
        "no relay turn was ever made, so no report reached the lead\n\
         stderr: {stderr}\n{}",
        dump(run)
    );
    // The `wake_bodies` check above is the real proof that a report reached the lead. This one is
    // weaker on purpose: the run's LAST reply is the relay's answer only when the wake landed
    // between turns. A wake that lands mid-turn folds into the CONTINUATION of that turn, which the
    // mock answers with `DISPATCH_ANSWER`, so `-p` prints that instead — both are a finished turn,
    // and asserting only `RELAY_ANSWER` fails every mid-turn wake.
    assert!(
        stdout.contains(RELAY_ANSWER) || stdout.contains(DISPATCH_ANSWER),
        "the run did not finish a turn on any answer, so nothing was folded\n\
         stdout: {stdout}\nstderr: {stderr}"
    );
}

/// (a) A log ending in an error nobody predicted wakes `needs-attention`, with no hint given.
///
/// This is the whole defect: `grep -E 'START|END|FAILED'` would stay silent on this line, because
/// the line is not one of the eight signatures code knows either. Only the judge can call it, and
/// the arm passes no `hints` at all.
#[test]
fn an_unpredicted_error_line_wakes_needs_attention_with_no_hint() {
    // The sentinel must not be readable off the command text, or the echoed `tool_use` input would
    // satisfy the evidence assertion for the wrong reason.
    assert!(
        !ERROR_SCRIPT.contains(ERROR_SENTINEL),
        "the script must not spell its own sentinel: {ERROR_SCRIPT}"
    );

    let run = run_case(
        "unpredicted",
        ERROR_SCRIPT,
        "watch the build",
        0.3,
        QUIET_STALL,
        ROOMY_MAX,
        3_500,
        0.97,
    );
    assert_ok(&run);

    // The arm itself names no hint. The input is a nested object in the body, so a `"hints":[` key
    // appears exactly when a hint array was passed — the tool SCHEMA's own `"hints"` key always
    // sits in every request and is not followed by a bracket.
    assert!(
        !run.leads[0].contains("\"hints\":["),
        "the arm must pass no hints, or a keyword could stand in for the judge\nbody: {}",
        run.leads[0]
    );
    assert!(
        run.judge_calls >= 1,
        "the stub judge was never called, so the cheap tier answered instead of the judge \
         (leads: {})",
        run.leads.len()
    );

    let bodies = wake_bodies(&run);
    let body = bodies.first().unwrap_or_else(|| {
        panic!(
            "no lead request carried a watcher report, so the error line never woke the lead; \
             requests: {}\nstderr: {}",
            run.leads.len(),
            String::from_utf8_lossy(&run.out.stderr)
        )
    });
    assert!(
        body.contains("needs-attention"),
        "the report does not carry the needs-attention verdict\nbody: {body}"
    );
    assert!(
        body.contains(GOAL),
        "the report does not carry the goal, so it is not the watcher's own report\nbody: {body}"
    );
    assert!(
        body.contains(ERROR_SENTINEL),
        "the report does not quote the evidence line ({ERROR_SENTINEL}), so the judgement cannot \
         be read back\nbody: {body}"
    );
}

/// (b) A log that prints nothing trips `stalled` once the silence passes the window.
///
/// The grep loop was blind to this by construction: no line arrives, so no pattern can match.
#[test]
fn a_silent_log_trips_stalled_after_the_window() {
    let run = run_case(
        "silent",
        SILENT_SCRIPT,
        "watch the silent build",
        0.2,
        0.6,
        60,
        3_500,
        0.97,
    );
    assert_ok(&run);

    let bodies = wake_bodies(&run);
    let body = bodies.first().unwrap_or_else(|| {
        panic!(
            "silence never woke the lead; requests: {}\nstderr: {}\n{}",
            run.leads.len(),
            String::from_utf8_lossy(&run.out.stderr),
            dump(&run)
        )
    });
    assert!(
        relay_text(&run).contains("stalled"),
        "the report is not the stalled verdict\nbody: {body}"
    );
    assert!(
        relay_text(&run).contains("no new output"),
        "the stalled reason does not name the silence\nbody: {body}"
    );
    assert!(
        relay_text(&run).contains(GOAL),
        "the report does not carry the goal\nbody: {body}"
    );
    // Nothing arrived to judge: the stall is decided by code, not by the judge.
    assert_eq!(
        run.judge_calls, 0,
        "a silent window must not spend a judge call"
    );
}

/// (c) A clean exit wakes `done-success` carrying the exit code.
///
/// The exit is the cheapest tier of all and outranks any judgement: nothing prints again. The judge
/// is set NOT to fire here (`attention = 0.02`), so the exit is the only possible cause. That also
/// removes a race — if the judge were allowed to answer, whether the exit was already detected at
/// the look would decide between one report and two.
#[test]
fn a_clean_exit_wakes_done_success_with_the_exit_code() {
    let run = run_case(
        "clean",
        CLEAN_SCRIPT,
        "watch the linking build",
        0.3,
        QUIET_STALL,
        ROOMY_MAX,
        2_500,
        0.02,
    );
    assert_ok(&run);

    let bodies = wake_bodies(&run);
    let body = bodies.first().unwrap_or_else(|| {
        panic!(
            "the clean exit never woke the lead; requests: {}\nstderr: {}",
            run.leads.len(),
            String::from_utf8_lossy(&run.out.stderr)
        )
    });
    assert!(
        body.contains("done-success"),
        "the report is not the done-success verdict\nbody: {body}"
    );
    assert!(
        body.contains("the command ended with exit code 0"),
        "the report does not carry the exit code\nbody: {body}"
    );
    assert!(
        body.contains(GOAL),
        "the report does not carry the goal\nbody: {body}"
    );
}

/// (d) Ordinary progress never wakes the lead — but is still read.
///
/// The negative half is graded against a known look: `judge_calls >= 1` proves the window was seen
/// and judged, so "no wake" cannot pass by the watcher never running. Exactly the dispatch request
/// and its answer are made, and neither carries a report.
///
/// The stall window and the look ceiling are both pushed out of the run's way (#857), because each
/// is independently reported as `stalled` news: `QUIET_STALL` (30 s) is far past a run, and
/// `ROOMY_MAX` (200 looks, ~60 s at 0.3 s) is past the ceiling. Under load a run reached 13.1 s
/// and its own 8 s stall fired first, so the arm failed for a tier it was not grading.
#[test]
fn progress_lines_never_wake_the_lead() {
    let run = run_case(
        "progress",
        PROGRESS_SCRIPT,
        "watch the progress build",
        0.3,
        QUIET_STALL,
        ROOMY_MAX,
        3_000,
        0.02,
    );

    let stdout = String::from_utf8_lossy(&run.out.stdout);
    let stderr = String::from_utf8_lossy(&run.out.stderr);
    assert!(
        run.out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        run.out.status
    );

    assert!(
        run.judge_calls >= 1,
        "the stub judge was never asked, so nothing was looked at and the quiet proves nothing \
         (leads: {})",
        run.leads.len()
    );
    assert!(
        relay_text(&run).is_empty(),
        "a progress-only window woke the lead — a relay was made: {}\n{}",
        relay_text(&run),
        dump(&run)
    );
    assert!(
        !stderr.contains("relaying a background result"),
        "the run relayed a report for a progress window\nstderr: {stderr}"
    );
}

/// (e) The judge is asked at most about once per debounce window, not once per line.
///
/// Eighteen lines arrive under a one-second interval while the hold is shorter than the script, so
/// no exit ends the watch and every look is caused by the interval alone. The 20-line burst trigger
/// stays out of reach, so a judgement per line would be eighteen calls. The bound is deliberately
/// loose — an interval under one second of jitter must not flake it — and still well under the
/// per-line count.
#[test]
fn the_judge_is_called_at_most_once_per_window() {
    let run = run_case(
        "debounce",
        TICK_SCRIPT,
        "watch the ticking build",
        1.0,
        30.0,
        60,
        8_000,
        0.02,
    );

    let stdout = String::from_utf8_lossy(&run.out.stdout);
    let stderr = String::from_utf8_lossy(&run.out.stderr);
    assert!(
        run.out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        run.out.status
    );

    // The watch really ran for the whole window: several looks were judged.
    assert!(
        run.judge_calls >= 2,
        "only {} judge call(s) landed in ~8 s of output, so the watcher barely looked\n\
         stderr: {stderr}",
        run.judge_calls
    );
    // ...and the lines did not each buy one. The property is a RATE — at most about one judged look
    // per interval — so the bound is derived from the time the turn really took, not a fixed count.
    // A fixed ceiling assumed a single 8 s turn; an announcing reply earns a continuation turn, so
    // the same watch can legitimately run ~16 s and twice the looks.
    let windows = run.elapsed.as_secs_f64() + 1.0;
    let ceiling = (windows.ceil() as usize) + 2;
    assert!(
        run.judge_calls <= ceiling,
        "{} judge calls for {TICK_LINES} lines over {:.1} s at a 1 s interval \
         ({ceiling} looks' worth) — the debounce is not holding\nstderr: {stderr}",
        run.judge_calls,
        run.elapsed.as_secs_f64()
    );
    // ...and the lines did not each buy one. Per-line judging would spend at least one call per
    // line, so strictly fewer calls than lines is the property that separates a debounced watcher
    // from a per-line one. Stated against `TICK_LINES` rather than the window count, which the
    // continuation turn can double.
    assert!(
        run.judge_calls < TICK_LINES,
        "the judge answered {} time(s) for {TICK_LINES} lines, which is per-line, not debounced",
        run.judge_calls
    );
}
