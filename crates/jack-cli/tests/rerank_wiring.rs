#![cfg(unix)]
//! #436 S1 + #536: the managed tier, the explicit opt-in, and the OFF switch.
//!
//! SAGE owns the managed reranker: `rerankd` starts one llama.cpp sidecar on loopback 8082, adopts
//! a healthy one across restarts, and re-starts a managed sidecar at each boot. Jack must NOT spawn
//! its own; with the explicit `SAGE_RERANK_ENABLED=1` opt-in it asks the node's setup routes
//! instead (`status → install-engine/download → start`) and calls `start` again when the node's own
//! probe says the sidecar is down. The stand-in node implements those routes and answers
//! `POST /v1/rerank` itself, so the whole wiring is exercised without a model or a real node.
//!
//! What each test pins:
//!
//! * **#536: an explicit `SAGE_RERANK_ENABLED=0` is OFF, and the off save is UNCONDITIONAL.** The
//!   node's SAVED preference is cleared even when the effective read already says off (the env-off
//!   masks it), even when the sidecar answering 8082 is foreign, and even when the save's read-back
//!   lags; the bounded retry verifies from the node's own report. Jack makes NO `setup/start` and
//!   NO `/v1/rerank` request
//!   ([`disabled_reranking_posts_the_off_save_despite_a_masked_read_and_a_foreign_sidecar`],
//!   [`disabled_reranking_posts_the_off_save_even_when_every_read_says_off`]);
//! * with the explicit `=1` opt-in, a sidecar the node reports down is started through
//!   `POST …/setup/start`, then Jack's own real rerank probe (not an HTTP ping) is the evidence,
//!   and the sentinel names the managed tier, the sidecar log, and the measured 10-document cost
//!   ([`a_down_sidecar_is_started_through_the_nodes_setup_route`]);
//! * a healthy, already-managed sidecar **recorded under this install's SAGE home** is ADOPTED —
//!   `start` is never called, so an operator's running reranker is not disturbed
//!   ([`an_adopted_sidecar_is_not_started_again`]);
//! * a sidecar that answers the shared port but has NO live `rerankd.pid` under this install's
//!   SAGE home belongs to ANOTHER instance: it is ignored LOUDLY and recall keeps RRF
//!   ([`a_sidecar_owned_by_another_instance_is_not_adopted`], #509/#536);
//! * a running sidecar with no managed preference is started once so SAGE will bring it back at
//!   the next boot ([`a_running_unmanaged_sidecar_is_marked_managed`]);
//! * a node without the managed reranker is reported LOUDLY and recall falls back to RRF
//!   ([`no_managed_reranker_is_loud`]);
//! * a dashboard health body without `embedder.reranker` is reported unverified
//!   ([`a_health_without_the_reranker_block_is_reported_unverified`]).
//!
//! Every test also asserts the child environment carries NO endpoint switch (`_KIND` / `_URL` /
//! `_MODEL`) and an explicit `SAGE_RERANK_ENABLED=0` — Jack's own off write, because Jack serves no
//! endpoint on the managed path; a launcher's stale value must not point the node at an endpoint
//! nothing serves (#505) — and that the ONE size knob Jack sets is the device-aware pool cap
//! (#451).

mod common;

