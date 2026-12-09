#![cfg(unix)]
//! #227: the **binary** starts the local embedding server with its node.
//!
//! The library tests already prove tier selection and the argv. This file asserts the half that
//! was missing: `sage_node::ensure` — reached by a real `jack` process, not a unit test — spawns
//! the installed `llama-server`, records it in the node sentinel, and stops it with the node.
//!
//! Five contracts, each on its own test:
//!
//! * #475: an explicitly configured remote is probed FIRST, and when it does not answer the
//!   installed local engine wins the **gpu** tier with the operator's measured argv — the fallback
//!   is automatic ([`the_binary_starts_the_local_server_and_stops_it_with_the_node`]);
//! * #505: every local model fits the scripted device, so the embedder keeps the **gpu** and the
//!   judge is placed on the GPU runner selected by compute capability (`OLLAMA_LLM_LIBRARY=cuda_v13`)
//!   ([`everything_fitting_puts_the_embedder_and_the_judge_on_the_gpu`]);
//! * with no semantic tier at all (the darwin bundle shape), the node-start path reaches the turn
//!   on keyword recall: it never enters SAGE's judge provisioning and never starts the reranker's
//!   first-time downloads — the repro of job 155484's 300 s kill
//!   ([`a_keyword_only_install_skips_memory_stack_provisioning`] and
//!   [`a_keyword_only_install_never_starts_the_reranker_downloads`]);
//! * but the judge is SAGE's and independent of the embed tier: an explicit gate opt-in on the
//!   same keyword-only shape DOES ask the node for it, and only the download routes are withheld
//!   ([`an_explicit_gate_opt_in_asks_for_the_judge_with_no_embedding_tier`]);
//! * with no local install, the configured remote is the **only** tier
//!   ([`the_configured_remote_is_the_first_tier_from_the_binary`]).
//!
//! These are stand-ins: `sage-gui` is a python listener that binds Jack's REST port and holds
//! connections (so `jack --dump-tasks` stays alive long enough to be signalled, the same fixture
//! `sage_node_signal.rs` uses), and `llama-server` is a python HTTP server that records the argv
//! it was launched with and answers a 1536-dim OpenAI embeddings probe. No real model, no real
//! node — the point is the WIRING, which does not depend on either.

mod common;

use common::{pid_alive, write_executable};
// The gate's env NAME comes from the product, not a second literal: the generated self-map scans
// every `JACK_` string literal in `crates/**` (integration tests included), so a copied spelling
// here would drift the conformance artifact (#448).
use jack_sage::cuda_cache;
use jack_sage::judge_server::GATE_ENV;
// #489: the embedder knob's NAME, taken from the product for the same reason as `GATE_ENV` above.
use jack_sage::EMBED_URL_ENV;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: bind the REST address jack chose and hold every connection open
/// WITHOUT answering, so jack's SAGE call blocks and jack stays up. The dashboard setup reads
/// (judge Ollama status, reranker status, health) are the exception: a direct 404 keeps the
/// judge/rerank reconciliation off their socket timeouts, so a gate-on run stays inside the test's
/// own deadline rather than spending ~20 s waiting out the fake (#448).
///
/// Every request line is appended to `EMBED_TEST_NODE_LEDGER` when that names a file, so a test
/// can assert which routes Jack never called (the provisioning routes, #448).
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
ledger = os.environ.get("EMBED_TEST_NODE_LEDGER")
# #452: the node environment Jack spawned is the ONE place the judge's placement is shaped, so
# record the two vars that decide it. A CPU pin here is the whole "judge on CPU" mechanism.
envfile = os.environ.get("EMBED_TEST_NODE_ENV")
if envfile:
    with open(envfile, "w", encoding="utf-8") as f:
        f.write("OLLAMA_LLM_LIBRARY=%s\n" % os.environ.get("OLLAMA_LLM_LIBRARY", ""))
        f.write("SAGE_LOCAL_JUDGE_MODEL=%s\n" % os.environ.get("SAGE_LOCAL_JUDGE_MODEL", ""))
        # #506: the CUDA JIT cache pair the managed Ollama inherits through the node.
        f.write("CUDA_CACHE_PATH=%s\n" % os.environ.get("CUDA_CACHE_PATH", ""))
        f.write("CUDA_CACHE_MAXSIZE=%s\n" % os.environ.get("CUDA_CACHE_MAXSIZE", ""))
