//! #680 Lever B end-to-end: `JACK_THINK_POLICY=adaptive` must reach the WIRE on the held driver.
//!
//! The classifier's unit tests live beside it in `jack_core::think_policy`, and the stub-provider
//! loop test in `jack_core::agent` proves the decision reaches `CallOptions`. Neither can catch a
//! WIRING break: the policy is resolved in `turn::run_held`, so a path that never set it would
//! leave every round byte-identical while both of those stayed green.
//!
//! This grades the shipped binary over a scripted gateway: one tool round, then the answer, run
//! with `JACK_THINK_POLICY=adaptive` AND a configured response language — the #615 directive that
//! made the lever inert. The assertion is on the request BODIES, never a log line.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

/// The model name the scripted gateway routes on. Any name works — the gateway scripts every turn.
const MODEL: &str = "stub-680-lever-b";

/// The operator's ask, delivered as the one `stream-json` user frame on stdin. A real user turn is
/// load-bearing — `action_evidence` starts from `dynmem::live_ask_index`, so with no ask the steer
/// could fire for a reason unrelated to a stalled run.
const PROMPT: &str = "read the file and tell me what changed";

/// The final answer. Present in every arm, so "the turn ran to its end" is assertable independently
/// of any marker — a steer that suppressed the deliverable would fail every arm here, not pass one.
const ANSWER: &str = "ANSWER-680-LEVER-B: done, one round of tool work and this answer.";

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
                // ONE tool round, then the answer: the continuation after a single successful
                // result is the only shape Lever B turns off.
                let sse = if i == 0 {
                    repeat_call("toolu-680-lb-c0")
                } else {
                    text_turn(ANSWER)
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
// The arm runner
// --------------------------------------------------------------------------------------------

// The per-arm scratch home is `common::ScratchDir`: it removes the dir on drop, panic path included
// (#644), and `JACK_KEEP_SCRATCH=1` keeps it for inspection (#900).

/// A fresh, TRUSTED scratch home. Unique per arm: tests in a binary run concurrently (#605).
///
/// A fresh directory is untrusted by design (#188), and an untrusted cwd refuses the session before
/// any provider is reached — so the trust is recorded the way a user records it, with the same
/// binary. The turn then must run FROM that directory, because trust is recorded per-directory.
fn scratch_home(label: &str) -> common::ScratchDir {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = common::ScratchDir::new(std::env::temp_dir().join(format!(
        "jack-680-lb-{label}-{}-{seq}-{nanos}",
        std::process::id()
    )));
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", dir.path())
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    dir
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
    /// Whether each request carried the off-switch, in arrival order.
    ///
    /// The held path runs the DEFAULT adapter (the Messages wire), where `disabled` is spelled
    /// `"thinking":{"type":"disabled"}`. The `openai-compat` wire spells the same decision
    /// `chat_template_kwargs.enable_thinking=false`; the mode-level test in `jack_core::agent`
    /// asserts that spelling on `CallOptions`.
    fn off_switches(&self) -> Vec<bool> {
        self.bodies
            .iter()
            .map(|body| body.contains("\"type\":\"disabled\""))
            .collect()
    }
}

/// Drive ONE held turn with the given switch and ceiling.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json
/// --output-format stream-json`. `think` and `language` are the ONLY variables between the arms;
/// every other variable — script, prompt, model, flags, and the explicit removal of every
/// neighbouring stage's switch — is identical, so a difference in the marker is attributable to them.
///
/// One user frame on stdin, then stdin is closed: EOF is a held session's task end, so the run exits
/// 0 on its own. `--messaging-socket-path` points into the arm's own scratch home because the peer
/// socket is per-PID by default and two held arms in one binary would otherwise fight for it.
fn run_arm(label: &str, think: Option<&str>, language: Option<&str>, session: &str) -> Ran {
    let home = scratch_home(label);
    // #615 fires off the PROJECT layer's `language` key. Writing it here is what puts the
    // `<response-language>` directive on the continuation — the very block that made the lever
    // inert, so without it this test would grade a shape that does not occur in the field.
    if let Some(lang) = language {
        let dir = home.path().join(".jack");
        std::fs::create_dir_all(&dir).expect("project settings dir");
        std::fs::write(
            dir.join("settings.json"),
            format!(
                "{{\"language\":{}}}",
                serde_json::to_string(lang).expect("language JSON")
            ),
        )
        .expect("write the language setting");
    }
    let (base_url, bodies) = serve_gateway();
    // NOT inside the scratch home. A unix socket path is capped at `SUN_LEN` (108 bytes), and the
    // per-arm home is `$TMPDIR/jack-680-lb-<label>-<pid>-<seq>-<nanos>` — already near the cap, so
    // the longest label overran it and the child died before its first request with
    // `peer inbox: path must be shorter than SUN_LEN` (measured on an arm64 CI host: `positive` fit by
    // two bytes, `switch-off` did not). That is a test-harness failure, not a product one, and it
    // read as a behavioural difference between arms. Built straight from `$TMPDIR` instead.
    let socket = std::env::temp_dir().join(format!("j680lb-{}-{label}.sock", std::process::id()));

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
    .env("JACK_API_KEY", "sk-680-lever-b-witness")
    .env("JACK_CONFIG_DIR", home.path())
    .env("HOME", home.path())
    // The scripted provider has no judge, so the shipped gate default would fail closed here; the
    // graph pilot would add its own consults and could spend a turn this arm does not script.
    .env("JACK_VERIFY_GATE", "0")
    .env("JACK_GRAPH", "0")
    // No SAGE node and no remote embedder: a live node would add recall latency to the very clock
    // this arm measures, and a remote embedder would put a network timeout inside the run.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_SAGE_ROLE")
    // Neighbouring stages, removed in EVERY arm including the treatment: a stray companion switch
    // would append rows of its own and could be read as the fold this file grades.
    .env_remove("JACK_COMPANION")
    .env_remove("JACK_COMPANION_MEMORY")
    .env_remove("JACK_COMPANION_STEER")
    .env_remove("JACK_COMPANION_INTERRUPT")
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    .env_remove("JACK_REASONING_AGENT")
    // #680's own terminator would end the run for a different reason, before the marker.
    .env_remove("JACK_STALL_TERMINATE")
    .current_dir(home.path())
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // The per-round policy under test. Set EXPLICITLY either way, so an operator's own
    // JACK_THINK_POLICY cannot turn a control into a treatment.
    match think {
        Some(v) => cmd.env("JACK_THINK_POLICY", v),
        None => cmd.env_remove("JACK_THINK_POLICY"),
    };
    // The session mode is the SESSION's, not the policy's: unset, so a per-round `disabled` can
    // only come from Lever B's own decision.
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
        "held arm {label}: requests={} off_switch={:?} wall={:.1}s exit_ok={}",
        ran.bodies.len(),
        ran.off_switches(),
        ran.wall.as_secs_f64(),
        ran.success
    );
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

/// **Lever B, end to end on the driver the bench uses.** One tool round, then the answer, run with
/// `JACK_THINK_POLICY=adaptive` and a configured response language.
///
/// The assertion is the A/B the lever exists for, read off the request BODIES:
/// the FIRST round keeps thinking ON, and the continuation after ONE successful tool result — the
/// request that carries the #615 `<response-language>` directive on its tail — states `disabled`.
///
/// This is the arm that is RED before the fix. With the directive opaque to the classifier the
/// continuation carried two blocks, answered `true`, and `adaptive` disabled ZERO rounds in six
/// requests on an arm64 CI host at `0ed5cb571` — the lever was inert in every language-configured
/// session, which is the ordinary case.
#[test]
fn adaptive_turns_thinking_off_on_the_continuation_through_the_shipped_binary() {
    let ran = run_arm(
        "lever-b",
        Some("adaptive"),
        Some("English"),
        "68000001-0000-4000-8000-000000000001",
    );
    report("lever-b", &ran);
    assert!(
        ran.success,
        "the adaptive held run must finish and answer\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 2,
        "the script needs the tool round and the answering call: {}",
        ran.bodies.len()
    );
    // The fixture reached the MECHANISM: the directive really rode the continuation. Without this
    // the test would pass on a shape the field never produces (#615 not firing at all).
    assert!(
        ran.bodies[1].contains("<response-language>"),
        "the #615 directive must ride the continuation for this test to mean anything: {}",
        ran.bodies[1]
    );
    let flags = ran.off_switches();
    assert_eq!(
        flags.first().copied(),
        Some(false),
        "the OPENING round must keep thinking on: the user's ask is a round to think about. \
         flags={flags:?}"
    );
    assert_eq!(
        flags.get(1).copied(),
        Some(true),
        "the continuation after one successful tool result must state `disabled` EVEN with the \
         #615 directive on its tail — the directive is the harness's frame, not something to \
         weigh. flags={flags:?}\nA `false` here is the #680 Lever B defect: adaptive is inert in \
         every session that states a response language.\nstdout:\n{}",
        ran.stdout
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}