use common::{write_executable, StubChild};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Serialise the tests in this binary (#532).
///
/// The product picks every server port by binding `0`, dropping the listener, then handing the
/// number to the child, which binds it seconds later after its interpreter starts. Two of these
/// tests running at once can therefore pick the SAME just-freed port: one child binds it and the
/// other exits with `EADDRINUSE` — but `node_is_jacks` saw a live child and *something* answering
/// on that address, so the loser's Jack reconciled against the WINNER's node and its own route
/// ledger stayed empty. Measured on the fleet host (default feature set, 1 of 50 runs): `start` and
/// `noblock` both selected `127.0.0.1:41069`; `noblock`'s child held it, and `start` failed with
/// `the health check...`-class `saw: []` and a stderr naming noblock's missing
/// `embedder.reranker` block. The same race redded `msrv-floor` job 196217 on `adopt`
/// (`the health check must probe the node; saw: []`). The sibling `rerank_gpu_wiring.rs` and
/// `embed_tier_wiring.rs` already serialize for this reason; this file did not.
static SUITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    // A panicked test poisons the lock; the next one still owns disjoint scratch dirs and ports,
    // so recover rather than cascade.
    SUITE.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// A `sage-gui serve` stand-in implementing the managed-reranker setup routes.
///
/// State is per-process: `RERANK_TEST_RUNNING` seeds the sidecar as up/down, `RERANK_TEST_MANAGED`
/// seeds the persisted preference, `RERANK_TEST_ENABLED` seeds the EFFECTIVE settings, and
/// `RERANK_TEST_AVAILABLE=0` makes the node a build with no rerankd manager;
/// `RERANK_TEST_HEALTH_BLOCK=0` makes the dashboard health answer the metrics shape. Every request
/// line is appended to `RERANK_TEST_CALLS`; `POST /v1/dashboard/settings/reranker` appends a
/// `settings enabled=…` line and persists the new state to `RERANK_TEST_STATE` so the test can
/// prove the stored preference was cleared.
const FAKE_NODE: &str = r#"#!/usr/bin/env python3
# #695: the product probes the node binary with `sage-gui version` to decide whether a start
# is an UPGRADE (and therefore needs a pre-start sage.db snapshot). Answer that one-shot read
# and exit; only the `serve` shape below binds a port. A stand-in that answered only `serve`
# hung the start path forever, which is what turned this MR's first pipeline red.
import sys
if "version" in sys.argv[1:]:
    print("sage-gui v11.25.12 (stand-in)")
    raise SystemExit(0)
import json, os, socket
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
url = "http://%s" % addr
calls_path = os.environ.get("RERANK_TEST_CALLS", "")
with open(os.environ["RERANK_TEST_ENV"], "w") as f:
    for k in ("SAGE_RERANK_ENABLED", "SAGE_RERANK_KIND", "SAGE_RERANK_URL", "SAGE_RERANK_MODEL",
              "SAGE_RERANK_TIMEOUT_MS", "SAGE_RERANK_MAX_CANDIDATES"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
available = os.environ.get("RERANK_TEST_AVAILABLE", "1") == "1"
running = os.environ.get("RERANK_TEST_RUNNING", "0") == "1"
managed = os.environ.get("RERANK_TEST_MANAGED", "0") == "1"
health_block = os.environ.get("RERANK_TEST_HEALTH_BLOCK", "1") == "1"
pidfile = os.environ.get("RERANK_TEST_PIDFILE", "")
owned = os.environ.get("RERANK_TEST_OWNED", "1") == "1"
state_path = os.environ.get("RERANK_TEST_STATE", "")
operator = os.environ.get("RERANK_TEST_OPERATOR_ID", "")
state_enabled = os.environ.get("RERANK_TEST_ENABLED",
                               "1" if (running or managed) else "0") == "1"
# #536 regression shapes: the node DB holds a SAVED preference (`SAVED_PREF`) that the env-off
# masks in the EFFECTIVE read (`EFFECTIVE_DISABLED`), and the save's read-back can lag by N reads
# (`DISABLE_AFTER`) before the node reports the reranker off.
saved_pref = os.environ.get("RERANK_TEST_SAVED_PREF", "0") == "1"
effective_disabled = os.environ.get("RERANK_TEST_EFFECTIVE_DISABLED", "0") == "1"
disable_after = int(os.environ.get("RERANK_TEST_DISABLE_AFTER", "0") or 0)
off_saved = False
pending_off = 0

def dump_state():
    if state_path:
        with open(state_path, "w") as f:
            json.dump({"enabled": state_enabled, "managed": managed, "running": running}, f)

# #509: SAGE's `rerankd` writes `<SAGE_HOME>/rerankd.pid` when it SPAWNS a sidecar. The stand-in is
# both manager and sidecar, so its own pid is the live record. `RERANK_TEST_OWNED=0` models a port
# answered by ANOTHER install's sidecar, which has no record under this home.
if pidfile and owned:
    with open(pidfile, "w") as f:
        f.write(str(os.getpid()))
dump_state()

def record(method, path):
    if calls_path:
        with open(calls_path, "a") as f:
            f.write("%s %s\n" % (method, path))

if saved_pref:
    # The supervisor's measured boot shape: a saved node-DB preference applied over the env.
    record("saved-pref", "enabled=true url=http://127.0.0.1:8082")

def respond(c, status, body, ctype="application/json"):
    c.sendall(("HTTP/1.1 %d OK\r\nContent-Type: %s\r\nContent-Length: %d\r\nConnection: close\r\n\r\n"
               % (status, ctype, len(body))).encode() + body)
    # The header promises `Connection: close`, so the stand-in must actually close: a peer that
    # writes a complete sized body and then keeps the socket open made a close-delimited reader
    # sit on its read timeout and throw the answer away (job 152318 red).
    c.close()

def full_body(c, head, rest):
    length = 0
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        if k.strip().lower() == b"content-length":
            length = int(v.strip() or 0)
    body = rest
    while len(body) < length:
        chunk = c.recv(length - len(body))
        if not chunk:
            break
        body += chunk
    return body

def request_headers(head):
    out = {}
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        # The key must be decoded: `operator_ok` looks headers up by `str`, and a bytes key made
        # every lookup miss, so this gate answered 403 to a correctly-shaped request (#447).
        out[k.strip().lower().decode("latin-1")] = v.strip().decode("latin-1", "replace")
    return out

# The node's REAL operator gate on the guided-setup wizard: the browser shape ONLY. `Origin` must
# equal the request authority and `Sec-Fetch-Site` must be `same-origin`, and the request must
# carry NO agent identity: the node rejects any request with `X-Agent-Id` from its browser arm
# (`isLoopbackCEREBRUMBrowserRequest`) and 403s it in `cerebrumBrowserLocalityGate`. Measured on a
# scratch node (#447): browser-only 200, browser + X-Agent-Id 403, bare 403.
def operator_ok(head):
    h = request_headers(head)
    host = h.get("host", "")
    if h.get("x-agent-id"):
        return False
    return bool(host) and h.get("sec-fetch-site") == "same-origin" \
        and h.get("origin") == "http://" + host

# Negative control for the gate ITSELF: accept the canonical browser shape, reject a bare request
# and the signed shape. Without the signed case, adding agent headers back to the call (the exact
# regression #447 is about) would still pass CI.
def _operator_probe(extra):
    return b"GET /probe HTTP/1.1\r\nHost: 127.0.0.1:1\r\n" + extra + b"\r\n"
if not (operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"))
        and not operator_ok(_operator_probe(b""))
        and not operator_ok(_operator_probe(
            b"Origin: http://127.0.0.1:1\r\nSec-Fetch-Site: same-origin\r\n"
            b"X-Agent-Id: 00\r\n"))):
    record("SELF-CHECK", "operator_ok is not discriminating")
    raise SystemExit("stand-in self-check failed: operator_ok is not discriminating")

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
s.bind((host, int(port)))
s.listen(16)
held = []
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    if not data:
        c.close()
        continue
    head, _, rest = data.partition(b"\r\n\r\n")
    parts = head.split(b"\r\n")[0].decode("latin-1").split(" ")
    if len(parts) < 2:
        c.close()
        continue
    method, path = parts[0], parts[1]
    record(method, path)
    body = full_body(c, head, rest)
    if path.startswith("/v1/dashboard/reranker/setup/"):
        if not operator_ok(head):
            # `record` takes (method, path); a one-arg call raised TypeError at the accept
            # decision and killed this single-threaded stand-in before it replied (#447).
            record("403", method + " " + path)
            respond(c, 403, b'{"error":"operator request needs Origin + Sec-Fetch-Site"}')
            continue
        record("same-origin", method + " " + path)
    if path == "/v1/dashboard/reranker/setup/status":
        payload = {"available": available}
        if available:
            payload.update({"os": "linux", "binary_found": True, "binary_path": "/bin/llama-server",
                            "engine_installed": True, "install_supported": True, "engine_bytes": 1,
                            "model_name": "bge-reranker-v2-m3 (Q8_0)", "model_bytes": 1,
                            "model_ready": True, "downloading": False, "installing": False,
                            "running": running, "url": url, "managed": managed})
        respond(c, 200, json.dumps(payload).encode())
    elif path in ("/v1/dashboard/reranker/setup/install-engine",
                  "/v1/dashboard/reranker/setup/download"):
        respond(c, 200, b"done: 0\n", "text/plain; charset=utf-8")
    elif path == "/v1/dashboard/reranker/setup/start":
        running = True
        managed = True
        state_enabled = True
        # `start` SPAWNS (and writes the record) when nothing answers; when it instead adopts a
        # process another install started, SAGE writes no record here and the product must refuse.
        if pidfile:
            with open(pidfile, "w") as f:
                f.write(str(os.getpid()))
        dump_state()
        respond(c, 200, json.dumps({"ok": True, "url": url}).encode())
    elif path == "/v1/dashboard/settings/reranker" and method == "GET":
        # The EFFECTIVE surface: the live attached reranker with persisted prefs applied. The
        # env-off can mask a saved preference, so `EFFECTIVE_DISABLED` reports off while the
        # setup/saved preference stays on; `pending_off` models the save's read-back lag.
        reported = state_enabled
        if pending_off > 0:
            pending_off -= 1
            reported = True
        elif effective_disabled and not off_saved:
            reported = False
        respond(c, 200, json.dumps({
            "enabled": reported,
            "url": url if (running or managed or state_enabled) else "",
            "model": "bge-reranker-v2-m3 (Q8_0)",
            "kind": "llamacpp"}).encode())
    elif path == "/v1/dashboard/settings/reranker":
        h = request_headers(head)
        signed = all(h.get(k) for k in
                     ("x-agent-id", "x-nonce", "x-timestamp", "x-signature"))
        is_operator = bool(operator) and h.get("x-agent-id") == operator
        try:
            asked = json.loads(body.decode("utf-8"))
        except Exception:
            asked = {}
        # `record` takes (method, path); joining with a space keeps the line the tests grade.
        record("settings", "enabled=%s signed=%s operator=%s"
               % (asked.get("enabled"), signed, is_operator))
        if not signed or not is_operator:
            respond(c, 403, b'{"error":"This CEREBRUM resource requires operator authority"}')
            continue
        if asked.get("enabled") is True:
            state_enabled = True
            running = True
            managed = True
        elif asked.get("enabled") is False:
            # The supported headless clear: the saved preference off and the managed sidecar
            # stopped. The read-back may lag (`DISABLE_AFTER`), which the retry loop must absorb.
            state_enabled = False
            running = False
            managed = False
            off_saved = True
            pending_off = disable_after
        dump_state()
        respond(c, 200, b'{"ok":true}')
    elif path == "/v1/dashboard/health" and health_block:
        respond(c, 200, json.dumps({"embedder": {"reranker": {
            "enabled": state_enabled, "model": "bge-reranker-v2-m3 (Q8_0)"}}}).encode())
    elif path == "/v1/dashboard/health":
        respond(c, 200, json.dumps({"status": "healthy"}).encode())
    elif path == "/v1/rerank":
        count = 2
        try:
            count = len(json.loads(body.decode("utf-8")).get("documents", []))
        except Exception:
            pass
        scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
                  for i in range(count)]
        respond(c, 200, json.dumps({"results": scores}).encode())
    elif path in ("/health", "/ready"):
        respond(c, 200, json.dumps({"status": "healthy"}).encode())
    else:
        held.append(c)
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack436-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn sentinel(dir: &Path) -> PathBuf {
    dir.join("sage").join("jack-node.json")
}

/// Ports this test binary holds, kept for the life of the process (#922).
///
/// The descriptor is held here rather than at the call site so every user of [`free_port`] is
/// covered without threading a guard through: a port whose test has finished is quite dead, and
/// the process ends with the descriptors.
static HELD_PORTS: std::sync::Mutex<Vec<std::os::unix::io::RawFd>> =
    std::sync::Mutex::new(Vec::new());

/// Try to take `port` for this process: bound with `SO_REUSEPORT`, deliberately NEVER listening.
///
/// Returns whether the port was GOT. `AddrInUse` yields `false` so the caller can move to the next
/// number instead of dying: the draw and the hold are ONE step (#922), and a port somebody else
/// took between two steps is only worth the next candidate, not a failed run. Any other bind error
/// is real and still panics, naming the step.
///
/// Both halves are load-bearing. A *plain*-held port REFUSES the stub's `SO_REUSEPORT` bind with
/// `EADDRINUSE`, so the stub must set the same option; and a hold that also *listened* would
/// swallow about half the connections into a backlog nobody drains. Bound-but-not-listening hands
/// every connection to the stub while still refusing a dial, so Jack's `addr_answers` reads
/// "nothing there yet" instead of "a foreign brain".
fn hold_port(port: u16) -> bool {
    // SAFETY: ordinary socket(2)/setsockopt(2)/bind(2) on a descriptor this process then owns;
    // every error is a panic naming the step, and the descriptor is stashed (never closed early).
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        // SOCK_CLOEXEC: the hold outlives several `Jack` children in a gate — without it every
        // one of them inherits the descriptor.
        assert!(fd >= 0, "socket(2) for the port hold failed");
        let on: libc::c_int = 1;
        // `SO_REUSEPORT` ONLY: `std`'s `TcpListener::bind` also sets `SO_REUSEADDR`, and two
        // `SO_REUSEADDR` binds on a not-yet-listening socket both succeed on Linux, so the
        // stranger this hold exists to refuse would get in. Measured both ways.
        assert!(
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                std::ptr::from_ref(&on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ) == 0,
            "setsockopt(SO_REUSEPORT) on the port hold failed"
        );
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let bound = libc::bind(
            fd,
            std::ptr::from_ref(&addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) == 0;
        if !bound {
            let err = std::io::Error::last_os_error();
            // #922: only "somebody else has it" is worth the next number. A lost race is what the
            // draw-and-hold exists to survive, so it must not fail the run; every other error
            // (EACCES, EAFNOSUPPORT, a bad descriptor) is real and still stops the test here.
            if err.raw_os_error() == Some(libc::EADDRINUSE) {
                // Closed, not stashed: the caller is trying the next number, and a retained
                // descriptor per lost race would accumulate for the life of the process.
                libc::close(fd);
                return false;
            }
            panic!("bind(2) of {port} for the port hold failed: {err:?}");
        }
        // Deliberately NOT listen(2): see the doc above.
        HELD_PORTS.lock().expect("held-port registry").push(fd);
        true
    }
}

/// A loopback port this test HOLDS, drawn below the ephemeral range rather than from it (#922).
///
/// `bind(0)` draws from `ip_local_port_range` (32768-60999), the pool every other client on the
/// box draws from, and drops that draw at once, so a stranger can take the port between the pick
/// and the stub's bind — the stub then dies on `EADDRINUSE`, which is how #854 went red on public
/// CI. Below the range the two sources are disjoint by construction (the #720 rule), and
/// [`hold_port`] keeps the port reserved for the whole pick-to-bind window. The cursor is seeded
/// per process so two test binaries do not both start on the same port.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let _ = NEXT.compare_exchange(
        0,
        20000 + (std::process::id() % 2000) as u16,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(port < 32768, "ran out of ports below the ephemeral range");
        // A PLAIN probe first, and BOTH halves are needed (#922). Measured: a `SO_REUSEPORT` bind
        // over ANOTHER `SO_REUSEPORT` hold SUCCEEDS, so `hold_port` alone cannot see a number that
        // a second test binary — or a second lane on the same uid — already holds; the two holds
        // would share its connections, a silent cross-talk rather than a panic. Only a plain bind
        // (which `std` makes `SO_REUSEADDR`) is refused by such a port. The probe does leave a
        // window, and `hold_port` covering it is why the hold answers whether the number was GOT:
        // either half saying no costs a number, not the run.
        let Ok(probe) = std::net::TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        drop(probe);
        if hold_port(port) {
            return port;
        }
    }
}

