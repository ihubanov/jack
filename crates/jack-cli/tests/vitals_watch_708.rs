//! #708 layers 2 and 3, measured on the **shipped binary** (`CARGO_BIN_EXE_jack`).
//!
//! Layer 1 (`jack vitals`, the registry) is covered by `tests/vitals.rs`, which asks the check
//! registry directly. This file covers the two layers that only exist once a *session* is running,
//! and so cannot be observed by invoking a subcommand:
//!
//! * **layer 2** — the startup pass. The claim is that a broken local check is SAID at launch
//!   (one line naming the broken piece) and never silently swallowed. The fault injected here is a
//!   transcript store whose chunks carry no vectors while an embedder is configured: the exact
//!   silent regression #217 is about, and one `run_fast` can see with no network at all.
//! * **layer 3** — the in-session watch. The claim is **once per cause, never per event**. The
//!   event here is a real one: the model calls `sage_recall` twice and the node's recall lanes
//!   answer 500 both times, so two degraded recalls happen in one session. A per-event
//!   implementation prints two lines and fails; the count is the whole assertion.
//!
//! Both tests run the real `--print` driver over a loopback model gateway, so nothing asserted here
//! is read off the source — it is what an operator's terminal receives.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Generous: these runs are local stubs, and a CI box under load must not turn a slow turn into a
/// failing one. Only a genuinely stuck child reaches it.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

/// How many times the scripted model asks for a recall. **Two** is the point: with one call a
/// once-per-cause watch and a per-event one are indistinguishable, so the second call is what makes
/// the count an actual measurement rather than a claim.
const RECALL_ROUNDS: usize = 2;

// ---- HTTP plumbing ---------------------------------------------------------------------------

/// The `starttime` (field 22) of `/proc/<pid>/stat`, read the way the CLI reads it.
///
/// Fields are taken after the LAST `)`, because `comm` may itself contain spaces and parens.
fn proc_starttime(pid: u32) -> u64 {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read stat");
    let rest = raw.rsplit_once(')').expect("stat has a comm field").1;
    rest.split_whitespace()
        .nth(19)
        .and_then(|f| f.parse().ok())
        .expect("starttime is field 22")
}

/// Read a whole HTTP/1.1 request off a socket, honouring `Content-Length`.
///
/// A body-only read would truncate a request whose head and body arrive in separate segments, and
/// the stub would then answer a half-request — which reads as a node fault in the test that is
/// supposed to be injecting none.
fn read_full_request(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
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
            Err(_) => break,
        }
    }
    buf
}

/// The method and path of a recorded request, plus its body.
#[derive(Clone)]
struct Request {
    method: String,
    path: String,
    body: String,
}

fn request_of(raw: &[u8]) -> Request {
    let text = String::from_utf8_lossy(raw).to_string();
    let (head, body) = match text.find("\r\n\r\n") {
        Some(i) => (&text[..i], text[i + 4..].to_string()),
        None => (text.as_str(), String::new()),
    };
    let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
    Request {
        method: parts.next().unwrap_or_default().to_string(),
        path: parts.next().unwrap_or_default().to_string(),
        body,
    }
}

fn respond(sock: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

// ---- the model gateway -----------------------------------------------------------------------

fn text_sse(reply: &str) -> String {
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

/// One assistant round that calls the `sage_recall` tool and nothing else.
fn recall_sse(n: usize) -> String {
    let input = serde_json::json!({ "query": format!("708 layer 3 probe round {n}") }).to_string();
    let input_json = serde_json::to_string(&input).expect("partial_json is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-708-{n}\",\"name\":\"sage_recall\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A model gateway that answers every round with plain text: the layer-2 test needs a session that
/// starts, not one that recalls, so it must not depend on a tool call landing.
fn plain_gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model gateway");
    let addr = listener.local_addr().expect("model gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                let _ = read_full_request(&mut sock);
                respond(
                    &mut sock,
                    "200 OK",
                    "text/event-stream",
                    &text_sse("708-STARTUP-DONE"),
                );
            });
        }
    });
    format!("http://{addr}")
}

