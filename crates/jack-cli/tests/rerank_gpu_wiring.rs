#![cfg(unix)]
//! #505: Jack owns a **GPU** reranker when the fit grants it a device.
//!
//! The stand-ins model the whole shape without a graphics card:
//!
//! * the fake `llama-server` answers `--list-devices` with the measured 2 GB MX130 line, so the
//!   placement grants the reranker 392 MiB, and answers `/v1/rerank` once Jack spawns it with
//!   `--rerank`;
//! * the fake `sage-gui` starts with a STORED MANAGED preference (health reports a different
//!   model, status says `managed=true`, URL 8082) — exactly the state that overrides the env
//!   triple — and flips only when a `/v1/dashboard/settings/reranker` save signed by the NODE
//!   OPERATOR (`<home>/agent.key`, the CEREBRUM Root id) arrives; a companion-signed save is 403;
//! * a fake `sage-gui` seeded as a FRESH node (`RERANK_TEST_MANAGED=0`) reports the env triple
//!   directly, so Jack must verify it and write nothing ([`a_fresh_node_keeps_the_env_triple_and_never_calls_setup_start`]);
//! * the test asserts the dynamic port (never 8082), the `-ngl 99` argv, the env triple, the
//!   sentinel's `owner: "jack"` record, and that the server dies with Jack.
//!
//! The Jack binary is COPIED into the scratch prefix so `RerankLocation::locate` reads
//! `<scratch>/etc/jack/rerank-engine.json`; the real `target/` record is never touched.
//!
//! #536: a GPU start that fails is NO RERANKING — never SAGE's managed CPU sidecar. The
//! over-budget test pins that the failure sends no `setup/start`, no `/v1/rerank` to 8082, and
//! clears the stored preference; the fitting-GPU test is the positive control (an explicitly
//! enabled GPU reranker still runs).

mod common;

/// The reranker tests each spawn processes and pick loopback ports; `free_port` releases the
/// listener before the child binds, so two concurrent tests can choose the same port. Serialize
/// them inside this binary. A poisoned lock (a panicked test) must not fail the next one.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

use common::{pid_alive, write_executable};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A fake engine: the MX130 device line for the probe, and llama.cpp's rerank dialect when Jack
/// launches it. Every launch's argv is appended to `RERANK_TEST_ARGV`.
const FAKE_ENGINE: &str = r#"#!/usr/bin/env python3
import json, os, socket, sys, time
args = sys.argv[1:]
if "--list-devices" in args:
    sys.stdout.write(
        "ggml_cuda_init: found 1 CUDA devices:\n"
        "  Device 0: NVIDIA GeForce MX130, compute capability 5.0, VMM: yes\n"
        "Available devices:\n"
        "  CUDA0: NVIDIA GeForce MX130 (2048 MiB, 1877 MiB free)\n")
    sys.stdout.flush()
    sys.exit(0)
argvlog = os.environ.get("RERANK_TEST_ARGV")
if argvlog:
    # argv[0] identifies WHICH installed engine this launch was, so a test can prove the CUDA
    # candidate served rather than the Vulkan fallback.
    open(argvlog, "a").write(sys.argv[0] + " " + " ".join(args) + "\n")
envlog = os.environ.get("RERANK_TEST_ENGINE_ENV")
if envlog:
    with open(envlog, "a") as f:
        f.write("LD_LIBRARY_PATH=%s\n" % os.environ.get("LD_LIBRARY_PATH", ""))
        f.write("GGML_BACKEND_PATH=%s\n" % os.environ.get("GGML_BACKEND_PATH", ""))
        # #506: the shared CUDA JIT cache Jack sets on its own engine.
        f.write("CUDA_CACHE_PATH=%s\n" % os.environ.get("CUDA_CACHE_PATH", ""))
        f.write("CUDA_CACHE_MAXSIZE=%s\n" % os.environ.get("CUDA_CACHE_MAXSIZE", ""))
# #505 gap 3: model load before the port is bound, so a test can prove session start does not
# wait for the cold engine.
cold_ms = int(os.environ.get("RERANK_TEST_COLD_MS", "0") or 0)
if cold_ms:
    time.sleep(cold_ms / 1000.0)
port = int(args[args.index("--port") + 1])
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port))
bound = os.environ.get("RERANK_TEST_BOUND")
if bound:
    open(bound, "w").write("bound\n")
s.listen(16)
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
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
    count = 2
    try:
        count = len(json.loads(body.decode("utf-8")).get("documents", []))
    except Exception:
        pass
    # #505 gap 2: make the warm ten-document probe miss SAGE's budget on purpose. The CUDA
    # candidate reads its own delay so one test can make ONLY the first engine slow.
    warm_ms = int(os.environ.get("RERANK_TEST_WARM_MS", "0") or 0)
    if "cuda" in sys.argv[0]:
        warm_ms = int(os.environ.get("RERANK_TEST_WARM_MS_CUDA", str(warm_ms)) or 0)
    if count >= 10 and warm_ms:
        time.sleep(warm_ms / 1000.0)
    sys.stderr.write(
        "0.03.592.154 I slot release: id 2 | task 1 | stop processing: n_tokens = 41, truncated = 0\n")
    sys.stderr.flush()
    scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
              for i in range(count)]
    payload = json.dumps({"results": scores}).encode()
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
               "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(payload)).encode() + payload)
    c.close()
"#;

