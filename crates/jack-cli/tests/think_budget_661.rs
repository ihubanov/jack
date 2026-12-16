//! #661 end-to-end: `JACK_THINK_POLICY=budget` must reach the WIRE on the held driver.
//!
//! The design's claim is a **per-step reasoning budget**: full thinking on the rounds that need it
//! (the first step, any step after a failed tool call, the verification step) and a capped budget
//! on the routine follow-up whose previous tool call succeeded. It reuses #680's classifier
//! (`jack_core::think_policy::wants_thinking`) and expresses the cap as the ONE measured lever —
//! the per-call effort hint (`CallOptions::effort`), which this wire carries as
//! `output_config.effort`.
//!
//! The classifier's unit tests live beside it in `jack_core::think_policy`, and the stub-provider
//! loop test in `jack_core::agent` proves the decision reaches `CallOptions`. Neither can catch a
//! WIRING break: the policy is resolved in `turn::run_held`, so a path that never set it would
//! leave every round byte-identical while both of those stayed green. This grades the shipped
//! binary over a scripted gateway, on the request BODIES, never a log line.
//!
//! What this file does NOT claim: that the capped rounds still PASS the task. No-pass-loss is the
//! paired bench arm's job (a scripted gateway has no judgement to lose), so it is not asserted
//! here and must not be read into a green run.

#![cfg(feature = "live-transport")]

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The model name the scripted gateway routes on. Any name works — the gateway scripts every turn.
const MODEL: &str = "stub-661-budget";

/// The operator's ask, delivered as the one `stream-json` user frame on stdin.
const PROMPT: &str = "check the build and tell me what changed";

/// The final answer. Present in every arm, so "the turn ran to its end" is assertable
/// independently of any marker — a change that suppressed the deliverable would fail every arm
/// here, not pass one.
const ANSWER: &str = "ANSWER-661-BUDGET: one round of tool work and this answer.";

/// How long any single held run may take before the test fails loudly. Deliberately far above the
/// ceiling so a wedged run is reported as a hang rather than read as a missing marker.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

/// The session effort the shipped CLI resolves when the operator states none (`--effort` absent).
///
/// `crates/jack-cli/src/main.rs`'s `DEFAULT_EFFORT`. Restated here so the switch-off arm's body is
/// ASSERTED against the shipped value rather than against "whatever it happens to be": a drift in
/// that default reds this file by name instead of quietly comparing two equally-moved arms.
const SHIPPED_SESSION_EFFORT: &str = "high";

/// The cap `budget` states on a routine round (`jack_core::think_policy::BUDGET_EFFORT`).
const CAPPED_EFFORT: &str = "low";

/// A scripted gateway turn: call index in, raw SSE out. Named so the parameter type stays readable
/// and under the `type_complexity` lint CI runs with `-D warnings`.
type Script = Arc<dyn Fn(usize) -> String + Send + Sync>;

// --------------------------------------------------------------------------------------------
// The scripted model gateway
// --------------------------------------------------------------------------------------------

/// One text-only SSE turn.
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

