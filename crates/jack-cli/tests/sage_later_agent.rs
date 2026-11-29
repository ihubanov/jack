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
//! brain down between them. The stand-in node therefore HOLDS the enrollment RPC (and every board
//! read) until the test writes a release file: A stays attached, B attaches beside it, and both
//! complete together. The hold is the assertion's mechanism, not latency hiding — and since #436
//! moved the board into Jack's local store, the session's only node call is the enrollment, so the
//! hold has to be there.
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
/// * when `JACK260_RELEASE` is set, HOLDS every board read until that file exists; when
///   `JACK260_RELEASE_DIR` is set, HOLDS each enrollment RPC until `<dir>/<ordinal>` exists, where
///   the ordinal is the connection's `/v1/agent/register` arrival order. A's enrollment is the
///   first register after the record reset, so it is ordinal 1 and B's is ordinal 2 — the test uses
///   this to release ONE session at a time and give the teardown a single, known last attacher
///   (#218). The enrollment hold is what keeps a session visible: #436 made the board local, so a
///   later session's only node call is its enrollment — a hold on board reads alone would let both
///   sessions bolt before a second attacher could be observed;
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
release_dir = os.environ.get("JACK260_RELEASE_DIR", "")
created = {}
# Ordinal of each `/v1/agent/register`, assigned BEFORE the request is recorded so a visible
# register line in the record means its ordinal is already claimed (no window in which a later
# connection could take it). The test spawns session B only after A's register line is visible.
reg_lock = threading.Lock()
reg_seq = [0]

def wait_for_path(path):
    if not path:
        return
    deadline = time.time() + 60
    while not os.path.exists(path) and time.time() < deadline:
        time.sleep(0.02)

def wait_release():
    wait_for_path(release_path)

def next_register_gate():
    if not release_dir:
        return ""
    with reg_lock:
        reg_seq[0] += 1
        n = reg_seq[0]
    return os.path.join(release_dir, str(n))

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
        is_register = path == "/v1/agent/register"
        # Claim the ordinal BEFORE the record line: once the test can see the line, this ordinal is
        # already taken, so no later connection can steal it.
        register_gate = next_register_gate() if is_register else ""
        if record_path:
            with open(record_path, "a") as f:
                f.write("%s %s %s\n" % (method, path, agent or "<none>"))
        if is_register:
            # #322: enrollment is its own RPC. Answer it explicitly so it is not mistaken for a
            # task write (which would put an empty task on the board this test reads).
            # #436: with the board local this is a session's ONLY node call, so the hold belongs
            # here — holding only the board GET would hold nobody, and both sessions would exit
            # before the sentinel could ever show two live attachers. The per-ordinal gate lets the
            # test release B first and A last (#218), instead of racing both detaches.
            wait_for_path(register_gate)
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

/// Bounded window for the child to show the progress a test is waiting on — start its node,
/// attach a peer — before the test fails.
///
/// #323: separate from [`RUN_DEADLINE`] because the two clocks measure different things. `collect`
/// bounds a run that is already under way; this bounds a *start* on a shared host. The datum is
/// p6657 (job 100533, `msrv-floor`): six test-stage jobs overlapped on one runner for the same
/// 06:22–06:31 window, and this wait was still unsatisfied at 60 s while the same commit's own
/// `test` job ran the same case green. So 60 s did not survive a measured loaded-host window; the
/// value here is three times the observation that failed, and still far inside the ~9-minute job.
/// A genuine hang is not laundered by that: it fails at this bound, with the child's own words.
const PROGRESS_DEADLINE: Duration = Duration::from_secs(180);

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
    /// Per-enrollment gate files `<ordinal>`, so the test can release one session at a time.
    release_dir: PathBuf,
}