/// A fake `sage-gui` that models the node's real reranker surfaces.
///
/// `state` is the EFFECTIVE configuration — the live attached reranker with persisted prefs
/// applied, which is what `GET /v1/dashboard/settings/reranker` returns (and what hybrid recall
/// uses). `status` is the MANAGED-sidecar view (`setup/status`): on a FRESH env-adopted node it is
/// deliberately stale/empty (`running=false, url=""`) while `state` already names the env triple —
/// the false negative that fired a needless save before this fix.
///
/// `RERANK_TEST_MANAGED=1` (default) starts with a stored managed preference, so `state` names
/// SAGE's sidecar until a node-operator save clears it. `RERANK_TEST_EFFECTIVE_STALE=1` models a
/// fresh-LOOKING status (managed=false) whose effective URL is still not ours. The `POST` route is
/// `isCEREBRUMOperatorRequest`: only `X-Agent-Id` equal to `RERANK_TEST_OPERATOR_ID` with the four
/// signature headers is accepted; anything else is 403. `RERANK_TEST_REFUSE_SAVE=1` refuses even a
/// correct operator save. Every request is recorded.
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
calls = os.environ.get("RERANK_TEST_CALLS", "")
with open(os.environ["RERANK_TEST_ENV"], "w") as f:
    for k in ("SAGE_RERANK_ENABLED", "SAGE_RERANK_KIND", "SAGE_RERANK_URL",
              "SAGE_RERANK_MODEL", "SAGE_RERANK_MAX_CANDIDATES"):
        f.write("%s=%s\n" % (k, os.environ.get(k, "")))
managed = os.environ.get("RERANK_TEST_MANAGED", "1") == "1"
stale_effective = os.environ.get("RERANK_TEST_EFFECTIVE_STALE", "0") == "1"
env_url = os.environ.get("SAGE_RERANK_URL", "http://127.0.0.1:8082")
env_model = os.environ.get("SAGE_RERANK_MODEL", "SAGE-managed-sidecar")
operator = os.environ.get("RERANK_TEST_OPERATOR_ID", "")
refuse = os.environ.get("RERANK_TEST_REFUSE_SAVE", "0") == "1"
MANAGED_URL = "http://127.0.0.1:8082"
MANAGED_MODEL = "bge-reranker-v2-m3 (Q8_0)"
# The EFFECTIVE surface: ours from boot on a fresh node, or the stored preference until the save.
state = {"enabled": True,
         "model": MANAGED_MODEL if (managed or stale_effective) else env_model,
         "url": MANAGED_URL if (managed or stale_effective) else env_url}
# The MANAGED-sidecar view. A fresh node never started the sidecar.
status = {"managed": managed}

def record(line):
    if calls:
        with open(calls, "a") as f:
            f.write(line + "\n")

def headers(head):
    out = {}
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        out[k.strip().lower().decode("latin-1")] = v.strip().decode("latin-1", "replace")
    return out

def respond(c, code, body, ctype="application/json"):
    c.sendall(("HTTP/1.1 %d OK\r\nContent-Type: %s\r\nContent-Length: %d\r\n"
               "Connection: close\r\n\r\n" % (code, ctype, len(body))).encode() + body)
    c.close()

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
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
    record(method + " " + path)
    if path == "/v1/dashboard/health":
        payload = {"embedder": {"reranker": {"enabled": state["enabled"],
                                             "model": state["model"]}}}
    elif path == "/v1/dashboard/reranker/setup/status":
        if status["managed"]:
            payload = {"available": True, "running": True, "managed": True,
                       "url": MANAGED_URL, "model_name": MANAGED_MODEL,
                       "engine_installed": True, "install_supported": True,
                       "model_ready": True}
        elif state["url"] == MANAGED_URL:
            # A stale stored URL with the managed flag already cleared: the sidecar is not the
            # effective endpoint, but the stored preference still overrides the env triple.
            payload = {"available": True, "running": False, "managed": False,
                       "url": "", "model_name": MANAGED_MODEL,
                       "engine_installed": True, "install_supported": True,
                       "model_ready": True}
        else:
            # The fresh env-adopted shape: the managed sidecar never started and knows nothing.
            payload = {"available": True, "running": False, "managed": False,
                       "url": "", "model_name": MANAGED_MODEL,
                       "engine_installed": True, "install_supported": True,
                       "model_ready": True}
    elif path == "/v1/dashboard/settings/reranker" and method == "GET":
        payload = {"enabled": state["enabled"], "url": state["url"],
                   "model": state["model"], "kind": "llamacpp"}
    elif path == "/v1/dashboard/settings/reranker":
        h = headers(head)
        signed = all(h.get(k) for k in
                     ("x-agent-id", "x-nonce", "x-timestamp", "x-signature"))
        is_operator = bool(operator) and h.get("x-agent-id") == operator
        try:
            asked = json.loads(body.decode("utf-8"))
        except Exception:
            asked = {}
        record("settings enabled=%s signed=%s operator=%s"
               % (asked.get("enabled"), signed, is_operator))
        if refuse or not signed or not is_operator:
            respond(c, 403, b"This CEREBRUM resource requires operator authority", "text/plain")
            continue
        if asked.get("enabled"):
            state.update(enabled=True, model=asked.get("model", ""),
                         url=asked.get("url", ""))
        else:
            state.update(enabled=False)
        status["managed"] = False
        payload = {"ok": True}
    elif path in ("/health", "/ready"):
        payload = {"status": "healthy"}
    else:
        payload = {}
    respond(c, 200, json.dumps(payload).encode())
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack505-rerank-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn sentinel(dir: &Path) -> PathBuf {
    dir.join("sage").join("jack-node.json")
}