# `EMBED_TEST_RERANKER=down` answers the managed-reranker status as a build that HAS the
# reranker but has neither installed its engine nor downloaded its model, with nothing running.
# That is the shape whose guided setup would stream a 15-minute install plus a 636 MB model.
reranker_down = os.environ.get("EMBED_TEST_RERANKER") == "down"
host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
held = []
while True:
    c, _ = s.accept()
    try:
        head = c.recv(65536)
    except OSError:
        continue
    line = head.split(b"\r\n", 1)[0]
    if ledger:
        with open(ledger, "a", encoding="utf-8") as f:
            f.write(line.decode("utf-8", "replace").split(" ", 1)[-1] + "\n")
    if reranker_down and b"/v1/dashboard/reranker/setup/status" in line:
        body = json.dumps({
            "available": True, "os": "linux", "binary_found": False,
            "engine_installed": False, "install_supported": True, "engine_bytes": 0,
            "model_name": "bge-reranker-v2-m3 (Q8_0)", "model_bytes": 0,
            "model_ready": False, "downloading": False, "installing": False,
            "running": False, "managed": False, "url": "http://%s" % addr,
        }).encode()
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                  + str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
        c.close()
    elif b"/v1/dashboard/" in line:
        c.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        c.close()
    else:
        held.append(c)
"#;

/// A `llama-server` stand-in: record the argv the product launched, then serve the pinned model's
/// embedding width on the loopback port it was given. Jack discards the child's stdout/stderr
/// (`Stdio::null`), so the argv file is the only witness of the launch flags.
const FAKE_LLAMA: &str = r#"#!/usr/bin/env python3
import json, os, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

args = sys.argv[1:]
# #505: the placement layer probes this binary with `--list-devices` before it is launched to
# serve. Answer that one-shot read from EMBED_TEST_DEVICES (default: one 8192 MiB CUDA device at
# compute 8.9, so "everything fits" is the scripted shape) and exit. This must NOT write the argv
# file: that file is the witness for the SERVE launch.
if "--list-devices" in args:
    print(os.environ.get("EMBED_TEST_DEVICES", """ggml_cuda_init: found 1 CUDA devices:
  Device 0: Fake GPU, compute capability 8.9, VMM: yes
Available devices:
  CUDA0: Fake GPU (8192 MiB, 8192 MiB free)
"""))
    sys.exit(0)
with open(os.environ["EMBED_TEST_ARGV"], "w") as f:
    f.write(" ".join(args))
