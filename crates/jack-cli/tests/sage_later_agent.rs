//! #260 (§148 §5.2): a later session joins the SAME brain without re-running setup.
//!
//! The operator ruling is **one key per user** (#238): every Jack session of a user signs as the
//! same agent id. "A later agent" is therefore a later SESSION of the same identity — there is no
//! second key, nothing to copy, and no config edit. The board is keyed by that agent id, so work
//! addressed to the identity is visible to every session of it.
//!
//! What this file asserts against the shipped binary:
//!
//! 1. a fresh `jack --dump-tasks` starts Jack's node (live pid, this jack recorded as an attacher)
//!    and mints exactly ONE identity: `<home>/sage/agents/jack/agent.key`, 32 bytes, mode 0600
//!    (#335: `<home>/sage/agent.key` is now the node's own Root key, minted by the node);
//! 2. session A (`jack --sage-board`) attaches/starts the brain and reads the board carrying the
//!    task addressed to the shared id;
//! 3. session B, later and WITHOUT re-running setup, attaches to the SAME node (the sentinel pid
//!    is unchanged and both jacks are attachers) and renders that same task; B's request carries
//!    the SAME `X-Agent-Id` as A; the key file is byte-identical and NO second key exists anywhere
//!    under the config home; B says once, on one line, that it joined the running brain;
//! 4. the last attacher's exit stops the node and removes the sentinel (#218).
//!
//! ## Why A is held open
//!
//! The node stops when the LAST attacher exits (#218), so a sequential A-then-B run would tear the
//! brain down between them. The stand-in node therefore HOLDS every board read until the test
//! writes a release file: A stays attached, B attaches beside it, and both complete together. The
//! hold is the assertion's mechanism, not latency hiding.
//!
//! ## What is NOT expressible on the shipped wire
//!
//! `sage_task` (the kanban create) is deliberately NOT implemented on the live transport — the
//! write route is not part of the captured wire and Jack refuses to invent one (#185, see
//! `crates/jack-sage/src/wire.rs`). So this test cannot have A CREATE a task through the CLI; it
//! seeds the task under the shared identity (what a task already addressed to that id looks like)
//! and measures that BOTH sessions of the identity reach it. A's `--sage-board` create step is a
//! loud, honest error, which is the existing contract this test preserves.
//!
//! The stand-in answers the board read and accepts a write-shaped POST; the real bundled node is
//! not exercised (same limit #259 declared). The negative control
//! `stand_in_node_keys_the_board_on_the_agent_header` proves the stub keys the board on
//! `X-Agent-Id` and returns an empty board when nothing is addressed to the caller.

mod common;

use common::write_executable;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in.
///
/// * binds the REST address Jack chose and serves each connection on its own thread, so two
///   sessions can be held at once;
/// * answers `GET /v1/memory/tasks` with the tasks seeded for the request's `X-Agent-Id`;
/// * when `JACK260_RELEASE` is set, HOLDS every board read until that file exists (keeps A attached
///   while B joins);
/// * accepts a write-shaped `POST` and stores its content under the submitting id (the current wire
///   never sends one — see the module docs);
/// * appends one line per HTTP request — `METHOD PATH X-Agent-Id` — to `JACK260_RECORD`; a bare
///   liveness connection with no request line is not a request and is not recorded (the bound
///   address goes to `JACK260_ADDR` for the negative control).
const STAND_IN_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket, threading, time

def read_json(path):
    try:
        with open(path) as f:
            return json.load(f)
    except Exception:
        return {}

addr = os.environ.get("REST_ADDR", "127.0.0.1:0")
host, _, port = addr.rpartition(":")
seed_path = os.environ.get("JACK260_SEED", "")
record_path = os.environ.get("JACK260_RECORD", "")
addr_path = os.environ.get("JACK260_ADDR", "")
release_path = os.environ.get("JACK260_RELEASE", "")
created = {}

def wait_release():
    if not release_path:
        return
    deadline = time.time() + 60
    while not os.path.exists(release_path) and time.time() < deadline:
        time.sleep(0.02)

