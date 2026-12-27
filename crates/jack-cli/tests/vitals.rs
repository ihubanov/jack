//! CLI-level integration tests for `jack vitals` (#708, layer 1) — the built-in self-check.
//!
//! These run the **shipped binary** (`CARGO_BIN_EXE_jack`) and assert what an operator and a bench
//! gate actually see: the per-check `render_line` output, the `--json` report, and the exit code.
//! The whole point of the feature is that a FAIL **names what is broken**, so every injected fault
//! here is asserted on its message text, never on the exit code alone.
//!
//! Two rules hold throughout, both from the repo's own test conventions:
//!
//! * **No `std::env::set_var`.** Tests share one process and run in parallel, so the environment is
//!   set **per spawned child** via `Command::env`/`env_clear`. A test that mutated the harness's own
//!   environment would race every other test in this file.
//! * **Every test owns its `JACK_CONFIG_DIR`** (a temp dir, removed in `Drop`), because `vitals`
//!   reads the transcript store and writes the binary-identity record under it.
//!
//! `std::env::set_var` is not merely avoided by preference: `vitals::config_home()` (vitals.rs) also
//! requires `HOME`, so each child gets a scratch `HOME` too. A child with `HOME` unset would SKIP
//! the store-backed checks with "no config home could be resolved" and the fixture would silently
//! stop testing anything.
//!
//! # Wiring note
//!
//! The registry ([`crates/jack-cli/src/vitals.rs`]) and the dispatch (`run_vitals` in `main.rs`) are
//! landed by the `vitals-wiring` lane. If the binary in the tree does not yet carry the `vitals`
//! subcommand, every test here fails at the clap parse with a usage error rather than silently
//! passing — which is the correct signal, not something to work around.

// The one shared fixture installer (#311). This file needs it only for the self-heal respawn test,
// which has to put a `sage-gui` stand-in on disk for `sage_node::ensure` to start; every other
// check here is driven by an in-process HTTP stub and needs no executable.
mod common;

use common::write_executable;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The vector width everything healthy agrees on. It is SAGE's observed 1536
/// (`OBSERVED_EMBEDDING_PROVIDER` in `jack-sage/src/wire.rs`), and it is what `check_embedder`
/// compares the probe's width against the store's.
const DIM: usize = 1536;

/// The embedder model name. Arbitrary — `check_embedder` only echoes it into the evidence — but it
/// must be **set**, because `jack_dynmem::embed_config()` requires both `JACK_EMBED_URL` and
/// `JACK_EMBED_MODEL` before the embedder checks run at all.
const EMBED_MODEL: &str = "gte-Qwen2-1.5B-instruct-test";

/// The wording a standalone run uses when neither its own env nor a session record has any
/// embedder config (#293) — the SKIP that replaced the false FAIL on a bare caller's shell.
const NO_SESSION_EVIDENCE: &str = "this shell lacks the session's embedder config";

/// The check ids, in the registry order `run_all()` returns them
/// (`Expectation::id()` in vitals.rs, called in that order by `run_all`).
const CHECK_IDS: [&str; 34] = [
    "node-reachable",
    "embedder-dim",
    "recall-path",
    "transcript-vectors",
    "judge-off-host",
    "managed-judge",
    // #607: beside the judge rows, because a held backlog is what the gate leaves behind when the
    // judge cannot answer or scores a write under the accept threshold.
    "held-backlog",
    // #125: the outbox is what a held write becomes, so it sits directly beside the backlog that
    // feeds it — `run_all` places it here too, and the two are read together.
    "held-write-outbox",
    // #561: beside the retry count it complements — `held-write-outbox` counts what the drain is
    // still retrying; this row counts what it has STOPPED retrying.
    "outbox-dead-letter",
    // #831: the two rows that explain the backlog above — WHO settled the verdict, and HOW OFTEN
    // it held. They sit beside it because they are the same subject at two distances.
    "gate-verdict-source",
    "gate-verdict-rate",
    "binary-not-replaced",
    // #859: beside the binary row, as `run_all` places it — both are facts about the INSTALL
    // rather than about a live session.
    "libgomp-present",
    "lesson-store-loads",
    // #957: the three rows on the file being the STORE, beside the load row they qualify — a
    // failed file write, a copy owed to the node for too long, and a live set buried under newer
    // candidates. Each list's its row ONCE: a row named twice is printed and counted twice.
    "lesson-file-writes",
    "lesson-copy-pending",
    "lesson-candidate-flood",
    // #968: the fourth row of that group — a walk cut by the page budget or the node's answer. It
    // sits beside the flood row, as `run_all` places it: both say the store a session reads is not
    // the whole set, one by too much piled on top and one by too little underneath.
    "lesson-pull-incomplete",
    // #825: the ceilings row, beside the lesson store it is armed with — both are reasoning-agent
    // rows and an inert arm is exactly what the pair is there to name.
    "ceilings-clear-route",
    // #318: beside the ceilings row, as `run_all` places it — both are reasoning-agent rows.
    "stop-evidence-armed",
    // #369: beside the stop-evidence row — reads the outcome-feedback tally written by the last
    // reporting run.
    "outcome-feedback",
    // #764: beside the outcome-feedback row, as `run_all` places it — both read a small persisted
    // record the real path wrote; this one the last N real recalls' `query_failed` flags.
    "recall-not-refused",
    "dense-tier-engaged",
    "language-drift",
    "hook-commands-resolve",
    "empty-stream",
    // #863: the consent counter, immediately before the memory row it survives a no-memory session
    // beside — the row reports a RATIO, and a skip here is not a failure.
    "forward-intent-consent",
    // #351: the situation-match rule's withheld/total directive ratio, beside the other live-counter
    // ratio rows — the rule withholds a scoped lesson when code cannot place the decision.
    "situation-withheld",
    // #726: last, because it explains the SKIPs above it on a no-memory session.
    "memory-mode",
    // #372: the resolved system-prompt placement for the configured model, beside the memory row
    // and before the derived index, as `run_all` places it.
    "system-placement",
    // #861: last, as `run_all` appends it, because it is the only row that answers whether the
    // DERIVED index behind the rows above is itself current.
    "dynmem-index",
    // #88: last, as `run_all` appends it — it names the installed settings profile the rows above
    // were resolved under, and SKIPs on an install that never installed one.
    "settings-profile",
    // #91 shape 6: last, as `run_all` appends it, and the only row with no host or file behind it —
    // the session publishes its own waits, so a standalone run SKIPs and it never gates here.
    "active-waits",
    // #298: last, as `run_all` appends it — it reports what the LAST RESUME did with the watches
    // that session's dead run left, so a session that was never resumed has nothing to report.
    "watches",
];

// ---- a stub HTTP service ---------------------------------------------------------------------

/// A blocking HTTP/1.1 stub on an ephemeral loopback port, answered by a `target → (status, body)`
/// closure.
///
/// One stub deliberately serves every role in a healthy stack (embedder, the SAGE node's embed and
/// query steps, and the judge): they are distinguished by request target, exactly as they would be
/// on one host, and one address means one port to keep alive. Faults are injected by pointing a
/// knob somewhere else (a dead port) or by changing the closure.
struct Stub {
    /// The base URL, `http://127.0.0.1:<port>` with no trailing slash.
    url: String,
    running: Arc<AtomicBool>,
}

impl Stub {
    fn serve(handler: impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static) -> Self {
        Self::serve_with_url(move |target, body, _own_url| handler(target, body))
    }

    /// Like [`Stub::serve`], but the handler also receives the stub's OWN base URL.
    ///
    /// The node's `start-ollama` route answers with the endpoint the engine came back on (#509), so a
    /// stub standing in for that route has to be able to name itself — which it cannot do before the
    /// listener is bound, hence this variant rather than a pre-computed URL.
    fn serve_with_url(
        handler: impl Fn(&str, &str, &str) -> (u16, String) + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().expect("stub addr").port();
        let url = format!("http://127.0.0.1:{port}");
        let running = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&running);
        let handler = Arc::new(handler);
        let own = url.clone();
        std::thread::spawn(move || {
            while flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let (target, body) = read_request(&mut sock);
                        let (status, payload) = handler(&target, &body, &own);
                        let _ = sock.write_all(response_bytes(status, &payload).as_bytes());
                        let _ = sock.flush();
                    }
                    // A non-blocking accept with nothing pending. Poll rather than block, so
                    // `Drop` can stop the thread instead of leaking it for the whole run.
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { url, running }
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

/// One `HTTP/1.1` response with a JSON body and `Connection: close` (the probes read to EOF).
fn response_bytes(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Read one whole request: the request line, headers, and exactly `Content-Length` body bytes.
///
/// Reading the head alone would be a bug, not an optimisation: `vitals`'s probe writes the head and
/// the body as two `write_all` calls (`http_call`), so a single `read()` can return the head only.
/// Writing the response and closing then leaves the unread body in the receive queue, and the kernel
/// answers with an RST that the client's `read_to_end` surfaces as `Connection reset by peer` instead
/// of the canned response. (`jack-sage/src/wire.rs` documents the same hazard for its own stub.)
fn read_request(sock: &mut TcpStream) -> (String, String) {
    let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
    // `(header_end, total_len)` once the head is complete.
    let mut framed: Option<(usize, usize)> = None;
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if framed.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
                let len = head
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                framed = Some((pos + 4, pos + 4 + len));
            }
        }
        if let Some((_, total)) = framed {
            if buf.len() >= total {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let target = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let body = framed
        .map(|(start, total)| {
            String::from_utf8_lossy(&buf[start..total.min(buf.len())]).into_owned()
        })
        .unwrap_or_default();
    (target, body)
}

/// Descriptors this process keeps BOUND (but never listening) so their ports stay unbindable for
/// the rest of the run (#671). Held here, not dropped, so the process's own dead address cannot be
/// stolen while the test runs.
#[cfg(unix)]
fn held_dead_fds() -> &'static std::sync::Mutex<Vec<std::os::fd::RawFd>> {
    static HELD: std::sync::OnceLock<std::sync::Mutex<Vec<std::os::fd::RawFd>>> =
        std::sync::OnceLock::new();
    HELD.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Claim a loopback port and HOLD it BOUND-but-not-listening, returning the port.
///
/// #671: the old `dead_url` bound 127.0.0.1:0, read the port, then DROPPED the listener and trusted
/// that the port stayed free. That is only a request: another fixture on the shared runner — a stub
/// node leaked from an earlier test (#716) — could bind the very port in the window before the run,
/// turning the "dead" node live and reporting `PASS node-reachable` with nothing to heal.
///
/// The fix is to stop relying on the port being free and instead make it UNBINDABLE: the kernel
/// assigns a port at `bind` time, and keeping the socket bound (with NO `listen`) reserves it for
/// this process — any other `bind` to that port fails with `EADDRINUSE`, `SO_REUSEADDR` or not —
/// while every `connect` is still refused (`ECONNREFUSED`), which is the exact "unreachable
/// endpoint" the probes must report. The descriptor is parked in [`held_dead_fds`] and lives until
/// the process exits, so no window exists in which the port is free.
#[cfg(unix)]
fn reserve_dead_port() -> Option<u16> {
    use std::net::Ipv4Addr;
    use std::os::fd::RawFd;
    unsafe {
        let fd: RawFd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return None;
        }
        // Never inherit this into the spawned `jack` child (it would still be refused, but the
        // holder belongs to the test process).
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);

        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = 0; // the kernel picks a free ephemeral port
        addr.sin_addr = libc::in_addr {
            s_addr: u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()),
        };
        if libc::bind(
            fd,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
        {
            libc::close(fd);
            return None;
        }
        // Deliberately NO `listen()`: bound without a listener holds the port exclusively while
        // refusing every connection.
        let mut bound: libc::sockaddr_in = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        if libc::getsockname(
            fd,
            &mut bound as *mut libc::sockaddr_in as *mut libc::sockaddr,
            &mut len,
        ) != 0
        {
            libc::close(fd);
            return None;
        }
        let port = u16::from_be(bound.sin_port);
        // Park the descriptor: this is what makes the port unbindable for the run.
        held_dead_fds().lock().unwrap().push(fd);
        Some(port)
    }
}

/// Non-unix fallback: Windows CI only COMPILES this file (`cargo test --no-run`), and a raw
/// bound-but-not-listening socket is not portable through the `libc` crate there. Fall back to the
/// old bind-then-drop probe so the file still builds; the held-port guarantee is unix-only.
#[cfg(not(unix))]
fn reserve_dead_port() -> Option<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    drop(listener);
    Some(port)
}

/// A loopback port that is HELD unbindable by this process and answers nothing (#671): a bound
/// socket with no listener, so a connection is an immediate `ECONNREFUSED` — the "unreachable
/// endpoint" case the probes must report.
fn dead_url() -> String {
    for _ in 0..20 {
        let Some(port) = reserve_dead_port() else {
            continue;
        };
        // A connect that REFUSES proves nothing is listening on the port. Anything else (accepted,
        // or a timeout) means something took it — try a different port. With the socket held bound
        // this can only be refused, but keep the check as a guard.
        if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            continue;
        }
        return format!("http://127.0.0.1:{port}");
    }
    panic!("no loopback port refused a connection in 20 tries");
}

