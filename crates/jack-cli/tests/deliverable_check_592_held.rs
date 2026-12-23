//! #592 on the **HELD** driver — the path the benchmark actually drives.
//!
//! `deliverable_check_592.rs` proves the mechanism through `-p`, and that was not enough. The whole
//! install A/B reaches jack as
//! `jack --print … --input-format stream-json --output-format stream-json`, which `main.rs` routes to
//! `turn::run_held`, and `run_held` never called `seed_deliverable_check`. So the check was correct
//! in a driver no trial runs and **absent from the driver every trial runs**: the activation gate
//! read `0` check lines in BOTH arms — ON and OFF identical — which is the "the switch never
//! reached the process" reading. It was true of this driver alone, and this file pins it.
//!
//! **#822 removed the switch, not the arming.** Seven days of real operator and lane logs held zero
//! firings for `JACK_DELIVERABLE_CHECK`, so the check is now unconditionally the behaviour of every
//! headless run and the stop gate's axis (E) arm refuses the ending on the disk fact. These arms
//! therefore set no switch at all: the shipped state IS the armed state, and what is pinned is the
//! driver seam (an arm only in `run_turn` is unreachable from the bench) and the per-turn placement.
//!
//! ## The three arms
//!
//! * **positive** (a task naming a file the stub never writes, held): the turn-end is refused with
//!   that path, once per unit of refusal budget, and the run ends unverified.
//! * **all met** (the same task with the file pre-written, held): nothing blocks and the session is
//!   the one-request path. This is the control the positive needs — without it the positive would
//!   also pass for a check that blocked unconditionally.
//! * **two prompts** (held): a session answering a SECOND task. The second turn must be judged
//!   against ITS OWN statement, not the session's first one — so the last refusal in the session
//!   names the second task's path, and the first refusal names only the first's.
//!
//! The third arm is what a once-per-session arm would fail, and it is the reason the arming sits
//! inside the loop rather than before it.
//!
//! ## The discriminator is the ITEM LINE, not the marker
//!
//! The held loop carries `messages = result.messages` into the next turn, so every later request
//! re-sends the earlier re-entry from history. Counting "bodies containing the marker" would
//! therefore grow with the session and could not distinguish "this turn checked its own task" from
//! "this turn replayed the last one's re-entry". Each arm tests the **per-task item line**
//! (`- <path> — does not exist`, `Unmet::line`) instead: it names one concrete path, so which task a
//! re-entry belongs to is readable off the body.
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the held driver, the turn loop, the accept-site seam, and the workspace
//! probe behind `TaskDeliverables::unmet` (a real path on a real disk). Stub: the model gateway (a
//! scripted SSE server on loopback). No egress, no model, no SAGE, no embedder.
//!
//! `live-transport` is required — the held branch of `main.rs` is itself behind it — so this file
//! compiles out of the default build, like every other wire witness in this directory.
//!
//! The verify gate is pinned OFF here, as in the `-p` witness: the scripted provider has no judge,
//! so the shipped default would fail closed and add consults this script does not answer. #592's
//! second cause — "it must fire with the gate at its DEFAULT" — is covered by
//! `a_missing_named_file_reenters_with_the_verify_gate_at_its_default`, which must keep passing.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The model name the scripted gateway routes on. Any name works — the gateway scripts every turn.
const MODEL: &str = "stub-592-held";

/// The one sentence the model is handed when a deliverable is missing, as
/// `deliverable_check::reentry_message` writes it.
///
/// Spelled out here rather than imported: this file grades the bytes on the wire, so sharing the
/// constant with the producer would let a rename pass on both sides at once.
const REENTRY_MARKER: &str = "not on disk";

/// The final answer, present in every arm. "The turn ran to its end" is then assertable independently
/// of any marker: a check that swallowed the answer would fail every arm here, not pass one.
const ANSWER: &str = "ANSWER-592-HELD: reported.";

/// How long any single held run may take before the test fails loudly. Far above the script's own
/// cost so a wedged run is reported as a hang rather than read as a missing re-entry.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

// --------------------------------------------------------------------------------------------
// The scripted model gateway
// --------------------------------------------------------------------------------------------

/// One text-only SSE turn, the shape a completion claim arrives in. Deliberately carries NO tool
/// call: the run must reach the accept site as a claim, which is exactly the shape #592 is about.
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