/// A model gateway that asks for a recall on rounds `0..RECALL_ROUNDS`, then ends the run.
fn recall_gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind model gateway");
    let addr = listener.local_addr().expect("model gateway addr");
    std::thread::spawn(move || {
        let round = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let round = Arc::clone(&round);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. `n` is handed to `recall_sse`, so a judge taking round 0
                // would shift every recall round's content by one. Answer it as JSON, no round.
                if common::is_judge_request(&String::from_utf8_lossy(&raw)) {
                    respond(&mut sock, "200 OK", "application/json", "{}");
                    return;
                }
                let n = round.fetch_add(1, Ordering::SeqCst);
                let body = if n < RECALL_ROUNDS {
                    recall_sse(n)
                } else {
                    text_sse("708-WATCH-DONE")
                };
                respond(&mut sock, "200 OK", "text/event-stream", &body);
            });
        }
    });
    format!("http://{addr}")
}

// ---- the node stub ---------------------------------------------------------------------------

/// A loopback SAGE node that answers the **embed** step and 500s both recall lanes.
///
/// Failing BOTH lanes is deliberate and is the only way to reach the degraded arm: the wire tries
/// `/v1/memory/hybrid` and then falls back to `/v1/memory/query`, and a single failing lane is
/// reported as a *fallback note*, not as a degradation (#436). A 500 on both is the #345 shape —
/// "the query never ran" — which is the state layer 3 must name.
fn degraded_node() -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
    let addr = listener.local_addr().expect("stub node addr");
    let seen: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let request = request_of(&raw);
                let path = request.path.clone();
                log.lock().unwrap().push(request);
                if path.contains("/v1/memory/hybrid") || path.contains("/v1/memory/query") {
                    respond(
                        &mut sock,
                        "500 Internal Server Error",
                        "application/json",
                        "{}",
                    );
                } else if path.contains("embed") {
                    // A real vector: the embed step is a named dependency, and its failure would be
                    // the *call's* error rather than the degraded answer this test is about.
                    let body = serde_json::json!({
                        "embedding": vec![0.25f64; 1536],
                        "len": 1536,
                    })
                    .to_string();
                    respond(&mut sock, "200 OK", "application/json", &body);
                } else {
                    respond(
                        &mut sock,
                        "200 OK",
                        "application/json",
                        r#"{"memories":[],"results":[],"returned":0,"total":0}"#,
                    );
                }
            });
        }
    });
    (format!("127.0.0.1:{}", addr.port()), seen)
}

// ---- scratch home ----------------------------------------------------------------------------

/// A per-test scratch config home, trusted once so the workspace gate does not refuse the run, and
/// removed on the panic path too.
struct Home {
    path: PathBuf,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "jack-708-l23-{}-{label}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch home");
        let status = Command::new(env!("CARGO_BIN_EXE_jack"))
            .arg("--trust-workspace")
            .env("JACK_CONFIG_DIR", &path)
            .env("HOME", &path)
            .current_dir(&path)
            .status()
            .expect("run jack --trust-workspace");
        assert!(status.success(), "recording trust must succeed");
        Self {
            path: std::fs::canonicalize(path).expect("canonical scratch home"),
        }
    }

    /// Record the stub as Jack's OWN node (`<home>/sage/jack-node.json`), naming a STAND-IN process.
    ///
    /// The pid must NOT be this test process (#920). On teardown the CLI stops "the node" by the pid
    /// the sentinel records, and the record used to carry `std::process::id()` with no `starttime`
    /// and no `comm`. Liveness alone then matched, so the SIGTERM landed on the harness itself: the
    /// run printed its lines and the binary died `signal: 15`, which CI reads as a test failure —
    /// and because test-threads=1 puts it mid-suite, the NEXT test never even started.
    ///
    /// So a real `sleep` stands in for the node and carries the full identity a real sentinel has —
    /// pid, start time and name. The node is then genuinely a different process from the harness and
    /// the teardown signals it instead. The `Child` is handed back for the caller to reap.
    fn write_sentinel(&self, addr: &str) -> std::process::Child {
        let stand_in = Command::new("sleep")
            .arg("300")
            .spawn()
            .expect("spawn a stand-in node process");
        let pid = stand_in.id();
        let dir = self.path.join("sage");
        std::fs::create_dir_all(&dir).expect("sage home");
        let sentinel = serde_json::json!({
            "pid": pid,
            "starttime": proc_starttime(pid),
            // `/proc/<pid>/comm`, truncated to 15 bytes by the kernel. `sleep` fits, so the CLI's
            // recorded-name comparison matches it as-is.
            "comm": "sleep",
            "addr": addr,
            "attachers": [],
        });
        std::fs::write(
            dir.join("jack-node.json"),
            serde_json::to_vec(&sentinel).expect("sentinel is JSON"),
        )
        .expect("write sentinel");
        stand_in
    }

    /// Seed `<home>/dynmem/chunks.jsonl` with chunks that carry NO vector.
    fn vectorless_chunks(&self, n: usize) {
        let store = self.path.join("dynmem");
        std::fs::create_dir_all(&store).expect("dynmem store");
        let body: String = (0..n)
            .map(|i| {
                format!(
                    "{}\n",
                    serde_json::json!({ "id": format!("c{i}"), "text": format!("chunk {i}"), "vec": [] })
                )
            })
            .collect();
        std::fs::write(store.join("chunks.jsonl"), body).expect("write chunks");
    }
}