/// Block until `url`'s port REFUSES a connection, or fail naming what still answers (#719).
///
/// [`dead_url`] proves the port was free when it was chosen, but a test then writes a sentinel,
/// builds a stub, and only after that runs the binary — a window of milliseconds in which a
/// leaked stand-in from another fixture (#716) can take the port. Checking the recorded address
/// immediately before the run closes the gap between "was dead" and "is dead when measured", so a
/// failure is reported here as a lost port instead of surfacing later as the misleading
/// `PASS node-reachable` with nothing to heal.
fn wait_provably_dead(url: &str) {
    let addr = url.trim_start_matches("http://").to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match TcpStream::connect(addr.as_str()) {
            Err(_) => return,
            // Something accepted: it may be a stand-in that exits any moment, so retry until the
            // deadline rather than failing on the first hit.
            Ok(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    panic!("{addr} still answers; the `dead` managed node is not provably dead");
}

/// A healthy stack: every probe route answers 200 with the shape its caller parses.
///
/// The embedder body is deliberately **combined**. Two callers read the same knob with two different
/// shapes, and the combined body satisfies both:
///
/// * `check_embedder` posts to `JACK_EMBED_URL` **verbatim** and decodes `data[].embedding`
///   (`jack-dynmem::embed::decode_embeddings`);
/// * the SAGE recall step posts to `JACK_EMBED_URL + "/v1/embed"` and deserialises a top-level
///   `{embedding, len}` (`EmbedResponse` in `jack-sage/src/wire.rs`).
///
/// See `jack_embed_url_is_read_as_a_full_endpoint_and_as_a_base` for why one value cannot satisfy
/// both without a body that carries both keys.
fn stack(dim: usize) -> Stub {
    // A drained backlog: every healthy fixture stays quiet, and the WARN case is its own fixture.
    stack_with_backlog(dim, 0, 0.0)
}

/// [`stack`] with the node's held backlog set (#607).
///
/// The backlog is the one field a healthy stack must state and a stale one must shout about, so it
/// is a parameter here rather than a second copy of the whole stub — the routes must stay identical
/// between the two, or a test would be measuring its own fixture.
fn stack_with_backlog(dim: usize, pending: u64, oldest_age_secs: f64) -> Stub {
    let embed_body = json!({
        // The SAGE wire's `EmbedResponse` (`jack-sage/src/wire.rs`).
        "embedding": vec![0.25f64; dim],
        "len": dim,
        // The OpenAI-compatible shape `decode_embeddings` reads.
        "data": [{ "embedding": vec![0.25f64; dim] }],
    })
    .to_string();
    let query_body = json!({
        // `WireQueryResponse`: every field is `#[serde(default)]`, so this is the honest full shape.
        "results": [],
        "total_count": 0,
        "filtered": {
            "by": ["confidence_floor"],
            "confidence_floor": 0.7,
            "hidden_by_confidence_floor": 0,
        },
    })
    .to_string();
    let judge_body = json!({
        // `parse_yes_no_results`: `{results: {id: {p_yes}}}`.
        "results": { "vitals-canary": { "p_yes": 0.97 } },
    })
    .to_string();
    // #607: the node's real `voter` block, field for field as `GET /ready` answers it — the shape
    // was read off a live node, so a renamed field would fail here rather than silently skip.
    let ready_body = json!({
        "status": "ready",
        "voter": {
            "checked": true,
            "running": true,
            "pending_proposed": pending,
            "oldest_proposed_age_seconds": oldest_age_secs,
        },
    })
    .to_string();
    Stub::serve(move |target, body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/ready") {
            (200, ready_body.clone())
        } else if target.contains("/v1/memory/query") {
            (200, query_body.clone())
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (200, judge_body.clone())
        } else {
            (404, json!({ "error": "no stub route" }).to_string())
        }
    })
}

// ---- the scratch tree ------------------------------------------------------------------------

/// One isolated config home plus `HOME`, so `vitals::config_home()` resolves and nothing leaks in
/// from the developer's or CI's own Jack install.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-vitals-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        for dir in ["", "home", "cfg", "cfg/dynmem", "cfg/vitals", "cwd"] {
            std::fs::create_dir_all(root.join(dir)).expect("create scratch dir");
        }
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    /// Write a live session record at `<JACK_CONFIG_DIR>/sessions/<pid>.json` (#293).
    ///
    /// The pid must be RUNNING for the record to count (the registry's own liveness rule), so the
    /// caller passes one — [`std::process::id`] of the test process is alive for the whole run.
    /// `embed` is the `(url, model)` the session supposedly resolved; `None` records a session
    /// with no embedder at all.
    fn session_record(&self, pid: u32, dense: bool, embed: Option<(&str, &str)>) {
        let mut record = json!({
            "pid": pid,
            "sessionId": format!("session-{pid}"),
            "cwd": "/work",
            "startedAt": 1,
            "kind": "interactive",
            "entrypoint": "cli",
            "messagingSocketPath": format!("/tmp/jack-1000/{pid}.sock"),
            "dense": dense,
        });
        if let Some((url, model)) = embed {
            record["embed"] = json!({ "url": url, "model": model });
        }
        let dir = self.cfg().join("sessions");
        std::fs::create_dir_all(&dir).expect("create sessions dir");
        std::fs::write(dir.join(format!("{pid}.json")), record.to_string())
            .expect("write session record");
    }

    /// Write the 32-byte Ed25519 seed the SAGE transport requires, and return its path.
    ///
    /// `read_agent_seed` in `jack-sage/src/wire.rs` never guesses a key location: it reads the path
    /// from `SAGE_AGENT_KEY` and nothing else, so the seed is useless unless `run()` points that
    /// variable at it (see `key_path`). It rejects any length but 32 as a config error, so a
    /// placeholder would be the wrong fixture — a real (if all-zero) seed is required.
    fn agent_key(&self) -> PathBuf {
        let path = self.root.join("sage-agent.key");
        std::fs::write(&path, [0u8; 32]).expect("write agent key");
        path
    }

    /// The seed path `agent_key()` writes, if the test configured a node at all.
    fn key_path(&self) -> PathBuf {
        self.root.join("sage-agent.key")
    }

    /// Seed `<JACK_CONFIG_DIR>/dynmem/chunks.jsonl` — the store `check_embedder` reads the existing
    /// vector width from and `check_transcript_vectors` counts vectors in.
    fn chunks(&self, lines: &[Value]) {
        let body: String = lines.iter().map(|chunk| format!("{chunk}\n")).collect();
        std::fs::write(self.cfg().join("dynmem").join("chunks.jsonl"), body).expect("write chunks");
    }

    /// Seed the binary-identity record `check_binary` compares against
    /// (`<JACK_CONFIG_DIR>/vitals/binary.json`, shape `{dev, ino, version}`).
    fn binary_record(&self, dev: u64, ino: u64) {
        let record = json!({ "dev": dev, "ino": ino, "version": "0.0.0-prior" });
        std::fs::write(
            self.cfg().join("vitals").join("binary.json"),
            record.to_string(),
        )
        .expect("write binary record");
    }

    /// `<JACK_CONFIG_DIR>/sage` — the managed node's data root (`sage_node::sage_home`).
    fn sage_home(&self) -> PathBuf {
        self.cfg().join("sage")
    }

    /// Record a MANAGED node's address in the sentinel `sage_node` owns (#708).
    ///
    /// This is the whole point of gap 1: every default install and every lane leaves
    /// `JACK_SAGE_URL` unset and runs a node Jack started, whose address lives only here. The
    /// `addr` key is the one `managed_node_addr` reads; the product writes more (pid, ports,
    /// attachers), and a fixture that wrote only `addr` would still be honest for a READ-ONLY
    /// vitals run, which is exactly the surface under test.
    fn managed_node(&self, url: &str) {
        std::fs::create_dir_all(self.sage_home()).expect("create sage dir");
        let addr = url
            .trim_end_matches('/')
            .trim_start_matches("http://")
            .to_string();
        std::fs::write(
            self.sage_home().join("jack-node.json"),
            json!({ "addr": addr }).to_string(),
        )
        .expect("write node sentinel");
    }

    /// Record a managed node AND the `judge` block the node writes when it provisions its engine
    /// (#708 layer 4).
    ///
    /// Written as the product writes it (`judge_report_record` in `sage_node.rs`): `mode`, `model`,
    /// `enabled`, and — only for a running gate — `url`. The `model` here is the tag the probe must
    /// ask for, so a fixture that omitted it would still pass while proving nothing about #505.
    fn managed_judge(&self, node_url: &str, judge_url: &str, model: &str) {
        std::fs::create_dir_all(self.sage_home()).expect("create sage dir");
        let addr = node_url
            .trim_end_matches('/')
            .trim_start_matches("http://")
            .to_string();
        std::fs::write(
            self.sage_home().join("jack-node.json"),
            json!({
                "addr": addr,
                "judge": {
                    "mode": "managed-ollama",
                    "model": model,
                    "enabled": true,
                    "device": "cpu",
                    "placement": "cpu",
                    "reason": "test fixture",
                    "url": judge_url,
                },
            })
            .to_string(),
        )
        .expect("write node sentinel with a judge block");
    }

    /// Seed the companion key a default install signs with
    /// (`<sage home>/agents/jack/agent.key`), and NOT the scratch `SAGE_AGENT_KEY`.
    ///
    /// This is deliberate: `env_clear()` in [`Scratch::run`] leaves `SAGE_AGENT_KEY` unset in the
    /// child, so the test only passes if `publish_managed_agent_key` fills it from the managed
    /// home — the behaviour a real default install depends on.
    fn managed_agent_key(&self) {
        let dir = self.sage_home().join("agents").join("jack");
        std::fs::create_dir_all(&dir).expect("create agent key dir");
        std::fs::write(dir.join("agent.key"), [0u8; 32]).expect("write managed agent key");
    }

    /// Run the shipped binary with a **hermetic** environment.
    ///
    /// `env_clear()` is deliberate: the harness process may itself have `JACK_SAGE_URL`,
    /// `JACK_EMBED_URL`, `JACK_JUDGE_URL` or `SAGE_AGENT_KEY` exported, and inheriting any of them
    /// would silently change which checks run. Only this test's own knobs are passed through.
    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
        command
            .args(args)
            .current_dir(self.root.join("cwd"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.home())
            .env("JACK_CONFIG_DIR", self.cfg())
            .stdin(Stdio::null());
        // The wire reads the signing seed from `SAGE_AGENT_KEY` and nowhere else, so a test that
        // seeded one must name it here — `env_clear()` above removes any inherited value.
        let key = self.key_path();
        if key.exists() {
            command.env("SAGE_AGENT_KEY", &key);
        }
        for (key, value) in envs {
            command.env(key, value);
        }
        let out = command.output().expect("run jack vitals");
        Run {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// `jack vitals --json`, parsed. A usage error (the subcommand missing from the binary) fails the
    /// test with the child's stderr, rather than being mistaken for a report.
    fn vitals_json(&self, envs: &[(&str, &str)]) -> (Option<i32>, Value) {
        let run = self.run(&["vitals", "--json"], envs);
        assert!(
            !run.stdout.trim().is_empty(),
            "`jack vitals --json` printed nothing (exit {:?}); stderr: {}",
            run.code,
            run.stderr
        );
        let report: Value = serde_json::from_str(run.stdout.trim()).unwrap_or_else(|err| {
            panic!(
                "`jack vitals --json` did not print one JSON object ({err}); \
                 exit {:?}; stdout: {}; stderr: {}",
                run.code, run.stdout, run.stderr
            )
        });
        (run.code, report)
    }

    /// `jack vitals` (plain mode) — the one-line-per-check rendering.
    fn vitals_text(&self, envs: &[(&str, &str)]) -> (Option<i32>, String) {
        let run = self.run(&["vitals"], envs);
        (run.code, format!("{}\n{}", run.stdout, run.stderr))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

// ---- report helpers --------------------------------------------------------------------------

/// The `checks[]` row for one check id.
fn row<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("report has no `checks` array: {report}"))
        .iter()
        .find(|check| check["check"] == id)
        .unwrap_or_else(|| panic!("no `{id}` check in the report: {report}"))
}

/// The `level` label (`PASS`/`WARN`/`FAIL`/`SKIP`) for one check.
fn level<'a>(report: &'a Value, id: &str) -> &'a str {
    row(report, id)["level"]
        .as_str()
        .unwrap_or_else(|| panic!("`{id}` has no string level: {report}"))
}

/// The `evidence` string for one check — what a FAIL must name.
fn evidence<'a>(report: &'a Value, id: &str) -> &'a str {
    row(report, id)["evidence"]
        .as_str()
        .unwrap_or_else(|| panic!("`{id}` has no string evidence: {report}"))
}