/// Serve every request with [`ANSWER`] and RECORD each request BODY, in arrival order.
///
/// The bodies are the whole point of the wire seam: which task a re-entry belongs to is only
/// provable from what the process actually sent.
fn serve_gateway() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_srv = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let bodies = Arc::clone(&bodies_srv);
            std::thread::spawn(move || {
                let (method, body) = read_request(&mut sock);
                // A `GET` is not a model call — it is the model list probe. Answered, not recorded,
                // so a probe cannot be mistaken for a request that carried the re-entry.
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
                let sse = text_turn(ANSWER);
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

/// A judge stub that answers NOTHING (an empty object), so no check is ever answered.
///
/// Load-bearing: the shipped judge default is the operator's LIVE `127.0.0.1:8791` service, so an
/// unpinned spawned-binary test could POST there.
fn deaf_judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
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
/// The method is read because a `GET` is not a model call. The body is returned alone — not the
/// head — because the marker this file grades rides in the JSON message list, and a head coincidence
/// would be indistinguishable from the re-entry.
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
/// binary. The turn then runs FROM that directory, because trust is recorded per-directory.
fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "jack-592-held-{label}-{}-{seq}-{nanos}",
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

/// The task statement naming one output path, shaped like the benchmark's (`/app/out.txt`).
///
/// An ABSOLUTE path in the arm's own scratch dir: the extractor accepts it, `unmet` resolves it
/// without the cwd, and the stub never writes it — so the arm differs from a met task only by
/// whether the file exists.
fn prompt_naming(dir: &std::path::Path, file: &str) -> String {
    format!("Save the report to {}", dir.join(file).display())
}

/// The per-task item line a re-entry carries for `path` (`Unmet::line`).
///
/// This — not [`REENTRY_MARKER`] — is the discriminator for the two-prompt arm: the held loop
/// replays the transcript, so the marker itself persists into later requests and cannot say which
/// task a re-entry belongs to.
fn item_line(dir: &std::path::Path, file: &str) -> String {
    format!("- {} — does not exist", dir.join(file).display())
}

/// What one arm produced.
struct Ran {
    stdout: String,
    stderr: String,
    /// Every request BODY the gateway received, in order.
    bodies: Vec<String>,
    /// The wall time of the whole child, so a run that only passed because it never reached the
    /// accept site is visible in the report.
    wall: Duration,
    success: bool,
}

impl Ran {
    /// The indexes of the requests that carried a deliverable re-entry.
    fn reentries(&self) -> Vec<usize> {
        self.bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.contains(REENTRY_MARKER))
            .map(|(i, _)| i)
            .collect()
    }

    /// The re-entry bodies that name `line`, in arrival order.
    ///
    /// A body names this task when it carries the marker AND the task's own item line.
    fn reentries_naming(&self, line: &str) -> Vec<usize> {
        self.bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.contains(REENTRY_MARKER) && body.contains(line))
            .map(|(i, _)| i)
            .collect()
    }

    /// A BOUNDED digest of the run, for assertion messages.
    ///
    /// The bodies carry the whole system prompt, so `{:#?}` on them produced a megabyte of failure
    /// output — the diagnostic drowned the assertion. This reports only what the arms discriminate
    /// on: how many requests, which carried the marker, and the size of each.
    fn summary(&self) -> String {
        format!(
            "requests={} reentered={:?} exit_ok={} wall={:.1}s body_sizes={:?}",
            self.bodies.len(),
            self.reentries(),
            self.success,
            self.wall.as_secs_f64(),
            self.bodies.iter().map(String::len).collect::<Vec<_>>()
        )
    }
}