impl NodeIo {
    fn in_dir(dir: &Path) -> Self {
        let release_dir = dir.join("release.d");
        let _ = std::fs::create_dir_all(&release_dir);
        Self {
            seed: dir.join("seed.json"),
            record: dir.join("agent-ids.txt"),
            addr: dir.join("node.addr"),
            release: dir.join("release"),
            release_dir,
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
        cmd.env("JACK260_RELEASE_DIR", &io.release_dir);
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
///
/// #323: the raw `{status:?}` on unix is `ExitStatus(unix_wait_status(1792))`, which names no exit
/// code — so the report also spells out `code()`/signal, which is what a reader needs to tell
/// "exited 7 because the node refused the board" from "killed by our own `kill()`".
fn child_report(child: &mut Child) -> String {
    let _ = child.kill();
    let status = match child.wait() {
        Ok(status) => match status.code() {
            Some(code) => format!("{status:?} (exit code {code})"),
            None => format!("{status:?} (no exit code: terminated by a signal)"),
        },
        Err(e) => format!("<wait failed: {e}>"),
    };
    format!(
        "exit state: {status}\nchild stderr (tail):\n{}\nchild stdout (tail):\n{}",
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

/// Assert the ownership sentinel has been REMOVED by the time the LAST attacher's `collect`
/// returned.
///
/// #218: `detach_on_exit` runs in the child's `main` BEFORE the child exits, and its
/// `stop_locked`/`remove_file(sentinel)` is synchronous, so `collect` (an OS wait/join on that
/// child) IS the completion event — the read after it needs no time budget. The test releases the
/// sessions one at a time so this last child is unambiguous: session A, the node's owner, exits
/// after session B has been reaped. A sentinel still present here is therefore a real contract
/// failure, not a loaded-runner timing miss. The panic carries the last observed
/// `(node pid, attacher count)` so a `(pid, 0)` teardown hold stays distinguishable from a
/// `(pid, n)` stale claim.
fn assert_sentinel_gone(dir: &Path) {
    let last = sentinel_state(dir);
    assert!(
        last.is_none(),
        "the last attacher's exit stops the node and removes the sentinel (#218); \
         still present after that child's `collect` returned, last sentinel: {last:?}"
    );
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

/// The #436 one-time migration's completion marker under this config home.
///
/// `LocalTaskStore::migrate_once` writes `jack_tasks::MIGRATION_MARKER` — non-empty, atomically —
/// ONLY after its source closure returned the node board (`legacy_task_rows`). Its presence is
/// therefore the product-side event "the fresh run read the node board", which is what this test
/// asserts; it is not produced on a later session (the marker turns the read into a no-op).
fn migration_marker(dir: &Path) -> PathBuf {
    dir.join("tasks").join("migrated-from-sage.json")
}

/// Wait for the fresh setup run's one-time migration board read, in two ordered steps, and return
/// the request record captured the moment the read is visible.
///
/// #532: the read used to be `recorded_requests(&io.record)` on a wall clock — immediately after
/// `collect(fresh)`, so the assertion saw `[]` under the throttled runner before the setup's own
/// records had landed. Each step now waits on the record that ONLY it writes:
///
/// 1. the product's migration marker (written after the node-board read succeeded);
/// 2. the stand-in's `GET /v1/memory/tasks` row that the read produced.
///
/// The stand-in appends a row BEFORE it answers, so step 1 already implies step 2; the second poll
/// is the evidence read itself, bounded. A budget miss panics naming the stage reached and every
/// datum that distinguishes "slow runner" from "setup never completed": the marker, the full
/// request record, the node's own log, the fresh run's captured streams, and the sentinel.
fn wait_setup_board_read(
    marker: &Path,
    io: &NodeIo,
    dir: &Path,
    fresh: &Output,
) -> Vec<(String, String, String)> {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    let diagnostic = |stage: &str| {
        let marker_state = std::fs::metadata(marker)
            .map(|meta| meta.len())
            .map_err(|e| e.kind());
        format!(
            "stage reached: {stage}\n  marker {}: {marker_state:?}\n  last sentinel: {:?}\n  \
             recorded requests:\n{:?}\n  node log:\n{}\n  fresh stdout:\n{}\n  fresh stderr:\n{}",
            marker.display(),
            sentinel_state(dir),
            recorded_requests(&io.record),
            node_log(io),
            stdout_of(fresh),
            stderr_of(fresh),
        )
    };
    // Step 1: the product's own record of the migration completing.
    while !std::fs::metadata(marker).is_ok_and(|meta| meta.len() > 0) {
        assert!(
            Instant::now() < deadline,
            "the fresh run never wrote its non-empty one-time migration marker, so the node board \
             was never read (#436);\n{}",
            diagnostic("setup migration marker")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Step 2: the stand-in's row for the read the marker proves happened.
    loop {
        let rows = recorded_requests(&io.record);
        if rows
            .iter()
            .any(|(method, path, _)| method == "GET" && path.starts_with("/v1/memory/tasks"))
        {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "the migration marker exists but the stand-in recorded no GET /v1/memory/tasks row for \
             the one-time migration;\n{}",
            diagnostic("setup board-read row")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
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
///
/// #323: the child is handed in, not just the directory it writes to. The red this issue was filed
/// on printed only `last sentinel: Some((13280, 0))` — how long it waited, nothing about why — even
/// though both of the child's streams were captured and in hand. Two shapes now fail differently:
///
/// - **the child exited** — its node never came up, it crashed, or it finished before doing what
///   the test waits for: the wait ends AT ONCE with the exit status and its own stderr/stdout,
///   instead of sitting out the deadline and reporting a timeout;
/// - **the child is still running at the bound** — the panic carries the same report, so "slow on
///   a loaded host" and "stuck" can be told apart by the child's own words.
fn wait_sentinel(
    child: &mut Child,
    dir: &Path,
    pred: impl Fn(u64, usize) -> bool,
    what: &str,
) -> (u64, usize) {
    wait_sentinel_within(child, dir, pred, what, PROGRESS_DEADLINE)
}

/// [`wait_sentinel`] under an explicit bound — the deadline and exit paths need short ones to be
/// testable.
fn wait_sentinel_within(
    child: &mut Child,
    dir: &Path,
    pred: impl Fn(u64, usize) -> bool,
    what: &str,
    bound: Duration,
) -> (u64, usize) {
    let deadline = Instant::now() + bound;
    let mut last = None;
    loop {
        if let Some(state) = sentinel_state(dir) {
            last = Some(state);
            if pred(state.0, state.1) {
                return state;
            }
        }
        // The child leaving without doing this is a failure NOW, not a timeout later: waiting out
        // the bound would report the wrong cause and burn the job's minutes doing it.
        if let Some(status) = child.try_wait().expect("poll child") {
            // One last look before calling it a failure: the child can reach the awaited state and
            // exit between two polls (setup is quick on an idle host). The STATE is what the test
            // waits for, not the child's continued life — and this recheck keeps the new fail-fast
            // from minting a race the old sit-out happened to absorb.
            if let Some(state) = sentinel_state(dir) {
                last = Some(state);
                if pred(state.0, state.1) {
                    return state;
                }
            }
            panic!(
                "{what} never happened: the child exited ({status:?}) first; last sentinel: {last:?}\n{}",
                child_report(child)
            );
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {what} within {bound:?}; last sentinel: {last:?}\n{}",
                child_report(child)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait until the stand-in's request record contains `needle`, failing at once if the child exits.
///
/// The stand-in claims a register ordinal BEFORE it writes the record line, so once the line is
/// visible the ordinal is taken. Waiting for session A's line here is what makes A ordinal 1 and
/// the later-spawned B ordinal 2, which is the ordering the deterministic teardown relies on
/// (#218).
fn wait_record_line(child: &mut Child, record: &Path, needle: &str, what: &str) {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let raw = std::fs::read_to_string(record).unwrap_or_default();
        if raw.lines().any(|line| line.contains(needle)) {
            return;
        }
        if let Some(status) = child.try_wait().expect("poll child") {
            panic!(
                "{what} never reached the stand-in: the child exited ({status:?}) first; \
                 record:\n{raw}\n{}",
                child_report(child)
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; record:\n{raw}\n{}",
            child_report(child)
        );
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
    let mut fresh = spawn_jack({
        let mut cmd = jack_cmd(&dir, &node, &io, false);
        cmd.arg("--dump-tasks");
        cmd
    });
    // Observe the live node + this jack's claim WHILE setup runs (teardown removes the sentinel).
    let fresh_live = |pid: u64, n: usize| n >= 1 && common::pid_alive(pid);
    let _ = wait_sentinel(
        &mut fresh,
        &dir,
        fresh_live,
        "the first run to start its node",
    );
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

    // #436: the task board is Jack's LOCAL store, shared through this config home. Seed it once;
    // A and B must BOTH see it. (The stand-in's node board stays empty: the one-time migration
    // reads it once, imports nothing, and writes its marker; it cannot supply the shared task.)
    let id = id_of(&fresh_bytes);
    let tasks_dir = dir.join("tasks");
    std::fs::create_dir_all(&tasks_dir).expect("create the local task store dir");
    std::fs::write(
        tasks_dir.join("local-tasks.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "tasks": [
                {"memory_id": "t-shared", "content": TASK, "task_status": "planned",
                 "idempotency_key": "jack260-seed"}
            ]
        }))
        .expect("encode local seed"),
    )
    .expect("write local seed");
    // #436: the one-time migration runs in the FIRST live session — this fresh run — and that is
    // the ONLY node board read. The record is reset below so the identity assertions cover A and
    // B alone, so keep the setup's rows: without them the migration's read would be erased and
    // the proof would read as "never read", even though it is exactly what makes A and B local.
    //
    // #532: this is an EVENT, not a wall clock. `collect(fresh)` only joins the CLI process; the
    // evidence the assertion needs is the product's migration marker and the stand-in node's
    // request row, so wait for each in order instead of reading the record immediately.
    let setup_requests = wait_setup_board_read(&migration_marker(&dir), &io, &dir, &fresh_out);
    std::fs::write(&io.seed, b"{}").expect("write the empty node seed");
    std::fs::write(&io.record, b"").expect("reset the recorded ids");
    let _ = std::fs::remove_file(&io.release);

    // 2. Session A: the board probe, held on its read so it stays attached.
    let mut session_a = {
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.arg("--sage-board");
        spawn_jack(cmd)
    };
    // 3. Session B joins LATER while A is still attached: plain `--dump-tasks`, no setup re-run.
    let (a_pid, _) = wait_sentinel(&mut session_a, &dir, |_, n| n >= 1, "session A to attach");
    // A's enrollment is the FIRST `/v1/agent/register` after the record reset (B is not spawned
    // yet) and the stand-in records the line only after claiming the ordinal, so A is gate 1 and
    // B can only be gate 2. That makes the teardown order below deterministic (#218).
    wait_record_line(
        &mut session_a,
        &io.record,
        "/v1/agent/register",
        "session A's enrollment",
    );
    let mut session_b = {
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.arg("--dump-tasks");
        spawn_jack(cmd)
    };
    let (ab_pid, attachers) = wait_sentinel(
        &mut session_b,
        &dir,
        |_, n| n >= 2,
        "session B to attach beside A",
    );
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

    // Both sessions are held at their enrollment (#436: their only node call, the board being
    // local). Release them ONE AT A TIME: B first (the later, non-owning session) is released and
    // reaped while A is still attached, then A — the session that STARTED the node — is released
    // as the sole, last attacher. A's `detach_on_exit` reaps the node and removes the sentinel
    // synchronously before it exits, so `collect(session_a)` is the completion event the final
    // assertion waits on (#218) — no wall-clock. The shared `release` file is written first only
    // to unblock the stand-in's GET gates used by the teardown probes.
    std::fs::write(&io.release, b"go").expect("release the stand-in's GET gates");
    std::fs::write(io.release_dir.join("2"), b"go").expect("release session B's enrollment");
    let out_b = collect(session_b);
    let after_b = sentinel_state(&dir);
    assert_eq!(
        after_b.map(|(_, n)| n),
        Some(1),
        "a non-last attacher must leave the node up and record the remaining attacher; \
         saw {after_b:?}"
    );
    std::fs::write(io.release_dir.join("1"), b"go").expect("release session A's enrollment");
    let out_a = collect(session_a);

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

    // Both enrollments signed as the SAME agent id — one key per user (#238).
    //
    // The stand-in records HTTP REQUESTS, not bare TCP connections: a liveness probe
    // (`addr_answers` connects and drops the socket) carries no request line and is not a
    // request. Counting connections is what made this assertion read `<none>` for correct
    // behaviour.
    //
    // #364: `GET /ready` is the setup probe that runs BEFORE the agent registers, so it cannot
    // carry an identity. #447: the whole `/v1/dashboard/*` router is the node's browser/operator
    // surface — Jack presents the same-origin browser shape there and must send NO agent identity,
    // because the node's browser arm rejects any request carrying `X-Agent-Id` outright
    // (`web/handler.go` `isLoopbackCEREBRUMBrowserRequest`) and `cerebrumBrowserLocalityGate` 403s
    // a signed non-operator, even with the browser headers present. That includes the managed
    // reranker setup routes, which used to be signed.
    //
    // Both sides are asserted, and neither may be empty: an unsigned dashboard call that started
    // signing would red the first, and an identity-bearing call that stopped signing would red the
    // second — so this cannot green by recording nothing, or by dropping a call.
    let requests = recorded_requests(&io.record);
    let board_reads: Vec<_> = setup_requests
        .iter()
        .filter(|(method, path, _)| method == "GET" && path.starts_with("/v1/memory/tasks"))
        .collect();
    // #436: only the FIRST live session (the fresh setup run above) runs the one-time migration;
    // later sessions read the local store. Its board read is therefore in the PRE-reset record —
    // and it must have signed as the one identity this run minted. (A and B below never read the
    // node board, which is the point of the local store.)
    assert!(
        !board_reads.is_empty(),
        "the fresh run's one-time migration must have read the node board; setup saw:\n{setup_requests:?}"
    );
    assert!(
        board_reads.iter().all(|(_, _, seen)| seen == &id),
        "the migration's board read must carry the one shared identity; setup saw:\n{setup_requests:?}"
    );
    let dashboard: Vec<_> = requests
        .iter()
        .filter(|(_, path, _)| path.starts_with("/v1/dashboard/"))
        .collect();
    let identity_bearing: Vec<_> = requests
        .iter()
        .filter(|(_, path, _)| path != "/ready" && !path.starts_with("/v1/dashboard/"))
        .collect();
    assert!(
        !dashboard.is_empty(),
        "the operator dashboard probes must be recorded; saw:\n{requests:?}"
    );
    assert!(
        dashboard
            .iter()
            .all(|(_, _, seen)| seen.as_str() == "<none>"),
        "no /v1/dashboard/* request may carry an agent identity; saw:\n{requests:?}"
    );
    assert!(
        !identity_bearing.is_empty(),
        "the registration and memory calls must be recorded; saw:\n{requests:?}"
    );
    assert!(
        identity_bearing.iter().all(|(_, _, seen)| seen == &id),
        "every /v1/agent/* and memory request must send the ONE shared X-Agent-Id; saw:\n{requests:?}"
    );

    // The node was torn down by the LAST attacher (A, released only after B was reaped), not by B
    // leaving. `collect(session_a)` already waited for that child, whose `detach_on_exit` removed
    // the sentinel before exiting — so this read is synchronous, not a wall-clock poll.
    assert_sentinel_gone(&dir);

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

/// #260 (§148 §5.2) — **the mint/registration path**: `jack sage join` makes an agent that did not
/// exist at setup addressable on the running node, WITHOUT re-running setup.
///
/// Before this, `jack sage` was `Stop`|`Wipe` only: an agent added after setup had no way onto the
/// node at all. The rule is unchanged (one key per user, #238), so join mints NOTHING — it runs the
/// setup path for one process on the identity that already exists and enrolls it.
///
/// What is asserted, in order: a fresh run mints the one identity; a held session A keeps the node
/// up; `jack sage join --name jack-dev` ATTACHES to that same node (same sentinel pid, two
/// attachers — it started no second brain) and exits 0; its output names the agent id the shared
/// key derives; the node saw that register carry that same `X-Agent-Id`; and afterwards the key is
/// byte-identical with still exactly ONE key file, which is the proof setup was not re-run.
///
/// The name is deliberately `jack-dev`, not `jack`: join must run at all when it asks for a name
/// the key does not hold. The stand-in echoes no `registered_name`, so the answer classifies as
/// `Registered` and stays silent — the id, not the name, is what this test measures (spec §7 r3).
#[cfg(unix)]
#[test]
fn sage_join_makes_a_later_agent_addressable_without_setup_rerun() {
    let dir = scratch("join-cmd");
    let node = write_stand_in(&dir);
    let io = NodeIo::in_dir(&dir);
    let sage_dir = dir.join("sage");
    let key = sage_dir.join("agents").join("jack").join("agent.key");

    // 1. Fresh setup: the one identity, minted by a plain run.
    let mut fresh = spawn_jack({
        let mut cmd = jack_cmd(&dir, &node, &io, false);
        cmd.arg("--dump-tasks");
        cmd
    });
    let _ = wait_sentinel(
        &mut fresh,
        &dir,
        |pid, n| n >= 1 && common::pid_alive(pid),
        "setup",
    );
    let fresh_out = collect(fresh);
    assert_eq!(fresh_out.status.code(), Some(0), "setup must complete");
    let id = id_of(&read_key(&key));
    let before = read_key(&key);
    // Setup's exit stopped the node (#218), so A must START it again.
    assert!(
        sentinel_state(&dir).is_none(),
        "setup stops the node on exit"
    );
    // Reset the request record so the enrollment count below covers A and the later agent ALONE.
    // The setup run's own register is not one of the two; it also claims no ordinal, because the
    // ordinal counter only advances when the enrollment gate is armed (hold_board).
    std::fs::write(&io.record, b"").expect("reset the recorded requests");

    // 2. Session A: held, so the brain stays up and there is something for the later agent to
    //    join. Its enrollment is register ordinal 1.
    let mut session_a = {
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.arg("--dump-tasks");
        spawn_jack(cmd)
    };
    let (a_pid, _) = wait_sentinel(&mut session_a, &dir, |_, n| n >= 1, "session A to attach");
    wait_record_line(
        &mut session_a,
        &io.record,
        "/v1/agent/register",
        "session A's enrollment",
    );

    // 3. The LATER agent. Nothing here re-runs setup: it is one `sage join`, on the same home.
    let mut later = spawn_jack({
        let mut cmd = jack_cmd(&dir, &node, &io, true);
        cmd.args(["sage", "join", "--name", "jack-dev"]);
        cmd
    });
    let (ab_pid, attachers) = wait_sentinel(
        &mut later,
        &dir,
        |_, n| n >= 2,
        "the later agent to attach beside A",
    );
    assert_eq!(
        a_pid, ab_pid,
        "join must attach to A's node, not start a second brain"
    );
    assert_eq!(attachers, 2, "join is a second attacher on the SAME node");
    // Its enrollment is ordinal 2 — release it, keep A attached as the last attacher (#218).
    std::fs::write(io.release_dir.join("2"), b"go").expect("release the later agent");
    let out_later = collect(later);

    let later_out = stdout_of(&out_later);
    let later_err = stderr_of(&out_later);
    assert_eq!(
        out_later.status.code(),
        Some(0),
        "`sage join` must succeed against a live node; stdout:\n{later_out}\nstderr:\n{later_err}\n\
         recorded requests:\n{:?}",
        recorded_requests(&io.record)
    );
    // It names the agent id — the discriminator a caller addresses — not just the name.
    assert!(
        later_out.contains(&id[..16]),
        "join must print the agent id the shared key derives ({id}), got:\n{later_out}"
    );
    assert!(
        later_out.contains("jack-dev"),
        "join must report the name it enrolled under, got:\n{later_out}"
    );

    // The enrollment reached the node carrying the SHARED identity, not a new one.
    let registers: Vec<_> = recorded_requests(&io.record)
        .into_iter()
        .filter(|(method, path, _)| method == "POST" && path == "/v1/agent/register")
        .collect();
    assert_eq!(
        registers.len(),
        2,
        "exactly two enrollments: A, then the later agent"
    );
    assert!(
        registers.iter().all(|(_, _, seen)| seen == &id),
        "every register must sign as the ONE shared identity; saw:\n{registers:?}"
    );

    // Setup was NOT re-run: no new identity, no changed identity.
    assert_eq!(
        read_key(&key),
        before,
        "join must not re-mint or edit the identity"
    );
    assert_eq!(
        key_files(&dir),
        vec![key.clone()],
        "join must mint no second key"
    );

    // 4. A is the last attacher; releasing it tears the node down.
    std::fs::write(io.release_dir.join("1"), b"go").expect("release session A");
    let out_a = collect(session_a);
    assert_eq!(
        out_a.status.code(),
        Some(0),
        "A must complete;\n{}",
        stderr_of(&out_a)
    );
    assert_sentinel_gone(&dir);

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

/// The panic message a `catch_unwind` caught, as text.
#[cfg(unix)]
fn panic_text(panic: Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default()
}

/// #323 (clause 1) at the wait site: the red this issue was filed on was a `wait_sentinel`
/// timeout, and that path printed only the sentinel tuple. The child in hand had already written
/// why. This is the positive control: the child outlives a short bound, and the panic must carry
/// the child's own words and exit state.
#[cfg(unix)]
#[test]
fn a_sentinel_wait_that_misses_its_deadline_panics_with_the_childs_stderr() {
    let dir = scratch("wait-deadline");
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf 'the child said: the node never came up\\n' >&2; printf 'child stdout: still attaching\\n'; exec sleep 30")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a child that outlives the wait bound");

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_sentinel_within(
            &mut child,
            &dir,
            |_, _| false,
            "the node to start",
            Duration::from_millis(300),
        )
    }))
    .expect_err("a child still running at the bound must panic");

    let message = panic_text(panic);
    assert!(
        message.contains("the child said: the node never came up"),
        "the wait panic must print what the child wrote; got:\n{message}"
    );
    assert!(
        message.contains("child stderr") && message.contains("child stdout: still attaching"),
        "the panic must show both streams the child wrote to; got:\n{message}"
    );
    assert!(
        message.contains("the node to start") && message.contains("timed out waiting"),
        "the panic must name what was awaited; got:\n{message}"
    );
}

/// #323 (clause 2): a child that dies during the wait used to sit out the whole bound and report a
/// timeout — the wrong cause, and the job's minutes spent learning nothing. It must end the wait
/// immediately, with its exit status and its own words.
#[cfg(unix)]
#[test]
fn a_child_that_dies_while_waited_for_ends_the_wait_at_once_with_its_status() {
    let dir = scratch("wait-exit");
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf 'the child said: the node refused the board\\n' >&2; exit 7")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a child that exits before the awaited state");

    let bound = Duration::from_secs(30);
    let started = Instant::now();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_sentinel_within(&mut child, &dir, |_, _| false, "the node to start", bound)
    }))
    .expect_err("a child that exits before the awaited state must panic");

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "the wait must end when the child exits, not at the {bound:?} bound; took {elapsed:?}"
    );

    let message = panic_text(panic);
    assert!(
        message.contains("the child exited") && message.contains("exit code 7"),
        "the panic must say the child exited and with what status; got:\n{message}"
    );
    assert!(
        message.contains("the child said: the node refused the board"),
        "the panic must still show the child's own words; got:\n{message}"
    );
}