/// Assert the report's own counters agree with its `checks[]` rows, and that the JSON row carries the
/// documented field set (`check`, `expectation`, `level`, `evidence`, `fix`).
///
/// This is the local equivalent of "the report is self-consistent": a counter that disagrees with the
/// rows would make every bench gate that reads `failed` lie about the run.
fn assert_report_is_self_consistent(report: &Value) {
    let checks = report["checks"].as_array().expect("checks array");
    assert_eq!(checks.len(), CHECK_IDS.len(), "registry size changed");
    for check in checks {
        for field in ["check", "expectation", "level", "evidence"] {
            assert!(
                check.get(field).is_some(),
                "row is missing `{field}`: {check}"
            );
        }
        assert!(
            check["check"]
                .as_str()
                .is_some_and(|id| CHECK_IDS.contains(&id)),
            "unknown check id: {}",
            check["check"]
        );
        // `fix` is present as a key, `null` when the expectation declares no fix line.
        assert!(check.get("fix").is_some(), "row is missing `fix`: {check}");
    }
    let count = |want: &str| checks.iter().filter(|check| check["level"] == want).count();
    assert_eq!(
        report["failed"],
        json!(count("FAIL")),
        "`failed` disagrees with the rows"
    );
    assert_eq!(
        report["warned"],
        json!(count("WARN")),
        "`warned` disagrees with the rows"
    );
    assert_eq!(
        report["skipped"],
        json!(count("SKIP")),
        "`skipped` disagrees with the rows"
    );
}

// ---- 1. the healthy stack --------------------------------------------------------------------

/// A healthy stub stack: every check that can pass does, the loopback judge WARNs, nothing FAILs, and
/// the exit code is 0.
///
/// `judge-off-host` is asserted as **WARN**, not PASS, because that is the contract: the check warns
/// when the judge answers from Jack's own host (`is_loopback` in vitals.rs), and a test can only bind
/// a stub on loopback. Claiming a PASS here would be asserting the opposite of the source.
#[test]
fn a_healthy_stub_stack_passes_every_check_and_exits_zero() {
    let scratch = Scratch::new("healthy");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": vec![0.5f32; DIM] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": vec![0.5f32; DIM] }),
    ]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(0), "a healthy stack must not gate: {report}");
    assert_report_is_self_consistent(&report);

    // The exact registry order, so a check silently disappearing from `run_all` is caught.
    let ids: Vec<&str> = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|check| check["check"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, CHECK_IDS, "the registry order or contents changed");

    // #964: one row per check NAME. `run_all` is the whole registry, so a name listed twice is
    // printed, counted and failed twice: `check_count` overstates the run, and a single broken
    // check reads as two failures. The three #957 rows were registered in two comment blocks and
    // the registry grew by SIX — the size assertion above alone cannot see that, because it only
    // compares against a list that was also grown by six.
    let mut names: Vec<&str> = ids.clone();
    names.sort_unstable();
    let before = names.len();
    names.dedup();
    assert_eq!(
        names.len(),
        before,
        "a check name occurs twice in the full registry: {:?}",
        ids
    );

    assert_eq!(level(&report, "node-reachable"), "PASS");
    assert!(
        evidence(&report, "node-reachable").contains("recall_mode=semantic_only"),
        "{}",
        evidence(&report, "node-reachable")
    );

    assert_eq!(level(&report, "embedder-dim"), "PASS");
    assert!(
        evidence(&report, "embedder-dim").contains("matching the store"),
        "a matching width must be reported as matching: {}",
        evidence(&report, "embedder-dim")
    );

    assert_eq!(level(&report, "recall-path"), "PASS");
    assert!(
        evidence(&report, "recall-path").contains("recall_mode=semantic_only"),
        "{}",
        evidence(&report, "recall-path")
    );

    assert_eq!(level(&report, "transcript-vectors"), "PASS");
    assert!(
        evidence(&report, "transcript-vectors").contains("2 of 2 chunk(s) carry a vector"),
        "{}",
        evidence(&report, "transcript-vectors")
    );

    // The stub answers on 127.0.0.1: reachable, but co-located — a WARN, never a PASS.
    assert_eq!(level(&report, "judge-off-host"), "WARN");
    assert!(
        evidence(&report, "judge-off-host").contains("Jack's own host"),
        "{}",
        evidence(&report, "judge-off-host")
    );

    assert_eq!(level(&report, "binary-not-replaced"), "PASS");
    assert!(
        evidence(&report, "binary-not-replaced").contains("identity recorded for the next run"),
        "the first run records the identity: {}",
        evidence(&report, "binary-not-replaced")
    );

    // #968: the pull-hold row, and it must PASS on a fresh home rather than SKIP — an empty fault
    // list is a real, checkable answer ("no domain was cut"), and a row that vanishes when nothing
    // is wrong cannot be told apart from one that was never wired. Its neighbour
    // `lesson-candidate-flood` skips here for the opposite reason: it needs a scope to drown.
    assert_eq!(level(&report, "lesson-pull-incomplete"), "PASS");
    assert!(
        evidence(&report, "lesson-pull-incomplete").contains("read to its end"),
        "an uncut store must say so: {}",
        evidence(&report, "lesson-pull-incomplete")
    );

    assert_eq!(report["failed"], json!(0));
    // Two WARNs, not one: `judge-off-host` as before, plus `dynmem-index` — with the backend now
    // sqlite by default and this install's store unmigrated, that row warns instead of skipping.
    assert_eq!(report["warned"], json!(2));
    // run stays quiet and greppable (`render_line`).
    let (code, text) = scratch.vitals_text(&envs);
    assert_eq!(code, Some(0), "text mode: {text}");
    for id in CHECK_IDS {
        assert!(
            text.contains(id),
            "`{id}` missing from the text report: {text}"
        );
    }
    assert!(
        text.contains("PASS  node-reachable"),
        "a PASS line must be the bare label plus the id: {text}"
    );
    assert!(
        text.contains("vitals: judge-off-host: "),
        "a WARN must be prefixed with `vitals:` so it is greppable: {text}"
    );
    assert!(
        text.contains("fix: point JACK_JUDGE_URL"),
        "a WARN must carry its fix line: {text}"
    );
    // #968: the pull-hold row renders as a plain PASS line — there is no `vitals:` prefix to find,
    // because nothing is held.
    assert!(
        text.contains("PASS  lesson-pull-incomplete"),
        "the uncut store must render its PASS line: {text}"
    );
}

// ---- 2. SKIP is not PASS (#217) ---------------------------------------------------------------

/// With no embedder and no node configured, those checks must report **SKIP** — never PASS — and the
/// exit code must stay 0.
///
/// This is the #217 rule the whole four-outcome design exists for: a check that could not run is not
/// a check that passed. The assertion is on the *label*, which is the thing an operator reads.
#[test]
fn an_unconfigured_install_reports_skip_not_pass() {
    let scratch = Scratch::new("skip");
    // No agent key, no store, no embedder, no node, and NO JUDGE. The judge arm belongs in this
    // list, not outside it: pointing `JACK_JUDGE_URL` at a stub (as an earlier draft did) made the
    // test pass while hiding a real defect — with no judge configured, `judge_config()` falls back
    // to the loopback `DEFAULT_JUDGE_URL`, the probe found nothing there, and the check reported
    // FAIL, so `jack vitals` exited 1 on a healthy fresh install. An unassumed default is a SKIP
    // `JACK_RERANK=skip`: the reranker is declined here, which keeps `libgomp-present` (#859) from
    // being a coin toss. The row reads the HOST's package state through `ldconfig`, so on an image
    // without libgomp it would FAIL a case that asserts nothing fails, and this suite cannot add
    // the package. Declining the tier is what turns a miss into the WARN the row is built to give.
    // The tier is declined explicitly: #76 promoted `JACK_TRANSCRIPT_DENSE` to default-ON, and
    // `dense-tier-engaged` FAILs when the tier is armed with no embedder to build it from — which
    // is precisely the unconfigured install asserted here as skip-not-pass.
    let envs: [(&str, &str); 2] = [("JACK_RERANK", "skip"), ("JACK_TRANSCRIPT_DENSE", "0")];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(0), "a SKIP must not gate: {report}");
    assert_report_is_self_consistent(&report);

    for id in [
        "node-reachable",
        "embedder-dim",
        "recall-path",
        "transcript-vectors",
        "judge-off-host",
        // #708: no sentinel records a managed node here, so there is no managed judge to ask. The
        // row still exists and still SKIPs — the check is in the registry on every install, which
        // is what makes the managed judge visible on the default install at all.
        "managed-judge",
    ] {
        assert_eq!(
            level(&report, id),
            "SKIP",
            "an unconfigured check must be SKIP, not {}: {report}",
            level(&report, id)
        );
    }
    // #708: the SKIP now names BOTH facts — the env is unset AND no managed node is recorded — so
    // an operator can tell "unconfigured" from "configured but broken". Asserting on the old
    // "no node configured" text would pin the very ambiguity this layer removed.
    assert!(
        evidence(&report, "node-reachable").contains("no node to check"),
        "{}",
        evidence(&report, "node-reachable")
    );
    assert!(
        evidence(&report, "node-reachable").contains("JACK_SAGE_URL is unset"),
        "{}",
        evidence(&report, "node-reachable")
    );
    // #293: with no session record either, the SHELL is the reason — the row says so and points
    // at `/vitals` instead of claiming the install has no embedder.
    assert!(
        evidence(&report, "embedder-dim").contains(NO_SESSION_EVIDENCE),
        "{}",
        evidence(&report, "embedder-dim")
    );
    assert!(
        evidence(&report, "embedder-dim").contains("JACK_EMBED_URL/JACK_EMBED_MODEL are unset"),
        "and it may still name the knobs: {}",
        evidence(&report, "embedder-dim")
    );
    // Seventeen SKIPs of nineteen: the other two, `binary-not-replaced` and `memory-mode`, PASS —
    // nothing swapped the binary, and an unset switch is the MANAGED default. Among the skips,
    // `lesson-store-loads` joins because the agent switch is off in this environment — a
    // check that did not run, reported as a skip rather than a pass. `ceilings-clear-route` (#825)
    // joins it for the same reason: with the agent off no ceiling is in play, so there is nothing to
    // compare and a PASS would claim a pair that was never used. `dense-tier-engaged` skips for
    // the same reason: with `JACK_TRANSCRIPT_DENSE` unset no tier is armed, so there is nothing to
    // measure. `language-drift` skips too: a fresh `jack vitals` process runs no session, so there
    // are no guard counters to read (#710). `hook-commands-resolve` (#715) skips on an install that
    // configures no hook at all: there is no command to resolve, and reporting that as a PASS would
    // claim a guard was checked that never existed (#217). `empty-stream` (#725) skips for the same
    // reason: a fresh `jack vitals` process runs no session, so it has no empty-stream counters.
    // `held-backlog` (#607) skips because there is no node to ask — and it must NEVER pass on that,
    // since a backlog nobody could read is exactly the silence #607 was filed about.
    // `gate-verdict-source` and `gate-verdict-rate` (#831) skip with it: both read the same node, so
    // with no node there is no arm to name and no window to count. `forward-intent-consent` (#863)
    // skips for `language-drift`'s reason: a fresh `jack vitals` process has armed no agent, so
    // there are no consent counters to read. `situation-withheld` (#351) skips for the same reason:
    // nothing has voted on a situation-scoped lesson in a fresh process.
    // `dynmem-index` (#861) no longer skips here: since #252 the backend defaults to sqlite, so
    // with an unmigrated store the row WARNs ("no migration has started") rather than skipping on
    // a jsonl backend — one skip out, and one warn added to the two assertions above.
    // `watches` (#298) skips for `language-drift`'s reason — no session, so no resume to report —
    // and it must NEVER pass on that: a silent loss of the watches a killed run was holding is
    // exactly what the record was introduced for.
    // The count therefore stays `libgomp-present`'s 18 plus `watches`, i.e. 19 of TWENTY-ONE (the
    // registry grew by one with #298): `libgomp-present`
    // joins `binary-not-replaced` and `memory-mode` as the third row that reports on an install
    // which configured nothing — it PASSes where the host has the runtime, and WARNs where it does
    // not, because `JACK_RERANK=skip` above has already declined the tier. `settings-profile` (#88)
    // joins them: this install has no profile installed, which is the SKIP the row is built to give.
    // `stop-evidence-armed` (#318) skips for its own reason — with `JACK_REASONING_STOPS` unset
    // nothing writes the store, so there is no file to find and a PASS would claim a wiring this
    // install never armed. That is one more skip, 20.
    // `outcome-feedback` (#369) skips on a fresh home too: no turn has reported yet, so there is
    // no tally file to read — and a PASS on a missing tally would claim the node accepted reports
    // that never left the process. That is 21.
    // `situation-withheld` (#351) is the 22nd skip: a fresh process has voted on no situation-scoped
    // lesson, so there are no live counters to read.
    // `recall-not-refused` (#764) is the 23rd skip: a fresh home has no real-recall ring yet, so
    // there is no history to judge and a PASS would claim recalls were seen that never happened.
    // `lesson-candidate-flood` (#957) is the 24th: a fresh home holds no scope, so no live set can
    // be buried and a PASS would claim a ranking that was never exercised. Its two siblings PASS
    // here rather than skip — an empty fault list and an empty owed list are real, checkable
    // answers ("nothing is broken yet"), which is why only this one moves the count.
    assert_eq!(report["skipped"], json!(24));
    assert_eq!(report["failed"], json!(0));

    // …and the text rendering makes the skip legible as a skip, with its reason.
    let (code, text) = scratch.vitals_text(&envs);
    assert_eq!(code, Some(0), "text mode: {text}");
    assert!(
        text.contains(&format!(
            "SKIP  embedder-dim  not checked: {NO_SESSION_EVIDENCE}"
        )),
        "a SKIP must say what was not checked, and name the shell (#293): {text}"
    );
    assert!(
        !text.contains("PASS  embedder-dim"),
        "SKIP must never read as PASS (#217): {text}"
    );
}