// ---- the runs --------------------------------------------------------------------------------

struct Run {
    stderr: String,
    status: Option<i32>,
}

/// Run one `--print` turn with a hermetic environment, so a developer's or CI's own node, key or
/// gateway can never become the subject of the measurement.
fn run(home: &Path, gateway: &str, sage: Option<&str>, envs: &[(&str, &str)]) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "708 layer 2/3 probe",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-708",
            "--max-turns",
            "10",
            "--session-id",
            "70870870-3708-4708-8708-708708708708",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("JACK_BASE_URL", gateway)
        // These stubs have no judge, and the verify gate is default-on and fails closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_AGENT")
        // Piped, and not merely inherited: `Child::wait_with_output` reads only pipes, so an
        // unpiped child returns EMPTY stdout/stderr and every assertion on the lines would read
        // nothing — which fails as "the feature is silent" rather than as "the harness is wrong".
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(home);
    if let Some(addr) = sage {
        command.env("JACK_SAGE_URL", format!("http://{addr}"));
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn jack");
    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the run did not finish within {RUN_DEADLINE:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().expect("collect jack output");
    Run {
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        status: out.status.code(),
    }
}

/// The `vitals: …` lines in a stream, in order.
fn vitals_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.trim_start().starts_with("vitals: "))
        .map(|l| l.trim().to_string())
        .collect()
}

// ---- layer 2 ---------------------------------------------------------------------------------

/// A **startup FAIL shows its line**, naming the broken piece (#708 layer 2).
///
/// The fault: an embedder is configured, and every chunk in the transcript store carries no vector.
/// That is the silent #217 regression — recall quietly falls back to BM25-only and nothing says so.
/// The run must announce it before the first prompt, on stderr, naming the check and the count.
#[test]
fn a_startup_fail_shows_its_line_naming_the_broken_piece() {
    let home = Home::new("startup-fail");
    home.vectorless_chunks(3);
    let gateway = plain_gateway();

    // An embedder must be configured, or the check correctly SKIPs (vector-less chunks are then
    // expected) and no fault is being injected at all.
    let run = run(
        &home.path,
        &gateway,
        None,
        &[
            ("JACK_EMBED_URL", "http://127.0.0.1:9/v1/embeddings"),
            ("JACK_EMBED_MODEL", "gte-Qwen2-1.5B-instruct-test"),
        ],
    );

    let lines = vitals_lines(&run.stderr);
    let fail = lines
        .iter()
        .find(|l| l.contains("transcript-vectors"))
        .unwrap_or_else(|| {
            panic!(
                "a vector-less store with an embedder configured must be SAID at startup, or the \
                 #217 regression is silent again.\nstatus: {:?}\nstderr:\n{}",
                run.status, run.stderr
            )
        });
    assert!(
        fail.contains("none carrying a vector"),
        "the line must name what is broken, not merely that something is: {fail}"
    );
    assert!(
        fail.contains("BM25"),
        "the line must name the consequence an operator can act on: {fail}"
    );
    // Exactly one line names this check, and it is the FIRST vitals line of the run. The ordering
    // is the load-bearing half: a later layer-3 line (an embedder miss, say) may legitimately
    // follow it, but this one has to be printed at startup — before the first prompt — or the
    // operator reads the miss after the work it made unreliable.
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("transcript-vectors"))
            .count(),
        1,
        "the startup pass must name this check exactly once; got: {lines:?}"
    );
    assert!(
        lines[0].contains("transcript-vectors"),
        "the startup FAIL must be the FIRST vitals line, not a late arrival: {lines:?}"
    );
}