def log_err(msg):
    # The node's stderr is Stdio::null() in sage_node.rs, so an exception here is INVISIBLE to
    # the test and the response reads as a zero-byte close ("no header terminator"). Persist the
    # server-side reason beside the request record instead; the test prints it on failure.
    try:
        if record_path:
            with open(record_path + ".err", "a") as f:
                f.write(msg.rstrip() + "\n")
    except Exception:
        pass

def handle(c):
    try:
        c.settimeout(10)
        req = b""
        while b"\r\n\r\n" not in req:
            chunk = c.recv(4096)
            if not chunk:
                break
            req += chunk
        head, _, body = req.partition(b"\r\n\r\n")
        lines = head.split(b"\r\n")
        request_line = lines[0].decode("latin-1").split(" ") if lines else []
        # A bare TCP liveness probe (`addr_answers` in sage_node.rs opens a socket and drops it)
        # carries NO request line. It is not an HTTP request and must not be recorded: logging the
        # connection as an id-less request made the shared-identity assertion read `<none>` on
        # correct product behaviour.
        if len(request_line) < 2 or not request_line[0]:
            # Expected for a bare liveness probe; logged (not recorded as a request) so a
            # zero-byte close can be told apart from an exception below. Log the REQUEST LINE
            # only: header bytes are never diagnostic here, and this file is printed into a CI
            # trace, so the write site must not carry anything header-shaped.
            log_err("NOREQ first_line=%r headers=%d" % (lines[0][:120], max(len(lines) - 1, 0)))
            return
        method, path = request_line[0], request_line[1]
        headers = {}
        for line in lines[1:]:
            if b":" in line:
                k, _, v = line.partition(b":")
                headers[k.strip().lower().decode("latin-1")] = v.strip().decode("latin-1")
        agent = headers.get("x-agent-id", "")
        if record_path:
            with open(record_path, "a") as f:
                f.write("%s %s %s\n" % (method, path, agent or "<none>"))
        if path == "/v1/agent/register":
            # #322: enrollment is its own RPC. Answer it explicitly so it is not mistaken for a
            # task write (which would put an empty task on the board this test reads).
            resp = b'{"tx_hash":"stub","nonce":1,"committed":true,"message":"ok"}'
            head = ("HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: "
                    + str(len(resp)) + "\r\nConnection: close\r\n\r\n")
            c.sendall(head.encode() + resp)
            return
        if method == "GET":
            wait_release()
            tasks = list(created.get(agent, []))
            tasks += read_json(seed_path).get(agent, [])
            resp = json.dumps({"returned": len(tasks), "total": len(tasks),
                               "scan_capped": False, "tasks": tasks}).encode()
        else:
            try:
                note = json.loads(body.decode("utf-8")) if body else {}
            except Exception:
                note = {}
            content = note.get("content") or note.get("memory") or ""
            created.setdefault(agent, []).append(
                {"memory_id": "stub-created-%d" % len(created.get(agent, [])),
                 "content": content if isinstance(content, str) else json.dumps(content),
                 "task_status": "planned"})
            resp = json.dumps({"ok": True, "memory_id": "stub-created"}).encode()
        head = ("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                + str(len(resp)) + "\r\nConnection: close\r\n\r\n")
        c.sendall(head.encode() + resp)
    except Exception:
        # Any exception here closes the socket before a header is written, which the client can
        # only report as "malformed response: no header terminator". Keep the reason.
        import traceback as _tb
        log_err("EXC " + _tb.format_exc())
    finally:
        try:
            c.close()
        except Exception:
            pass

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
if addr_path:
    with open(addr_path, "w") as f:
        f.write("%s:%d" % s.getsockname()[:2])
while True:
    conn, _ = s.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
"#;

/// Bounded window for one `jack` run. A hang must fail the test, not the job.
const RUN_DEADLINE: Duration = Duration::from_secs(60);

/// The task addressed to the shared identity. Rendered by BOTH sessions of it.
const TASK: &str = "task addressed to the shared identity";

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack260-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_stand_in(dir: &Path) -> PathBuf {
    write_executable(&dir.join("sage-gui"), STAND_IN_NODE)
}

/// The files the stand-in node and the test share.
struct NodeIo {
    seed: PathBuf,
    record: PathBuf,
    addr: PathBuf,
    release: PathBuf,
}

impl NodeIo {
    fn in_dir(dir: &Path) -> Self {
        Self {
            seed: dir.join("seed.json"),
            record: dir.join("agent-ids.txt"),
            addr: dir.join("node.addr"),
            release: dir.join("release"),
        }
    }
}

/// A `jack` invocation with a clean environment: a developer's (or CI's) live node, key or
/// `JACK_SAGE_URL` must never become the subject of this test.
fn jack_cmd(dir: &Path, node: &Path, io: &NodeIo, hold_board: bool) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("JACK260_SEED", &io.seed)
        .env("JACK260_RECORD", &io.record)
        .env("JACK260_ADDR", &io.addr);
    if hold_board {
        cmd.env("JACK260_RELEASE", &io.release);
    }
    cmd
}