// ---- 3. the injected faults, each naming its cause --------------------------------------------

/// #697: a configured-but-dead node is a FAIL that names the node.
#[test]
fn an_unreachable_node_fails_naming_the_node() {
    let scratch = Scratch::new("node-down");
    scratch.agent_key();
    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let dead = dead_url();
    // #719: prove the port is STILL dead at the moment the binary reads it -- `dead_url` proves
    // only that it was free when chosen, and a stand-in leaked from another fixture (#716) can take
    // it in the milliseconds since. Left unguarded, the injected fault vanishes and the run passes
    // for the wrong reason.
    wait_provably_dead(&dead);
    let envs = [
        ("JACK_SAGE_URL", dead.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a dead node must gate: {report}");
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "node-reachable"), "FAIL");
    let node_evidence = evidence(&report, "node-reachable");
    assert!(
        node_evidence.contains("node unreachable"),
        "the FAIL must say the node is unreachable: {node_evidence}"
    );
    // …and it must name WHICH node, or the operator has to guess.
    assert!(
        node_evidence.contains(&dead),
        "the FAIL must name the configured endpoint `{dead}`: {node_evidence}"
    );

    // The recall path depends on that same node, so it is a FAIL too, and it says so rather than
    // reporting a clean "keyword_only".
    assert_eq!(level(&report, "recall-path"), "FAIL");
    assert!(
        evidence(&report, "recall-path").contains("recall could not be read"),
        "{}",
        evidence(&report, "recall-path")
    );

    let (_, text) = scratch.vitals_text(&envs);
    assert!(
        text.contains("vitals: node-reachable: "),
        "the operator-facing line must be prefixed and named: {text}"
    );
}

/// #109: an unreachable embedder is a FAIL that names the embedder and its URL — distinct from a
/// dead SAGE node, which is the distinction the `EmbeddingUnavailable`/`Transport` split exists for.
#[test]
fn an_unreachable_embedder_fails_naming_the_embedder() {
    let scratch = Scratch::new("embed-down");
    scratch.agent_key();
    let stub = stack(DIM);
    let dead = dead_url();
    // #719: prove the port is STILL dead at the moment the binary reads it -- `dead_url` proves
    // only that it was free when chosen, and a stand-in leaked from another fixture (#716) can take
    // it in the milliseconds since. Left unguarded, the injected fault vanishes and the run passes
    // for the wrong reason.
    wait_provably_dead(&dead);
    let dead_embed = format!("{dead}/v1/embeddings");
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", dead_embed.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a dead embedder must gate: {report}");
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "embedder-dim"), "FAIL");
    let embed_evidence = evidence(&report, "embedder-dim");
    assert!(
        embed_evidence.contains("embedder unreachable"),
        "the FAIL must say the embedder is unreachable: {embed_evidence}"
    );
    assert!(
        embed_evidence.contains(&dead_embed),
        "the FAIL must name the endpoint `{dead_embed}`: {embed_evidence}"
    );
}

/// #705: the dim-blindness behind the Oct 18 regression. A stub returning 8-dim vectors against a
/// store holding 1536-dim ones is a FAIL that names **both** widths — the numbers are the evidence an
/// operator needs to see which side changed.
#[test]
fn an_embedder_width_mismatch_fails_naming_both_widths() {
    let scratch = Scratch::new("width");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] }),
        json!({ "id": "c2", "text": "another chunk", "vec": vec![0.5f32; DIM] }),
    ]);

    // The stub models a swapped-in 8-dim model; the store was built at 1536.
    let stub = stack(8);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a width mismatch must gate: {report}");
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "embedder-dim"), "FAIL");
    let mismatch = evidence(&report, "embedder-dim");
    assert!(
        mismatch.contains("embedder returns 8-dim vectors but the store holds 1536-dim vectors"),
        "the FAIL must name both widths: {mismatch}"
    );
    assert!(
        mismatch.contains(EMBED_MODEL),
        "the FAIL must name the model that answered: {mismatch}"
    );

    // The store's own chunks DO carry vectors, so the transcript check is unaffected: this fixture
    // isolates the width disagreement rather than the missing-vector one.
    assert_eq!(level(&report, "transcript-vectors"), "PASS");
}

/// #603: `recall_path` reports the mode the **client derived from its own env**, not any flag the
/// node puts on the wire.
///
/// `WireQueryResponse::into_envelope` (jack-sage/src/wire.rs) takes `semantic_degraded` as an
/// argument supplied by `HttpSageConfig::semantic_degraded()` (`!embedder_configured`), so it is
/// **synthesised client-side**. A node that *says* `"semantic_degraded": true` in its body cannot
/// make recall look degraded: those keys are not fields of `WireQueryResponse` at all, and serde
/// ignores unknown fields. So this degraded-looking body still reads as `recall_mode=semantic_only`.
///
/// This is the "cannot be faked" half of the check — the node's own honesty is not trusted. The
/// reachable FAIL is the next test, via the one env shape where the two predicates disagree.
#[test]
fn recall_path_derives_the_mode_from_the_env_not_the_wire() {
    let scratch = Scratch::new("degraded-wire");
    scratch.agent_key();
    // Answer the query with a body that claims degradation in every spelling a node might use.
    let query_body = json!({
        "results": [],
        "total_count": 0,
        "filtered": { "by": ["confidence_floor"], "confidence_floor": 0.7,
                      "hidden_by_confidence_floor": 0 },
        "recall_mode": "keyword_only",
        "semantic_degraded": true,
    })
    .to_string();
    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let stub = Stub::serve(move |target, body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/v1/memory/query") {
            (200, query_body.clone())
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (
                200,
                json!({ "results": { "vitals-canary": { "p_yes": 0.97 } } }).to_string(),
            )
        } else {
            (404, "{}".to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "an env-derived semantic mode must not gate: {report}"
    );
    assert_eq!(level(&report, "recall-path"), "PASS");
    assert!(
        evidence(&report, "recall-path").contains("recall_mode=semantic_only"),
        "the mode must come from the configured embedder, not the node's body: {}",
        evidence(&report, "recall-path")
    );
}

/// A whitespace-only `JACK_EMBED_URL` does NOT degrade recall on this node, and the two sides of
/// `check_recall_path` read the knob through two different emptiness tests:
///
/// * the check's gate is `jack_dynmem::embed_config().is_some()`, via `jack_config::first_set`,
///   which filters `!value.is_empty()` and **does not trim** — so `" "` counts as configured;
/// * `HttpSageConfig::from_env` sets `embedder_configured` from `!s.trim().is_empty()`, so the same
///   value counts as **not** configured and recall runs the node's OWN embed step (`/v1/embed`).
///
/// The earlier reading of this state was that the transport then reports `keyword_only` and the
/// check FAILs. It does not: `recall_embed` (#364) falls back to `embed_node`, the node's own embeds
/// answer over the same stub, the lane is not `keyword_only`, and `check_recall_path` PASSes. Pinned
/// here because that is the shipped behaviour — if either predicate starts (or stops) trimming, this
/// test fails and the two sides must be reconciled rather than silently disagreeing.
///
/// `JACK_EMBED_MODEL` must still be set, because `embed_config` requires **both** knobs.
#[test]
fn a_whitespace_embed_url_leaves_recall_on_the_nodes_own_embed_step() {
    let scratch = Scratch::new("degraded-whitespace");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack(DIM);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        // Whitespace only: non-empty to `first_set`, empty after `trim()`.
        ("JACK_EMBED_URL", " "),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    // The gate is still non-zero: `embedder-dim` FAILs, because it posts to the knob verbatim and a
    // space is not a URL. That FAIL is the honest report of a broken knob.
    assert_eq!(code, Some(1), "a whitespace embed URL must gate: {report}");
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "embedder-dim"), "FAIL");
    assert!(
        evidence(&report, "embedder-dim").contains("not an http url"),
        "{}",
        evidence(&report, "embedder-dim")
    );

    // But recall itself is NOT degraded: the node's own `/v1/embed` served it (#364), so the check
    // must report the lane that actually ran rather than claiming a degradation that did not occur.
    assert_eq!(level(&report, "recall-path"), "PASS");
    let recall_evidence = evidence(&report, "recall-path");
    assert!(
        !recall_evidence.contains("keyword_only"),
        "recall ran on the node's embed step, not the text lane: {recall_evidence}"
    );
}

/// The reachable `recall-path` FAIL: the node answers, and answers with an error. The message must
/// name the failure rather than reporting a mode.
#[test]
fn recall_path_fails_and_names_a_node_that_answers_with_an_error() {
    let scratch = Scratch::new("recall-error");
    scratch.agent_key();
    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let stub = Stub::serve(move |target, body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/v1/memory/query") {
            // A non-200 from the query RPC is `SageError::Rejected` — an answered error, not an
            // unreachable node, and the check must say so.
            (
                500,
                json!({ "title": "recall engine unavailable" }).to_string(),
            )
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (
                200,
                json!({ "results": { "vitals-canary": { "p_yes": 0.97 } } }).to_string(),
            )
        } else {
            (404, "{}".to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "an errored recall must gate: {report}");
    assert_eq!(level(&report, "recall-path"), "FAIL");
    let recall_evidence = evidence(&report, "recall-path");
    assert!(
        recall_evidence.contains("recall could not be read"),
        "the FAIL must name the recall read failure: {recall_evidence}"
    );
    assert!(
        recall_evidence.contains("500"),
        "the FAIL must carry the node's status: {recall_evidence}"
    );
}

/// #643: the vitals canary recall must be a valid, **disclosure-bounded** query on an answering node.
///
/// A node holding more committed memories than its disclosure bound refuses an unscoped recall with
/// HTTP 422 `"Too many candidates require authorization; choose a domain, provider, tag, or tighter
/// status filter."` — the issue measured that a non-empty `domain_tag` is the only lever that clears
/// it (`top_k`, `min_confidence`, `provider` and `status_filter=committed` do not). The stub below
/// models exactly that node: an empty `domain_tag` is refused 422, anything else answers 200.
///
/// On the unfixed tree the canary goes out unscoped (`domain_tag: ""`), the node's 422 is swallowed
/// into the `#345` degrade envelope, and both checks FAIL — `node-reachable` with "the query did not
/// run" and `recall-path` with "recall could not be read". With the canary scoped they both PASS on
/// a node that answers.
#[test]
fn the_canary_recall_is_domain_scoped_so_an_answering_node_passes() {
    let scratch = Scratch::new("canary-scoped-422");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let query_body = json!({
        "results": [],
        "total_count": 0,
        "filtered": {
            "by": ["confidence_floor"],
            "confidence_floor": 0.7,
            "hidden_by_confidence_floor": 0,
        },
    })
    .to_string();
    // The exact 422 body the node answered in the issue.
    let too_broad = json!({
        "detail": "Too many candidates require authorization; choose a domain, provider, tag, or \
                   tighter status filter.",
        "status": 422,
        "title": "Recall query too broad",
        "type": "https://sage.dev/errors/422",
    })
    .to_string();
    let judge_body = json!({
        // `parse_yes_no_results`: `{results: {id: {p_yes}}}`.
        "results": { "vitals-canary": { "p_yes": 0.97 } },
    })
    .to_string();
    // The node's real `voter` block, copied from `stack_with_backlog`, so this fixture is the
    // healthy stack plus ONE difference: the disclosure bound on an unscoped recall.
    let ready_body = json!({
        "status": "ready",
        "voter": {
            "checked": true,
            "running": true,
            "pending_proposed": 0,
            "oldest_proposed_age_seconds": 0.0,
        },
    })
    .to_string();
    // Every recall body the node actually received, so the scope is proven on the wire.
    let seen: Arc<std::sync::Mutex<Vec<Value>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let stub = Stub::serve(move |target, body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/ready") {
            (200, ready_body.clone())
        } else if target.contains("/v1/memory/query") {
            let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            recorded.lock().expect("seen lock").push(parsed.clone());
            let scoped = parsed["domain_tag"]
                .as_str()
                .is_some_and(|domain| !domain.is_empty());
            if scoped {
                (200, query_body.clone())
            } else {
                (422, too_broad.clone())
            }
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (200, judge_body.clone())
        } else {
            (404, "{}".to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        level(&report, "node-reachable"),
        "PASS",
        "the node ANSWERED (200 on a scoped canary), so it is reachable: {report}"
    );
    assert_eq!(
        level(&report, "recall-path"),
        "PASS",
        "a scoped canary is answerable, so recall is not degraded: {report}"
    );
    assert_eq!(
        code,
        Some(0),
        "with a scoped canary the stack is healthy: {report}"
    );

    // The scope is proven on the bytes the node RECEIVED, not on the request struct.
    let bodies = seen.lock().expect("seen lock");
    let canary = bodies
        .iter()
        .find(|body| body["query"] == json!("jack vitals canary"))
        .unwrap_or_else(|| panic!("no recall body carried the canary query; bodies: {bodies:?}"));
    assert!(
        canary["domain_tag"]
            .as_str()
            .is_some_and(|domain| !domain.is_empty()),
        "the canary recall must carry a non-empty domain_tag: {canary}"
    );
}

/// #643: a node that answers **with a refusal** is reachable; only a node that does not answer is not.
///
/// The same answering node, but refusing EVERY recall with 422 (no domain clears its bound). The
/// degrade envelope hides that 4xx before the transport arm can see it, so `node-reachable` used to
/// report "node unreachable"/"the query did not run" for a node that plainly answered. It must PASS
/// and NAME the refusal; `recall-path` keeps failing, because recall genuinely is degraded.
#[test]
fn a_node_that_refuses_the_canary_query_is_still_reachable() {
    let scratch = Scratch::new("canary-refused");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let stub = Stub::serve(move |target, body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/v1/memory/query") || target.contains("/v1/memory/hybrid") {
            (
                422,
                json!({
                    "detail": "Too many candidates require authorization; choose a domain, \
                               provider, tag, or tighter status filter.",
                    "status": 422,
                    "title": "Recall query too broad",
                })
                .to_string(),
            )
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (
                200,
                json!({ "results": { "vitals-canary": { "p_yes": 0.97 } } }).to_string(),
            )
        } else {
            (404, "{}".to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (_, report) = scratch.vitals_json(&envs);
    assert_eq!(
        level(&report, "node-reachable"),
        "PASS",
        "the node answered with a 422 refusal, so it is NOT unreachable: {report}"
    );
    let node_evidence = evidence(&report, "node-reachable");
    assert!(
        !node_evidence.contains("node unreachable"),
        "an answering node must not be reported as unreachable: {node_evidence}"
    );
    assert!(
        node_evidence.contains("answered at") && node_evidence.contains("422"),
        "the row must say the node answered and name the refusal: {node_evidence}"
    );

    assert_eq!(
        level(&report, "recall-path"),
        "FAIL",
        "recall genuinely did not run, so recall-path still fails: {report}"
    );
}

/// #705, the Oct 18 shape: chunks on disk, none carrying a vector. That is BM25-only recall, and the
/// message must say so in those terms.
#[test]
fn a_store_of_vectorless_chunks_fails_as_bm25_only() {
    let scratch = Scratch::new("vectorless");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": [] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": [] }),
    ]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a vector-less store must gate: {report}");
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "transcript-vectors"), "FAIL");
    let store_evidence = evidence(&report, "transcript-vectors");
    assert!(
        store_evidence.contains("2 chunk(s) in the store, none carrying a vector"),
        "the FAIL must name how many chunks and that none has a vector: {store_evidence}"
    );
    assert!(
        store_evidence.contains("BM25-only"),
        "the FAIL must name the consequence: {store_evidence}"
    );

    // With no vector in the store there is no width to disagree with, so the embedder check passes
    // and reports the observed width rather than inventing a mismatch.
    assert_eq!(level(&report, "embedder-dim"), "PASS");
    assert!(
        evidence(&report, "embedder-dim").contains("store holds no vectors yet"),
        "{}",
        evidence(&report, "embedder-dim")
    );
}