// ---- layer 3 ---------------------------------------------------------------------------------

/// A mid-session degradation warns **exactly once**, however many times it recurs (#708 layer 3).
///
/// Two `sage_recall` calls are made and the node fails both recall lanes each time, so the same
/// cause is raised twice. The once-per-cause rule is what turns that into one line; a per-event
/// implementation would print two, which is the failure this test is built to catch.
///
/// The count is only meaningful if the degradation actually happened, so the node is also asserted
/// to have RECEIVED the recall attempts — otherwise "one warning" could be a run that never recalled
/// anything and the watch was simply never reached.
#[test]
fn a_mid_session_degradation_warns_exactly_once() {
    let home = Home::new("watch-oncd");
    let (addr, seen) = degraded_node();
    // The stand-in the sentinel names, so the teardown has something other than the harness to
    // signal (#920). Reaped below either way.
    let mut stand_in = home.write_sentinel(&addr);
    let gateway = recall_gateway();

    let run = run(&home.path, &gateway, Some(&addr), &[]);

    // Reap the stand-in: `try_wait` also proves the CLI left it alone, since a stand-in the
    // teardown SIGTERMed has already exited here and returns its status rather than needing the
    // `kill` below.
    if matches!(stand_in.try_wait(), Ok(None)) {
        let _ = stand_in.kill();
    }
    let _ = stand_in.wait();

    let requests = (*seen.lock().unwrap()).clone();
    let attempts = requests
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("POST"))
        .filter(|r| r.path.contains("/v1/memory/hybrid") || r.path.contains("/v1/memory/query"))
        .count();
    assert!(
        attempts >= RECALL_ROUNDS,
        "the node received {attempts} recall attempt(s); fewer than {RECALL_ROUNDS} means the \
         session did not degrade {RECALL_ROUNDS} times and the once-per-cause count proves nothing.\
         \nstatus: {:?}\nstderr:\n{}\npaths: {:?}",
        run.status,
        run.stderr,
        requests.iter().map(|r| r.path.clone()).collect::<Vec<_>>()
    );

    // The stub answered a REAL recall this session: the query the model asked for is on the wire,
    // so the degradation was produced by an ordinary recall rather than by a startup probe.
    assert!(
        requests
            .iter()
            .any(|r| r.body.contains("708 layer 3 probe round")),
        "no recall request carried the scripted query; bodies: {:?}",
        requests.iter().map(|r| r.body.clone()).collect::<Vec<_>>()
    );

    let lines = vitals_lines(&run.stderr);
    let warned: Vec<&String> = lines.iter().filter(|l| l.contains("recall-path")).collect();

    assert_eq!(
        warned.len(),
        1,
        "a degradation that recurs must warn ONCE per cause, not once per event — {} recall \
         attempt(s) produced {} warning(s): {lines:?}\nstderr:\n{}",
        attempts,
        warned.len(),
        run.stderr
    );
    assert!(
        warned[0].contains("recall query failed"),
        "the warning must carry the node's own reason: {}",
        warned[0]
    );
    assert!(
        warned[0].contains("jack vitals"),
        "the warning must point at the full report: {}",
        warned[0]
    );
}