/// One SSE turn that calls `name` with `input`.
///
/// `call_id` is a parameter, not a constant: the transcript attributes a result to its call by id,
/// so a script that reused one id would overwrite its own attribution and the following round
/// would stop describing the call this file grades.
fn tool_use_turn(call_id: &str, name: &str, input: &serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{call_id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A `Bash` round whose command SUCCEEDS — the routine case: one call, one non-error result, so the
/// round after it is the mechanical follow-up the cap exists for.
fn succeeding_tool_round(call_id: &str) -> String {
    tool_use_turn(
        call_id,
        "Bash",
        &serde_json::json!({
            "command": "echo ok",
            "description": "record the build state",
        }),
    )
}

/// A `Bash` round whose command FAILS. `crates/jack-tools/src/bash.rs` renders a non-zero exit as
/// `Outcome::error` and sets `is_error`, which is what makes the round after it one that must keep
/// its full budget: the model has to diagnose, not economise.
fn failing_tool_round(call_id: &str) -> String {
    tool_use_turn(
        call_id,
        "Bash",
        &serde_json::json!({
            "command": "exit 1",
            "description": "run the failing build",
        }),
    )
}

/// Serve `script` on loopback: turn `i` is `script(i)`, and every request BODY is recorded in
/// arrival order.
///
/// Returns the base URL and the bodies — the bodies are the whole point of the wire seam, since the
/// per-step budget is only provable from what the process actually sent.
fn serve_gateway(script: Script) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let n = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_srv = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let n = Arc::clone(&n);
            let bodies = Arc::clone(&bodies_srv);
            let script = Arc::clone(&script);
            std::thread::spawn(move || {
                let (method, body) = read_request(&mut sock);
                // A `GET` is not a model call. It is answered and NOT counted: the script is
                // indexed by model-call number, so letting a probe consume an index would shift
                // every arm's turns and make the graded turn numbers wrong in a way that still
                // produced a plausible-looking transcript.
                if method == "GET" {
                    let list = serde_json::json!({ "data": [{ "id": MODEL }] }).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        list.len(),
                        list
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                // #838: the judge rides this stub's own base URL when no judge URL is named, so its
                // POST arrives here too. Answer it as JSON and do NOT count it — the script is
                // indexed by model-call number, so a judge body would shift every arm's turns.
                //
                // #364: the bare `answer_checks` substring is not enough — the phase-4 `hunch`
                // self-knowledge row carries `"main_route_tool": "answer_checks"` and is inlined
                // into any prompt with a subject word, so a lead turn now contains the literal.
                // The judge is the request that FORCES the tool through `tool_choice`.
                let request_text = String::from_utf8_lossy(&body);
                if common::is_judge_request(request_text.as_ref()) {
                    let r = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(r);
                    let _ = sock.flush();
                    return;
                }
                bodies
                    .lock()
                    .expect("bodies")
                    .push(String::from_utf8_lossy(&body).to_string());
                let i = n.fetch_add(1, Ordering::SeqCst);
                let sse = script(i);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// The byte offset of `needle` in `hay`, or `None`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Read one HTTP request and return its METHOD (uppercased) and its BODY.
///
/// The method is read because a `GET` is not a model call, and counting one would shift every arm's
/// scripted turn numbers. The body is returned alone — not the head — because the marker this file
/// grades rides in the JSON body, and a head coincidence would make that indistinguishable from a
/// real per-call effort.
fn read_request(sock: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_string();
            let method = head
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let need = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return (method, buf[sep + 4..sep + 4 + need].to_vec());
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return (String::new(), Vec::new()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

// --------------------------------------------------------------------------------------------
// Reading the bodies
// --------------------------------------------------------------------------------------------

/// The `output_config.effort` a body actually sent, or `None` when it sent no `output_config` at
/// all. Parsed as JSON, never substring-matched: `"low"` appears in plenty of innocent places (a
/// tool description, a command string), so a substring test would grade its own fixture.
fn sent_effort(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).expect("every body is JSON");
    value
        .get("output_config")?
        .get("effort")?
        .as_str()
        .map(str::to_string)
}

/// Whether the body states a per-round thinking mode at all.
///
/// `budget` must NEVER state one — that is what leaves the session's `JACK_THINKING` in charge, and
/// it is the one field that would make `budget` a second spelling of `adaptive`.
fn states_thinking(body: &str) -> bool {
    let value: serde_json::Value = serde_json::from_str(body).expect("every body is JSON");
    value.get("thinking").is_some()
}

/// Every round's sent effort, in arrival order, for the report line and the assertions.
fn efforts(bodies: &[String]) -> Vec<Option<String>> {
    bodies.iter().map(|body| sent_effort(body)).collect()
}

// --------------------------------------------------------------------------------------------
// The arm runner
// --------------------------------------------------------------------------------------------

/// A per-arm scratch home, removed on the panic path too (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A fresh, TRUSTED scratch home. Unique per arm: tests in a binary run concurrently (#605).
///
/// A fresh directory is untrusted by design (#188), and an untrusted cwd refuses the session before
/// any provider is reached — so the trust is recorded the way a user records it, with the same
/// binary. The turn then must run FROM that directory, because trust is recorded per-directory.
fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "jack-661-budget-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    ScratchHome { path: dir }
}

/// One `stream-json` user frame, as the benchmark adapter writes it on stdin.
fn user_line(text: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] },
    })
    .to_string()
}

/// What one arm produced.
struct Ran {
    stdout: String,
    stderr: String,
    /// Every request BODY the gateway received, in order.
    bodies: Vec<String>,
    /// The wall time of the whole child, so a run that only passed because it never reached the
    /// graded round is visible in the report.
    wall: Duration,
    success: bool,
}

/// Drive ONE held turn with the given policy and scripted gateway.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json
/// --output-format stream-json`. `policy` and `script` are the ONLY variables between the arms;
/// every other variable — prompt, model, flags, and the explicit removal of every neighbouring
/// stage's switch — is identical, so a difference in the bodies is attributable to them.
///
/// One user frame on stdin, then stdin is closed: EOF is a held session's task end, so the run exits
/// 0 on its own. `--messaging-socket-path` points outside the scratch home because the peer socket
/// is per-PID by default and two held arms in one binary would otherwise fight for it (and because
/// the path is capped at `SUN_LEN`, which a per-arm temp dir can overrun — #680 measured that).
fn run_arm(label: &str, policy: Option<&str>, script: Script, session: &str) -> Ran {
    let home = scratch_home(label);
    let (base_url, bodies) = serve_gateway(script);
    let socket = std::env::temp_dir().join(format!("j661-{}-{label}.sock", std::process::id()));

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--permission-mode",
        "bypassPermissions",
        "--session-id",
        session,
        "--max-turns",
        "16",
        "--model",
        MODEL,
        "--messaging-socket-path",
    ])
    .arg(&socket)
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_MODEL", MODEL)
    // A stubbed gateway needs a credential-shaped value but never checks it.
    .env("JACK_API_KEY", "sk-661-budget-witness")
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here; the
    // graph pilot would add its own consults and could spend a turn this arm does not script.
    .env("JACK_VERIFY_GATE", "0")
    .env("JACK_GRAPH", "0")
    // No SAGE node and no remote embedder: a live node would add recall latency, and a remote
    // embedder would put a network timeout inside the run.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_SAGE_ROLE")
    // Neighbouring stages, removed in EVERY arm including the treatment: a stray companion switch
    // would append rounds of its own and could be read as the per-step budget.
    .env_remove("JACK_COMPANION")
    .env_remove("JACK_COMPANION_MEMORY")
    .env_remove("JACK_COMPANION_STEER")
    .env_remove("JACK_COMPANION_INTERRUPT")
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    .env_remove("JACK_REASONING_AGENT")
    // #680's own terminator would end the run for a different reason, before the marker.
    .env_remove("JACK_STALL_TERMINATE")
    .current_dir(&home.path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // The per-round policy under test. Set EXPLICITLY either way, so an operator's own
    // JACK_THINK_POLICY cannot turn a control into a treatment.
    match policy {
        Some(v) => cmd.env("JACK_THINK_POLICY", v),
        None => cmd.env_remove("JACK_THINK_POLICY"),
    };
    // The session mode is the SESSION's, not the policy's: unset, so anything observing a
    // `thinking` field could only have come from the policy's own decision.
    cmd.env_remove("JACK_THINKING");

    let started = Instant::now();
    let mut child = cmd.spawn().expect("spawn jack in held stream-json mode");
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        stdin
            .write_all(format!("{}\n", user_line(PROMPT)).as_bytes())
            .expect("write the user frame");
        stdin.flush().expect("flush the user frame");
    }
    // EOF ends the held session once the in-flight turn finishes, so the run finishes on its own.
    drop(child.stdin.take());

    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the held run ({label}) exceeded {RUN_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let wall = started.elapsed();
    let out = child.wait_with_output().expect("collect jack output");
    let bodies = bodies.lock().expect("bodies").clone();
    Ran {
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        bodies,
        wall,
        success: out.status.success(),
    }
}