fn spawn_jack(mut cmd: Command) -> Child {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack")
}

/// How many trailing lines of a child's output a diagnostic panic keeps.
const TAIL_LINES: usize = 40;

/// The last [`TAIL_LINES`] lines of `bytes`.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

/// What a [`drain`] has collected so far, as the same tail [`tail`] would print.
fn drained(seen: &std::sync::Mutex<Vec<u8>>) -> String {
    let text = match seen.lock() {
        Ok(buf) => tail(buf.as_slice()),
        Err(_) => return "<buffer poisoned by a panicking reader>".to_string(),
    };
    if text.is_empty() {
        "<no output>".to_string()
    } else {
        text
    }
}

/// Read one of a dead child's pipes without risking the job.
///
/// #323: a child that forked, or was itself still running at the deadline, can keep the write end
/// open past its own exit, so a plain `read_to_end` could block forever. The read is bounded, and it
/// publishes into a shared buffer so that a pipe which never reaches EOF still hands back the lines
/// the child already wrote — the held-open pipe is the very case this diagnostic exists for, so it
/// must not come back empty.
fn drain<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> String {
    drain_within(pipe, Duration::from_secs(5))
}

/// [`drain`] under an explicit bound — the held-open-pipe case needs a short one to be testable.
fn drain_within<R: std::io::Read + Send + 'static>(pipe: Option<R>, bound: Duration) -> String {
    let mut pipe = match pipe {
        Some(pipe) => pipe,
        None => return "<not captured>".to_string(),
    };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&seen);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        let outcome = loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    if let Ok(mut sink) = sink.lock() {
                        sink.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(bound) {
        Ok(Ok(())) => drained(&seen),
        Ok(Err(e)) => format!(
            "{}\n<unreadable after the lines above: {e}>",
            drained(&seen)
        ),
        Err(_) => format!(
            "{}\n<the pipe stayed open: a process that outlived the child still holds it>",
            drained(&seen)
        ),
    }
}

/// What `child` said, for a panic that must show it. Kills the child first so its pipes close.
fn child_report(child: &mut Child) -> String {
    let _ = child.kill();
    let status = child.wait();
    format!(
        "exit state: {status:?}\nchild stderr (tail):\n{}\nchild stdout (tail):\n{}",
        drain(child.stderr.take()),
        drain(child.stdout.take())
    )
}

/// Wait for `child` to exit, but never longer than [`RUN_DEADLINE`].
fn collect(child: Child) -> Output {
    collect_within(child, RUN_DEADLINE, "jack")
}