// ---- 4. the judge ----------------------------------------------------------------------------

/// A judge answering on loopback is a **WARN**, and a WARN does not change the exit code.
///
/// This is the "judge on the laptop CPU" miss: the check can observe that the address is Jack's own
/// host, and cannot observe whether a remote judge has a GPU. So it warns, and CI keeps passing.
#[test]
fn a_loopback_judge_warns_without_changing_the_exit_code() {
    let scratch = Scratch::new("judge-loopback");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a WARN must not gate CI — only a FAIL does: {report}"
    );

    assert_eq!(level(&report, "judge-off-host"), "WARN");
    assert_eq!(report["failed"], json!(0));
    // `dynmem-index` warns alongside it: sqlite is the default backend and this install has not
    // migrated, which is a degrade to name rather than a gate.
    assert_eq!(report["warned"], json!(2));

    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains("Jack's own host"),
        "the WARN must name the co-location: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains("competing for the local CPU"),
        "the WARN must name why it matters: {judge_evidence}"
    );
}

/// An unreachable judge is a FAIL: the check declares the judge *answers*, and it did not.
#[test]
fn an_unreachable_judge_fails_naming_the_judge() {
    let scratch = Scratch::new("judge-down");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let dead = dead_url();
    // #719: prove the port is STILL dead at the moment the binary reads it -- `dead_url` proves
    // only that it was free when chosen, and a stand-in leaked from another fixture (#716) can take
    // it in the milliseconds since. Left unguarded, the injected fault vanishes and the run passes
    // for the wrong reason.
    wait_provably_dead(&dead);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", dead.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "an unreachable judge must gate: {report}");

    assert_eq!(level(&report, "judge-off-host"), "FAIL");
    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains("judge unreachable"),
        "the FAIL must say the judge is unreachable: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains(&format!("{dead}/v1/judge")),
        "the FAIL must name the probe URL: {judge_evidence}"
    );
}

