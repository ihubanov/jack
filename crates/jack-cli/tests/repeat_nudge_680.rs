//! #680 W1 at the **process boundary**: the repeat nudge, through the shipped binary.
//!
//! The architect's round analysis measured the shape this grades in **37 passed trials**: 26 rounds,
//! 563 s of wall clock spent re-issuing a byte-identical command whose earlier run had already
//! answered (`python3 -c 'load_dataset(...)'` four times in `count-dataset-tokens`). **46 of 50** of
//! those repeats SUCCEEDED, which is precisely why the existing stuck detector never saw them: it is
//! errors-based, and nothing here fails.
//!
//! ## The three arms
//!
//!  * **ON, repeat without an edit**: two identical `Bash` rounds. The second result carries the
//!    note, citing the first call and quoting what it answered.
//!  * **ON, repeat after an edit**: identical `Bash` rounds with a `Write` between them. The world
//!    moved, so the second result carries **no** note.
//!  * **OFF**: the first arm's script with only the switch differing — no note anywhere.
//!
//! The second arm is the one that stops the nudge from being a blanket "you already ran this": the
//! module's whole licence is that it stays silent when something actually changed.
//!
//! ## The read-out is the wire
//!
//! The note is attached to the tool result the model receives, so it is observable exactly where it
//! matters: in the request body that carries that result. Reading the debug sink instead would prove
//! a log line, not that the model was told. Every arm also asserts the script ran to its end
//! ([`ANSWER`]), so "no note" cannot be confused with "the run died before the repeat".
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the held driver, the turn loop, the tool executor (a real `echo` and a
//! real `Write`), and the note's own attachment. Stub: the model gateway (a scripted SSE server on
//! loopback). No egress, no model, no SAGE, no embedder.
//!
//! `live-transport` is required — the held branch of `main.rs` is behind it — so this file compiles
//! out of the default build, like every other wire witness in this directory.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

/// The model name the scripted gateway routes on. Any name works — the gateway scripts every turn.
const MODEL: &str = "stub-680-w1";

/// The note's opening, as [`crate::repeat_nudge`]'s `note` writes it.
///
/// Spelled out here rather than imported: this file grades the bytes on the wire, so sharing the
/// constant with the producer would let a rename pass on both sides at once.
const NOTE_MARK: &str = "identical to call ";

/// The operator's ask, as one `stream-json` user frame on stdin.
const PROMPT: &str = "measure the dataset and record each step you take on the way";

/// The final answer, present in every arm so "the run reached its end" is assertable independently
/// of any note.
const ANSWER: &str = "ANSWER-680-W1: the dataset measurement is recorded.";

/// The `Bash` call every repeat arm issues, byte for byte. Identical arguments are what make the
/// second round a repetition instead of a new observation.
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

/// The state-changing call that sits between the two repeats in the "after an edit" arm.
fn write_call(call_id: &str, path: &str) -> String {
    tool_use_turn(
        call_id,
        "Write",
        &serde_json::json!({
            "file_path": path,
            "content": "OFFSET=12\n",
        }),
    )
}

/// How long any single held run may take before the test fails loudly.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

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
/// `call_id` is a parameter, not a constant: the transcript attributes a result to its call by id, so
/// a script that reused one id would overwrite its own attribution and the second round would stop
/// being a repeat of the first — the quantity this file is built on.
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

/// The turns a scripted arm can be given, in order.
enum Turn {
    /// Re-issue the same `Bash` call.
    Repeat(&'static str),
    /// Write a file, which is a real state change.
    Write(&'static str),
    /// Finish the run with the answer.
    Answer,
}

/// Serve the scripted run on loopback, returning the base URL and every request BODY in arrival
/// order. The bodies are the whole point: the note is only real if the model was sent it.
fn serve_gateway(script: Vec<Turn>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let n = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_srv = Arc::clone(&bodies);
    let script = Arc::new(script);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let n = Arc::clone(&n);
            let bodies = Arc::clone(&bodies_srv);
            let script = Arc::clone(&script);
            std::thread::spawn(move || {
                let (method, path, body) = read_request(&mut sock);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. The script is indexed by model-call number, so an unrouted
                // judge consumes a turn and the run never reaches the repeat that must carry the
                // note. Answer it as JSON and take no index.
                if common::is_judge_request(format!("{path}\n{}", String::from_utf8_lossy(&body))) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                // A `GET` is not a model call. Answered and NOT counted: the script is indexed by
                // model-call number, so letting a probe consume an index would shift the turns.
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
                bodies
                    .lock()
                    .expect("bodies")
                    .push(String::from_utf8_lossy(&body).to_string());
                let i = n.fetch_add(1, Ordering::SeqCst);
                let sse = match script.get(i) {
                    Some(Turn::Repeat(id)) => repeat_call(id),
                    Some(Turn::Write(id)) => write_call(id, "rig-offsets.txt"),
                    Some(Turn::Answer) | None => text_turn(ANSWER),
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

/// Read one HTTP request and return its METHOD (uppercased), its PATH, and its BODY.
fn read_request(sock: &mut std::net::TcpStream) -> (String, String, Vec<u8>) {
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
            let path = head
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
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
        "jack-680-w1-{label}-{}-{seq}-{nanos}",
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
    success: bool,
}

impl Ran {
    /// The indexes of the requests that carried the note.
    fn noted(&self) -> Vec<usize> {
        self.bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.contains(NOTE_MARK))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Drive ONE held turn with the given script and switch.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json --output-format
/// stream-json`. `nudge` is the ONLY variable between the arms; every other variable — script,
/// prompt, model and the explicit removal of every neighbouring stage's switch — is identical, so a
/// difference in the note is attributable to it.
fn run_arm(label: &str, script: Vec<Turn>, nudge: Option<&str>, session: &str) -> Ran {
    let home = scratch_home(label);
    let (base_url, bodies) = serve_gateway(script);
    // NOT inside the scratch home: a unix socket path is capped at `SUN_LEN` (108 bytes), and the
    // per-arm home is already near the cap.
    let socket = std::env::temp_dir().join(format!("j680w1-{}-{label}.sock", std::process::id()));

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
    .env("JACK_API_KEY", "sk-680-w1-witness")
    .env("JACK_CONFIG_DIR", home.path())
    .env("HOME", home.path())
    // The scripted provider has no judge, so the shipped gate default would fail closed here; the
    // graph pilot would add its own consults and could spend a turn this arm does not script.
    .env("JACK_VERIFY_GATE", "0")
    .env("JACK_GRAPH", "0")
    // No SAGE node and no remote embedder: a live node would add recall latency to the run and a
    // remote embedder would put a network timeout inside it.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_SAGE_ROLE")
    // Neighbouring stages, removed in EVERY arm including the treatment: a stray switch could
    // append rows of its own and be read as the note this file grades.
    .env_remove("JACK_COMPANION")
    .env_remove("JACK_COMPANION_MEMORY")
    .env_remove("JACK_COMPANION_STEER")
    .env_remove("JACK_COMPANION_INTERRUPT")
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    .env_remove("JACK_REASONING_AGENT")
    .env_remove("JACK_STAGNATION")
    .env_remove("JACK_STALL_TERMINATE")
    .current_dir(home.path())
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Set EXPLICITLY either way — `env_remove` on the control — so an operator's own
    // `JACK_REPEAT_NUDGE` cannot silently turn a control into a treatment.
    match nudge {
        Some(v) => cmd.env("JACK_REPEAT_NUDGE", v),
        None => cmd.env_remove("JACK_REPEAT_NUDGE"),
    };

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
    let out = child.wait_with_output().expect("collect jack output");
    let bodies = bodies.lock().expect("bodies").clone();
    let ran = Ran {
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        bodies,
        success: out.status.success(),
    };
    eprintln!(
        "arm {label}: requests={} noted={:?} wall={:.1}s exit_ok={}",
        ran.bodies.len(),
        ran.noted(),
        started.elapsed().as_secs_f64(),
        ran.success
    );
    ran
}

/// The note's text as it landed on the wire, for a precise assertion.
fn note_on_wire(ran: &Ran) -> Option<String> {
    ran.bodies.iter().find_map(|body| {
        let at = body.find(NOTE_MARK)?;
        let tail = &body[at..];
        // The note ends at the sentence this module always closes with.
        let end = tail.find("Reuse it unless something external changed.")?;
        Some(tail[..end + "Reuse it unless something external changed.".len()].to_string())
    })
}

/// Every arm ends on the answer, so "no note" can never be read as "the run died early".
fn assert_finished(label: &str, ran: &Ran) {
    assert!(
        ran.success,
        "{label}: the run must exit 0\nstderr:\n{}",
        ran.stderr
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "{label}: the run must reach its final answer\nstdout:\n{}",
        ran.stdout
    );
}

// --------------------------------------------------------------------------------------------
// The witnesses
// --------------------------------------------------------------------------------------------

/// **The positive.** Armed, the same `Bash` twice with nothing changed between: the second result
/// carries the note, citing the first call and quoting what it answered.
///
/// This arm is RED before the implementation: no note exists at all, so `noted()` is empty.
#[test]
fn on_a_repeat_without_an_edit_gets_the_note() {
    let ran = run_arm(
        "repeat",
        vec![
            Turn::Repeat("toolu-680w1-c0"),
            Turn::Repeat("toolu-680w1-c1"),
            Turn::Answer,
        ],
        Some("1"),
        "68000000-0000-4000-8000-000000000001",
    );
    assert_finished("repeat", &ran);
    assert_eq!(
        ran.noted().len(),
        1,
        "exactly one request must carry the note, got {:?}\nbodies:\n{}",
        ran.noted(),
        ran.bodies.join("\n---\n")
    );
    let note = note_on_wire(&ran).expect("the note must be on the wire");
    assert!(
        note.starts_with("identical to call 1 with nothing changed since"),
        "the note must cite the first call, got: {note}"
    );
    assert!(
        note.contains("its result was ok"),
        "the note must quote the earlier result, got: {note}"
    );
}

/// **The negative that makes the rule narrow.** A real state change between the two runs means the
/// world moved, so the second result carries no note.
///
/// This is the arm that stops the nudge from being a blanket "you already ran this".
#[test]
fn on_a_repeat_after_an_edit_gets_no_note() {
    let ran = run_arm(
        "after-edit",
        vec![
            Turn::Repeat("toolu-680w1-e0"),
            Turn::Write("toolu-680w1-ew"),
            Turn::Repeat("toolu-680w1-e1"),
            Turn::Answer,
        ],
        Some("1"),
        "68000000-0000-4000-8000-000000000002",
    );
    assert_finished("after-edit", &ran);
    assert_eq!(
        ran.noted(),
        Vec::<usize>::new(),
        "an edit between the runs must suppress the note, got {:?}",
        ran.noted()
    );
}

/// **The switch.** The positive's exact script, with only the switch differing: no note anywhere.
#[test]
fn off_gets_no_note() {
    let ran = run_arm(
        "off",
        vec![
            Turn::Repeat("toolu-680w1-o0"),
            Turn::Repeat("toolu-680w1-o1"),
            Turn::Answer,
        ],
        // #76: the switch is on by default, so the off arm spells the opt-out.
        Some("0"),
        "68000000-0000-4000-8000-000000000003",
    );
    assert_finished("off", &ran);
    assert_eq!(
        ran.noted(),
        Vec::<usize>::new(),
        "the switch off must produce no note, got {:?}",
        ran.noted()
    );
}
