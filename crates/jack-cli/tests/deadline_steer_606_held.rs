//! #606 §4.2 (Mechanism B) on the **HELD** driver — the path the benchmark actually drives.
//!
//! `deadline_steer_606.rs` proves the mechanism through `-p`. That is not the path that matters for
//! the whole-install A/B: `bench/tbench2-adapter/jack_agent.py` builds
//! `jack --print … --input-format stream-json --output-format stream-json`, which `main.rs:2034`
//! routes to `turn::run_held`. So a `-p`-only witness can be green while every in-container
//! `--timeout` is inert — and that is exactly what shipped: `run_held` passed `None` where `-p`
//! passed `timeout.map(Duration::from_secs)`, so `AgentConfig::run_budget` was `None` on the held
//! path, `budget_pressure` was false by construction, and no run could ever steer. Measured on
//! an arm64 CI host: `JACK_STAGNATION=1 --timeout 30` over four identical `sleep 10` rounds and six
//! answered requests produced no steer at all.
//!
//! ## The three arms
//!
//!  * **Treatment** (`JACK_STAGNATION=1`, `--timeout 20`, held): the model repeats one `Bash` twice
//!    while the clock crosses 2/3 of the ceiling, so the third request carries `[deliver] …`.
//!  * **Switch off** (`--timeout 20`, no `JACK_STAGNATION`, held): same script and ceiling with only
//!    the switch differing — not one request carries the marker.
//!  * **Undeclared ceiling** (`JACK_STAGNATION=1`, no `--timeout`, held): the switch is armed but
//!    nothing declared the ceiling, so the fraction is undefined and the marker stays absent.
//!
//! The aid that makes this the RED arm on pre-fix code is the treatment alone: with `run_budget`
//! hard-wired to `None`, arm one reads exactly like arm three.
//!
//! ## Why the clock is spent on the GATEWAY
//!
//! A held session does not arm the stop monitor, so the ceiling only reaches the loop as the
//! declared budget — no run is killed at it. The two calls before the fire point are still SLOW
//! (`SLOW_TURN`) so the elapsed time the gate measures is real model-call time, the way it is in a
//! benchmark, and each arm finishes well inside [`RUN_DEADLINE`].
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the held driver, the turn loop, the tool executor (a real `echo`), the
//! `PlanGate`, and the budget `run_held` now forwards. Stub: the model gateway (a scripted SSE
//! server on loopback). No egress, no model, no SAGE, no embedder.
//!
//! `live-transport` is required — the held branch of `main.rs` is itself behind it — so this file
//! compiles out of the default build, like every other wire witness in this directory.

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
const MODEL: &str = "stub-606-held";

/// The steer's opening, as `DELIVER_STEER_PREFIX` writes it.
///
/// Spelled out here rather than imported: this file grades the bytes on the wire, so sharing the
/// constant with the producer would let a rename pass on both sides at once.
const DELIVER_MARK: &str = "[deliver] ";

/// The operator's ask, delivered as the one `stream-json` user frame on stdin. A real user turn is
/// load-bearing — `action_evidence` starts from `dynmem::live_ask_index`, so with no ask the steer
/// could fire for a reason unrelated to a stalled run.
const PROMPT: &str = "produce the offsets report and record each step you take on the way";

/// The final answer. Present in every arm, so "the turn ran to its end" is assertable independently
/// of any marker — a steer that suppressed the deliverable would fail every arm here, not pass one.
const ANSWER: &str =
    "ANSWER-606-HELD: the offsets report is written; the remaining steps are listed.";

/// The declared ceiling, in seconds (`--timeout`). The fire point is 2/3 of this: 13.3 s.
const TIME_LIMIT_SECS: u32 = 20;

/// How long the stub holds each of the two calls before the fire point.
///
/// With `T` = [`TIME_LIMIT_SECS`] (20 s) and `S` = this (8 s): the steer is evaluated at the TOP of
/// each turn, so turn 1's check sees 8 s (40 %, under 2/3, must be clean) and turn 2's sees 16 s
/// (80 %, past 2/3, must fire). The run then ends on the fast answering call at ~16 s.
const SLOW_TURN: Duration = Duration::from_millis(8_000);