/// [`collect`] under an explicit bound — the deadline's own test needs a short one.
fn collect_within(child: Child, bound: Duration, what: &str) -> Output {
    let mut child = child;
    let deadline = Instant::now() + bound;
    loop {
        if child.try_wait().expect("poll child").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "{what} did not finish within {bound:?}; {}",
                child_report(&mut child)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().expect("collect child output")
}

fn read_key(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read key {}: {e}", path.display()))
}

fn id_of(seed: &[u8]) -> String {
    let signer = jack_sage::SageSigner::from_seed(seed).expect("valid Ed25519 seed");
    signer.agent_id().to_string()
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// `(node pid, number of recorded attachers)` from the ownership sentinel, if it is present.
fn sentinel_state(dir: &Path) -> Option<(u64, usize)> {
    let raw = std::fs::read_to_string(dir.join("sage").join("jack-node.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pid = v.get("pid")?.as_u64()?;
    let attached = v
        .get("attachers")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    Some((pid, attached))
}

/// Every `*.key` under the config home (the identity surface this slice must keep at exactly one).
fn key_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("key") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// One recorded HTTP request: `(method, path, agent id)`. A liveness connection with no request
/// line is never written by the stand-in, so every row here is a real request.
fn recorded_requests(path: &Path) -> Vec<(String, String, String)> {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let method = parts.next()?.to_string();
            let path = parts.next()?.to_string();
            let agent = parts.next().unwrap_or("<none>").to_string();
            Some((method, path, agent))
        })
        .collect()
}

/// The stand-in's own failure log (`<record>.err`): `NOREQ` rows for connections that carried no
/// parseable request line, `EXC` rows for server-side exceptions. The node's stderr is
/// `Stdio::null()` in `sage_node.rs`, so without this a zero-byte close ("no header terminator")
/// reaches the test with its cause erased.
fn node_log(io: &NodeIo) -> String {
    std::fs::read_to_string(format!("{}.err", io.record.display())).unwrap_or_default()
}

fn response_body(response: &str) -> String {
    let (_, body) = response.split_once("\r\n\r\n").unwrap_or(("", ""));
    body.to_string()
}

fn http_get(addr: &str, agent: Option<&str>) -> String {
    let mut stream = TcpStream::connect(addr).unwrap_or_else(|e| panic!("connect {addr}: {e}"));
    let header = match agent {
        Some(id) => format!("X-Agent-Id: {id}\r\n"),
        None => String::new(),
    };
    write!(
        stream,
        "GET /v1/memory/tasks HTTP/1.1\r\nHost: {addr}\r\n{header}Connection: close\r\n\r\n"
    )
    .expect("write direct request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read direct response");
    response
}

fn wait_for_addr(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let addr = raw.trim().to_string();
            if !addr.is_empty() {
                return addr;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the stand-in node never wrote its bound address"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Poll the sentinel until `pred` holds, returning its last observation.
fn wait_sentinel(dir: &Path, pred: impl Fn(u64, usize) -> bool, what: &str) -> (u64, usize) {
    let deadline = Instant::now() + RUN_DEADLINE;
    let mut last = None;
    loop {
        if let Some(state) = sentinel_state(dir) {
            last = Some(state);
            if pred(state.0, state.1) {
                return state;
            }
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}; last sentinel: {last:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// §5.2: a later session joins the SAME brain, as the same identity, without re-running setup.
#[test]
fn later_session_joins_the_same_identity_and_board_without_setup_rerun() {
    let dir = scratch("join");
    let node = write_stand_in(&dir);
    let io = NodeIo::in_dir(&dir);
    let sage_dir = dir.join("sage");
    let key = sage_dir.join("agents").join("jack").join("agent.key");

    // 1. Fresh state: the first run starts the node and mints the ONE identity.
    assert!(
        !key.exists(),
        "the test must start from no identity to observe the mint"
    );
    let fresh = spawn_jack({
        let mut cmd = jack_cmd(&dir, &node, &io, false);
        cmd.arg("--dump-tasks");
        cmd
    });
    // Observe the live node + this jack's claim WHILE setup runs (teardown removes the sentinel).
    let fresh_live = |pid: u64, n: usize| n >= 1 && common::pid_alive(pid);
    let _ = wait_sentinel(&dir, fresh_live, "the first run to start its node");
    let fresh_out = collect(fresh);
    assert_eq!(
        fresh_out.status.code(),
        Some(0),
        "the first run must complete; stdout:\n{}\nstderr:\n{}",
        stdout_of(&fresh_out),
        stderr_of(&fresh_out)
    );
    let fresh_bytes = read_key(&key);
    assert_eq!(fresh_bytes.len(), 32, "the identity is a 32-byte seed");
    #[cfg(unix)]
    assert_eq!(mode_of(&key), 0o600, "the identity seed is owner-only");
    // It is gone before session A starts; A must START the brain (only B announces an attach).
    assert!(
        sentinel_state(&dir).is_none(),
        "the last attacher's exit must remove the sentinel before session A (#218)"
    );
    assert_eq!(
        key_files(&dir),
        vec![key.clone()],
        "exactly ONE identity exists"
    );

    // Seed the task addressed to the identity the key derives. A and B must BOTH see it.
    let id = id_of(&fresh_bytes);
    let mut seed = serde_json::Map::new();
    seed.insert(
        id.clone(),
        serde_json::json!([
            {"memory_id": "t-shared", "content": TASK, "task_status": "planned"}
        ]),
    );
    let seed = serde_json::Value::Object(seed);
    let encoded = serde_json::to_vec(&seed).expect("encode seed");
    std::fs::write(&io.seed, encoded).expect("write seed");
    std::fs::write(&io.record, b"").expect("reset the recorded ids");
    let _ = std::fs::remove_file(&io.release);

    // 2. Session A: the board probe, held on its read so it stays attached.
    let session_a = {
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.arg("--sage-board");
        spawn_jack(cmd)
    };
    // 3. Session B joins LATER while A is still attached: plain `--dump-tasks`, no setup re-run.
    let (a_pid, _) = wait_sentinel(&dir, |_, n| n >= 1, "session A to attach");
    let session_b = {
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.arg("--dump-tasks");
        spawn_jack(cmd)
    };
    let (ab_pid, attachers) = wait_sentinel(&dir, |_, n| n >= 2, "session B to attach beside A");
    assert_eq!(
        a_pid, ab_pid,
        "B must attach to A's node, not restart the brain (#5.2 / #218)"
    );
    assert_eq!(
        attachers, 2,
        "the sentinel records BOTH sessions as attachers"
    );
    // Binding environment rule: the probe's node is the SCRATCH node on its OWN dynamically
    // selected port — never the operator's fixed node address (127.0.0.1:8099) and never the
    // documented fallback. A scratch home plus OS-assigned ports makes this structural.
    let bound = std::fs::read_to_string(&io.addr).expect("read the stand-in's bound address");
    assert!(
        !bound.trim().ends_with(":8099") && !bound.trim().ends_with(":8097"),
        "the scratch node must use its own dynamic port, never a fixed host-node address; got {}",
        bound.trim()
    );

    // Both reads are held; release them and let the sessions finish.
    std::fs::write(&io.release, b"go").expect("release the held board reads");
    let out_a = collect(session_a);
    let out_b = collect(session_b);

    // A (the first session) read the board addressed to the identity.
    assert_eq!(
        out_a.status.code(),
        Some(0),
        "the board probe must stay honest against a live node; stdout:\n{}\nstderr:\n{}\n\
         recorded requests:\n{:?}\nnode log:\n{}",
        stdout_of(&out_a),
        stderr_of(&out_a),
        recorded_requests(&io.record),
        node_log(&io)
    );
    assert!(
        stdout_of(&out_a).contains(TASK),
        "session A must see the task addressed to the identity; stdout:\n{}",
        stdout_of(&out_a)
    );

    // B (the LATER session) renders the same task without any setup re-run.
    assert_eq!(
        out_b.status.code(),
        Some(0),
        "the later session must complete; stdout:\n{}\nstderr:\n{}\n\
         recorded requests:\n{:?}\nnode log:\n{}",
        stdout_of(&out_b),
        stderr_of(&out_b),
        recorded_requests(&io.record),
        node_log(&io)
    );
    assert!(
        stdout_of(&out_b).contains(TASK),
        "the later session must render the SAME task; stdout:\n{}",
        stdout_of(&out_b)
    );
    let b_stderr = stderr_of(&out_b);
    assert!(
        b_stderr.contains("joined the running brain as agent") && b_stderr.contains(&id[..12]),
        "B says once, on one line, that it joined as the shared identity; stderr:\n{b_stderr}"
    );

    // One identity, unchanged by either session.
    //
    // Compared through the DERIVED PUBLIC id, never the seed bytes: `assert_eq!` prints its
    // operands on failure, and a CI trace is a leak path — the seed must not reach it. The id is
    // a deterministic function of the seed, so equal ids imply the same seed.
    assert_eq!(
        id_of(&read_key(&key)),
        id,
        "no session may re-mint the identity"
    );
    assert_eq!(
        key_files(&dir),
        vec![key.clone()],
        "no second key may appear"
    );

    // Both board reads signed as the SAME agent id — one key per user (#238).
    //
    // The stand-in records HTTP REQUESTS, not bare TCP connections: a liveness probe
    // (`addr_answers` connects and drops the socket) carries no request line and is not a
    // request. Counting connections is what made this assertion read `<none>` for correct
    // behaviour.
    //
    // #364: the ONE request the product sends unsigned is `GET /ready`. That route is in the
    // node's unauthenticated allowlist by design (`api/rest/server.go:731`) and is the setup
    // probe that runs BEFORE the agent registers, so it cannot carry an identity — it is not a
    // second identity and must not be read as one. Every OTHER request must carry the one id.
    const UNSIGNED_BY_DESIGN: [&str; 1] = ["/ready"];
    let requests = recorded_requests(&io.record);
    let board_reads: Vec<_> = requests
        .iter()
        .filter(|(method, path, _)| method == "GET" && path.starts_with("/v1/memory/tasks"))
        .collect();
    assert!(
        board_reads.len() >= 2,
        "one board read per session; saw:\n{requests:?}"
    );
    let identity_bearing: Vec<_> = requests
        .iter()
        .filter(|(_, path, _)| !UNSIGNED_BY_DESIGN.contains(&path.as_str()))
        .collect();
    assert!(
        !identity_bearing.is_empty(),
        "the registration and board reads must be recorded; saw:\n{requests:?}"
    );
    assert!(
        identity_bearing.iter().all(|(_, _, seen)| seen == &id),
        "every identity-bearing request must send the ONE shared X-Agent-Id; saw:\n{requests:?}"
    );

    // The node was torn down by the LAST attacher, not by B leaving.
    assert!(
        sentinel_state(&dir).is_none(),
        "the last attacher's exit stops the node and removes the sentinel (#218)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Negative control for the harness: the stand-in keys the board on `X-Agent-Id`, and a brain with
/// nothing addressed to the caller reads EMPTY. So the non-empty board above cannot pass vacuously.
#[test]
fn stand_in_node_keys_the_board_on_the_agent_header() {
    let dir = scratch("control");
    let node = write_stand_in(&dir);
    let io = NodeIo::in_dir(&dir);
    let known_id = id_of(&[7u8; 32]);
    let unknown_id = id_of(&[9u8; 32]);
    let control_task = serde_json::json!([
        {"memory_id": "t-control", "content": "control task", "task_status": "planned"}
    ]);
    let mut seed = serde_json::Map::new();
    seed.insert(known_id.clone(), control_task);
    let seed = serde_json::Value::Object(seed);
    let encoded = serde_json::to_vec(&seed).expect("encode seed");
    std::fs::write(&io.seed, encoded).expect("write seed");

    // `REST_ADDR=127.0.0.1:0` lets the OS pick a port; the stub reports what it bound. No release
    // file: this stand-in answers immediately.
    let mut child = Command::new(&node)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("REST_ADDR", "127.0.0.1:0")
        .env("JACK260_SEED", &io.seed)
        .env("JACK260_ADDR", &io.addr)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stand-in node");
    let addr = wait_for_addr(&io.addr);

    let count = |agent: Option<&str>| -> usize {
        let raw = http_get(&addr, agent);
        let parsed: serde_json::Value =
            serde_json::from_str(&response_body(&raw)).expect("stand-in replies with JSON");
        parsed["tasks"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_else(|| panic!("no tasks array in:\n{raw}"))
    };
    assert_eq!(
        count(None),
        0,
        "a request with no header gets an empty board"
    );
    assert_eq!(
        count(Some(&unknown_id)),
        0,
        "an unknown identity gets an empty board"
    );
    assert_eq!(
        count(Some(&known_id)),
        1,
        "the known identity gets exactly its seeded task"
    );

    // A FRESH brain with nothing addressed to that same identity reads EMPTY: the non-empty board
    // above is the task addressed to the identity, not a board the stand-in fabricates for every
    // caller. (The live wire has no task create, so "without the create" means "without the seed".)
    let empty_seed = dir.join("empty.json");
    std::fs::write(&empty_seed, b"{}").expect("write empty seed");
    let empty_addr_file = dir.join("empty.addr");
    let mut fresh = Command::new(&node)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("REST_ADDR", "127.0.0.1:0")
        .env("JACK260_SEED", &empty_seed)
        .env("JACK260_ADDR", &empty_addr_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a fresh stand-in node");
    let fresh_addr = wait_for_addr(&empty_addr_file);
    let raw = http_get(&fresh_addr, Some(&known_id));
    let parsed: serde_json::Value =
        serde_json::from_str(&response_body(&raw)).expect("fresh stand-in replies with JSON");
    assert_eq!(
        parsed["tasks"].as_array().map(Vec::len),
        Some(0),
        "a fresh brain with no task for the identity reads EMPTY; got:\n{raw}"
    );
    let _ = fresh.kill();
    let _ = fresh.wait();

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #323: a wait that misses its deadline must fail with the child's own words, not a bare
/// "jack did not finish within 60s". The flake this guards is the diagnostic, not the timing.
///
/// The child here is a shell that writes a distinctive line to stderr and then outlives a very
/// short deadline, so the panic path is reached deterministically with something to report.
#[cfg(unix)]
#[test]
fn a_wait_that_misses_its_deadline_panics_with_the_childs_stderr() {
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf 'the child said: node refused the board\\n' >&2; printf 'child stdout: the board refused\\n'; exec sleep 30")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a child that outlives the deadline");

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        collect_within(child, Duration::from_millis(300), "the timed-out child")
    }))
    .expect_err("a child still running at the deadline must panic");

    let message = panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default();
    assert!(
        message.contains("the child said: node refused the board"),
        "the deadline panic must print what the child wrote; got:\n{message}"
    );
    assert!(
        message.contains("the timed-out child") && message.contains("child stderr"),
        "the panic must name the run and the stream it is showing; got:\n{message}"
    );
}

/// #323: a pipe can stay open past the child's exit when a process it forked still holds the write
/// end, so the stream never reaches EOF. That is precisely the case the diagnostic exists for, so the
/// lines the child already wrote must survive the deadline instead of the drain coming back empty.
#[cfg(unix)]
#[test]
fn a_pipe_held_open_still_yields_the_lines_the_child_already_wrote() {
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf 'kept open: the node never answered\\n'; exec sleep 30")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a child that holds its stdout open");

    let mut child = child;
    let taken = child
        .stdout
        .take()
        .expect("stdout was piped, so there is something to drain");

    let report = drain_within(Some(taken), Duration::from_millis(300));

    let _ = child.kill();
    let _ = child.wait();

    assert!(
        report.contains("kept open: the node never answered"),
        "a pipe that stays open must still yield what the child wrote; got:\n{report}"
    );
    assert!(
        report.contains("the pipe stayed open"),
        "the report must say why it stopped reading; got:\n{report}"
    );
}