/// Drive ONE held session with the given user frames.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json
/// --output-format stream-json`. `prompts` is the ONLY variable between the arms; every other one —
/// model, flags, and the explicit removal of every neighbouring stage's switch — is identical, so a
/// difference in the block is attributable to it.
///
/// Every frame is written, then stdin is closed: EOF is a held session's task end, so the run exits
/// on its own. `--messaging-socket-path` points into `$TMPDIR` because the peer socket is per-PID
/// by default and two held arms in one binary would otherwise fight for it; NOT into the scratch
/// home, whose per-arm name pushes the path past `SUN_LEN` (108 bytes) — the failure the #606 held
/// witness recorded, where the child died before its first request and it read as a behavioural
/// difference between arms.
fn run_arm(label: &str, prompts: &[String], session: &str) -> Ran {
    let home = scratch_home(label);
    let (base_url, bodies) = serve_gateway();
    let judge_url = deaf_judge();
    let socket = std::env::temp_dir().join(format!("j592h-{}-{label}.sock", std::process::id()));
    // The `exit_stage` markers are written through `jack_provider::debug::log`, which is a no-op
    // unless a sink is installed — so without this flag every `held-*`/`jack-exit` start marker is
    // dead here and a hang cannot say which step it is in. The file lives in the arm's own scratch
    // home and is dumped on BOTH endings (the deadline panic drops the piped stderr, so reading the
    // pipe alone would lose exactly the log the panic needs).
    let debug_log = home.path.join("child.log");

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
        "40",
        "--model",
        MODEL,
        "--messaging-socket-path",
    ])
    .arg(&socket)
    .arg("--debug-file")
    .arg(&debug_log)
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_MODEL", MODEL)
    // A stubbed gateway needs a credential-shaped value but never checks it.
    .env("JACK_API_KEY", "sk-592-held-witness")
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    .env("JACK_JUDGE_URL", &judge_url)
    .env("JACK_JUDGE_MODE", "http")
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
    // would append rows of its own and could be read as the re-entry this file grades.
    .env_remove("JACK_COMPANION")
    .env_remove("JACK_COMPANION_MEMORY")
    .env_remove("JACK_COMPANION_STEER")
    .env_remove("JACK_COMPANION_INTERRUPT")
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    .env_remove("JACK_REASONING_AGENT")
    .env_remove("JACK_STALL_TERMINATE")
    .current_dir(&home.path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = cmd.spawn().expect("spawn jack in held stream-json mode");
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        for prompt in prompts {
            stdin
                .write_all(format!("{}\n", user_line(prompt)).as_bytes())
                .expect("write a user frame");
            stdin.flush().expect("flush a user frame");
        }
    }
    // EOF ends the held session once the in-flight turn finishes, so the run finishes on its own.
    drop(child.stdin.take());

    // DRAIN the child's pipes on their own threads, and only then poll for its exit.
    //
    // This is the fix for a real hang, not tidying. `try_wait` below reads no pipe, and a held
    // session writes far more than a pipe can hold: the two-prompt arm's terminal `result` frame
    // alone is ~62 KiB (the repeated re-entry text sits in it), and the frames already written fill
    // the rest of the 64 KiB buffer. The child therefore parked in `pipe_write` with a COMPLETE
    // turn on the wire and never exited, so the deadline killed a run whose work was already done.
    // Measured on a wedged run: `/proc/<pid>/wchan` was `pipe_write`, and draining its stdout by
    // hand (62 031 bytes) released it instantly.
    //
    // Reading only after `wait_with_output` is not enough — that call reads the pipes, but only
    // once it is entered, and it is entered only after the exit this is waiting for. The two must
    // overlap, so the readers run from the moment of spawn until the child is gone.
    let out_pipe = child.stdout.take().expect("child stdout");
    let err_pipe = child.stderr.take().expect("child stderr");
    let drain = |mut pipe: std::process::ChildStdout| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };
    let out_reader = drain(out_pipe);
    // `ChildStderr` is a different newtype with the same body: the stderr half is spelled out here
    // rather than generalising a closure over two types (a closure cannot take a type parameter).
    let err_reader = {
        let mut pipe = err_pipe;
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };

    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            // Read the debug sink BEFORE panicking: `kill` takes the pipes with it, so the panic's
            // own message is the last chance to carry the open `exit_stage` marker out.
            let stages = std::fs::read_to_string(&debug_log).unwrap_or_default();
            panic!(
                "the held run ({label}) exceeded {RUN_DEADLINE:?}\n--- child debug log ({}) ---\n{}",
                debug_log.display(),
                stages
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let wall = started.elapsed();
    // The child is reaped, so both readers are at EOF and join immediately. Joining, rather than
    // reading after a `wait_with_output`, is what keeps the drained bytes: `wait_with_output` would
    // find the pipes already taken by the threads above and return empty vectors.
    let status = child.wait().expect("reap jack");
    let stdout = out_reader.join().expect("stdout reader");
    let stderr = err_reader.join().expect("stderr reader");
    let bodies = bodies.lock().expect("bodies").clone();
    Ran {
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
        bodies,
        wall,
        success: status.success(),
    }
}