fn sentinel_json(dir: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(sentinel(dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn env_file_value(path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

/// Copy the built Jack into the scratch prefix and write the reranker install record the way
/// `install.sh` does (an engine list plus the pinned GGUF), so `locate()` resolves under it.
fn install_prefix(dir: &Path, engines: &[(&str, &Path)]) -> PathBuf {
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let jack = bin_dir.join("jack");
    std::fs::copy(env!("CARGO_BIN_EXE_jack"), &jack).expect("copy jack into the scratch prefix");
    std::fs::set_permissions(&jack, std::fs::Permissions::from_mode(0o755)).expect("chmod jack");

    let gguf = dir.join("lib/jack/models/bge-reranker-v2-m3-Q8_0.gguf");
    std::fs::create_dir_all(gguf.parent().unwrap()).expect("model dir");
    std::fs::write(&gguf, b"gguf").expect("write a stand-in GGUF");

    let etc = dir.join("etc/jack");
    std::fs::create_dir_all(&etc).expect("etc dir");
    // The record is ordered exactly as the installer writes it: the CUDA engine (if this install
    // shipped one) first, then Vulkan/Metal, then CPU.
    let recorded: Vec<serde_json::Value> = engines
        .iter()
        .map(|(backend, path)| {
            serde_json::json!({ "backend": backend, "path": path.display().to_string() })
        })
        .collect();
    let record = serde_json::json!({
        "schema": 1,
        "pin": "b11510",
        "model": { "path": gguf.display().to_string(), "sha256": "x", "bytes": 4 },
        "engines": recorded,
    });
    std::fs::write(etc.join("rerank-engine.json"), record.to_string())
        .expect("write the reranker record");
    jack
}

fn base_command(dir: &Path, jack: &Path, node: &Path, engine: &Path, env_file: &Path) -> Command {
    std::fs::create_dir_all(dir.join("sage")).expect("sage dir");
    // The legacy layout: `<home>/agent.key` is the signing seed, no companion dir. That key is the
    // NODE's operator identity, which the settings route requires (#536); Jack's client identity is
    // the companion it mints beside it (#539).
    let seed = [3u8; 32];
    std::fs::write(dir.join("sage").join("agent.key"), seed).expect("agent key");
    // #539: a pre-#335 home IS an existing node, so its chain is already born. The genesis is now
    // the only "already initialized" marker (`legacy_layout` no longer stands in for it). Without
    // it this fixture models an UNINITIALIZED home: `performs_first_init` records `bootstrap_at`
    // and the SIGTERM teardown takes the #364 first-setup hold, leaving both the node and Jack's
    // reranker running — which is exactly what the `outlived Jack` assertion below forbids.
    let genesis = dir
        .join("sage")
        .join("data")
        .join("cometbft")
        .join("config")
        .join("genesis.json");
    std::fs::create_dir_all(genesis.parent().expect("genesis parent")).expect("genesis dir");
    std::fs::write(&genesis, "{}").expect("genesis");
    let operator = jack_sage::SageSigner::from_seed(&seed)
        .expect("32-byte seed")
        .agent_id()
        .to_string();
    let mut cmd = Command::new(jack);
    cmd.arg("--dump-tasks")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK_SAGE_BIN", node)
        .env("JACK_LLAMA_SERVER_BIN", engine)
        .env("RERANK_TEST_ENV", env_file)
        .env("RERANK_TEST_OPERATOR_ID", operator)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("jack.err")).expect("jack stderr"),
        ));
    cmd
}

fn wait_for_jack_record(dir: &Path, jack: &mut std::process::Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = sentinel_json(dir) {
            let attached = v
                .get("attachers")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty());
            // The owner is recorded as WARMING as soon as the engine spawns (#505 gap 3), so wait
            // for the finisher's terminal verdict — never the provisional row.
            let terminal = v.get("rerank").is_some_and(|r| {
                r.get("verified").and_then(serde_json::Value::as_bool) == Some(true)
            });
            if attached
                && terminal
                && v.get("rerank")
                    .and_then(|r| r.get("owner"))
                    .and_then(serde_json::Value::as_str)
                    == Some("jack")
            {
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never recorded a Jack-owned reranker; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_fitting_gpu_starts_jacks_reranker_and_points_the_node_at_it() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("gpu");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        // #536: the positive control — an EXPLICITLY enabled GPU reranker still runs. The managed
        // CPU tier is not involved; this pins that the off-switch fix did not turn reranking off.
        .env("SAGE_RERANK_ENABLED", "1")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    // 1. The node was told the endpoint triple, on a DYNAMIC port that is not SAGE's 8082.
    let url = env_file_value(&env_file, "SAGE_RERANK_URL").expect("the env triple carries the URL");
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("1"),
        "jack.err:\n{log}"
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_KIND").as_deref(),
        Some("llamacpp")
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_MODEL").as_deref(),
        Some("BAAI/bge-reranker-v2-m3"),
        "the label is distinct from SAGE's managed display name so the node's report can \
         distinguish the two servers"
    );
    let port: u16 = url
        .rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("URL without a port: {url}"));
    assert_ne!(port, 8082, "SAGE's shared managed port must never be used");
    assert_eq!(
        rerank.get("url").and_then(serde_json::Value::as_str),
        Some(url.as_str())
    );
    assert_eq!(
        rerank.get("port").and_then(serde_json::Value::as_u64),
        Some(u64::from(port))
    );
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu")
    );
    assert_eq!(
        rerank.get("verified").and_then(serde_json::Value::as_bool),
        Some(true),
        "the node's own report must confirm the manual endpoint; jack.err:\n{log}"
    );
    assert!(
        rerank
            .get("log")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.ends_with("jack-rerankd.log")),
        "the recall witness needs Jack's own server log; sentinel:\n{snap:#}"
    );

    // 2. The engine was launched with the measured GPU profile and the pinned GGUF.
    let launched = std::fs::read_to_string(&argv).expect("engine argv");
    for expected in [
        "--rerank",
        "--pooling rank",
        "-ngl 99",
        "-c 2048",
        "bge-reranker-v2-m3-Q8_0.gguf",
    ] {
        assert!(
            launched.contains(expected),
            "missing `{expected}`: {launched}"
        );
    }
    assert!(launched.contains(&format!("--port {port}")), "{launched}");

    // 3. The stored managed preference was OVERRIDDEN by the NODE-OPERATOR save, and the node's
    //    read-back — not the fact that we posted — is the evidence. The stand-in enforces
    //    `isCEREBRUMOperatorRequest`, so `operator=True` means the POST carried the node's own
    //    Root identity (`<home>/agent.key`), not Jack's companion key.
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        calls.contains("GET /v1/dashboard/settings/reranker"),
        "the stale preference must be read from the EFFECTIVE surface (setup/status describes \
         only the managed sidecar); calls:\n{calls}"
    );
    assert_eq!(
        calls
            .lines()
            .filter(|line| *line == "POST /v1/dashboard/settings/reranker")
            .count(),
        1,
        "the save is written once; calls:\n{calls}"
    );
    assert!(
        calls.contains("settings enabled=True signed=True operator=True"),
        "the settings save must carry the node-operator identity and its signature; \
         calls:\n{calls}"
    );

    // 4. The recall witness has llama.cpp's slot line in Jack's own log.
    let sidecar = dir.join("sage").join("jack-rerankd.log");
    let witness = std::fs::read_to_string(&sidecar).unwrap_or_default();
    assert!(
        witness.contains("stop processing:"),
        "Jack's server log must be the witness; {}:\n{witness}",
        sidecar.display()
    );

    // 5. Teardown reaps Jack's server. The record is captured above; SIGTERM exercises the
    //    signal path (`detach_on_exit`), which is what a real session's exit runs.
    let pid = rerank
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .expect("the record names the server pid");
    assert!(pid_alive(pid), "the server must be alive while Jack is");
    let _ = Command::new("kill")
        .arg("-TERM")
        .arg(jack.id().to_string())
        .status();
    let deadline = Instant::now() + Duration::from_secs(10);
    while jack.try_wait().ok().flatten().is_none() {
        if Instant::now() >= deadline {
            let _ = jack.kill();
            panic!("jack did not exit after SIGTERM; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) {
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .arg("-KILL")
                .arg(pid.to_string())
                .status();
            panic!("Jack's reranker (pid {pid}) outlived Jack");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 defect 1: SAGE adopts `SAGE_RERANK_*` at boot on a fresh node, but `setup/status` still
/// describes only the MANAGED sidecar (`running=false, url=""`) — the surface the old check read,
/// which fired a needless node-operator save. The EFFECTIVE settings route already names our
/// endpoint, so Jack must confirm from it and write nothing.
#[test]
fn a_fresh_env_adopted_node_confirms_the_effective_settings_and_never_saves() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("fresh");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    // The env triple reached the node and the node's own report confirms it — no write needed.
    let url = env_file_value(&env_file, "SAGE_RERANK_URL").expect("env URL");
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("1"),
        "jack.err:\n{log}"
    );
    assert_eq!(
        rerank.get("verified").and_then(serde_json::Value::as_bool),
        Some(true),
        "the fresh node's report must confirm the env endpoint; jack.err:\n{log}\n{snap:#}"
    );
    assert_eq!(
        rerank.get("url").and_then(serde_json::Value::as_str),
        Some(url.as_str())
    );

    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        calls.contains("GET /v1/dashboard/settings/reranker"),
        "the EFFECTIVE configuration is the confirmation surface; calls:\n{calls}"
    );
    assert!(
        !calls.contains("POST /v1/dashboard/settings/reranker"),
        "a fresh node needs no settings save; calls:\n{calls}"
    );
    assert!(
        !calls.contains("POST /v1/dashboard/reranker/setup/start"),
        "the unmanaged path must NEVER call setup/start (it persists reranker_managed=1); \
         calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 defect 1 (positive save arm): the status looks fresh/unmanaged but the EFFECTIVE endpoint
/// is not ours (a stored `reranker_url` still points at SAGE's sidecar). That IS a genuinely stale
/// preference, so the node-operator save must be posted exactly once and the effective read-back
/// must be the verdict.
#[test]
fn a_stale_effective_endpoint_triggers_the_operator_save() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("stale-effective");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .env("RERANK_TEST_EFFECTIVE_STALE", "1")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("verified").and_then(serde_json::Value::as_bool),
        Some(true),
        "the save's read-back must confirm the effective endpoint; jack.err:\n{log}\n{snap:#}"
    );
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(
        calls
            .lines()
            .filter(|line| *line == "POST /v1/dashboard/settings/reranker")
            .count(),
        1,
        "a stale effective URL is a real override and needs the save; calls:\n{calls}"
    );
    assert!(
        calls.contains("settings enabled=True signed=True operator=True"),
        "the save must carry the node-operator identity; calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 defect 1 (fallback arm) + #536: a refused node-operator save is loud, does not leave
/// Jack's server reported as serving, and leaves reranking OFF (never the CPU sidecar).
#[test]
fn a_refused_save_leaves_reranking_off_loudly() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("refused-save");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "1")
        .env("RERANK_TEST_REFUSE_SAVE", "1")
        .spawn()
        .expect("spawn jack");

    let log = wait_for_log_line(
        &dir.join("jack.err"),
        "could not confirm Jack's GPU reranker",
        &mut jack,
    );
    assert!(
        log.contains("the node-operator save was refused"),
        "the refusal must be named, not swallowed; jack.err:\n{log}"
    );
    assert!(
        log.contains("stopping Jack's server"),
        "a refused save must fall back rather than leave a dead endpoint; jack.err:\n{log}"
    );
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        calls.contains("POST /v1/dashboard/settings/reranker"),
        "the save was attempted before falling back; calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 defect 2: on a CUDA machine Jack launches Ollama's bundled engine with the CUDA backend
/// environment (`LD_LIBRARY_PATH=<variant>:<dir>`, `GGML_BACKEND_PATH=<variant>/libggml-cuda.so`),
/// not the prebuilt Vulkan engine. The operator measured the bundled CUDA engine at ~750 ms warm
/// for the 10-document shape vs 2,556 ms on Vulkan on the same MX130.
#[test]
fn a_cuda_device_launches_the_bundled_engine_with_the_backend_env() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("cuda-engine");
    common::guard_thread(&dir);
    // The install record still names the Vulkan prebuilt (it must exist for `locate`), but the
    // CUDA device + Ollama runtime must win.
    let record_engine = write_executable(&dir.join("engine/vulkan/llama-server"), FAKE_ENGINE);
    let ollama = dir.join("sage").join("ollama").join("lib").join("ollama");
    std::fs::create_dir_all(&ollama).expect("ollama dir");
    let bundled = write_executable(&ollama.join("llama-server"), FAKE_ENGINE);
    for variant in ["cuda_v12", "cuda_v13"] {
        std::fs::create_dir_all(ollama.join(variant)).expect("variant dir");
        std::fs::write(ollama.join(variant).join("libggml-cuda.so"), b"so").expect("backend so");
    }
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &record_engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");
    let engine_env = dir.join("engine-env");

    let mut jack = base_command(&dir, &jack, &node, &record_engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_ENGINE_ENV", &engine_env)
        .env("RERANK_TEST_MANAGED", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("engine").and_then(serde_json::Value::as_str),
        Some("cuda_v12"),
        "the MX130 is compute 5.0, so CUDA 12 is the bundled runner; jack.err:\n{log}\n{snap:#}"
    );
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("gpu")
    );

    assert!(bundled.is_file(), "the bundled engine must exist");
    let launched = std::fs::read_to_string(&argv).expect("engine argv");
    assert!(launched.contains("-ngl 99"), "{launched}");
    let engine_env = std::fs::read_to_string(&engine_env).expect("engine env");
    let expected_backend = ollama.join("cuda_v12").join("libggml-cuda.so");
    assert!(
        engine_env.contains(&format!("GGML_BACKEND_PATH={}", expected_backend.display())),
        "the bundled CUDA backend must be selected; env:\n{engine_env}"
    );
    assert!(
        engine_env.contains("LD_LIBRARY_PATH=") && engine_env.contains("cuda_v12"),
        "the CUDA backend dir must be on LD_LIBRARY_PATH; env:\n{engine_env}"
    );
    // #506: Jack's own engine carries the same persistent JIT cache as the node's managed Ollama,
    // so whichever loads first warms the other. JACK_CONFIG_DIR is the scratch dir this run set.
    let cache_dir = jack_sage::cuda_cache::cache_dir_under(&dir);
    assert!(
        engine_env.contains(&format!(
            "{}={}",
            jack_sage::cuda_cache::CUDA_CACHE_PATH_ENV,
            cache_dir.display()
        )),
        "the reranker must carry the shared CUDA JIT cache path {}:\n{engine_env}",
        cache_dir.display()
    );
    assert!(
        engine_env.contains(&format!(
            "{}={}",
            jack_sage::cuda_cache::CUDA_CACHE_MAXSIZE_ENV,
            jack_sage::cuda_cache::CUDA_CACHE_MAXSIZE
        )),
        "the reranker must carry the CUDA JIT cache cap:\n{engine_env}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 gap 1: on a FRESH home there is no `<SAGE_HOME>/ollama`, so Ollama's `cuda_v12` runner
/// does not exist yet. The installer-provided `cuda/` engine is the only CUDA backend available
/// and MUST be chosen; the record's Vulkan prebuilt is present as the fallback but measured
/// 2430 ms warm on the MX130 (over `SAGE_RERANK_TIMEOUT_MS=2000`).
#[test]
fn a_fresh_home_launches_the_shipped_cuda_engine() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("fresh-cuda-engine");
    common::guard_thread(&dir);
    let cuda = write_executable(&dir.join("engine/cuda/llama-server"), FAKE_ENGINE);
    let vulkan = write_executable(&dir.join("engine/vulkan/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("cuda", &cuda), ("vulkan", &vulkan)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &vulkan, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("engine").and_then(serde_json::Value::as_str),
        Some("cuda"),
        "a fresh home must launch the shipped CUDA engine, not Vulkan; jack.err:\n{log}\n{snap:#}"
    );
    let launched = std::fs::read_to_string(&argv).expect("engine argv");
    // The probe's `--list-devices` runs are in this log too; only the servers carry `--rerank`.
    let serving: Vec<&str> = launched
        .lines()
        .filter(|line| line.contains("--rerank"))
        .collect();
    assert!(
        serving
            .iter()
            .any(|line| line.contains("engine/cuda/llama-server")),
        "the CUDA engine is the one launched: {launched}"
    );
    assert!(
        serving
            .iter()
            .all(|line| !line.contains("engine/vulkan/llama-server")),
        "the Vulkan engine must not be launched while the CUDA engine serves: {launched}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 gap 2: the CUDA engine's warm ten-document probe (here deliberately 1.2 s against a
/// 300 ms budget) is REJECTED; the next engine in preference order serves and the rejection is
/// named.
#[test]
fn an_over_budget_engine_is_rejected_and_the_next_engine_serves() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("over-budget-walk");
    common::guard_thread(&dir);
    let cuda = write_executable(&dir.join("engine/cuda/llama-server"), FAKE_ENGINE);
    let vulkan = write_executable(&dir.join("engine/vulkan/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("cuda", &cuda), ("vulkan", &vulkan)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");

    let mut jack = base_command(&dir, &jack, &node, &vulkan, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .env("RERANK_TEST_WARM_MS_CUDA", "1200")
        .env("SAGE_RERANK_TIMEOUT_MS", "300")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_jack_record(&dir, &mut jack);
    let rerank = snap.get("rerank").expect("rerank record");
    assert_eq!(
        rerank.get("engine").and_then(serde_json::Value::as_str),
        Some("vulkan"),
        "the over-budget CUDA engine must be replaced by the next candidate; {snap:#}"
    );
    // #565: the evidence line is emitted AFTER the sentinel is written (`record_jack_rerank`
    // then `rerank_line` in `finish_accepted_rerank`), so a loaded runner can hand the record
    // back before the child has flushed its stderr. Poll for the accepted server's line; it
    // carries BOTH needles asserted below.
    let log = wait_for_log_line(&dir.join("jack.err"), "rejected cuda:", &mut jack);
    assert!(
        log.contains("EXCEEDS SAGE_RERANK_TIMEOUT_MS"),
        "the rejection names the measured number: jack.err:\n{log}"
    );
    assert!(
        log.contains("rejected cuda:"),
        "the accepted server's evidence line must carry the rejected candidate: jack.err:\n{log}"
    );
    // The walk finished INSIDE the session grace, so the node was spawned with the WINNING
    // engine's URL (the env triple). The node's own settings read confirms it; no save is needed.
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        calls.contains("GET /v1/dashboard/settings/reranker"),
        "the confirmation must read the effective settings; calls:\n{calls}"
    );
    assert!(
        !calls.contains("POST /v1/dashboard/settings/reranker"),
        "a warm-path winner needs no node-operator save; calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 gap 2 + #536: when every installed engine is over budget the GPU placement FAILS, and the
/// outcome is NO RERANKING — never SAGE's managed CPU sidecar. Jack must not keep a server SAGE
/// will time out on, must send no `setup/start` (which would adopt/persist the CPU tier), must not
/// probe 8082, and must clear any stored preference so a later boot does not resurrect it.
#[test]
fn every_over_budget_engine_leaves_reranking_off_and_never_starts_the_cpu_sidecar() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("over-budget-all");
    common::guard_thread(&dir);
    let vulkan = write_executable(&dir.join("engine/vulkan/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &vulkan)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");

    let mut jack = base_command(&dir, &jack, &node, &vulkan, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_MANAGED", "0")
        .env("RERANK_TEST_WARM_MS", "1200")
        .env("SAGE_RERANK_TIMEOUT_MS", "300")
        .spawn()
        .expect("spawn jack");

    // The over-budget walk can finish inside the 3 s session grace (the failing warm probe is
    // 1.2 s), in which case the off decision is made BEFORE the node boots; a slower walk makes it
    // in the background finisher. Both funnel through `disable_rerank`, so wait for the recorded
    // `tier: off` verdict rather than one path's exact log line.
    let snap = wait_for_rerank_off(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    assert!(
        log.contains("EXCEEDS SAGE_RERANK_TIMEOUT_MS"),
        "the off reason carries the measured over-budget evidence: jack.err:\n{log}"
    );
    assert!(
        log.contains("reranking is off ("),
        "the off state must be loud and named; jack.err:\n{log}"
    );
    assert!(
        !log.contains("falling back to SAGE's managed CPU sidecar")
            && !log.contains("managed CPU sidecar"),
        "#536: a failed GPU start must never fall back to the CPU sidecar; jack.err:\n{log}"
    );
    let rerank = snap.get("rerank").cloned().unwrap_or_default();
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("off"),
        "sentinel:\n{snap:#}"
    );
    assert_eq!(
        rerank.get("verified").and_then(serde_json::Value::as_bool),
        Some(true),
        "the node's effective settings must confirm the off state: {rerank:#}"
    );

    let seen = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        !seen.contains("POST /v1/dashboard/reranker/setup/start"),
        "a failed GPU start must never start/adopt SAGE's CPU sidecar; calls:\n{seen}"
    );
    assert!(
        !seen.contains("POST /v1/rerank"),
        "no rerank request may reach the managed endpoint; calls:\n{seen}"
    );
    assert!(
        seen.contains("settings enabled=False signed=True operator=True"),
        "the stored preference must be cleared by the node-operator save; calls:\n{seen}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #505 gap 3: a cold engine must not block session start. The fake engine sleeps 20 s before it
/// even binds its port. The witness is the ORDER of two events, never elapsed time: Jack reaches
/// the non-blocking branch and spawns the node (writing its env file) while the engine has not
/// yet bound. The only clock is a generous deadlock guard.
#[test]
fn a_cold_engine_does_not_block_the_node_start() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("cold-engine");
    common::guard_thread(&dir);
    let vulkan = write_executable(&dir.join("engine/vulkan/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &vulkan)]);
    let env_file = dir.join("node-env");
    let engine_bound = dir.join("engine-bound");
    let engine_argv = dir.join("engine-argv");
    let err_log = dir.join("jack.err");

    let mut jack = base_command(&dir, &jack, &node, &vulkan, &env_file)
        .env("RERANK_TEST_MANAGED", "0")
        .env("RERANK_TEST_COLD_MS", "20000")
        .env("RERANK_TEST_BOUND", &engine_bound)
        .env("RERANK_TEST_ARGV", &engine_argv)
        .spawn()
        .expect("spawn jack");

    // Event 1: after the 3 s readiness grace Jack reports the detach and continues.
    let log = wait_for_log_line(&err_log, "session start is not blocked", &mut jack);
    assert!(
        log.contains("is still loading on port"),
        "the detach must name the bounded grace: jack.err:\n{log}"
    );

    // Event 2: the node is spawned with the env triple, and the engine was really launched (the
    // fake writes its argv before its 20 s cold sleep), while the engine has NOT yet bound. If
    // session start genuinely waited on the cold engine, the bound sentinel would already exist
    // here and this fails. The 20 s cold knob and the 3 s grace leave a wide margin.
    wait_for_path(&env_file, Duration::from_secs(60), &mut jack);
    wait_for_path(&engine_argv, Duration::from_secs(60), &mut jack);
    assert!(
        !engine_bound.exists(),
        "the node was spawned only after the cold engine bound its port — session start waited \
         on the engine; jack.err:\n{}",
        std::fs::read_to_string(&err_log).unwrap_or_default()
    );

    // The start command must return. This is a deadlock guard, never a speed assertion: job
    // 182214's loaded runner took just over 15 s, and Jack's exit reaps the engine before its
    // 20 s bind, so the bound sentinel is deliberately not waited for.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(status) = jack.try_wait().expect("try_wait") {
            assert!(status.success(), "jack exited {status}; jack.err:\n{log}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = jack.kill();
            let _ = jack.wait();
            panic!(
                "the start command never returned (deadlock guard); jack.err:\n{}",
                std::fs::read_to_string(&err_log).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Jack's exit runs its teardown, which reaps the engine; belt-and-braces if it did not.
    if let Some(pid) = sentinel_json(&dir)
        .and_then(|v| v.get("rerank")?.get("pid")?.as_u64())
        .filter(|pid| pid_alive(*pid))
    {
        let _ = Command::new("kill")
            .arg("-KILL")
            .arg(pid.to_string())
            .status();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Wait for a filesystem event with a generous budget that is a deadlock guard, not a deadline
/// the assertion depends on.
fn wait_for_path(path: &Path, budget: Duration, jack: &mut std::process::Child) {
    let deadline = Instant::now() + budget;
    loop {
        if path.exists() {
            return;
        }
        if Instant::now() >= deadline {
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("{} never appeared", path.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait for the product's `tier: "off"` record (#536). The record is written after the node-operator
/// save and its read-back, so grading the request log on it means the save line has landed.
fn wait_for_rerank_off(dir: &Path, jack: &mut std::process::Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(60);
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
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("no `tier: off` record within 60s (#536); jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait for a request line to land in the child's captured call log, then return the whole log.
///
/// The "not serving" line is emitted BEFORE the off save is sent (#676), so a bare read of the
/// call log the instant that line appears races the save: it misses whenever the save has the
/// node-operator key to check, the retry loop, or just a scheduling gap ahead of it. Grading the
/// call log wants the call itself, not the log line that precedes it.
fn wait_for_call(path: &Path, needle: &str, jack: &mut std::process::Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let calls = std::fs::read_to_string(path).unwrap_or_default();
        if calls.contains(needle) {
            return calls;
        }
        if Instant::now() >= deadline {
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("{needle:?} was never called; calls:\n{calls}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A port this test OWNS, drawn below the ephemeral range rather than from it (#922).
///
/// `bind(0)` draws from `ip_local_port_range` (32768-60999), the pool every other client on the
/// box draws from, and drops that draw at once, so a stranger can take the port before the stub
/// binds it and the stub dies on `EADDRINUSE`. Below the range the two sources are disjoint by
/// construction and the bind still proves the port free (the #720 rule). The cursor is seeded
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
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}
/// A stand-in REMOTE reranker (#676): the llama.cpp `/v1/rerank` dialect with the ordering the
/// probe requires (document 0 clearly above document 1). It binds port 0 and publishes the chosen
/// port so the test can hand Jack a real base URL. Every request line is appended to
/// `RERANK_TEST_REMOTE_HITS`, so "Jack probed the operator's endpoint" is measured, not assumed.
const FAKE_REMOTE: &str = r#"#!/usr/bin/env python3
import json, os, socket
portfile = os.environ["RERANK_TEST_REMOTE_PORT"]
hits = os.environ.get("RERANK_TEST_REMOTE_HITS", "")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0))
open(portfile, "w").write(str(s.getsockname()[1]))
s.listen(16)
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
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
    if hits:
        with open(hits, "a") as f:
            f.write(head.split(b"\r\n")[0].decode("latin-1") + "\n")
    count = 2
    try:
        count = len(json.loads(body.decode("utf-8")).get("documents", []))
    except Exception:
        pass
    scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
              for i in range(count)]
    payload = json.dumps({"results": scores}).encode()
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
               "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(payload)).encode() + payload)
    c.close()
"#;

/// Start [`FAKE_REMOTE`] and return `(child, base URL)` once it publishes its port.
fn start_remote_reranker(dir: &Path, hits: &Path) -> (Child, String) {
    let bin = write_executable(&dir.join("remote-reranker"), FAKE_REMOTE);
    let port_file = dir.join("remote.port");
    let mut child = Command::new(&bin)
        .env("RERANK_TEST_REMOTE_PORT", &port_file)
        .env("RERANK_TEST_REMOTE_HITS", hits)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the remote reranker stand-in");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("http://127.0.0.1:{port}"));
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the remote reranker stand-in never published its port");
}

/// Wait for the sentinel's `rerank` record to reach a VERIFIED terminal verdict, whoever owns the
/// endpoint. [`wait_for_jack_record`] additionally requires `owner: "jack"`, which is right for a
/// local engine and wrong for the operator's remote (`owner: "operator"`, #676).
fn wait_for_verified_rerank(dir: &Path, jack: &mut std::process::Child) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = sentinel_json(dir) {
            if v.get("rerank")
                .and_then(|r| r.get("verified"))
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return v;
            }
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("jack never recorded a verified reranker; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// #676, the positive arm: a configured remote starts NO local engine and reaches the node.
///
/// The scratch prefix ships a GPU engine the placement would happily grant, so an EMPTY argv log is
/// what proves the remote tier suppressed it — "no engine spawned" is measured, not inferred from a
/// mode value.
#[test]
fn a_configured_remote_reranker_starts_no_engine_and_reaches_the_node() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("remote");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");
    let hits = dir.join("remote-hits");
    let (mut remote, url) = start_remote_reranker(&dir, &hits);

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .env("JACK_RERANK_URL", &url)
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_verified_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    // 1. The node was handed the OPERATOR's endpoint through the existing env triple.
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_URL").as_deref(),
        Some(url.as_str()),
        "jack.err:\n{log}"
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_ENABLED").as_deref(),
        Some("1")
    );
    // #676 follow-up: with only JACK_RERANK_URL set, the dialect is the llama.cpp default.
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_KIND").as_deref(),
        Some("llamacpp")
    );

    // 2. NO local engine was launched, even though the install ships one the fit would grant.
    let launched = std::fs::read_to_string(&argv).unwrap_or_default();
    assert!(
        launched.is_empty(),
        "a configured remote must start no local engine; launches:\n{launched}"
    );

    // 3. The record names the operator's endpoint, and Jack's probe actually reached it.
    assert_eq!(
        rerank.get("tier").and_then(serde_json::Value::as_str),
        Some("remote")
    );
    assert_eq!(
        rerank.get("owner").and_then(serde_json::Value::as_str),
        Some("operator")
    );
    assert!(
        rerank.get("pid").is_none(),
        "Jack owns no process here, so there is no pid to record: {rerank:#}"
    );
    assert_eq!(
        rerank.get("url").and_then(serde_json::Value::as_str),
        Some(url.as_str())
    );
    let seen = std::fs::read_to_string(&hits).unwrap_or_default();
    assert!(
        seen.contains("POST /v1/rerank"),
        "Jack must probe the operator's endpoint; hits:\n{seen}"
    );

    // 4. No managed-sidecar route was touched (it would persist `reranker_managed=1`).
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        !calls.contains("POST /v1/dashboard/reranker/setup/start"),
        "the remote tier must never call setup/start; calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = remote.kill();
    let _ = remote.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// #676, the failure arm: an unreachable remote is OFF with a named reason — never a local engine,
/// never SAGE's managed CPU sidecar (#536).
#[test]
fn an_unreachable_remote_turns_reranking_off_without_a_local_engine() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("remote-down");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let calls = dir.join("calls");
    let argv = dir.join("engine-argv");
    // A port the OS just released: nothing listens there, so the probe must fail fast.
    let dead = format!("http://127.0.0.1:{}", free_port());

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_CALLS", &calls)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .env("JACK_RERANK_URL", &dead)
        .spawn()
        .expect("spawn jack");

    let log = wait_for_log_line(
        &dir.join("jack.err"),
        "the remote reranker is not serving",
        &mut jack,
    );
    assert!(
        log.contains(&dead),
        "the unreachable endpoint must be NAMED, not swallowed; jack.err:\n{log}"
    );

    // OFF means no local engine — the whole point of "never a CPU sidecar" (#536).
    let launched = std::fs::read_to_string(&argv).unwrap_or_default();
    assert!(
        launched.is_empty(),
        "an unreachable remote must start no local engine; launches:\n{launched}"
    );
    let calls = wait_for_call(&calls, "POST /v1/dashboard/settings/reranker", &mut jack);
    assert!(
        !calls.contains("POST /v1/dashboard/reranker/setup/start"),
        "an unreachable remote must never adopt the managed sidecar; calls:\n{calls}"
    );
    assert!(
        calls.contains("POST /v1/dashboard/settings/reranker"),
        "the off save must still clear a stored preference; calls:\n{calls}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_for_log_line(path: &Path, needle: &str, jack: &mut std::process::Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = std::fs::read_to_string(path).unwrap_or_default();
        if log.contains(needle) {
            return log;
        }
        if Instant::now() >= deadline {
            let _ = jack.kill();
            let _ = jack.wait();
            panic!("{needle:?} never appeared; jack.err:\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A TEI-shaped stand-in remote (#676 follow-up): `POST /rerank` answering a bare
/// `[{index, score}]` array, the shape the shared gateway endpoint at `:9501` returns.
const FAKE_REMOTE_TEI: &str = r#"#!/usr/bin/env python3
import json, os, socket
portfile = os.environ["RERANK_TEST_REMOTE_PORT"]
hits = os.environ.get("RERANK_TEST_REMOTE_HITS", "")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0))
open(portfile, "w").write(str(s.getsockname()[1]))
s.listen(16)
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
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
    if hits:
        with open(hits, "a") as f:
            f.write(head.split(b"\r\n")[0].decode("latin-1") + "\n")
    count = 2
    try:
        asked = json.loads(body.decode("utf-8"))
        count = len(asked.get("texts") or asked.get("documents") or [])
    except Exception:
        pass
    scores = [{"index": i, "score": (0.9999 if i == 0 else 0.0953)}
              for i in range(count)]
    payload = json.dumps(scores).encode()
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
               "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(payload)).encode() + payload)
    c.close()
"#;

fn start_tei_remote_reranker(dir: &Path, hits: &Path) -> (Child, String) {
    let bin = write_executable(&dir.join("remote-reranker-tei"), FAKE_REMOTE_TEI);
    let port_file = dir.join("remote.port");
    let mut child = Command::new(&bin)
        .env("RERANK_TEST_REMOTE_PORT", &port_file)
        .env("RERANK_TEST_REMOTE_HITS", hits)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the TEI remote reranker stand-in");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(port) = std::fs::read_to_string(&port_file) {
            if let Ok(port) = port.trim().parse::<u16>() {
                return (child, format!("http://127.0.0.1:{port}"));
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("the TEI remote reranker stand-in never published its port");
}

/// #676 follow-up: a TEI remote is probed at `/rerank`, the node is handed `KIND=tei`, and the
/// sentinel records the dialect. Before this, the llama.cpp-only probe called a healthy TEI
/// endpoint "unreachable" and turned reranking OFF — a shared endpoint could not be used at all.
#[test]
fn a_tei_remote_reranker_is_probed_in_its_own_dialect() {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = scratch("remote-tei");
    common::guard_thread(&dir);
    let engine = write_executable(&dir.join("engine/llama-server"), FAKE_ENGINE);
    let node = write_executable(&dir.join("sage-gui"), FAKE_NODE);
    let jack = install_prefix(&dir, &[("vulkan", &engine)]);
    let env_file = dir.join("node-env");
    let argv = dir.join("engine-argv");
    let hits = dir.join("remote-hits");
    let (mut remote, url) = start_tei_remote_reranker(&dir, &hits);

    let mut jack = base_command(&dir, &jack, &node, &engine, &env_file)
        .env("RERANK_TEST_ARGV", &argv)
        .env("RERANK_TEST_MANAGED", "0")
        .env("JACK_RERANK_URL", &url)
        .env("JACK_RERANK_KIND", "tei")
        .spawn()
        .expect("spawn jack");

    let snap = wait_for_verified_rerank(&dir, &mut jack);
    let log = std::fs::read_to_string(dir.join("jack.err")).unwrap_or_default();
    let rerank = snap.get("rerank").expect("rerank record");

    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_KIND").as_deref(),
        Some("tei"),
        "jack.err:\n{log}"
    );
    assert_eq!(
        env_file_value(&env_file, "SAGE_RERANK_URL").as_deref(),
        Some(url.as_str())
    );
    let seen = std::fs::read_to_string(&hits).unwrap_or_default();
    assert!(
        seen.contains("POST /rerank"),
        "a TEI remote must be probed at /rerank; hits:\n{seen}"
    );
    assert_eq!(
        rerank.get("engine").and_then(serde_json::Value::as_str),
        Some("tei"),
        "the sentinel must name the dialect: {rerank:#}"
    );
    let launched = std::fs::read_to_string(&argv).unwrap_or_default();
    assert!(
        launched.is_empty(),
        "a configured remote must start no local engine; launches:\n{launched}"
    );

    let _ = jack.kill();
    let _ = jack.wait();
    let _ = remote.kill();
    let _ = remote.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