/// #366: on the main route the judge rides the session's gateway, which serves `/v1/messages` and
/// NOT `/v1/judge`. Probing `/v1/judge` there reported a healthy gateway as a FAIL and told the
/// operator to set JACK_JUDGE_URL — advice that would turn off the main-route judge they chose.
///
/// The stub serves the gateway's `/v1/messages` and 404s `/v1/judge`, exactly as the live gateway
/// does. The check must PASS, name the model it rides, and must not offer the JACK_JUDGE_URL fix.
#[test]
fn a_main_route_judge_passes_on_messages_and_never_probes_v1_judge() {
    let scratch = Scratch::new("judge-main-route");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let message_body = json!({
        "type": "message",
        "content": [{
            "type": "tool_use",
            "id": "judge",
            "name": "answer_checks",
            "input": { "vitals-canary": 0.9 },
        }],
    })
    .to_string();
    let stub = Stub::serve(move |target, _body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.starts_with("/v1/messages") {
            (200, message_body.clone())
        } else if target.contains("/v1/memory/query") {
            (200, json!({ "results": [], "total_count": 0 }).to_string())
        } else {
            // No `/v1/judge` route at all — the gateway shape the issue reported.
            (404, json!({ "error": "no stub route" }).to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_BASE_URL", stub.url.as_str()),
        ("JACK_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash-1214"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a main-route judge must not FAIL the run: {report}"
    );
    assert_eq!(level(&report, "judge-off-host"), "PASS");
    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains("judge rides the main route"),
        "the PASS must say the judge rides the main route: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains("deepseek-ai/DeepSeek-V4.1-Flash-1214"),
        "the PASS must name the model the judge rides: {judge_evidence}"
    );
    assert!(
        !judge_evidence.contains("/v1/judge"),
        "the main route must never be probed at /v1/judge: {judge_evidence}"
    );
    // The wrong advice must not survive on the row: JACK_JUDGE_URL would abandon the main route.
    let fix = row(&report, "judge-off-host")["fix"]
        .as_str()
        .unwrap_or_default();
    assert!(
        !fix.contains("JACK_JUDGE_URL"),
        "a main-route PASS must not advise JACK_JUDGE_URL: {fix}"
    );
}

/// #434: a keyed main-route gateway on a LOOPBACK host is the deployment the probe exists for —
/// the key must still be sent and the check still PASS. This is one half of the guard's
/// both-sides proof; the public-host half follows.
#[test]
fn a_keyed_main_route_gateway_on_loopback_still_passes() {
    let scratch = Scratch::new("judge-main-route-key-loopback");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let message_body = json!({
        "type": "message",
        "content": [{
            "type": "tool_use",
            "id": "judge",
            "name": "answer_checks",
            "input": { "vitals-canary": 0.9 },
        }],
    })
    .to_string();
    let stub = Stub::serve(move |target, _body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.starts_with("/v1/messages") {
            (200, message_body.clone())
        } else if target.contains("/v1/memory/query") {
            (200, json!({ "results": [], "total_count": 0 }).to_string())
        } else {
            (404, json!({ "error": "no stub route" }).to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_BASE_URL", stub.url.as_str()),
        ("JACK_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash-1214"),
        ("JACK_API_KEY", "sk-test-not-a-real-key"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a keyed loopback main-route judge must not FAIL the run: {report}"
    );
    assert_eq!(level(&report, "judge-off-host"), "PASS");
    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains("judge rides the main route"),
        "the PASS must say the judge rides the main route: {judge_evidence}"
    );
}

/// #434: the guard's other side — a key about to travel over cleartext http:// to a public host
/// must FAIL before the request is sent, naming the host and stating the key was not sent.
///
/// The public host is RFC 5737 TEST-NET-3 (203.0.113.0/24), a documentation range that is never a
/// real gateway. The guard fires before `http_call` connects, so the test never touches the
/// network; "the key was not sent" in the evidence is the observable proof.
#[test]
fn a_key_about_to_go_over_http_to_a_public_host_fails_without_sending() {
    let scratch = Scratch::new("judge-key-public-http");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let envs = [
        ("JACK_BASE_URL", "http://203.0.113.10:8791"),
        ("JACK_MODEL", "deepseek-ai/DeepSeek-V4.1-Flash-1214"),
        ("JACK_API_KEY", "sk-test-not-a-real-key"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(1),
        "a refused key send must gate the run: {report}"
    );
    assert_eq!(level(&report, "judge-off-host"), "FAIL");
    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains("refusing to send the API key"),
        "the FAIL must say the key was refused: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains("the key was not sent"),
        "the FAIL must state the key was not sent: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains("203.0.113.10"),
        "the FAIL must name the public host: {judge_evidence}"
    );
    assert!(
        !judge_evidence.contains("judge unreachable"),
        "the guard must fire before the probe connects: {judge_evidence}"
    );
}

/// #366: a NAMED JACK_JUDGE_URL still probes `/v1/judge`, and a 404 there is still a FAIL.
///
/// The fix must not have loosened the named-judge arm: that is a separate service with its own
/// route, and a 404 on it is the real "judge is mis-addressed" fault.
#[test]
fn a_named_judge_url_that_404s_still_fails() {
    let scratch = Scratch::new("judge-named-404");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let stub = Stub::serve(move |target, _body| {
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/v1/memory/query") {
            (200, json!({ "results": [], "total_count": 0 }).to_string())
        } else {
            // No `/v1/judge`: a named judge service that does not serve the route.
            (404, json!({ "error": "no stub route" }).to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a 404 named judge must gate: {report}");
    assert_eq!(level(&report, "judge-off-host"), "FAIL");
    let judge_evidence = evidence(&report, "judge-off-host");
    assert!(
        judge_evidence.contains(&format!("{}/v1/judge", stub.url)),
        "the FAIL must name the /v1/judge probe URL: {judge_evidence}"
    );
    assert!(
        judge_evidence.contains("404"),
        "the FAIL must name the HTTP status: {judge_evidence}"
    );
}

// ---- 4b. the held backlog (#607) --------------------------------------------------------------

/// A held backlog past the expectation is a **WARN** that names both numbers — the surface #607
/// said was missing entirely.
///
/// This is the whole point of the row: 609 memories sat in `proposed` for 14 days and no command
/// said so. A WARN (not a FAIL) because a hold is a design choice, not breakage; but a WARN the
/// operator reads, carrying the count, the age, and why nothing clears it on its own.
#[test]
fn a_stale_held_backlog_warns_naming_the_count_and_the_age() {
    let scratch = Scratch::new("held-backlog");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    // 609 rows, 14.4 days — #607's own figures, from a real `/ready` voter block.
    let stub = stack_with_backlog(DIM, 609, 1_242_150.0);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a held backlog is a WARN, not a FAIL — it must not gate CI: {report}"
    );
    assert_report_is_self_consistent(&report);

    assert_eq!(level(&report, "held-backlog"), "WARN");
    let backlog_evidence = evidence(&report, "held-backlog");
    assert!(
        backlog_evidence.contains("609 memories"),
        "the WARN must name the size: {backlog_evidence}"
    );
    assert!(
        backlog_evidence.contains("14d 9h"),
        "the WARN must name the age in the operator's units: {backlog_evidence}"
    );
    assert!(
        backlog_evidence.contains("never re-judges"),
        "the WARN must say why it will not clear itself: {backlog_evidence}"
    );
    assert!(
        row(&report, "held-backlog")["fix"].as_str().is_some(),
        "a WARN must carry a fix line naming the command that drains it: {report}"
    );
}

/// The same install with a drained backlog passes quietly — and still states the number, so an
/// operator reading a PASS can tell "zero held" from "not measured".
#[test]
fn a_drained_held_backlog_passes_and_still_states_the_count() {
    let scratch = Scratch::new("held-backlog-clear");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack_with_backlog(DIM, 0, 0.0);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(0), "a drained backlog must not gate: {report}");
    assert_eq!(level(&report, "held-backlog"), "PASS");
}

// ---- 5. the stale binary ---------------------------------------------------------------------

/// A prior `vitals/binary.json` recording a different `dev`/`ino` than the running binary: the binary
/// was replaced after that run, so this process is no longer what a fresh `jack` would start.
///
/// `check_binary` reports this as a **WARN** (it never FAILs), so the exit code stays 0 while the
/// message names the replacement and both identities. The prior record is built from the *real*
/// identity of `CARGO_BIN_EXE_jack` with the inode nudged by one, so the mismatch is guaranteed
/// rather than depending on a magic number that a real filesystem might collide with.
///
/// Unix-gated because `identity_of` in vitals.rs is: off-unix it returns `None`, which makes the check
/// FAIL ("cannot stat the running binary") rather than compare anything.
#[cfg(unix)]
#[test]
fn a_replaced_binary_warns_naming_the_replacement() {
    let scratch = Scratch::new("stale-binary");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(env!("CARGO_BIN_EXE_jack")).expect("stat the test binary");
        (meta.dev(), meta.ino())
    };

    scratch.binary_record(dev, ino.wrapping_add(1));

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a replaced binary is a WARN, not a FAIL: {report}"
    );

    assert_eq!(level(&report, "binary-not-replaced"), "WARN");
    let binary_evidence = evidence(&report, "binary-not-replaced");
    assert!(
        binary_evidence.contains("the binary was replaced since the last vitals run"),
        "the WARN must name the replacement: {binary_evidence}"
    );
    // Both identities, so an operator can tell which one moved.
    assert!(
        binary_evidence.contains(&format!("was dev {dev}, ino {}", ino.wrapping_add(1))),
        "the WARN must record the PRIOR identity: {binary_evidence}"
    );
    assert!(
        binary_evidence.contains(&format!("now dev {dev}, ino {ino}")),
        "the WARN must record the CURRENT identity: {binary_evidence}"
    );
}

/// The two readings of `JACK_EMBED_URL` in the shipped sources, pinned so a change to either side is
/// noticed.
///
/// `check_embedder` (vitals.rs) POSTs to the knob **verbatim** and decodes `data[].embedding`, i.e. it
/// assumes the documented full endpoint (`http://host:9501/v1/embeddings`, see
/// `jack-dynmem/src/embed.rs`). The SAGE recall step (`HttpSageTransport::embed` in
/// `jack-sage/src/wire.rs`) appends `/v1/embed` to the same knob, i.e. it assumes a **base** URL, and
/// deserialises a top-level `{embedding, len}`. With the documented value, recall's embed step
/// therefore requests `…/v1/embeddings/v1/embed`.
///
/// Both checks pass only because this fixture's stub answers any target containing `embed` with a body
/// carrying **both** shapes. This test exists so that disagreement is recorded rather than discovered
/// by an operator whose embedder a real service has pointed at exactly one of the two paths.
#[test]
fn jack_embed_url_is_read_as_a_full_endpoint_and_as_a_base() {
    let scratch = Scratch::new("embed-url-shape");
    scratch.agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    // Record what the SAGE recall step actually requests.
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let embed_body = json!({
        "embedding": vec![0.25f64; DIM],
        "len": DIM,
        "data": [{ "embedding": vec![0.25f64; DIM] }],
    })
    .to_string();
    let stub = Stub::serve(move |target, body| {
        sink.lock().expect("seen").push(target.to_string());
        if target.contains("embed") {
            (200, embed_body.clone())
        } else if target.contains("/v1/memory/query") {
            (
                200,
                json!({ "results": [], "total_count": 0,
                          "filtered": { "confidence_floor": 0.7 } })
                .to_string(),
            )
        } else if common::is_judge_request(format!("{target}\n{body}")) {
            (
                200,
                json!({ "results": { "vitals-canary": { "p_yes": 0.97 } } }).to_string(),
            )
        } else {
            (404, "{}".to_string())
        }
    });
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(level(&report, "embedder-dim"), "PASS");
    assert_eq!(level(&report, "recall-path"), "PASS");

    let targets = seen.lock().expect("seen").clone();
    assert!(
        targets.iter().any(|t| t == "/v1/embeddings"),
        "`check_embedder` posts to JACK_EMBED_URL verbatim: {targets:?}"
    );
    // …and it must NOT append `/v1/embed` to an endpoint that is already `/v1/embeddings`.
    // That concatenation produced `…/v1/embeddings/v1/embed` (404) on the live wiring, and an
    // empty decisions tier hid it; `normalise_embed_endpoint` in `jack-sage/src/wire.rs` exists
    // precisely to prevent it, so this is a regression guard, not a description.
    assert!(
        !targets.iter().any(|t| t.contains("/v1/embeddings/v1/")),
        "the same knob must not have its path appended twice: {targets:?}"
    );
}

// ---- 5. the MANAGED node (#708 gap 1) --------------------------------------------------------

/// `JACK_SAGE_URL` unset and a healthy managed node recorded in the sentinel: PASS.
///
/// This is the gap the first real lane run exposed. `JACK_SAGE_URL` is unset on every default
/// install and every lane — the node is the one Jack started, and its address lives only in
/// `<JACK_CONFIG_DIR>/sage/jack-node.json`. Before this, both node checks SKIPped on that shape,
/// so a dead managed node was invisible to the one command meant to find it.
///
/// The key is deliberately seeded at the MANAGED path and NOT via `Scratch::agent_key`, so
/// `SAGE_AGENT_KEY` is unset in the child and the signing seed can only come from
/// `publish_managed_agent_key`. A PASS therefore also proves the default install can sign.
#[test]
fn a_managed_node_recorded_in_the_sentinel_is_checked_and_passes() {
    let scratch = Scratch::new("managed-up");
    scratch.managed_agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack(DIM);
    scratch.managed_node(&stub.url);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    // NO `JACK_SAGE_URL`: the whole point of the test.
    let envs = [
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(
        code,
        Some(0),
        "a healthy managed node must not gate: {report}"
    );

    assert_eq!(
        level(&report, "node-reachable"),
        "PASS",
        "the managed node must be checked, not skipped: {report}"
    );
    let node_evidence = evidence(&report, "node-reachable");
    assert!(
        node_evidence.contains("managed node"),
        "the evidence must say WHICH node answered (the managed one): {node_evidence}"
    );
    assert!(
        node_evidence.contains("127.0.0.1"),
        "the evidence must name the recorded address: {node_evidence}"
    );
    // The recall path runs against the same managed node.
    assert_eq!(level(&report, "recall-path"), "PASS");
}

/// The same managed node, with a DEAD recorded address: FAIL and name it — never SKIP.
///
/// The distinction is the whole value of the check: a managed node that is not answering is a
/// regression an operator must act on, and "no node configured" advice would send them looking for
/// a knob that is not the problem.
#[test]
fn a_managed_node_with_a_dead_address_fails_naming_it() {
    let scratch = Scratch::new("managed-down");
    scratch.managed_agent_key();
    let stub = stack(DIM);
    let dead = dead_url();
    scratch.managed_node(&dead);
    // #719: `dead_url` proves the port was free WHEN IT WAS CHOSEN, not that it still is. The
    // sentinel write and the stub build above take milliseconds, and a stand-in leaked from another
    // fixture (#716) can take the port in that window. The recorded node is then no longer dead,
    // `node-reachable` answers, and the run exits 0 -- the reported red, whose report row read
    // "answered at http://127.0.0.1:35027". The sibling heal test closes this same window the same
    // way, for the same reason; here the window decides the EXIT CODE, so it needs the guard at
    // least as much.
    wait_provably_dead(&dead);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a dead managed node must gate: {report}");

    assert_eq!(
        level(&report, "node-reachable"),
        "FAIL",
        "a recorded-but-dead managed node is a FAIL, not a SKIP: {report}"
    );
    let node_evidence = evidence(&report, "node-reachable");
    assert!(
        node_evidence.contains("node unreachable"),
        "the FAIL must say the node is unreachable: {node_evidence}"
    );
    // The `http://` wrapper the sentinel's `addr` is dressed in must not hide the host:port the
    // operator has to check.
    let dead_addr = dead.trim_start_matches("http://");
    assert!(
        node_evidence.contains(dead_addr),
        "the FAIL must name the recorded address `{dead_addr}`: {node_evidence}"
    );
    assert!(
        node_evidence.contains("managed node"),
        "and it must say the node is Jack's own: {node_evidence}"
    );
}

/// A CONFIGURED endpoint (`JACK_SAGE_URL`) with no `SAGE_AGENT_KEY` exported must still PASS.
///
/// The companion key lives at the managed path and `SAGE_AGENT_KEY` is left unset by `env_clear()`,
/// and NO `jack-node.json` sentinel is written — so the run takes the `Configured` arm, not the
/// `Managed` one. That arm used to skip `publish_managed_agent_key` entirely, so every shell that
/// exported `JACK_SAGE_URL` saw `node-reachable` FAIL with "no SAGE agent key" even though the key
/// sits at `sage/agents/jack/agent.key` and the node answers. The evidence still names
/// `JACK_SAGE_URL`, which is what proves the `Configured` arm was exercised.
#[test]
fn a_configured_node_signs_with_the_companion_key_and_passes() {
    let scratch = Scratch::new("configured-agent-key");
    scratch.managed_agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    // `JACK_SAGE_URL` is the only node knob: no `managed_node(...)` sentinel, so `node_target`
    // resolves the `Configured` arm and NOT `Managed`.
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(0), "a configured node must not gate: {report}");

    assert_eq!(
        level(&report, "node-reachable"),
        "PASS",
        "the configured arm must publish the companion key, not FAIL as unusable: {report}"
    );
    let node_evidence = evidence(&report, "node-reachable");
    assert!(
        node_evidence.contains("JACK_SAGE_URL"),
        "the evidence must say WHICH node answered (the configured one): {node_evidence}"
    );
    // The recall path rides the same transport, so it signs with the same published key.
    assert_eq!(
        level(&report, "recall-path"),
        "PASS",
        "recall-path must sign through the configured arm too: {report}"
    );
}

// ---- 6. the dense-off fix names the real cause (#708 gap 2) ----------------------------------

/// A vector-less store with the dense tier OFF must name `JACK_TRANSCRIPT_DENSE` as the cause.
///
/// The shipped fix ("re-run a turn with the embedder reachable") is wrong advice here: the embedder
/// can be perfectly reachable and no vector will ever appear while the tier that writes them is
/// off. Advice that sends an operator to check a working subsystem is worse than none.
#[test]
fn a_vectorless_store_with_the_dense_tier_off_names_the_knob() {
    let scratch = Scratch::new("dense-off");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": [] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": [] }),
    ]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    // `JACK_TRANSCRIPT_DENSE` is an explicit 0, not merely absent: #76 promoted the tier to
    // default-ON, so absent is now the armed lane and the row would take its backfill advice
    // instead of naming the knob this test is about.
    let envs = [
        ("JACK_TRANSCRIPT_DENSE", "0"),
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a vector-less store gates: {report}");
    assert_eq!(level(&report, "transcript-vectors"), "FAIL");

    let fix = row(&report, "transcript-vectors")["fix"]
        .as_str()
        .expect("a FAIL must carry a fix line");
    assert!(
        fix.contains("JACK_TRANSCRIPT_DENSE"),
        "with the dense tier off the fix must NAME the knob: {fix}"
    );
    assert!(
        fix.contains("BM25-only"),
        "and it must say what stays true while the tier is off: {fix}"
    );
    assert!(
        !fix.contains("re-run a turn with the embedder reachable to backfill"),
        "the shipped fix is the wrong advice on this lane: {fix}"
    );
}

/// The same store with the tier ON: the fix is the backfill advice, never the knob.
#[test]
fn a_vectorless_store_with_the_dense_tier_on_names_the_backfill() {
    let scratch = Scratch::new("dense-on");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": [] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": [] }),
    ]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
        ("JACK_TRANSCRIPT_DENSE", "1"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a vector-less store gates: {report}");
    assert_eq!(level(&report, "transcript-vectors"), "FAIL");

    let fix = row(&report, "transcript-vectors")["fix"]
        .as_str()
        .expect("a FAIL must carry a fix line");
    assert!(
        fix.contains("backfill"),
        "with the tier on the vectors are backfillable, and the fix must say so: {fix}"
    );
    assert!(
        !fix.contains("JACK_TRANSCRIPT_DENSE"),
        "with the tier already on, telling the operator to set it is wrong advice: {fix}"
    );
}