/// Print one arm's numbers, so a green arm states what it measured rather than implying it.
fn report(label: &str, ran: &Ran) {
    eprintln!(
        "held arm {label}: requests={} reentered={:?} wall={:.1}s exit_ok={}",
        ran.bodies.len(),
        ran.reentries(),
        ran.wall.as_secs_f64(),
        ran.success
    );
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

/// **The positive, on the driver the bench uses.** A task naming an output path the stub never
/// writes: the shipped binary refuses each turn end on that path, up to the run's refusal budget,
/// and the run ends having been prevented from concluding on `ok`.
///
/// This is the arm that was RED for #592: `run_held` never called `seed_deliverable_check`, so no
/// arm on this driver could ever carry the marker, and the activation gate read `0` check lines in
/// both arms. It stays the arm for #822 too — with the switch gone there is no "off" to be the
/// control, so the control is [`held_driver_with_every_deliverable_met_does_nothing`], which differs
/// only by the file existing.
#[test]
fn held_driver_blocks_a_missing_named_file_up_to_the_budget() {
    let home = scratch_home("positive-probe");
    let prompt = prompt_naming(&home.path, "out.txt");
    let ran = run_arm(
        "positive",
        std::slice::from_ref(&prompt),
        "59200001-0000-4000-8000-000000000001",
    );
    report("positive", &ran);
    assert!(
        !ran.success,
        "the blocked held run is UNVERIFIED, not a clean finish: a named file nobody wrote is \
         still missing, so it must exit non-zero even though it answered\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert!(
        ran.bodies.len() >= 2,
        "the script needs the opening ask and the block that follows it: {}",
        ran.bodies.len()
    );
    // The opening request must be clean: a seam that fired before the model had a chance to answer
    // would be checking a task nobody had attempted yet.
    assert!(
        !ran.bodies[0].contains(REENTRY_MARKER),
        "the FIRST request must never carry the block: {}",
        ran.bodies[0]
    );
    // **#822 — why this is not "once".** The removed re-entry bought the run exactly one turn, so
    // this arm pinned `[1..=bound]`. The disk fact now sits on the stop gate's E axis, which refuses
    // EVERY turn end on it, and #821 hands a spent refusal budget back rather than ending the job (a
    // budget never stops work by itself). So the block is contiguous from the request after the
    // first claim to the last request the cap allows — more than one refusal, and the run does not
    // get to answer its way out while the file is still absent.
    let bound = jack_core::verify::DEFAULT_MAX_REFUSALS as usize;
    let blocks = ran.reentries();
    let expected: Vec<usize> = (1..ran.bodies.len()).collect();
    assert_eq!(
        blocks,
        expected,
        "the block must fire on every request after a claim — the disk fact is on the stop gate's E \
         axis now, so a budget spent is regranted (#821) and no turn end is accepted while the file \
         is missing. `run_held` not arming the check would leave an empty list, which is the #592 \
         held-path defect. {bound} is the per-grant allowance. {} requests in {:.1}s\nstdout:\n{}",
        ran.bodies.len(),
        ran.wall.as_secs_f64(),
        ran.stdout
    );
    assert!(
        blocks.len() > bound,
        "the run must have been blocked MORE times than one budget allows ({bound}), because a spent \
         budget is regranted rather than ending the job: {blocks:?} in {} requests",
        ran.bodies.len()
    );
    assert!(
        ran.bodies[1].contains(&item_line(&home.path, "out.txt")),
        "the block must name the concrete missing path, not just say something was missing: {}",
        ran.bodies[1]
    );
    // And the answer still landed: the check is an instruction, never a swallow.
    assert!(
        ran.stdout.contains(ANSWER),
        "the run must still end with the model's answer\nstdout:\n{}",
        ran.stdout
    );
}

/// **The control, now that there is no switch to be the control.** Byte-identical to the positive —
/// same stub, same prompt, same flags — with the one difference the check reads: the named file
/// already exists, so every deliverable is met.
///
/// Not one request may carry the marker, and the run is the one-call path. Without this arm the
/// assertions above would also pass for a check that blocked unconditionally.
#[test]
fn held_driver_with_every_deliverable_met_does_nothing() {
    let home = scratch_home("met-probe");
    let prompt = prompt_naming(&home.path, "out.txt");
    std::fs::write(home.path.join("out.txt"), b"# report\n").expect("precreate deliverable");
    let ran = run_arm(
        "all-met",
        std::slice::from_ref(&prompt),
        "59200002-0000-4000-8000-000000000002",
    );
    report("all-met", &ran);
    assert!(
        ran.success,
        "the control run must finish exactly as the positive did\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
    assert_eq!(
        ran.reentries(),
        Vec::<usize>::new(),
        "a held run whose named file is on disk was blocked anyway: {} requests, {:.1}s",
        ran.bodies.len(),
        ran.wall.as_secs_f64()
    );
    assert_eq!(
        ran.bodies.len(),
        1,
        "the all-met held path is byte-identical to an unarmed run: one ask, no continuation. \
         stderr={}",
        ran.stderr
    );
    assert!(
        ran.stdout.contains(ANSWER),
        "the all-met run still answers\nstdout:\n{}",
        ran.stdout
    );
}

/// **The arm that pins the arming's PLACEMENT.** A held session answering a second task must judge
/// that task against its own statement.
///
/// The arming sits inside the loop, per turn. An arm placed before it — once per session, from the
/// session's first prompt — would pass the two arms above and fail only here: turn two would check
/// the FIRST task's path again, so the session's last block would name the first task's file and
/// the second task's file would never be named at all.
///
/// The discriminator is the per-task item line, because the held loop replays the transcript: the
/// marker itself persists into turn two's requests, so "some body carried a block" cannot say
/// which task it belonged to. Which concrete path a block names can.
#[test]
fn a_second_held_prompt_is_judged_against_its_own_task() {
    let home = scratch_home("two-prompts");
    let first = prompt_naming(&home.path, "first.txt");
    let second = prompt_naming(&home.path, "second.txt");
    let ran = run_arm(
        "two-prompts",
        &[first.clone(), second.clone()],
        "59200003-0000-4000-8000-000000000003",
    );
    report("two-prompts", &ran);
    // Both named files are missing, so the run ends unverified — this arm is about WHICH task each
    // block names, not about the exit code, so it only pins that a run did reach an end.
    assert!(
        !ran.success,
        "the two-task session ends unverified (neither file was written)\nstdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );

    let first_line = item_line(&home.path, "first.txt");
    let second_line = item_line(&home.path, "second.txt");

    // Turn one checked the first task, and only it.
    let naming_first = ran.reentries_naming(&first_line);
    assert!(
        !naming_first.is_empty(),
        "the first task's re-entry must name the first task's path: {}",
        ran.summary()
    );

    // Turn two checked the SECOND task — this is the assertion a once-per-session arm fails.
    let naming_second = ran.reentries_naming(&second_line);
    assert!(
        !naming_second.is_empty(),
        "a held session's SECOND task must be judged against its own statement: its path is never \
         named in any re-entry, which means the second turn re-checked the first turn's task. {}",
        ran.summary()
    );

    // And the LAST re-entry in the session belongs to the second task — so the session ended having
    // judged the task it was actually last asked for.
    let all = ran.reentries();
    let last = *all
        .last()
        .expect("a re-entry was required by the assertions above");
    assert!(
        ran.bodies[last].contains(&second_line),
        "the session's last re-entry (request {last}) must name the SECOND task's path: {} \
         requests, re-entered at {:?}",
        ran.bodies.len(),
        all
    );
    // The FIRST re-entry cannot mention the second task: that task had not been asked yet. This is
    // the assertion a once-per-session arming fails, and unlike "the last body does not contain the
    // first task's line" it survives the transcript replay — turn two's request re-sends turn one's
    // re-entry from history, so the first task's line is *expected* in every later body.
    let first_reentry = all[0];
    assert!(
        !ran.bodies[first_reentry].contains(&second_line),
        "the first re-entry (request {first_reentry}) already names the second task's path, so the \
         check read a task that had not been asked yet: {} requests, re-entered at {:?}",
        ran.bodies.len(),
        all
    );

    assert!(
        ran.stdout.contains(ANSWER),
        "a two-task session still answers\nstdout:\n{}",
        ran.stdout
    );
}