/// How long any single held run may take before the test fails loudly. Deliberately far above the
/// ceiling so a wedged run is reported as a hang rather than read as a missing marker.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

/// The `Bash` call both rounds issue, byte for byte. Identical arguments are what make the second
/// round a repetition instead of a new observation; `echo` is neither a read tool nor a shell read,
/// so it counts as an action on the ruler.
fn repeat_call(call_id: &str) -> String {
    tool_use_turn(
        call_id,
        "Bash",
        &serde_json::json!({
            "command": "echo ok",
            "description": "record the rig state",
        }),
    )
}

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
/// so a script that reused one id would overwrite its own attribution and the second round would
/// stop being a repeat of the first — the quantity this test is built on.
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

/// Serve the scripted run on loopback: index 0 and 1 are the SAME slow `Bash` round (the elapsed
/// model time that crosses the fire point), index 2 and everything after it is the final answer.
///
/// Returns the base URL and every request BODY, in arrival order — the bodies are the whole point of
/// the wire seam, since the fold is only provable from what the process actually sent.
fn serve_gateway() -> (String, Arc<Mutex<Vec<String>>>) {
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
            std::thread::spawn(move || {
                let (method, path, body) = read_request(&mut sock);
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
                // #838: the judge borrows this arm's own base URL. Answered and NOT counted, for
                // the same reason a `GET` is — a judge call that took an index would fire every
                // arm one turn early and the graded turn indexes would all be off by one.
                if common::is_judge_request(format!("{path}\n{}", String::from_utf8_lossy(&body))) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                bodies
                    .lock()
                    .expect("bodies")
                    .push(String::from_utf8_lossy(&body).to_string());
                let i = n.fetch_add(1, Ordering::SeqCst);
                let sse = match i {
                    // The two rounds BEFORE the fire point, held long enough for the gate's clock
                    // to pass 2/3 of the declared ceiling.
                    0 => {
                        std::thread::sleep(SLOW_TURN);
                        repeat_call("toolu-606-held-c0")
                    }
                    1 => {
                        std::thread::sleep(SLOW_TURN);
                        repeat_call("toolu-606-held-c1")
                    }
                    _ => text_turn(ANSWER),
                };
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
/// grades rides in the JSON message list, and a head coincidence would make that indistinguishable
/// from the fold.
fn read_request(sock: &mut std::net::TcpStream) -> (String, String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_string();
            let mut line = head.split_whitespace();
            let method = line.next().unwrap_or_default().to_ascii_uppercase();
            let path = line.next().unwrap_or_default().to_string();
            let need = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return (method, path, buf[sep + 4..sep + 4 + need].to_vec());
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return (String::new(), String::new(), Vec::new()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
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
        "jack-606-held-{label}-{}-{seq}-{nanos}",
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
    /// fire point is visible in the report.
    wall: Duration,
    success: bool,
}

impl Ran {
    /// The indexes of the requests that carried the deliver steer.
    fn steered(&self) -> Vec<usize> {
        self.bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.contains(DELIVER_MARK))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Drive ONE held turn with the given switch and ceiling.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json
/// --output-format stream-json`. `stagnation` and `timeout` are the ONLY variables between the arms;
/// every other variable — script, prompt, model, flags, and the explicit removal of every
/// neighbouring stage's switch — is identical, so a difference in the marker is attributable to them.
///
/// One user frame on stdin, then stdin is closed: EOF is a held session's task end, so the run exits
/// 0 on its own. `--messaging-socket-path` points into the arm's own scratch home because the peer
/// socket is per-PID by default and two held arms in one binary would otherwise fight for it.
fn run_arm(label: &str, stagnation: Option<&str>, timeout: Option<u32>, session: &str) -> Ran {
    let home = scratch_home(label);
    let (base_url, bodies) = serve_gateway();
    // NOT inside the scratch home. A unix socket path is capped at `SUN_LEN` (108 bytes), and the
    // per-arm home is `$TMPDIR/jack-606-held-<label>-<pid>-<seq>-<nanos>` — already near the cap, so
    // the longest label overran it and the child died before its first request with
    // `peer inbox: path must be shorter than SUN_LEN` (measured on an arm64 CI host: `positive` fit by
    // two bytes, `switch-off` did not). That is a test-harness failure, not a product one, and it
    // read as a behavioural difference between arms. Built straight from `$TMPDIR` instead.
    let socket = std::env::temp_dir().join(format!("j606h-{}-{label}.sock", std::process::id()));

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
    .env("JACK_API_KEY", "sk-606-held-witness")
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here; the
    // graph pilot would add its own consults and could spend a turn this arm does not script.
    .env("JACK_VERIFY_GATE", "0")
    .env("JACK_GRAPH", "0")
    // No SAGE node and no remote embedder: a live node would add recall latency to the very clock
    // this arm measures, and a remote embedder would put a network timeout inside the run.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_SAGE_ROLE")
    // Neighbouring stages, off in EVERY arm including the treatment: a stray companion switch would
    // append rows of its own and could be read as the fold this file grades. Set to `0` rather than
    // removed — since #76 every one of them is promoted, so absent would mean ON.
    .env("JACK_COMPANION", "0")
    .env("JACK_COMPANION_MEMORY", "0")
    .env("JACK_COMPANION_STEER", "0")
    .env("JACK_COMPANION_INTERRUPT", "0")
    .env("JACK_MEMORY_PREFETCH", "0")
    .env("JACK_MEMORY_HOTSET", "0")
    .env_remove("JACK_REASONING_AGENT")
    // #680's own terminator would end the run for a different reason, before the marker.
    .env_remove("JACK_STALL_TERMINATE")
    // #76: the poll nudge is promoted, and its note is LATCHED (once per run) — so the first
    // `Bash` round's result carries it and the identical second round does not. That makes the
    // repeat score as NEW evidence (`evidence_rose`), and Mechanism B stands down on exactly the
    // stalled shape this file exists to prove. Disarmed so both rounds' results are the same bytes.
    .env("JACK_POLL_NUDGE", "0")
    // #817 is the bigger half of the same problem: its repeat cache ANSWERS the second identical
    // read and appends `(unchanged, cached from round 1; …)`, so the result text is 168 bytes
    // instead of 2 and `action_evidence` reads a fresh observation. Promotion made a repeated
    // action look different from itself, which is the one thing a stagnation test depends on.
    .env("JACK_REPEAT_SHRINK", "0")
    // #816 HOLDS a repeated unchanged poll inside the call — it sleeps on a backoff and blocks
    // until the output differs or the cap expires. That is a third way the repeat stops being a
    // plain round: the second round never returns on schedule, so the run burns its ceiling inside
    // one tool call (`stop_reason: interrupted`, 20.1 s, two requests) and the steer never gets a
    // request to ride. Disarmed so a repeat round is a round again.
    .env("JACK_POLL_BACKOFF", "0")
    // #680's repeat nudge is the fourth and last appender — it rewrites the repeated call's result
    // to `identical to call 1 with nothing changed since; …`. It lives on the agent loop
    // (`agent.rs` `RepeatNudgeSettings::from_env`), not on the tool, and is default-ON. With the
    // other three off this was the only thing left making an identical repeat look different.
    .env("JACK_REPEAT_NUDGE", "0")
    .current_dir(&home.path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Set EXPLICITLY either way — `env_remove` on the controls — so an operator's own
    // `JACK_STAGNATION` cannot silently turn a control into a treatment.
    match stagnation {
        Some(v) => cmd.env("JACK_STAGNATION", v),
        None => cmd.env_remove("JACK_STAGNATION"),
    };
    if let Some(secs) = timeout {
        cmd.args(["--timeout", &secs.to_string()]);
    }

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
        "held arm {label}: requests={} steered={:?} wall={:.1}s exit_ok={}",
        ran.bodies.len(),
        ran.steered(),
        ran.wall.as_secs_f64(),
        ran.success
    );
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

/// **The positive, on the driver the bench uses.** Switch armed and a ceiling declared: past 2/3 of
/// the ceiling with a repeating round and no new evidence, the shipped binary folds the
/// forced-deliverable steer into the very next request — once, and only after the fire point.
///
/// This is the arm that is RED before the fix: `run_held` hard-wired the declared budget to `None`,
/// so this frame read exactly like [`held_driver_without_a_declared_ceiling_sends_no_deliver_steer`]
/// — three requests, no marker.
///
/// "Once, and only after" is the graded half. A seam that fired on the opening request would BE the
/// request (`turn_request_text` reads the last user message), and a seam that fired on every turn
/// would be a command the model learns to ignore; both are checked by the indexes, not by presence.
#[test]
fn held_driver_fires_the_deliver_steer_through_the_shipped_binary() {
    let ran = run_arm(
        "positive",
        Some("1"),
        Some(TIME_LIMIT_SECS),
        "60600001-0000-4000-8000-000000000001",
    );
    report("positive", &ran);
    assert!(
        ran.success,
        "the steered held run must still finish and answer\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 3,
        "the script needs at least the two tool rounds and the answering call: {:?}",
        ran.bodies.len()
    );
    // Turn 0 is refused by design (`turns == 0`): a steer there would become the request itself.
    assert!(
        !ran.bodies[0].contains(DELIVER_MARK),
        "the FIRST request must never carry the steer: {}",
        ran.bodies[0]
    );
    // Turn 1 is before the fire point: 8 s of a 20 s ceiling is 40 %, well under 2/3.
    assert!(
        !ran.bodies[1].contains(DELIVER_MARK),
        "a request before 2/3 of the declared ceiling must not be steered: {}",
        ran.bodies[1]
    );
    assert_eq!(
        ran.steered(),
        vec![2],
        "exactly one steer, on the request past the fire point: {:.1}s of a {TIME_LIMIT_SECS}s \
         ceiling, {} requests. An empty list here means `run_held` did not forward `--timeout` \
         into the loop's declared budget — the #606 held-path defect.\nstdout:\n{}",
        ran.wall.as_secs_f64(),
        ran.bodies.len(),
        ran.stdout
    );
    // And the deliverable still landed: the steer is an instruction, never a swallow.
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}

/// **The control the switch exists for.** Byte-identical to the positive — same script, same
/// `--timeout 20`, same seeds, same slow calls — with only `JACK_STAGNATION` removed. Not one
/// request may carry the marker.
///
/// This is the arm a build that resolved the switch nowhere (or read it as always-on) would fail,
/// and it is what makes the whole-install A/B — one binary, one environment variable — a real
/// experiment rather than a claim.
#[test]
fn held_driver_with_the_switch_off_sends_no_deliver_steer() {
    let ran = run_arm(
        "switch-off",
        // #76: the switch is on by default, so the control arm spells the opt-out.
        Some("0"),
        Some(TIME_LIMIT_SECS),
        "60600002-0000-4000-8000-000000000002",
    );
    report("switch-off", &ran);
    assert!(
        ran.success,
        "the control run must finish exactly as the positive did\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 3,
        "the control must reach the same requests as the positive, or it proves nothing: {}",
        ran.bodies.len()
    );
    assert_eq!(
        ran.steered(),
        Vec::<usize>::new(),
        "a held run with JACK_STAGNATION unset was steered anyway: {} requests, {:.1}s",
        ran.bodies.len(),
        ran.wall.as_secs_f64()
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "the control still answers\nstdout:\n{}",
        ran.stdout
    );
}

/// **Mechanism B's own "unset is OFF", on the held path.** The switch armed, no `--timeout`: nothing
/// declared the run's ceiling, so the fraction of a budget is undefined and no signal exists.
///
/// Paired with the positive this separates the two independent conditions — the switch, and the
/// declared budget. Only the budget differs here, so a seam that fired on the switch alone (or a
/// held path that invented a ceiling it was never given) would be caught.
#[test]
fn held_driver_without_a_declared_ceiling_sends_no_deliver_steer() {
    let ran = run_arm(
        "no-budget",
        Some("1"),
        None,
        "60600003-0000-4000-8000-000000000003",
    );
    report("no-budget", &ran);
    assert!(
        ran.success,
        "the undeclared-ceiling run must finish\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        !ran.bodies.is_empty(),
        "the run must reach the provider, or the absent marker means nothing"
    );
    assert_eq!(
        ran.steered(),
        Vec::<usize>::new(),
        "a held run with no declared ceiling was steered: {} requests, {:.1}s",
        ran.bodies.len(),
        ran.wall.as_secs_f64()
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "the unarmed run still answers\nstdout:\n{}",
        ran.stdout
    );
}