/// #801: a partially dense store reports N/M AND where the backfill has got to.
///
/// A bare `1 of 3` cannot distinguish a sweep that is working from one that has never reached a
/// row, which is how a store stuck at 0 of 4733 stayed invisible for weeks. The persisted resume
/// cursor is the observable that answers it.
#[test]
fn a_partly_dense_store_reports_its_progress_row() {
    let scratch = Scratch::new("progress-row");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": [1.0, 0.0] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": [] }),
        json!({ "id": "c3", "text": "the third chunk", "vec": [] }),
    ]);
    // What a finished pass leaves behind: the row it stopped at.
    std::fs::write(scratch.cfg().join("dynmem").join("backfill.cursor"), "3")
        .expect("write cursor");

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
        ("JACK_TRANSCRIPT_DENSE", "1"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a partly dense store warns: {report}");
    assert_eq!(level(&report, "transcript-vectors"), "WARN");
    let evidence = evidence(&report, "transcript-vectors");
    assert!(
        evidence.contains("1 of 3 chunk(s) carry a vector"),
        "the row must report N/M: {evidence}"
    );
    assert!(
        evidence.contains("2 still sparse"),
        "and how far it still has to go: {evidence}"
    );
    assert!(
        evidence.contains("resume cursor at row 3"),
        "and where the backfill resumes: {evidence}"
    );
}

/// The same row with no cursor file: an honest "nothing covered yet", never an error or a zero row
/// dressed up as progress.
#[test]
fn a_partly_dense_store_with_no_cursor_says_nothing_has_run() {
    let scratch = Scratch::new("progress-none");
    scratch.agent_key();
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the first chunk", "vec": [1.0, 0.0] }),
        json!({ "id": "c2", "text": "the second chunk", "vec": [] }),
    ]);

    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
        ("JACK_TRANSCRIPT_DENSE", "1"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "a partly dense store warns: {report}");
    let evidence = evidence(&report, "transcript-vectors");
    assert!(
        evidence.contains("no backfill pass has covered a row yet"),
        "an absent cursor must read as not-yet, not as row 0: {evidence}"
    );
}

// ---- 7. self-heal (#708 layer 4) -------------------------------------------------------------

/// A non-repairable fault stays exactly as measured, even with the switch armed.
///
/// The allowlist is a small closed set. Everything else must be REPORTED, never touched, and the
/// embedder width mismatch is the clearest surviving case: the only remedy is an operator decision
/// — repoint `JACK_EMBED_URL` at the model the store was built with, or rebuild the store — and
/// nothing Jack may do on its own can pick which of those the operator meant.
///
/// This example MOVED once already. It used to be the vector-less store, which was advice until
/// #708 armed the dense tier's own backfill; that check is now ON the allowlist, so using it here
/// would assert the opposite of the product's behaviour. The test is about an *unrepairable* fault,
/// so it has to name one the allowlist has never held.
#[test]
fn an_armed_run_leaves_a_non_repairable_fault_untouched() {
    let scratch = Scratch::new("heal-advice");
    scratch.agent_key();
    // Chunks that DO carry vectors, so `transcript-vectors` passes and cannot be the thing healed:
    // the armed run must act on nothing here, and a repairable check failing in the background
    // would hide whether the untouched row was really untouched.
    scratch.chunks(&[
        json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] }),
        json!({ "id": "c2", "text": "another chunk", "vec": vec![0.5f32; DIM] }),
    ]);

    // The stub models a swapped-in 8-dim model while the store was built at DIM.
    let stub = stack(8);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    let envs = [
        ("JACK_SAGE_URL", stub.url.as_str()),
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_JUDGE_URL", stub.url.as_str()),
        ("JACK_SELF_HEAL", "1"),
    ];

    let (code, report) = scratch.vitals_json(&envs);
    assert_eq!(code, Some(1), "the fault still gates: {report}");

    // Untouched means untouched: same FAIL, same evidence, and its fix line still present.
    assert_eq!(
        level(&report, "embedder-dim"),
        "FAIL",
        "an armed run must not heal a check outside the allowlist: {report}"
    );
    assert!(
        evidence(&report, "embedder-dim")
            .contains("embedder returns 8-dim vectors but the store holds"),
        "the evidence must be the measurement, not a repair claim: {}",
        evidence(&report, "embedder-dim")
    );
    assert!(
        row(&report, "embedder-dim")["fix"].is_string(),
        "the operator still gets the exact fix command: {report}"
    );

    // And no heal line was printed for it: the `vitals: healed` prefix is the promise, and only an
    // allowlisted repair may make it.
    let (_, text) = scratch.vitals_text(&envs);
    assert!(
        !text.contains("vitals: healed"),
        "no heal line may be printed for a non-repairable fault: {text}"
    );
}

/// A `sage-gui serve` stand-in that ANSWERS, unlike the hold-open fixtures elsewhere: it replies to
/// the recall route so a re-run check can reach PASS.
///
/// `version` is answered and the process exits, because the product probes the binary that way to
/// decide whether a start is an upgrade (#695); a stand-in that answered only `serve` would hang the
/// start path. This mirrors `embed_tier_wiring.rs`'s `FAKE_NODE`, narrowed to the routes vitals
/// needs.
const ANSWERING_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket, sys
if "version" in sys.argv[1:]:
    print("sage-gui v11.25.12 (stand-in)")
    raise SystemExit(0)
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
query = json.dumps({"results": [], "total_count": 0,
                    "filtered": {"by": ["confidence_floor"], "confidence_floor": 0.7,
                                 "hidden_by_confidence_floor": 0}}).encode()
judge = json.dumps({"results": {"vitals-canary": {"p_yes": 0.97}}}).encode()
embed = json.dumps({"embedding": [0.25] * 1536, "len": 1536,
                    "data": [{"embedding": [0.25] * 1536}]}).encode()
while True:
    try:
        c, _ = s.accept()
    except OSError:
        continue
    try:
        head = c.recv(65536)
    except OSError:
        c.close()
        continue
    line = head.split(b"\r\n", 1)[0]
    parts = line.split(b" ")
    path = parts[1] if len(parts) > 1 else b"/"
    if b"/v1/memory/query" in path:
        status, body = b"200 OK", query
    elif b"/v1/judge" in path:
        status, body = b"200 OK", judge
    elif b"/v1/embed" in path:
        status, body = b"200 OK", embed
    else:
        status, body = b"404 Not Found", b"{}"
    c.sendall(b"HTTP/1.1 " + status + b"\r\nContent-Type: application/json\r\nContent-Length: "
              + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
    c.close()
"#;

/// Behind `JACK_SELF_HEAL=1`, a dead managed node is RESPAWNED and the check flips to PASS.
///
/// The repair goes through `sage_node::ensure()` — the same lifecycle a session uses — against
/// `JACK_SAGE_BIN` pointing at [`ANSWERING_NODE`]. The assertions are the two facts the feature
/// promises: the `vitals: healed` line was printed, and the reported row is PASS (a healed check is
/// reported at its post-repair level, because the re-run is the confirmation).
#[test]
fn an_armed_run_respawns_a_dead_managed_node_and_the_check_passes() {
    let scratch = Scratch::new("heal-respawn");
    scratch.managed_agent_key();
    scratch.chunks(&[json!({ "id": "c1", "text": "a chunk", "vec": vec![0.5f32; DIM] })]);
    let bin = write_executable(&scratch.root.join("sage-gui"), ANSWERING_NODE);

    // The managed node is recorded but DEAD: the first check is a FAIL, which is the trigger.
    let dead = dead_url();
    scratch.managed_node(&dead);
    // #719: the sentinel and stub above take milliseconds, so prove the port is STILL dead at the
    // moment the binary reads it. Without this a leaked stand-in that took the port in between
    // turned the "dead" node live and the run reported PASS with nothing to heal.
    wait_provably_dead(&dead);
    let stub = stack(DIM);
    let envs = [
        // No `JACK_SAGE_URL`: the managed path is the one under test.
        ("JACK_SAGE_BIN", bin.to_str().expect("bin path")),
        // NO `JACK_EMBED_URL`/`JACK_EMBED_MODEL` on purpose. `recall-path` and
        // `transcript-vectors` are node-dependent, and `run_all()` measures every check BEFORE
        // `heal_failures` runs — so on a dead managed node they would be recorded as FAIL from the
        // pre-repair observation and would gate the run even after the node was back. Self-heal's
        // permission is one repair tied to ONE check, so leaving those checks unconfigured (SKIP)
        // is the honest way to isolate the repair being tested from a measurement ordering that is
        // by design.
        // The tier is armed on the node, not over `JACK_EMBED_URL`, so with no embedder in the env
        // `dense-tier-engaged` (#714) would FAIL on its own and spend the very gate this test is
        // measuring. #76 made it default-ON; declining it restores the pre-promotion run shape.
        ("JACK_TRANSCRIPT_DENSE", "0"),
        // A loopback judge is a WARN, and a WARN does not gate.
        ("JACK_JUDGE_URL", stub.url.as_str()),
        ("JACK_SELF_HEAL", "1"),
        // The node's own cgroup scope needs `systemd-run`; the guarantee is irrelevant to this
        // test and a missing binary is a NAMED fallback, but opting out keeps the run honest about
        // what is being measured (the repair, not #603).
        ("JACK_SAGE_NODE_NO_SCOPE", "1"),
        // No judge provisioning: this test is about the node, and the gate's install routes would
        // be minutes of stand-in traffic for nothing.
        ("JACK_SAGE_MEMORY_GATE", "0"),
    ];

    let (code, text) = scratch.vitals_text(&envs);
    assert!(
        text.contains("vitals: healed the managed SAGE node"),
        "the repair must be logged in the `vitals: healed …` shape; text:\n{text}"
    );
    assert!(
        text.contains("node-reachable is now PASS"),
        "the heal line must report the CONFIRMATION, not the attempt; text:\n{text}"
    );
    // The reported row is PASS *in the same run*, because the repair re-ran the check and that is
    // the evidence. It must be asserted here and not by a second `jack vitals`: `ensure()` makes
    // this process an ATTACHER, and `detach_on_exit` stops the last attacher out — so the node this
    // run just started is stopped as it exits, and a second run would correctly find no managed
    // node at all. Within the run that healed it, the check flipped to PASS.
    assert!(
        text.contains("PASS  node-reachable"),
        "a respawned managed node must report PASS in the run that healed it; text:\n{text}"
    );
    assert!(
        !text.contains("FAIL  node-reachable"),
        "the FAIL row must be replaced by the post-repair result; text:\n{text}"
    );
    // The exit code follows the repaired report: the fault that gated the run is gone.
    assert_eq!(code, Some(0), "a healed run must not gate; text:\n{text}");
}

/// Behind `JACK_SELF_HEAL=1` with the dense tier armed, a vector-less store is BACKFILLED and
/// `transcript-vectors` flips to PASS in the same run.
///
/// The repair embeds through the tier's own write path (`jack_dynmem::set_vector`), which **appends
/// a superseding line** instead of rewriting the row. That is why this test is the one that pins
/// `count_chunks`'s last-wins counting: a raw line tally would see four lines with two vectors after
/// this backfill — WARN, never PASS — and would report a fully-dense store as still half-sparse.
#[test]
fn an_armed_run_backfills_vectorless_chunks_and_the_check_passes() {
    let scratch = Scratch::new("heal-backfill");
    // Two sparse-only rows: the exact shape `transcript-vectors` FAILs on.
    scratch.chunks(&[
        json!({ "id": "c1", "text": "the fold decided about the tail budget", "vec": [] }),
        json!({ "id": "c2", "text": "the judge runs in its own scope", "vec": [] }),
    ]);

    // An embedder that answers one vector PER INPUT. A batch backfill reads one vector per text in
    // input order, so a stub with a single canned vector would be refused as a count mismatch —
    // which is the honest behaviour, and not what this test is measuring.
    let embedder = Stub::serve(|target, body| {
        if !target.contains("embed") {
            return (404, json!({ "error": "no stub route" }).to_string());
        }
        let inputs = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|parsed| parsed["input"].as_array().map(Vec::len))
            .unwrap_or(1);
        let data: Vec<Value> = (0..inputs)
            .map(|_| json!({ "embedding": vec![0.25f64; DIM] }))
            .collect();
        (200, json!({ "data": data }).to_string())
    });
    let embed_url = format!("{}/v1/embeddings", embedder.url);

    let envs = [
        ("JACK_EMBED_URL", embed_url.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        // The tier the repair requires. With it off every write stays sparse by design.
        ("JACK_TRANSCRIPT_DENSE", "1"),
        ("JACK_SELF_HEAL", "1"),
        // NO `JACK_JUDGE_URL`: this stub 404s every non-embed route, so configuring a judge here
        // would turn `judge-off-host` into a FAIL that gates the run and the exit-code assertion
        // below would be measuring the judge instead of the repair. Unset, the judge check is a
        // SKIP — the honest isolation, the same way the respawn test leaves node checks out.
    ];

    let (code, text) = scratch.vitals_text(&envs);
    assert!(
        text.contains("vitals: healed the transcript store's missing vectors"),
        "the repair must be logged in the `vitals: healed …` shape; text:\n{text}"
    );
    assert!(
        text.contains("transcript-vectors is now PASS"),
        "the heal line must report the CONFIRMATION, not the attempt; text:\n{text}"
    );
    assert!(
        text.contains("PASS  transcript-vectors"),
        "the reported row must be the post-repair result; text:\n{text}"
    );
    assert!(
        !text.contains("FAIL  transcript-vectors"),
        "the FAIL row must be replaced by the post-repair result; text:\n{text}"
    );

    // The store really gained vectors — the repair is a write, not a claim.
    let store = std::fs::read_to_string(scratch.cfg().join("dynmem").join("chunks.jsonl"))
        .expect("read the store back");
    let dense_rows = store
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["vec"].as_array().is_some_and(|vec| !vec.is_empty()))
        .count();
    assert_eq!(
        dense_rows, 2,
        "both chunks must carry a vector on disk; store:\n{store}"
    );

    assert_eq!(code, Some(0), "a healed run must not gate; text:\n{text}");
}