host = args[args.index("--host") + 1]
port = int(args[args.index("--port") + 1])

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        body = json.dumps({"data": [{"embedding": [0.0] * 1536}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass

HTTPServer((host, port), Handler).serve_forever()
"#;

/// A configured "remote" embedder that WOULD answer: it records the first request it receives and
/// serves 1536 dims. Its port is published to a file so the test can build `JACK_EMBED_URL`.
const FAKE_REMOTE: &str = r#"#!/usr/bin/env python3
import json, os
from http.server import BaseHTTPRequestHandler, HTTPServer

hits = os.environ["EMBED_TEST_REMOTE_HITS"]

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        with open(hits, "a") as f:
            f.write("hit\n")
        body = json.dumps({"data": [{"embedding": [0.0] * 1536}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass

server = HTTPServer(("127.0.0.1", 0), Handler)
with open(os.environ["EMBED_TEST_REMOTE_PORT"], "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
"#;

/// A per-test scratch dir that is removed on EVERY exit path, and every child it started.
///
/// #644: the old `fn scratch` removed the directory only at the END of a passing test — a failed
/// assertion (or any `panic!` before that last line) left a ~795 MB `jack227-*` dir behind carrying
/// a copy of the embed model. On the fleet host `/tmp` IS the root filesystem, so hundreds of those
/// filled it. The directory is now owned by a guard whose `Drop` runs during unwinding too, and the
/// same guard owns every spawned `Child`, so a panicking test leaves neither a directory nor an
/// orphaned process behind.
///
/// Which exit path is covered by what, stated exactly:
/// * **normal return** — the test's own teardown still runs first (it asserts on the exit!), then
///   `Drop` finds each child already reaped and removes the directory;
/// * **panicking assertion** — `Drop` runs while unwinding: `SIGTERM` to each live child, wait
///   bounded by [`SIGTERM_EXIT_SECS`], then `SIGKILL`, then remove the directory. `SIGTERM` first
///   because that is the product's graceful path, the one that stops the node AND the
///   `llama-server` the node owns — a bare `SIGKILL` would strand the grandchildren;
/// * **`SIGKILL` of this test binary** — no `Drop` runs, so the directory and any child DO survive.
///   That residue is now small in the only place it matters: the build host points `TMPDIR` at its
///   data volume, off the root disk, and the pre-clean in [`Scratch::new`] reuses the name so the
///   next run overwrites rather than accumulates. A guard cannot cover an uncatchable signal;
///   moving the residue off the filling partition is the only thing that can, and it is done there.
///
/// `Deref<Target = Path>` keeps every call site reading as before (`dir.join(..)`, `&dir` for a
/// `&Path` parameter). The children sit behind a `RefCell` because a test hands `&dir` and
/// `&mut dir.child(slot)` to the same helper at once; `RefCell` lets the shared path view and the
/// mutable child view coexist without threading a second `PathBuf` through every function.
struct Scratch {
    root: PathBuf,
    /// Owned so `Drop` can reap them. A bare pid would not do: `kill` on a handle the test already
    /// reaped is refused by std (ECHILD) and can never re-signal a recycled pid, and `try_wait`
    /// distinguishes "still running" from "already reaped" without a race.
    children: std::cell::RefCell<Vec<Child>>,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        // Kept SHORT: `herdr_launch.rs::the_test_socket_path_fits_the_sun_path_budget` measures the
        // socket-path budget for the tests that bind one, so the name is a fixed prefix plus the tag
        // and the pid — never a deep path.
        let root = std::env::temp_dir().join(format!("jack227-{tag}-{}", std::process::id()));
        // Belt-and-braces against a dir left by a previous SIGKILLed run (which no `Drop` can
        // reach). Not the fix, and nothing downstream relies on it for teardown.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch dir");
        Self {
            root,
            children: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Spawn `what` from `cmd` and take ownership of the child. Returns the slot
    /// [`Scratch::child`] hands back, so a test never keeps the `Child` in a local it owns — a
    /// local is exactly what made the orphans: nothing tied it to a cleanup path.
    ///
    /// Takes `&mut Command` because every call site builds one inline (`base_command(..).env(..)`),
    /// and that chain is a `&mut Command` borrowing a statement temporary. The temporary outlives
    /// this call, so the spawn still sees the fully-configured command.
    fn spawn(&self, what: &str, cmd: &mut Command) -> usize {
        let child = cmd
            .spawn()
            .unwrap_or_else(|err| panic!("spawn {what}: {err}"));
        self.adopt(child)
    }

    /// Take ownership of an already-spawned child (the remote stub is started by a helper).
    fn adopt(&self, child: Child) -> usize {
        let mut children = self.children.borrow_mut();
        children.push(child);
        children.len() - 1
    }

    /// The child in `slot`, as the `&mut Child` every wait/signal helper here takes.
    fn child(&self, slot: usize) -> std::cell::RefMut<'_, Child> {
        std::cell::RefMut::map(self.children.borrow_mut(), |children| &mut children[slot])
    }

    /// The child's pid, for the `signal(pid, ..)` helper, which takes a number rather than a handle.
    fn pid(&self, slot: usize) -> u64 {
        u64::from(self.children.borrow()[slot].id())
    }

    /// Stop the child in `slot` and reap it now, so a passing test does not leave the reaping (and
    /// its grace window) to `Drop`.
    fn stop(&self, slot: usize) {
        let mut children = self.children.borrow_mut();
        let _ = children[slot].kill();
        let _ = children[slot].wait();
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.root
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // `get_mut` (not `borrow_mut`): `Drop` has `&mut self`, so no runtime borrow check is owed
        // here even if a `RefMut` outlived its statement (it cannot, but this needs no argument).
        for child in self.children.get_mut() {
            // Signal only a child that is still RUNNING. A passing test has already driven this
            // teardown itself, so the wait below is a no-op there and the graceful grace is only
            // paid by a panicking one.
            if matches!(child.try_wait(), Ok(None)) {
                signal(u64::from(child.id()), libc::SIGTERM);
                let _ = wait_child_exit(child, SIGTERM_EXIT_SECS);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Serialise the tests in this binary.
///
/// The product picks every server port by binding `0`, dropping the listener, then handing the
/// number to the child — a measurement it documents as a readiness failure, not a silent wrong
/// endpoint. Two of these tests running at once can therefore race for the same just-freed port:
/// one child binds it and the other exits before answering, so an arm that pins a tier would fall
/// back to CPU by luck (p8299 msrv-floor job 155937: `gpu: the server exited before answering the
/// probe (exit status: 1)` with nothing on the judge probe). The tests are the only process group
/// in this container, so making them take turns removes the race without a retry or a sleep.
static SUITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SUITE.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn sentinel(dir: &Path) -> PathBuf {
    dir.join("sage").join("jack-node.json")
}

fn sentinel_json(dir: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(sentinel(dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Start the remote stub and return (child, full `/v1/embeddings` URL).
fn start_remote(dir: &Path) -> (Child, String) {
    let bin = write_executable(&dir.join("remote-embedder"), FAKE_REMOTE);
    let port_file = dir.join("remote.port");
    let mut child = Command::new(&bin)
        .env("EMBED_TEST_REMOTE_PORT", &port_file)
        .env("EMBED_TEST_REMOTE_HITS", dir.join("remote.hits"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn remote stub");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("http://127.0.0.1:{port}/v1/embeddings"));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the remote stub never published its port");
}

/// The env every spawn shares: an isolated HOME/data root and a readable 32-byte agent key, so the
/// live transport is built (`jack-sage` rejects any other seed length before dialing the node).
fn base_command(dir: &Path, node: &Path) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    std::fs::write(dir.join("sage").join("agent.key"), [0u8; 32]).expect("agent key");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("EMBED_TEST_NODE_LEDGER", dir.join("node.ledger"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr file"),
        ));
    cmd
}

/// Wait until the sentinel records a live node with an attacher AND the `embed` record, then
/// return the parsed sentinel.
fn wait_attached_with_embed(dir: &Path, jack: &mut Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if attached && v.get("embed").is_some() {
                // Give ensure() the instant it needs to set ATTACHED after writing the claim.
                std::thread::sleep(Duration::from_millis(250));
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never attached its node with an embed record; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_gone(pid: u64, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !pid_alive(pid)
}

/// #505: how long a SIGTERMed `jack` may take to EXIT before the test calls it a deadlock.
///
/// The teardown is bounded but ADDITIVE against a node that never answers `/ready`: the
/// vote-settle poll runs for 3 s, the first-setup probe costs up to 400 ms, the start-lock wait is
/// 2 s, and `stop_pid` waits up to 20 × 150 ms per pid. Under `msrv-floor` load that stack
/// overran the old 8 s (`everything_fitting_...` red in job 182452, then green on retry at
/// 4.07 s). This is still a PROCESS-STATE deadline — [`wait_child_exit`] polls `try_wait`; it is
/// not a sleep, and the assertion still requires that jack actually exited.
const SIGTERM_EXIT_SECS: u64 = 20;

fn wait_child_exit(child: &mut Child, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    matches!(child.try_wait(), Ok(Some(_)))
}

/// The millisecond value a teardown marker records for `step`, or `None` when it does not name it
/// with a numeric one (#505).
fn step_ms(line: &str, step: &str) -> Option<u128> {
    let rest = line.split(&format!(" {step}=")).nth(1)?;
    rest.split("ms").next()?.parse().ok()
}

fn signal(pid: u64, sig: libc::c_int) {
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

/// #475: the configured remote is probed **first**; when it does not answer, the installed local
/// engine wins the **gpu** tier automatically with the measured GPU argv, and the server dies with
/// the node.
#[test]
fn the_binary_starts_the_local_server_and_stops_it_with_the_node() {
    let _serial = serial();
    let dir = Scratch::new("gpu");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");
    let env_file = dir.join("node.env");
    // #475: a configured-but-unreachable remote. Port 1 is never served, so the probe is refused
    // at once — the prompt, bounded "did not answer" case that must fall back to the local tier.
    let remote_url = "http://127.0.0.1:1/v1/embeddings".to_string();

    let mut cmd = base_command(&dir, &node);
    // #452 control arm: with the gate OFF neither SAGE's judge nor the CPU pin is configured; the
    // embedder keeps the shipped GPU → CPU order like it does with the gate on.
    cmd.env(GATE_ENV, "off")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("JACK_EMBED_URL", &remote_url)
        .env("EMBED_TEST_ARGV", &argv_file)
        .env("EMBED_TEST_NODE_ENV", &env_file);
    let jack = dir.spawn("jack", &mut cmd);

    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu"),
        "the local GPU tier must win over a configured remote; sentinel:\n{snap:#}\n\
         jack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the gpu tier records the child's pid");
    let url = embed
        .get("url")
        .and_then(serde_json::Value::as_str)
        .expect("embed url");
    assert!(
        url.starts_with("http://127.0.0.1:") && url.ends_with("/v1/embeddings"),
        "{url}"
    );

    // The launch flags are the operator's measurement — a selector that dropped one would fill
    // the store with vectors incomparable with the remote tier. The context/batch budget is
    // pinned too (#448): the tier above is `gpu` only because the stand-in answered a 1536-dim
    // probe, and the server must not be handed a larger window/batch than this budget.
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    for flag in [
        "--embedding",
        "--pooling last",
        "--override-kv qwen2.attention.causal=bool:false",
        "--host 127.0.0.1",
        "-ngl 99",
        "-c 512",
        "-b 512",
        "-ub 512",
    ] {
        assert!(argv.contains(flag), "missing `{flag}` in argv: {argv}");
    }
    assert_eq!(
        argv.matches("--model").count(),
        1,
        "the GGUF must be named once: {argv}"
    );

    assert!(pid_alive(server_pid), "the embedding server must be live");
    // #452 control: with the gate off there is no judge to place, so the CPU pin must be REMOVED
    // from the node environment rather than inherited from the launch shell.
    let node_env = std::fs::read_to_string(&env_file).expect("the node was spawned");
    assert!(
        node_env.contains("OLLAMA_LLM_LIBRARY=\n"),
        "the gate-off node must not carry a judge CPU pin:\n{node_env}"
    );

    // The last attacher's teardown stops the server WITH the node.
    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the embedding server (pid {server_pid}) outlived the node — #227 regression"
    );
    assert!(
        !sentinel(&dir).exists(),
        "the teardown must remove the node sentinel"
    );
}

/// No local install: the explicitly configured remote is the FIRST tier and serves the session,
/// and no local child is spawned.
#[test]
fn the_configured_remote_is_the_first_tier_from_the_binary() {
    let _serial = serial();
    let dir = Scratch::new("remote");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    // The stub is spawned by a helper, so it is adopted rather than spawned through the guard —
    // either way `Drop` reaps it if an assertion fails before the explicit stop below.
    let (remote, remote_url) = start_remote(&dir);
    let remote_slot = dir.adopt(remote);

    let mut cmd = base_command(&dir, &node);
    cmd.env("JACK_EMBED_URL", &remote_url)
        .env("EMBED_TEST_ARGV", dir.join("argv"))
        .env("EMBED_TEST_REMOTE_HITS", dir.join("remote.hits"));
    let jack = dir.spawn("jack", &mut cmd);

    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("remote"),
        "the configured remote must serve as the fallback tier; sentinel:\n{snap:#}\n\
         jack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    assert!(
        embed.get("pid").is_none(),
        "the remote tier owns no child; sentinel:\n{snap:#}"
    );
    assert_eq!(
        embed.get("url").and_then(serde_json::Value::as_str),
        Some(remote_url.as_str())
    );
    assert!(
        dir.join("remote.hits").exists(),
        "the probe must have measured the remote, not assumed it"
    );
    assert!(
        !dir.join("argv").exists(),
        "no local server may be spawned when no install exists"
    );

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
    // The stub is reaped by the guard; stopping it here keeps the passing path explicit.
    dir.stop(remote_slot);
}

/// #505: every local model goes on the GPU when it fits, per model — the embedder at `-ngl 99`
/// and the judge on the GPU runner the fit calculation selected (compute 8.9 -> `cuda_v13`).
///
/// This is the binary-level witness: a real `jack` process probes the fake engine's
/// `--list-devices`, builds the node environment from the placement, and launches the embedder.
/// The scripted device is 8192 MiB, so everything fits. The partial-fit / all-CPU / override arms
/// are the injected-device unit tests in `jack_sage::placement`.
#[test]
fn everything_fitting_puts_the_embedder_and_the_judge_on_the_gpu() {
    let _serial = serial();
    let dir = Scratch::new("judge-cpu");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let argv_file = dir.join("argv");
    let env_file = dir.join("node.env");

    let mut cmd = base_command(&dir, &node);
    cmd.env(GATE_ENV, "on")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("EMBED_TEST_ARGV", &argv_file)
        .env("EMBED_TEST_NODE_ENV", &env_file);
    let jack = dir.spawn("jack", &mut cmd);

    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let embed = snap.get("embed").expect("embed record");
    let tier = embed.get("tier").and_then(serde_json::Value::as_str);
    let report = embed
        .get("report")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let argv = std::fs::read_to_string(&argv_file).expect("the server was launched");
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let node_env = std::fs::read_to_string(&env_file).expect("the node was spawned");
    assert_eq!(
        tier,
        Some("gpu"),
        "the embedder is the frequent path and keeps the card; sentinel:\n{snap:#}\njack.err:\n{err}"
    );
    assert!(
        !report.contains("yielded to the managed memory judge"),
        "the embedder no longer yields the card: {report}"
    );
    assert!(
        argv.contains("-ngl 99"),
        "the GPU tier offloads as it always did: {argv}"
    );
    // #505: the scripted device has room for every model, so the judge is placed on the GPU with
    // the runner the compute capability selects. The managed Ollama inherits the value.
    assert!(
        node_env.contains("OLLAMA_LLM_LIBRARY=cuda_v13"),
        "a fitting GPU placement must pin the compute-8.9 CUDA runner:\n{node_env}"
    );
    assert!(
        node_env.contains(&format!(
            "SAGE_LOCAL_JUDGE_MODEL={}",
            jack_sage::judge_server::JUDGE_MODEL
        )),
        "the gate is on, so SAGE must be told to build its judge:\n{node_env}"
    );
    // #506: the managed Ollama's runner inherits the node environment, so the shared CUDA JIT
    // cache is set here with the config home this run resolved (JACK_CONFIG_DIR = the scratch dir).
    let cache_dir = cuda_cache::cache_dir_under(&dir);
    assert!(
        node_env.contains(&format!(
            "{}={}",
            cuda_cache::CUDA_CACHE_PATH_ENV,
            cache_dir.display()
        )),
        "the node must carry the shared CUDA JIT cache path {}:\n{node_env}",
        cache_dir.display()
    );
    assert!(
        node_env.contains(&format!(
            "{}={}",
            cuda_cache::CUDA_CACHE_MAXSIZE_ENV,
            cuda_cache::CUDA_CACHE_MAXSIZE
        )),
        "the node must carry the CUDA JIT cache cap:\n{node_env}"
    );
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("a local tier records the child's pid");
    assert!(pid_alive(server_pid), "the embedding server must be live");

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the local embedding server (pid {server_pid}) outlived the node"
    );
}

/// #505: the SIGNAL teardown names every step it ran with its elapsed milliseconds, so the next
/// `jack did not exit on SIGTERM` points at the step that ate the time instead of leaving only the
/// bound to read. The fixture's node never answers `/ready`, so the run really crosses the
/// first-setup probe, the 3 s vote-settle poll, and `stop` — the additive stack the bound covers.
///
/// The line is stderr-gated to the signal path (where this teardown already speaks); a clean exit
/// stays quiet, so a normal run gains no line. This test drives the ordinary teardown to its end
/// through that path, so the diagnostic cannot rot silently.
#[test]
fn the_signal_teardown_names_each_step_with_elapsed_milliseconds() {
    let _serial = serial();
    let dir = Scratch::new("teardown-marker");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = dir.spawn("jack", &mut base_command(&dir, &node));
    let _snap = wait_attached_with_embed(&dir, &mut dir.child(jack));

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );

    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let line = err
        .lines()
        .find(|l| l.contains("teardown:"))
        .unwrap_or_else(|| panic!("the teardown must name its steps; jack.err:\n{err}"));
    for step in ["lock", "first_setup", "vote_settle", "stop"] {
        assert!(
            step_ms(line, step).is_some(),
            "the teardown marker must name `{step}` with a numeric ms value: {line}"
        );
    }
    assert!(
        step_ms(line, "total").is_some(),
        "the teardown marker must carry a numeric total: {line}"
    );
    // The stack this marker exists to expose is real on this fixture, not a zeroed placeholder:
    // the poll loop is the dominant step.
    assert!(
        step_ms(line, "vote_settle").is_some_and(|ms| ms >= 2_500),
        "the node never answers /ready, so the vote-settle poll must dominate: {line}"
    );
}

/// #448, the darwin shape: no local engine, no remote, and the gate at its default (ON) — exactly
/// the bundle that hung job 155484 to its 300 s kill. With no semantic tier the node-start path
/// must reach the turn on keyword recall. SAGE's provisioning is deliberately not attempted: the
/// judge's routes stream a 900 s Ollama install (which a *default-on* switch does not license; an
/// explicit opt-in does — see the sibling test) and the reranker's stream a 15-minute
/// engine/model download a keyword-only install can never use. The ledger proves the routes were
/// never called (the old code called them the moment the dashboard answered), and the sentinel
/// records the measured no-tier shape rather than a stale tier claim.
#[test]
fn a_keyword_only_install_skips_memory_stack_provisioning() {
    let _serial = serial();
    let dir = Scratch::new("keyword-only");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let jack = dir.spawn("jack", &mut base_command(&dir, &node));
    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("none"),
        "no engine and no remote is the measured no-tier shape; sentinel:\n{snap:#}\njack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    // #448: only the LONG streams are withheld. The reranker's status read (and the adoption of a
    // sidecar that is already running) is how the session tells the truth about the node, so it
    // is not tier-gated; its first-time engine/model downloads are.
    for forbidden in [
        "/v1/dashboard/embeddings/",
        "/v1/dashboard/reranker/setup/install-engine",
        "/v1/dashboard/reranker/setup/download",
    ] {
        assert!(
            !ledger.contains(forbidden),
            "a keyword-only install must not enter SAGE provisioning ({forbidden}); ledger:\n{ledger}"
        );
    }
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        err.contains("skipped this run"),
        "the skip must be named, not silent; jack.err:\n{err}"
    );

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
}

/// #448: a keyword-only install must not START the reranker's first-time downloads. The status
/// read is allowed — it is how Jack reports what the node serves — but with `tier: "none"` the
/// `install-engine` (up to 15 minutes) and `download` (a 636 MB model) streams can never be used
/// by anything, and on the darwin bundle that is the hold the 300 s kill was made of. The node
/// here HAS the reranker and reports it down with nothing installed, so the refusal can only come
/// from the tier gate; the ledger proves no stream was entered and the line names the skip.
#[test]
fn a_keyword_only_install_never_starts_the_reranker_downloads() {
    let _serial = serial();
    let dir = Scratch::new("keyword-rerank");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let mut cmd = base_command(&dir, &node);
    cmd.env("EMBED_TEST_RERANKER", "down")
        // #536: the managed CPU tier is reachable only with this explicit opt-in, and THIS test is
        // about the #448 download gate INSIDE that tier. An unset switch would be OFF, so the
        // tier-gated skip line this test grades would never be produced.
        .env("SAGE_RERANK_ENABLED", "1");
    let jack = dir.spawn("jack", &mut cmd);
    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert_eq!(
        snap.get("embed")
            .and_then(|e| e.get("tier"))
            .and_then(serde_json::Value::as_str),
        Some("none"),
        "the fixture has no engine and no remote; sentinel:\n{snap:#}\njack.err:\n{err}"
    );

    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    assert!(
        ledger.contains("/v1/dashboard/reranker/setup/status"),
        "the status read is how the session reports what the node serves; ledger:\n{ledger}"
    );
    for forbidden in [
        "/v1/dashboard/reranker/setup/install-engine",
        "/v1/dashboard/reranker/setup/download",
        "/v1/dashboard/reranker/setup/start",
    ] {
        assert!(
            !ledger.contains(forbidden),
            "a keyword-only install must not enter the reranker's setup stream ({forbidden}); \
             ledger:\n{ledger}"
        );
    }
    assert!(
        err.contains("there is no semantic embedding tier to rerank") && err.contains("skipped"),
        "the skip must be loud and name the reason; jack.err:\n{err}"
    );

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
}

/// #448: the judge belongs to SAGE and is INDEPENDENT of Jack's embedding tier. The skip above is
/// not "a keyword-only install may never have a judge"; it is "a *default-on* switch must not spend
/// a 900 s runtime download on a device that never asked". The same keyword-only shape with the
/// switch set explicitly must still ask the node — this is the shape `judge_single_instance` runs,
/// and the seam it asserts. The fake node 404s the dashboard routes, so the ask is visible in the
/// ledger and the refusal is loud, without any download or hold.
#[test]
fn an_explicit_gate_opt_in_asks_for_the_judge_with_no_embedding_tier() {
    let _serial = serial();
    let dir = Scratch::new("keyword-opt-in");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);

    let mut cmd = base_command(&dir, &node);
    cmd.env(GATE_ENV, "on");
    let jack = dir.spawn("jack", &mut cmd);
    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("none"),
        "the tier is measured, not implied by the opt-in; sentinel:\n{snap:#}\njack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );

    let ledger = std::fs::read_to_string(dir.join("node.ledger")).unwrap_or_default();
    assert!(
        ledger.contains(jack_sage::judge_server::EMBEDDINGS_STATUS_PATH),
        "an explicit opt-in must ask the node for its managed runtime even with no embed \
         tier; ledger:\n{ledger}"
    );
    assert!(
        !ledger.contains(jack_sage::judge_server::OLLAMA_INSTALL_PATH),
        "the 404 status must stop the provisioning before any install stream; ledger:\n{ledger}"
    );
    assert!(
        !ledger.contains("/v1/dashboard/reranker/setup/install-engine")
            && !ledger.contains("/v1/dashboard/reranker/setup/download"),
        "the reranker's first-time downloads need a semantic tier; ledger:\n{ledger}"
    );

    let err = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        err.contains("could not be prepared"),
        "a refused setup must be loud, never silent (#447); jack.err:\n{err}"
    );
    assert!(
        !err.contains("yielded to the managed memory judge"),
        "the embedder no longer yields the card (#452); jack.err:\n{err}"
    );

    signal(dir.pid(jack), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(jack), SIGTERM_EXIT_SECS),
        "jack did not exit on SIGTERM"
    );
}

/// #489 rule 1, at the binary: a session that SET `JACK_EMBED_URL` keeps it and does NOT adopt the
/// local embedder its node records.
///
/// The first Jack starts the node and its local `gpu` tier, which the sentinel records. A second
/// Jack then attaches to that SAME node with a remote endpoint configured. The adopt path is the
/// defect: it re-exported the node's recorded local URL over the operator's choice, so two live
/// sessions held connections to `127.0.0.1:42351` while their environment named the fleet host
/// embedder. The log is the witness because the adopted/kept decision is exactly what it prints:
/// before #489 the second Jack says "joined the running SAGE node's embedding tier gpu at <local>";
/// after it, "keeping the configured embedding tier at <remote>".
///
/// The URL is unreachable on purpose: an ATTACH never probes (the deciding half is `adopt_embed`),
/// so a dead endpoint keeps the test bounded and proves the precedence is a decision rather than a
/// side effect of a successful probe.
#[test]
fn a_second_session_keeps_its_configured_embed_url_instead_of_adopting_the_node_record() {
    let _serial = serial();
    let dir = Scratch::new("precedence");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");
    let remote_url = "http://127.0.0.1:9/v1/embeddings";

    // A: starts the node and the local gpu tier (no JACK_EMBED_URL set).
    let mut cmd = base_command(&dir, &node);
    cmd.env(GATE_ENV, "off")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("EMBED_TEST_ARGV", dir.join("argv"));
    let first = dir.spawn("the first jack", &mut cmd);
    let snap = wait_attached_with_embed(&dir, &mut dir.child(first));
    let embed = snap.get("embed").expect("embed record");
    assert_eq!(
        embed.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu"),
        "the owner must have recorded a LOCAL tier to adopt; sentinel:\n{snap:#}\njack.err:\n{}",
        std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
    );
    let server_pid = embed
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the gpu tier records the child's pid");

    // B: attaches to the SAME node with a configured remote. `base_command` creates its stderr
    // file, so the handle is replaced here to keep A's log from being truncated by B.
    let b_err = dir.join("jack-b.err");
    let mut cmd = base_command(&dir, &node);
    cmd.env(GATE_ENV, "off")
        .env(EMBED_URL_ENV, remote_url)
        .stderr(Stdio::from(
            std::fs::File::create(&b_err).expect("b stderr"),
        ));
    let second = dir.spawn("the second jack", &mut cmd);

    let deadline = Instant::now() + Duration::from_secs(40);
    let log = loop {
        let log = std::fs::read_to_string(&b_err).unwrap_or_default();
        if log.contains("keeping the configured embedding tier") {
            break log;
        }
        if Instant::now() >= deadline {
            // Stop it here rather than leaving it to `Drop`: the panic message below reads A's log,
            // and B's own teardown is what the operator will want named.
            dir.stop(second);
            panic!(
                "the attaching session never kept its configured endpoint; jack-b.err:\n{log}\n\
                 jack.err:\n{}",
                std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        log.contains(remote_url),
        "the kept endpoint must be named so the operator knows what this session uses:\n{log}"
    );
    assert!(
        !log.contains("joined the running SAGE node's embedding tier"),
        "a set JACK_EMBED_URL must NOT adopt the node's local record (#489):\n{log}"
    );
    // The node record is still A's and still local: B adopted nothing and wrote nothing.
    let after = sentinel_json(&dir).expect("sentinel still present");
    assert_eq!(
        after
            .get("embed")
            .and_then(|e| e.get("url"))
            .and_then(serde_json::Value::as_str),
        embed.get("url").and_then(serde_json::Value::as_str),
        "an attacher must not rewrite the owner's embed record; sentinel:\n{after:#}"
    );

    // B leaves first (A is still attached), then A leaves as the last attacher and stops both.
    signal(dir.pid(second), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(second), SIGTERM_EXIT_SECS),
        "the attaching jack did not exit on SIGTERM"
    );
    assert!(
        pid_alive(server_pid),
        "the embedder must outlive the exit of a non-last attacher"
    );
    signal(dir.pid(first), libc::SIGTERM);
    assert!(
        wait_child_exit(&mut dir.child(first), SIGTERM_EXIT_SECS),
        "the owner jack did not exit on SIGTERM"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the last attacher's teardown must stop the embedding server"
    );
}

/// #489 rule 2: a spawned embedder dies with its owner even when the owner runs NO exit hook.
///
/// The issue's orphan had a parent that had exited, leaving the 8.7 GB `llama-server` re-parented
/// to `systemd --user` for 27 h. `SIGKILL` is the shape that produces it: no `detach_on_exit`, no
/// signal handler, no `LocalServer::drop` — so nothing in Jack can stop the child, and only a
/// kernel-level tie saves it. This is that tie, asserted at the binary: the embedder is a child of
/// the `jack` process, so `PR_SET_PDEATHSIG` (armed in `embed_server::spawn`'s `pre_exec`) makes
/// the kernel kill it the moment its owner is gone.
///
/// The measurement is the death of a process this test never signals: `wait_gone` polls
/// `/proc/<pid>`, and the only signal sent here goes to JACK. Before #489 the child survived (the
/// test failed on that assert), which is what makes it a gate rather than a tautology.
#[cfg(target_os = "linux")]
#[test]
fn the_embedding_server_dies_when_a_sigkilled_owner_leaves() {
    let _serial = serial();
    let dir = Scratch::new("pdeathsig");
    common::guard_thread(&dir);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let llama = write_executable(&dir.join("llama-server"), FAKE_LLAMA);
    let gguf = dir.join("gte.gguf");
    std::fs::write(&gguf, b"stub").expect("gguf stub");

    let mut cmd = base_command(&dir, &node);
    cmd.env(GATE_ENV, "off")
        .env("JACK_LLAMA_SERVER_BIN", &llama)
        .env("JACK_EMBED_GGUF", &gguf)
        .env("EMBED_TEST_ARGV", dir.join("argv"));
    let jack = dir.spawn("jack", &mut cmd);
    let snap = wait_attached_with_embed(&dir, &mut dir.child(jack));
    let server_pid = snap
        .get("embed")
        .and_then(|e| e.get("pid"))
        .and_then(serde_json::Value::as_u64)
        .expect("the gpu tier records the child's pid");
    assert!(pid_alive(server_pid), "the embedding server must be live");

    // SIGKILL: no handler runs, so the ONLY thing that can stop the child is the kernel tie.
    signal(dir.pid(jack), libc::SIGKILL);
    assert!(
        wait_child_exit(&mut dir.child(jack), 8),
        "jack did not die on SIGKILL, so nothing is being measured"
    );
    assert!(
        wait_gone(server_pid, 5),
        "the embedding server (pid {server_pid}) outlived a SIGKILLed owner — this is the #489 \
         orphan: nothing reaps it, and it holds the card until the next Jack happens to"
    );

    // No teardown ran (that is the point), so this test stops the node it started itself.
    let node_pid =
        sentinel_json(&dir).and_then(|v| v.get("pid").and_then(serde_json::Value::as_u64));
    if let Some(node_pid) = node_pid.filter(|p| pid_alive(*p)) {
        signal(node_pid, libc::SIGKILL);
        let _ = wait_gone(node_pid, 5);
    }
}