fn sentinel_json(dir: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(sentinel(dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn base_command(dir: &Path, node: &Path, env_file: &Path) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    // #539: a pre-#335 home IS an existing node, so its chain is already born. The genesis is now
    // the only "already initialized" marker (`legacy_layout` no longer stands in for it), so
    // without this the fixture models an UNINITIALIZED home: `performs_first_init` records
    // `bootstrap_at` and the #364 first-setup hold keeps the node running past the last attacher
    // instead of stopping it. Before #539 `legacy_layout` suppressed that.
    let genesis = dir
        .join("sage")
        .join("data")
        .join("cometbft")
        .join("config")
        .join("genesis.json");
    std::fs::create_dir_all(genesis.parent().expect("genesis parent")).expect("genesis dir");
    std::fs::write(&genesis, "{}").expect("genesis");
    // The legacy layout: `<home>/agent.key` is the node's own operator identity — the off path's
    // settings save is accepted only when signed by it (#536). Jack's client identity is the
    // companion it mints beside it (#539).
    let seed = [3u8; 32];
    std::fs::write(dir.join("sage").join("agent.key"), seed).expect("agent key");
    let operator = jack_sage::SageSigner::from_seed(&seed)
        .expect("32-byte seed")
        .agent_id()
        .to_string();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("RERANK_TEST_ENV", env_file)
        .env("RERANK_TEST_OPERATOR_ID", operator)
        .env("RERANK_TEST_STATE", dir.join("node-state"))
        // #716: the node stand-in defaults to the shared :8097, so two fixtures at once collide.
        .env("REST_ADDR", format!("127.0.0.1:{}", free_port()))
        // SAGE's own record, under THIS install's SAGE data root (`JACK_CONFIG_DIR=dir`).
        .env("RERANK_TEST_PIDFILE", dir.join("sage").join("rerankd.pid"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ));
    // #716: the guard's teardown then reaches anything the stub forks, not just the stub.
    cmd.process_group(0);
    cmd
}

/// Wait for an attached sentinel carrying a `rerank` record.
fn wait_attached_with_rerank(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("rerank").is_some() {
                std::thread::sleep(Duration::from_millis(300));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never attached with a rerank record; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Wait for the product record written ONLY once the adoption event has happened (#532).
///
/// [`wait_attached_with_rerank`] returns as soon as the sentinel carries ANY `rerank` record, but
/// `report_rerank_failure` writes one too (`tier: "none"`) — an attach-time record is NOT the
/// adoption event, and a test that grades `calls` on that snapshot reads the route log before
/// Jack's `GET …/setup/status` probe has landed (job 196452 saw `[]`). The managed record
/// (`tier: "managed"`) is written only after the status read RETURNED and Jack's own rerank probe
/// answered, so waiting on it means the status route line is already in `calls`.
///
/// This is a deadline on a product state change, not a speed assertion: a healthy adopt publishes
/// the record at once. At the bound the panic names the last `rerank` record (so a genuine
/// fallback stays distinguishable from a slow runner), the routes seen so far, and Jack's stderr.
fn wait_adopted_managed(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            let managed = v
                .get("rerank")
                .and_then(|r| r.get("tier"))
                .and_then(serde_json::Value::as_str)
                == Some("managed");
            if attached && managed {
                return v;
            }
        }
        if Instant::now() >= deadline {
            let snap = sentinel_json(dir).unwrap_or(serde_json::Value::Null);
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let seen = calls(dir);
            let _ = jack.kill();
            let _ = jack.wait();
            panic!(
                "no managed-adoption record within 40s (#532): the recorded sidecar must be \
                 adopted, not restarted;\nsentinel.rerank={:#}\nroutes:\n{}\njack.err:\n{log}",
                snap.get("rerank")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                seen.join("\n")
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

/// Wait for the product record written ONLY once the disabled path has cleared the node (#536).
///
/// The `tier: "off"` record is written AFTER the settings save and its read-back, so grading the
/// request log on it means the save line has landed. A deadline (not a speed assertion) names the
/// last record, the routes and Jack's stderr at the bound.
fn wait_disabled(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            let off = v
                .get("rerank")
                .and_then(|r| r.get("tier"))
                .and_then(serde_json::Value::as_str)
                == Some("off");
            if attached && off {
                return v;
            }
        }
        if Instant::now() >= deadline {
            let snap = sentinel_json(dir).unwrap_or(serde_json::Value::Null);
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let seen = calls(dir);
            let _ = jack.kill();
            let _ = jack.wait();
            panic!(
                "no `tier: off` record within 40s (#536);\nsentinel.rerank={:#}\nroutes:\n{}\n\
                 jack.err:\n{log}",
                snap.get("rerank")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                seen.join("\n")
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn assert_rerank_environment_is_cap_only(env_file: &Path, log: &str) {
    // #505: the managed path writes an EXPLICIT off, so an inherited launcher value cannot point
    // the node at a stale endpoint. No endpoint switch is sent.
    assert_eq!(
        env_file_value(env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("0"),
        "the managed path must switch the reranker off explicitly; jack.err:\n{log}"
    );
    for key in ["SAGE_RERANK_KIND", "SAGE_RERANK_URL", "SAGE_RERANK_MODEL"] {
        assert_eq!(
            env_file_value(env_file, key).as_deref(),
            Some(""),
            "{key} must be left to SAGE's managed preference; jack.err:\n{log}"
        );
    }
    // #451: the ONE `SAGE_RERANK_*` Jack sets is the size cap, and with no GPU tier measured in
    // this harness it is the CPU bound.
    assert_eq!(
        env_file_value(env_file, "SAGE_RERANK_MAX_CANDIDATES").as_deref(),
        Some("10"),
        "the rerank pool must be capped at the CPU bound; jack.err:\n{log}"
    );
}

/// #536 regression, the headline: an explicit `SAGE_RERANK_ENABLED=0` means OFF, and the node's
/// SAVED preference must be cleared even in the shape that defeated the first fix —
///
/// * the EFFECTIVE read already says disabled (the env-off masks the saved preference),
/// * the saved preference is still enabled (SAGE would re-apply it at the next boot),
/// * the sidecar answering 8082 is FOREIGN (no `rerankd.pid` under this home),
/// * the save's read-back LAGS two reads before it reports disabled.
///
/// The off save must still be posted (to THIS node's settings, not as a signal to the foreign
/// process), the retry must absorb the lag and verify, and no `/setup/start` or `/v1/rerank` may
/// reach the sidecar.
#[test]
fn disabled_reranking_posts_the_off_save_despite_a_masked_read_and_a_foreign_sidecar() {
    let _serial = serial();
    let dir = scratch("off-saved-pref");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "1")
            .env("RERANK_TEST_MANAGED", "1")
            .env("RERANK_TEST_SAVED_PREF", "1")
            // The regression: the effective surface reads off while the saved preference stays on.
            .env("RERANK_TEST_EFFECTIVE_DISABLED", "1")
            .env("RERANK_TEST_ENABLED", "0")
            // Foreign :8082: the answering sidecar has no record under this install's home.
            .env("RERANK_TEST_OWNED", "0")
            // The node reports enabled for the first two reads AFTER the save, then converges.
            .env("RERANK_TEST_DISABLE_AFTER", "2")
            .env("SAGE_RERANK_ENABLED", "0")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_disabled(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);

    assert!(
        seen.iter()
            .any(|line| line == "saved-pref enabled=true url=http://127.0.0.1:8082"),
        "the stand-in must model the saved node-DB preference the fix missed; saw:\n{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|line| line.starts_with("settings enabled=False")),
        "the off save must be posted even though the effective read says off and 8082 is foreign; \
         saw:\n{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|line| line == "POST /v1/dashboard/reranker/setup/start"),
        "a disabled reranker must never be started or adopted; saw:\n{seen:?}"
    );
    assert!(
        !seen.iter().any(|line| line == "POST /v1/rerank"),
        "a disabled reranker must never receive a rerank call; saw:\n{seen:?}"
    );
    // The node's own state is the verdict: the save cleared both the effective endpoint and the
    // saved preference, so the NEXT boot cannot resurrect the CPU sidecar.
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("node-state")).expect("the node wrote its state"),
    )
    .expect("node state JSON");
    assert_eq!(
        state.get("enabled").and_then(serde_json::Value::as_bool),
        Some(false),
        "the effective settings must name no reranker; {state:#}"
    );
    assert_eq!(
        state.get("managed").and_then(serde_json::Value::as_bool),
        Some(false),
        "the saved preference must not remain enabled; {state:#}"
    );
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("off"),
        "sentinel:\n{snap:#}\njack.err:\n{log}"
    );
    assert_eq!(
        rerank.get("verified").and_then(serde_json::Value::as_bool),
        Some(true),
        "the retry read-back must verify the off state; sentinel:\n{snap:#}"
    );
    assert!(
        log.contains("reranking is off (SAGE_RERANK_ENABLED is off)"),
        "the off state must be loud and named; jack.err:\n{log}"
    );
    assert!(
        log.contains("the node reports no reranker"),
        "the verified line must name the node's report; jack.err:\n{log}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// #536: the write is UNCONDITIONAL. Even when every read says the reranker is already off and no
/// sidecar is answering, Jack still posts the node-operator off save — a masked read is not proof
/// the saved preference is cleared, and the POST is what prevents it winning at the next boot.
#[test]
fn disabled_reranking_posts_the_off_save_even_when_every_read_says_off() {
    let _serial = serial();
    let dir = scratch("off-all-reads-off");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "0")
            .env("RERANK_TEST_MANAGED", "0")
            .env("RERANK_TEST_ENABLED", "0")
            .env("RERANK_TEST_OWNED", "0")
            .env("SAGE_RERANK_ENABLED", "0")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_disabled(&dir, &mut jack);
    let seen = calls(&dir);
    assert!(
        seen.iter()
            .any(|line| line.starts_with("settings enabled=False")),
        "the off save must be posted regardless of what the reads say; saw:\n{seen:?}"
    );
    assert!(
        !seen.iter().any(|line| line == "POST /v1/rerank"),
        "a disabled reranker must never receive a rerank call; saw:\n{seen:?}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("verified"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "the node's report must verify the off state; sentinel:\n{snap:#}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
}

#[test]
fn a_down_sidecar_is_started_through_the_nodes_setup_route() {
    let _serial = serial();
    let dir = scratch("start");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "0")
            // #536: the managed CPU tier is reachable ONLY through the explicit opt-in.
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    // The node's own probe said "down", so Jack ran the guided setup.
    let seen = calls(&dir);
    assert!(
        seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "a down sidecar must be started through the node's route; saw:\n{seen:?}"
    );
    // #447: the stand-in enforces the node's same-origin gate, so this line is the witness that
    // Jack's signed request ALSO carried Origin + Sec-Fetch-Site. Without them the route 403s and
    // the start above never happens.
    assert!(
        seen.contains(&"same-origin GET /v1/dashboard/reranker/setup/status".to_string()),
        "the status probe must present the node's same-origin browser shape; saw:\n{seen:?}"
    );
    assert!(
        seen.iter().all(|line| !line.starts_with("403 ")),
        "no setup route may be refused by the node's operator rule; saw:\n{seen:?}"
    );
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("managed"),
        "sentinel:\n{snap:#}\njack.err:\n{log}"
    );
    let url = rerank
        .get("url")
        .and_then(serde_json::Value::as_str)
        .expect("rerank url");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(
        rerank
            .get("log")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.ends_with("rerankd.log")),
        "the sentinel must name SAGE's sidecar log; sentinel:\n{snap:#}"
    );

    // Jack's OWN probe is the evidence, and it reports the steady-state cost against the budget.
    assert!(log.contains("managed reranker at"), "jack.err:\n{log}");
    assert!(log.contains("10-doc probe"), "jack.err:\n{log}");
    assert!(log.contains("SAGE_RERANK_TIMEOUT_MS="), "jack.err:\n{log}");
    assert!(
        log.contains("node reports its managed reranker enabled"),
        "jack.err:\n{log}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// An operator's (or a previous boot's) healthy sidecar is already on 8082 and already managed,
/// and its `rerankd.pid` record is under THIS install's SAGE home: Jack must adopt it and must NOT
/// call `start` again.
///
/// This is also the ISOLATED-install-owns-its-service arm (#509): the scratch `HOME` /
/// `JACK_CONFIG_DIR` is a separate instance, and the sidecar is provably its own because the
/// record lives under that instance's data root.
#[test]
fn an_adopted_sidecar_is_not_started_again() {
    let _serial = serial();
    let dir = scratch("adopt");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "1")
            .env("RERANK_TEST_MANAGED", "1")
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    // #532: the attach snapshot is not the adoption event — wait for the managed record before
    // grading the route log, or the status probe may not have landed yet (`calls` reads `[]`,
    // job 196452).
    let snap = wait_adopted_managed(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);
    assert!(
        seen.contains(&"GET /v1/dashboard/reranker/setup/status".to_string()),
        "the health check must probe the node; saw:\n{seen:?}"
    );
    assert!(
        !seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "a healthy managed sidecar must be adopted, never restarted; saw:\n{seen:?}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("managed"),
        "jack.err:\n{log}"
    );
    assert!(
        !log.contains("owned by another instance"),
        "a sidecar recorded under this isolated home is provably ours; jack.err:\n{log}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// #509 J1: the node's `running` is its probe of the DEVICE-WIDE port, so a fresh isolated
/// install sees another instance's sidecar and used to adopt it as its own. With no live
/// `rerankd.pid` under THIS SAGE home the answer is refused: a loud "owned by another instance"
/// line, `tier: none`, and NO `start` route (which would have adopted and persisted it).
#[test]
fn a_sidecar_owned_by_another_instance_is_not_adopted() {
    let _serial = serial();
    let dir = scratch("foreign");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "1")
            .env("RERANK_TEST_MANAGED", "1")
            // No record under this home: the answering sidecar is the host instance's.
            .env("RERANK_TEST_OWNED", "0")
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);

    assert!(
        log.contains("owned by another instance"),
        "the refused adoption must be loud and say WHY; jack.err:\n{log}"
    );
    assert!(
        log.contains("SAGE's managed reranker")
            && log.contains("rerankd.pid")
            && log.contains("SAGE data root"),
        "the line must name the service and the missing ownership record; jack.err:\n{log}"
    );
    assert!(
        !seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "start would adopt another instance's sidecar; saw:\n{seen:?}"
    );
    assert!(
        !seen.contains(&"POST /v1/rerank".to_string()),
        "a foreign sidecar must not be probed/adopted as this install's tier; saw:\n{seen:?}"
    );
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("none"),
        "sentinel:\n{snap:#}\njack.err:\n{log}"
    );
    let reason = rerank
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        reason.contains("owned by another instance"),
        "the sentinel must carry the same reason; got: {reason:?}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// A running sidecar with no managed preference will NOT survive the next node boot. `start`
/// adopts it and persists `reranker_managed=1`; it does not disturb the process. Its record is
/// under this home, so it is provably this install's (the normal shared-service case).
#[test]
fn a_running_unmanaged_sidecar_is_marked_managed() {
    let _serial = serial();
    let dir = scratch("persist");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_CALLS", dir.join("calls"))
            .env("RERANK_TEST_RUNNING", "1")
            .env("RERANK_TEST_MANAGED", "0")
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let seen = calls(&dir);
    assert!(
        seen.contains(&"POST /v1/dashboard/reranker/setup/start".to_string()),
        "start is what persists the managed preference; saw:\n{seen:?}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("managed"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "jack.err:\n{log}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

#[test]
fn no_managed_reranker_is_loud() {
    let _serial = serial();
    let dir = scratch("unavailable");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_AVAILABLE", "0")
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("does not expose the managed reranker"),
        "the silent fallback must be loud; jack.err:\n{log}"
    );
    assert_eq!(
        snap.get("rerank")
            .and_then(|r| r.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("none"),
        "jack.err:\n{log}"
    );
    assert_rerank_environment_is_cap_only(&env_file, &log);

    let _ = jack.kill();
    let _ = jack.wait();
}

/// The pinned node's metrics `/health` carries no reranker block. A dashboard health that answers
/// the same way must be reported unverified — never as "the reranker is on".
#[test]
fn a_health_without_the_reranker_block_is_reported_unverified() {
    let _serial = serial();
    let dir = scratch("noblock");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let env_file = dir.join("node-env");

    let mut jack = StubChild::new(
        base_command(&dir, &node, &env_file)
            .env("RERANK_TEST_HEALTH_BLOCK", "0")
            .env("SAGE_RERANK_ENABLED", "1")
            .spawn()
            .expect("spawn jack"),
    );

    let snap = wait_attached_with_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("carries no embedder.reranker block"),
        "the unverified path must name the missing block; \
         jack.err:\n{log}\nsentinel:\n{snap:#}"
    );
    assert!(
        !log.contains("node reports its managed reranker enabled"),
        "a body without the block must never read as a match; jack.err:\n{log}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
}