/// Print one arm's numbers, so a green arm states what it measured rather than implying it.
fn report(label: &str, ran: &Ran) {
    eprintln!(
        "held arm {label}: requests={} effort_per_round={:?} thinking_stated={:?} wall={:.1}s exit_ok={}",
        ran.bodies.len(),
        efforts(&ran.bodies),
        ran.bodies.iter().map(|b| states_thinking(b)).collect::<Vec<_>>(),
        ran.wall.as_secs_f64(),
        ran.success
    );
}

/// The three scripts, as closures over the call ids they hand out.
fn success_then_answer() -> Script {
    Arc::new(|i: usize| {
        if i == 0 {
            succeeding_tool_round("toolu-661-c0")
        } else {
            text_turn(ANSWER)
        }
    })
}

fn failure_then_answer() -> Script {
    Arc::new(|i: usize| {
        if i == 0 {
            failing_tool_round("toolu-661-f0")
        } else {
            text_turn(ANSWER)
        }
    })
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

/// **Assertion 1: the switch off is the shipped path, byte for byte.**
///
/// With `JACK_THINK_POLICY` unset, every request must be exactly today's: the session's resolved
/// effort (`high`, the `--effort` default) and NO `thinking` field, so nothing per round is stated.
/// A `low` anywhere here means the cap leaked into a deployment that never asked for it — the one
/// failure that would make this change unshippable.
#[test]
fn switch_off_sends_the_shipped_request_on_every_round() {
    let ran = run_arm(
        "off",
        None,
        success_then_answer(),
        "66100001-0000-4000-8000-000000000001",
    );
    report("off", &ran);
    assert!(
        ran.success,
        "the switch-off held run must finish and answer\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 2,
        "the script needs the tool round and the answering call: {}",
        ran.bodies.len()
    );
    let sent = efforts(&ran.bodies);
    assert_eq!(
        sent,
        vec![Some(SHIPPED_SESSION_EFFORT.to_string()); ran.bodies.len()],
        "with the switch unset every round must carry the session's own effort and nothing else, \
         so the request is byte-identical to the shipped path. sent={sent:?}"
    );
    for (i, body) in ran.bodies.iter().enumerate() {
        let value: serde_json::Value = serde_json::from_str(body).expect("body is JSON");
        assert_eq!(
            value.get("output_config"),
            Some(&serde_json::json!({ "effort": SHIPPED_SESSION_EFFORT })),
            "round {i}: `output_config` must be exactly the shipped `{{\"effort\":\"high\"}}` — no \
             per-call cap, no added key. body:\n{body}"
        );
        assert!(
            !states_thinking(body),
            "round {i}: the policy is Off, so no `thinking` field may appear. body:\n{body}"
        );
    }
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}

/// **Assertions 2 and 3: the routine follow-up is capped, the first round is NOT.**
///
/// One successful `Bash` round, then the answer. Request 0 is the opening ask — the task is being
/// read for the first time, so it keeps the full session budget. Request 1 is the continuation
/// after exactly one SUCCESSFUL single-call result: the measured routine round, capped to `low`.
///
/// This is the A/B the mode exists for, read off the request bodies. It is also why `budget` states
/// no `thinking` at all: the round still reasons, it just reasons on a smaller budget, so silencing
/// it (what `adaptive` does) is a different, stronger lever.
#[test]
fn budget_caps_the_round_after_one_successful_tool_result_and_not_the_first() {
    let ran = run_arm(
        "cap",
        Some("budget"),
        success_then_answer(),
        "66100002-0000-4000-8000-000000000002",
    );
    report("cap", &ran);
    assert!(
        ran.success,
        "the budget held run must finish and answer\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 2,
        "the script needs the tool round and the answering call: {}",
        ran.bodies.len()
    );
    let sent = efforts(&ran.bodies);
    // Assertion 3: the first round is full budget.
    assert_eq!(
        sent.first().cloned().flatten().as_deref(),
        Some(SHIPPED_SESSION_EFFORT),
        "the OPENING round must keep the session's full effort: the ask is being read for the \
         first time. sent={sent:?}"
    );
    // Assertion 2: the routine follow-up is capped.
    assert_eq!(
        sent.get(1).cloned().flatten().as_deref(),
        Some(CAPPED_EFFORT),
        "the round after ONE SUCCESSFUL tool result is the routine follow-up this mode caps. \
         sent={sent:?}\nA `high` here means the cap never reached the wire: the policy resolved but \
         the round was not classified, or the wire refused the per-call effort.\nstdout:\n{}",
        ran.stdout
    );
    for (i, body) in ran.bodies.iter().enumerate() {
        assert!(
            !states_thinking(body),
            "round {i}: `budget` must never state a `thinking` mode — the round keeps the \
             session's mode and only its effort changes, which is what separates it from \
             `adaptive`. body:\n{body}"
        );
    }
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}

/// **Assertion 4: a FAILED tool call keeps the full budget.**
///
/// The safety property of the whole design. A continuation after an error has to diagnose it, so
/// the round must NOT be economised: a `Bash` command that exits non-zero (`crates/jack-tools`'
/// `Outcome::error` sets `is_error`) leaves the following request at the session's own effort.
///
/// Asserting the exact session value rather than "not `low`" is deliberate: "not low" would also
/// pass for a round that sent a DIFFERENT wrong effort, or none at all.
#[test]
fn budget_keeps_the_full_budget_after_a_failed_tool_call() {
    let ran = run_arm(
        "fail",
        Some("budget"),
        failure_then_answer(),
        "66100003-0000-4000-8000-000000000003",
    );
    report("fail", &ran);
    assert!(
        ran.success,
        "the budget held run over a failing command must finish and answer\nstdout:\n{}\n\
         stderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 2,
        "the script needs the failing tool round and the answering call: {}",
        ran.bodies.len()
    );
    // The fixture reached the MECHANISM: the failure really rode the continuation. Without this the
    // test would pass on a run whose command silently succeeded, proving nothing about the cap.
    let continuation = &ran.bodies[1];
    let value: serde_json::Value = serde_json::from_str(continuation).expect("body is JSON");
    let error_result = value
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|messages| {
            messages.iter().any(|message| {
                message
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(|blocks| {
                        blocks.iter().any(|block| {
                            block.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                                && block.get("is_error").and_then(|e| e.as_bool()) == Some(true)
                        })
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    assert!(
        error_result,
        "the continuation must carry an `is_error` tool_result for this test to mean anything: a \
         command that silently succeeded would grade the routine case instead. body:\n{continuation}"
    );
    let sent = efforts(&ran.bodies);
    assert_eq!(
        sent.get(1).cloned().flatten().as_deref(),
        Some(SHIPPED_SESSION_EFFORT),
        "a round after a FAILED tool call must keep the session's full budget — the model has to \
         diagnose the failure, not economise. sent={sent:?}\nstdout:\n{}",
        ran.stdout
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}