/// Behind `JACK_SELF_HEAL=1`, a backfill whose embedder is down is **fail-open**: it reports why it
/// did not heal, writes nothing, and never corrupts the store.
///
/// The one attempt is spent (that is the budget rule), so this is also the pin that an armed run
/// cannot loop on a broken embedder: the rows are exactly the rows that were there before.
#[test]
fn a_backfill_with_a_dead_embedder_writes_nothing_and_reports_the_failure() {
    let scratch = Scratch::new("heal-backfill-down");
    let seeded = [
        json!({ "id": "c1", "text": "the fold decided about the tail budget", "vec": [] }),
        json!({ "id": "c2", "text": "the judge runs in its own scope", "vec": [] }),
    ];
    scratch.chunks(&seeded);
    let before = std::fs::read_to_string(scratch.cfg().join("dynmem").join("chunks.jsonl"))
        .expect("read the seeded store");

    let dead = dead_url();
    // #719: prove the port is STILL dead at the moment the binary reads it -- `dead_url` proves
    // only that it was free when chosen, and a stand-in leaked from another fixture (#716) can take
    // it in the milliseconds since. Left unguarded, the injected fault vanishes and the run passes
    // for the wrong reason.
    wait_provably_dead(&dead);
    let envs = [
        // Configured but unreachable: the tier resolves, and every embed fails.
        ("JACK_EMBED_URL", dead.as_str()),
        ("JACK_EMBED_MODEL", EMBED_MODEL),
        ("JACK_TRANSCRIPT_DENSE", "1"),
        ("JACK_SELF_HEAL", "1"),
    ];

    let (code, text) = scratch.vitals_text(&envs);
    assert!(
        text.contains("vitals: healed the transcript store's missing vectors"),
        "the attempt must still be logged, so an operator sees it was tried; text:\n{text}"
    );
    assert!(
        text.contains("transcript-vectors is now FAIL"),
        "the line must report the check's real post-attempt level; text:\n{text}"
    );
    assert!(
        text.contains("attempt failed:"),
        "a failed attempt must name its reason (#322: never silently); text:\n{text}"
    );
    assert_eq!(
        code,
        Some(1),
        "nothing was repaired, so the FAIL still gates; text:\n{text}"
    );

    // Fail-open means the store is untouched, not truncated, and not half-written.
    let after = std::fs::read_to_string(scratch.cfg().join("dynmem").join("chunks.jsonl"))
        .expect("read the store back");
    assert_eq!(
        after, before,
        "a failed backfill must write nothing at all; store:\n{after}"
    );
}

/// Behind `JACK_SELF_HEAL=1`, an unreachable managed judge is RESTARTED through the node's own
/// route, and the check flips to PASS (#708 layer 4, repair 1).
///
/// The fault is injected where the product records it: the sentinel's `judge.url` names an engine
/// that has died, while the node itself is healthy. The repair is the node's `start-ollama` route —
/// the same route a session uses, which is what places the engine in the node's own scope rather
/// than the session's — so the stub answers that route with its OWN address and then serves a loaded
/// model on the chat route `probe_judge` asks.
///
/// Both assertions matter. The `vitals: healed` line is the action; the PASS row is the
/// CONFIRMATION, and a repair that ran but could not be confirmed is `Attempted`, not `Healed` — so
/// asserting only the log line would pass on a restart that fixed nothing.
#[test]
fn an_armed_run_restarts_an_unreachable_managed_judge_and_the_check_passes() {
    let scratch = Scratch::new("heal-judge");
    scratch.managed_agent_key();

    // A dead address is the fault the check exists to catch, injected in the sentinel because that
    // is where the product records the engine it provisioned.
    //
    // `dead_url()` is taken AFTER the stub is bound, not before: it picks a free port by binding and
    // closing, so if it ran first the OS could hand that very port to the stub — and the injected
    // fault would silently vanish while the test still passed for the wrong reason.
    let stub = Stub::serve_with_url(|target, _body, own| {
        if target.contains("start-ollama") {
            // The route reports the endpoint the engine came back on (#509): here, itself.
            (200, json!({ "url": own }).to_string())
        } else if target.contains("/v1/chat/completions") {
            // Exactly what `probe_judge` reads: a non-empty `choices`.
            (
                200,
                json!({ "choices": [{ "message": { "content": "Y" } }] }).to_string(),
            )
        } else if target.contains("/v1/embed") {
            // The node's OWN embed step, which recall runs when no `JACK_EMBED_URL` is set (this
            // test sets none, so that `embedder-dim` and friends SKIP). `node-reachable` is a
            // RECALL probe, so a 404 here fails it — measured on a healthy node, which would then
            // spend self-heal's one repair on the node and blur what this test proves.
            //
            // `EmbedResponse` in `jack-sage/src/wire.rs`: `{embedding, len}`. `len` is
            // `Option<u64>` and `embedding_provider` is `#[serde(default)]`, so the pair is the
            // honest full shape and the provider stamp may be left to the node.
            (
                200,
                json!({ "embedding": vec![0.25f64; DIM], "len": DIM }).to_string(),
            )
        } else if target.contains("/v1/memory/query") {
            // The same full `WireQueryResponse` shape `stack` serves, deliberately: `node-reachable`
            // must PASS here, or self-heal would spend its ONE repair on the node instead of the
            // judge and this test would prove nothing about the judge.
            (
                200,
                json!({
                    "results": [],
                    "total_count": 0,
                    "filtered": {
                        "by": ["confidence_floor"],
                        "confidence_floor": 0.7,
                        "hidden_by_confidence_floor": 0,
                    },
                })
                .to_string(),
            )
        } else {
            (404, json!({ "error": "no stub route" }).to_string())
        }
    });
    let dead = dead_url();
    // #719: prove the port is STILL dead at the moment the binary reads it -- `dead_url` proves
    // only that it was free when chosen, and a stand-in leaked from another fixture (#716) can take
    // it in the milliseconds since. Left unguarded, the injected fault vanishes and the run passes
    // for the wrong reason.
    wait_provably_dead(&dead);
    scratch.managed_judge(&stub.url, &dead, "sage-memory-judge:test");

    let envs = [
        // NO `JACK_SAGE_URL` and NO `JACK_JUDGE_URL`. The managed node and the managed judge are
        // the two things under test, and an operator-named judge would make `managed-judge` SKIP.
        ("JACK_SELF_HEAL", "1"),
        // No embedder on purpose: `embedder-dim`, `recall-path` and `transcript-vectors` then SKIP,
        // so the judge is the only row that can gate. Self-heal's permission is ONE repair tied to
        // ONE check, and a second configured check failing from the same dead engine would blur
        // which repair this test proved.
        // The effect of #76 here is sharper still: `dense-tier-engaged` FAILs on an armed tier
        // with no embedder, and `run_all()` measures before `heal_failures`, so it would sit among
        // the FAILs self-heal is allowed to repair and compete with the judge repair. Declining the
        // tier keeps the judge the single gating row.
        ("JACK_TRANSCRIPT_DENSE", "0"),
    ];

    let (code, text) = scratch.vitals_text(&envs);
    assert!(
        text.contains("vitals: healed the managed judge"),
        "the repair must be logged in the `vitals: healed …` shape; text:\n{text}"
    );
    assert!(
        text.contains("managed-judge is now PASS"),
        "the heal line must report the CONFIRMATION, not the attempt; text:\n{text}"
    );
    assert!(
        text.contains("PASS  managed-judge"),
        "a restarted managed judge must report PASS in the run that healed it; text:\n{text}"
    );
    assert!(
        !text.contains("FAIL  managed-judge"),
        "the FAIL row must be replaced by the post-repair result; text:\n{text}"
    );
    // The exit code follows the repaired report: the fault that gated the run is gone.
    assert_eq!(code, Some(0), "a healed run must not gate; text:\n{text}");
}

// ---- 8. a standalone run judges the SESSION's config, not the caller's (#293) ------------------

/// The reported false FAIL: a bare shell (docker exec, none of the launcher's env) next to a live
/// session that has an embedder must never FAIL `dense-tier-engaged`.
///
/// The launcher exports `JACK_EMBED_*` into the session process only, so a standalone run saw no
/// embedder and reported "no tier can be built at all" on a perfectly healthy lane. The session's
/// record now carries the resolved config, and the standalone run reads it.
///
/// The row must SKIP, not PASS: the counters are per-process, so this run has measured nothing
/// (#217). The point under test is the FAIL becoming a skip *because* the record was read — the
/// embedder it names is a live stub, so a `check_embedder` probe over the same record also answers,
/// which is what makes this "the session's config" rather than a lucky default.
#[test]
fn an_empty_env_beside_a_session_record_never_fails_the_dense_row() {
    let scratch = Scratch::new("session-config");
    let stub = stack(DIM);
    let embed_url = format!("{}/v1/embeddings", stub.url);
    // The session this shell is standing next to. Its pid is this test process: alive all run.
    scratch.session_record(std::process::id(), true, Some((&embed_url, EMBED_MODEL)));

    // A caller env with no `JACK_EMBED_*` and no `JACK_TRANSCRIPT_DENSE`. `JACK_RERANK` is the one
    // knob set: declining the tier keeps the HOST's own libgomp package state (#859) from being the
    // thing that decides this test's exit code.
    let envs: [(&str, &str); 1] = [("JACK_RERANK", "skip")];
    let (code, report) = scratch.vitals_json(&envs);

    assert_eq!(
        level(&report, "dense-tier-engaged"),
        "SKIP",
        "a bare shell beside a configured session must not FAIL the dense row (#293): {report}"
    );
    let dense_evidence = evidence(&report, "dense-tier-engaged");
    assert!(
        dense_evidence.contains("no session in this process"),
        "the skip must be the unmeasured one, not the no-embedder one: {dense_evidence}"
    );
    // The record's embedder was really used: the probe over it answered rather than skipping as
    // "no embedder configured".
    assert_ne!(
        level(&report, "embedder-dim"),
        "SKIP",
        "the recorded embedder must be probed, not skipped: {report}"
    );
    assert_ne!(
        level(&report, "embedder-dim"),
        "FAIL",
        "and it must answer at the recorded address: {report}"
    );
    // Nothing FAILs at all on this healthy pairing.
    assert_eq!(
        report["failed"],
        json!(0),
        "a bare shell must not gate: {report}"
    );
    assert_eq!(code, Some(0), "no FAIL must mean no exit 1: {report}");
}

/// The mirror case: a bare caller with NO session record to read must SKIP and name the shell —
/// never FAIL on the caller's own environment.
///
/// With `JACK_TRANSCRIPT_DENSE` unset the tier is armed by default (#76) and there is no embedder
/// in sight, which is exactly the state that used to FAIL.
#[test]
fn an_empty_env_with_no_session_record_skips_and_names_the_shell() {
    let scratch = Scratch::new("no-session-config");
    // Same guard as the sibling: only the reranker is declined, so every env-dependent row is
    // judged from a bare caller's shell exactly as the issue's report was produced.
    let envs: [(&str, &str); 1] = [("JACK_RERANK", "skip")];

    let (code, report) = scratch.vitals_json(&envs);

    assert_eq!(
        level(&report, "dense-tier-engaged"),
        "SKIP",
        "with no session config the row must skip, not fail: {report}"
    );
    assert!(
        evidence(&report, "dense-tier-engaged").contains(NO_SESSION_EVIDENCE),
        "the skip must name the bare shell: {}",
        evidence(&report, "dense-tier-engaged")
    );
    assert_eq!(code, Some(0), "a bare shell must not gate: {report}");

    // The same words reach the operator in text mode, with the pointer to `/vitals`.
    let (code, text) = scratch.vitals_text(&[]);
    assert_eq!(code, Some(0), "text mode: {text}");
    assert!(
        text.contains("this shell lacks the session's embedder config"),
        "the reason must be in the rendered line: {text}"
    );
    assert!(
        text.contains("run /vitals inside a session"),
        "and must point at the in-session route: {text}"
    );
}
