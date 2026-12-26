#![cfg(all(unix, feature = "live-transport"))]
//! #726 — `JACK_MEMORY=off` really runs a turn with no SAGE node, no judge and no SAGE tool.
//!
//! The issue is an operator sandbox that forbids Jack's SAGE node: there was no supported way to
//! say "run without memory", so every absence read as a broken install. Unit tests pin the switch's
//! VALUE (`jack_config::resolve_memory_mode`) and the surfaces that report it (`vitals`). What a unit
//! test cannot see is the thing the acceptance asks for: that a REAL turn, driven by the shipped
//! binary, spawns no `sage-gui`, no `ollama` and no `llama-server` at all.
//!
//! So the witness is the SET OF BINARIES on `PATH` for that run, not a mock's call log. Three
//! stand-ins are placed in a directory that is the ONLY `PATH` entry the child sees, and each one
//! appends its own name to a ledger before answering. Any engine Jack starts — the managed node, the
//! judge's Ollama, the embedder's `llama-server` — must land in that ledger, because there is nowhere
//! else on its `PATH` to come from. `JACK_SAGE_BIN` points at the same stand-in, so the managed
//! node's own lookup cannot escape the trap either.
//!
//! Two arms, and both matter because they are the two halves of the switch:
//!
//! 1. **`JACK_MEMORY=off`** — the turn runs, the transcript tier still uses the live remote embedder
//!    stub, and the ledger holds NO engine. This is the acceptance.
//! 2. **`JACK_JUDGE_URL` set** — the managed judge is never provisioned: the node is still started
//!    (the memory tier is `managed`, unchanged), but the `install-ollama` route is never called.
//!    A recording node stand-in proves it, because that route is a request, not a process.
//!
//! Why not `--print` alone: `-p` needs a provider, so the same loopback SSE stub every scripted-turn
//! test uses answers the model. The turn's CONTENT is irrelevant here — the assertions are on what
//! was never started.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The memory switch's NAME, taken from the product so a rename is a compile error rather than a
/// silently ignored environment variable. The generated self-map scans every `JACK_` literal in
/// `crates/**`, integration tests included, so a copied spelling here would drift the artifact.
const MEMORY_KEY: &str = jack_config::MEMORY_KEYS[0];

/// The engine names the acceptance forbids on an `off` run.
const ENGINES: [&str; 3] = ["sage-gui", "ollama", "llama-server"];

/// A fresh scratch dir per test, unique by pid and a counter so two tests never share a home.
fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jack726-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Write an executable stand-in for `name` that records its own invocation, then exits.
///
/// The ledger is the whole trap: whether Jack reaches the engine through `PATH` or through
/// `JACK_SAGE_BIN`, the only implementation it can find is this one, and this one always writes.
fn trap_engine(dir: &Path, name: &str, ledger: &Path) -> PathBuf {
    let path = dir.join(name);
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' '{name}' >> '{ledger}'\nexit 0\n",
        name = name,
        ledger = ledger.display()
    );
    write_executable(&path, &body);
    path
}

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write stand-in");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod stand-in");
}

/// An ABSOLUTE `python3`, resolved from the TEST's own `PATH` before the child is constrained.
///
/// The stand-ins below are written as `#!/usr/bin/env python3`, which cannot work in these runs:
/// the child's `PATH` holds exactly one directory — the engine trap — and that directory has no
/// `python3` in it, so `/usr/bin/env` execs, fails to find the interpreter, and exits `127`. The
/// node stand-in would then never bind, `sage_node::ensure` would fail before reaching the
/// provisioning it is meant to witness, and arm 2 would pass while measuring nothing at all.
///
/// Resolving here rather than at spawn keeps the trap intact: the child's `PATH` is still the trap
/// directory only, so no engine can be found outside it, and the shebang needs no `PATH` lookup.
fn python3() -> String {
    const FALLBACK: &str = "/usr/bin/python3";
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("python3"))
        .find(|candidate| candidate.is_file())
        .map_or_else(
            || FALLBACK.to_string(),
            |candidate| candidate.display().to_string(),
        )
}

/// Record the scratch dir as a trusted workspace, the way an operator does.
///
/// A fresh scratch dir is untrusted by design (#188), and an untrusted cwd refuses to build a
/// provider or a tool set at all — so the turn would exit non-zero for a reason that has nothing to
/// do with #726, and the arm-2 run would never reach the node whose requests it is counting. Every
/// scripted-turn test records trust first for this reason. The trap `PATH` is kept, because this
/// invocation must not be able to find an engine either.
fn record_trust(home: &Path, path_dir: &Path) {
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env_clear()
        .env("PATH", path_dir)
        .env("HOME", home)
        .env("JACK_CONFIG_DIR", home)
        .env("TMPDIR", home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(
        status.success(),
        "recording workspace trust must succeed, or the turn below is refused before any switch \
         is read (#188)"
    );
}

/// The engine ledger's contents — empty means no engine was started.
fn ledger_lines(ledger: &Path) -> Vec<String> {
    std::fs::read_to_string(ledger)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// One assistant text turn, as the Messages wire's SSE the provider adapter parses.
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

fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                    let want = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + want {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    buf
}

/// Serve the scripted model and the remote embedder on one loopback listener.
///
/// Two routes, because an `off` run must still prove the transcript tier works while memory does
/// not: `POST …/v1/messages` is the provider's turn, and `POST …/v1/embeddings` is the embedder the
/// turn uses. Serving both from one stub also means the run cannot reach a real service by accident.
fn serve_model_and_embedder(reply: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock service");
    let addr = listener.local_addr().expect("mock addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let first = text.lines().next().unwrap_or_default().to_string();
                let (content_type, body) = if first.contains("embeddings") {
                    (
                        "application/json",
                        serde_json::json!({ "data": [{ "embedding": vec![0.0f32; 1536] }] })
                            .to_string(),
                    )
                } else {
                    ("text/event-stream", text_turn(reply))
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

/// A `sage-gui` stand-in that RECORDS every request line, so a test can assert which route was
/// never called.
///
/// It ANSWERS every route promptly, and that is load-bearing twice over. The first version of this
/// stand-in held non-dashboard connections open without replying, copied from the signal fixture
/// where "stays up long enough to be signalled" is the point. That is the wrong shape for a run that
/// must COMPLETE: the turn's own recall call then blocked on a socket that never spoke, `jack` never
/// exited, and this test hung instead of asserting. A witness that outlives the run is not a witness
/// if the run cannot end.
///
/// The managed-engine status is deliberately the PERMISSIVE one — "not installed, but installable" —
/// because that is the answer whose `JudgePrep::Install` arm POSTs `install-ollama`. Answering it any
/// other way would let the assertion pass without the guard ever being reachable.
fn recording_node(dir: &Path, ledger: &Path) -> PathBuf {
    let path = dir.join("sage-gui");
    let body = format!(
        r#"#!{python}
import sys, os, socket, json
if "version" in sys.argv[1:]:
    print("sage-gui v11.25.12 (stand-in)")
    raise SystemExit(0)
ledger = {ledger:?}
addr = os.environ.get("REST_ADDR", "127.0.0.1:8097")
host, _, port = addr.rpartition(":")
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)

def send(c, code, body, ctype="application/json"):
    reason = "OK" if code == 200 else "Not Found"
    head = "HTTP/1.1 %d %s\r\nContent-Type: %s\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % (code, reason, ctype, len(body))
    c.sendall(head.encode() + body)
    c.close()

while True:
    c, _ = s.accept()
    try:
        raw = c.recv(65536)
    except OSError:
        c.close()
        continue
    line = raw.split(b"\r\n", 1)[0]
    with open(ledger, "a", encoding="utf-8") as f:
        f.write(line.decode("utf-8", "replace") + "\n")
    text = line.decode("utf-8", "replace")
    if "/v1/dashboard/embeddings/status" in text:
        send(c, 200, json.dumps(dict(
            ollama_engine_installed=False,
            ollama_running=False,
            ollama_install_supported=True,
        )).encode())
    elif "/v1/dashboard/" in text:
        send(c, 404, b"", "text/plain")
    else:
        send(c, 200, json.dumps(dict(memories=[], results=[], returned=0, total=0)).encode())
"#,
        python = python3(),
        ledger = ledger.display().to_string()
    );
    write_executable(&path, &body);
    path
}

/// The child's whole environment for these runs: no inherited node/judge/embedder knob, one PATH
/// entry (the trap), and the two switches the run needs.
#[allow(clippy::too_many_arguments)]
fn jack_command(home: &Path, path_dir: &Path, base_url: &str, extra: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        "reply with a single word",
        "--permission-mode",
        "bypassPermissions",
        "--model",
        "stub-726",
    ])
    .current_dir(home)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    // Hermetic: nothing from the runner's own session may reach this process.
    .env_clear()
    .env("PATH", path_dir)
    .env("HOME", home)
    .env("JACK_CONFIG_DIR", home)
    .env("TMPDIR", home)
    .env("JACK_BASE_URL", base_url)
    // #445: the scripted stub has no judge, so the gate's default-on would fail closed.
    .env("JACK_VERIFY_GATE", "0")
    // The node stand-in's address, in the shape the product reads.
    .env("REST_ADDR", "127.0.0.1:8097");
    for (key, value) in extra {
        cmd.env(key, value);
    }
    cmd
}

/// How long one whole `jack --print` turn may take before the test calls it a hang.
///
/// Generous against a real turn (a scripted stub answers in well under a second) and tight against
/// the failure it exists for: a stand-in that binds but never answers leaves the product blocked on
/// a socket, and an unbounded wait turns that into a hung CI job with no diagnosis at all.
const TURN_BUDGET: Duration = Duration::from_secs(180);

/// Run a turn to completion under [`TURN_BUDGET`].
///
/// Bounded, and drained on their own threads, for two independent reasons. `Command::output` waits
/// forever, which is how the first version of this file hung instead of failing. And the pipes are
/// drained concurrently so a child that writes more than a pipe buffer (or that blocks on a socket
/// while holding stdout) cannot deadlock against the deadline that is meant to catch it.
fn run(cmd: &mut Command) -> Output {
    let mut child = cmd.spawn().expect("spawn jack");
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };
    let out_handle = drain(Box::new(stdout));
    let err_handle = drain(Box::new(stderr));
    let deadline = Instant::now() + TURN_BUDGET;
    let status = loop {
        match child.try_wait().expect("poll jack") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let seen = err_handle.join().unwrap_or_default();
                panic!(
                    "jack did not finish within {}s, so a stand-in is holding it open instead of \
                     answering (#726) — this is a hang, not a slow turn\nstderr: {}",
                    TURN_BUDGET.as_secs(),
                    String::from_utf8_lossy(&seen)
                );
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    Output {
        status,
        stdout: out_handle.join().unwrap_or_default(),
        stderr: err_handle.join().unwrap_or_default(),
    }
}

/// Assert the turn itself succeeded, with the child's own words in the message.
///
/// The reply text is passed in rather than guessed: the assertion's job is "the model's answer
/// reached stdout", and a looser substring search would pass on a boot line that happens to contain
/// the word.
fn assert_turn_ran(out: &Output, arm: &str, reply: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "{arm}: jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert!(
        stdout.contains(reply),
        "{arm}: the model's answer ({reply}) never reached stdout, so no turn completed\nstdout: \
         {stdout}\nstderr: {stderr}"
    );
}

/// **#726 acceptance (1.1)** — with `JACK_MEMORY=off` and a live remote embedder, a turn runs and
/// NO engine is spawned: not `sage-gui`, not `ollama`, not `llama-server`.
///
/// The trap is the ledger: every engine name resolves to a stand-in that records itself, so a start
/// of any of them is visible even though the stand-in exits cleanly and Jack's own code would see a
/// successful launch. That is deliberately stronger than checking a live process at the end — a
/// node started and torn down inside the turn would pass a process scan and fail this.
#[test]
fn a_turn_runs_with_no_engine_at_all_when_memory_is_off() {
    let home = scratch("off");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let ledger = home.join("engines.log");
    for engine in ENGINES {
        trap_engine(&bin_dir, engine, &ledger);
    }
    let base_url = serve_model_and_embedder("MEMORY-OFF-TURN-726");
    record_trust(&home, &bin_dir);

    let mut cmd = jack_command(
        &home,
        &bin_dir,
        &base_url,
        &[
            (MEMORY_KEY, "off"),
            // The transcript tier is a SEPARATE switch and must still work: the remote embedder
            // answers, which is what proves `off` narrowed memory rather than crippling the turn.
            ("JACK_EMBED_URL", base_url.as_str()),
            ("JACK_EMBED_MODEL", "stub-embed-726"),
            // The managed node's own lookup, pointed INSIDE the trap's territory so it cannot
            // escape by resolving the binary through another route.
            ("JACK_SAGE_BIN", bin_dir.join("sage-gui").to_str().unwrap()),
        ],
    );
    let out = run(&mut cmd);
    assert_turn_ran(&out, "JACK_MEMORY=off", "MEMORY-OFF-TURN-726");

    let engines = ledger_lines(&ledger);
    assert!(
        engines.is_empty(),
        "a JACK_MEMORY=off turn started an engine, which the switch forbids (#726): {engines:?}"
    );
}

/// **#923** — the numeric spelling `JACK_MEMORY=0` is the same arm as `off`, on the real binary.
///
/// The parser row (`jack_config::resolve_memory_mode`) pins the value, but the operator's report is
/// about PROCESSES that outlived their session, not about a resolved enum. `0` used to land in the
/// unreadable arm, which is `Managed`: every `off` guard in `sage_node` was bypassed, the node and
/// its orphan watchdog were spawned, and both kept running after the session exited. So the witness
/// has to be the same engine ledger the `off` row uses — an empty ledger is the whole acceptance.
///
/// The trap is identical to the `off` row on purpose: if `0` ever regressed to `Managed` again, the
/// node stand-in is started and the ledger is non-empty, and this row fails where the `off` row
/// (which only ever exercises the word) would still pass.
#[test]
fn the_numeric_zero_spelling_also_starts_no_engine() {
    let home = scratch("zero");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let ledger = home.join("engines.log");
    for engine in ENGINES {
        trap_engine(&bin_dir, engine, &ledger);
    }
    let base_url = serve_model_and_embedder("MEMORY-ZERO-TURN-923");
    record_trust(&home, &bin_dir);

    let mut cmd = jack_command(
        &home,
        &bin_dir,
        &base_url,
        &[
            (MEMORY_KEY, "0"),
            ("JACK_EMBED_URL", base_url.as_str()),
            ("JACK_EMBED_MODEL", "stub-embed-923"),
            ("JACK_SAGE_BIN", bin_dir.join("sage-gui").to_str().unwrap()),
        ],
    );
    let out = run(&mut cmd);
    assert_turn_ran(&out, "JACK_MEMORY=0", "MEMORY-ZERO-TURN-923");

    let engines = ledger_lines(&ledger);
    assert!(
        engines.is_empty(),
        "JACK_MEMORY=0 started an engine, so `0` was not read as OFF and the node outlives the \
         session (#923): {engines:?}"
    );
}

/// **#726 acceptance (1.2)** — `jack vitals` on the same session says memory is OFF by request.
///
/// The switch has to be legible from the tool an operator reaches for, or an absent tier reads as a
/// fault again. The row is asserted by its stable id and its wording, and the node check is asserted
/// to SKIP naming the switch rather than FAIL — a FAIL is what exits non-zero and would tell a CI
/// gate that a sandbox is broken.
#[test]
fn vitals_reports_memory_off_by_request_not_broken() {
    let home = scratch("vitals-off");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let ledger = home.join("engines.log");
    for engine in ENGINES {
        trap_engine(&bin_dir, engine, &ledger);
    }

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["vitals", "--json"])
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env("PATH", &bin_dir)
        .env("HOME", &home)
        .env("JACK_CONFIG_DIR", &home)
        .env("TMPDIR", &home)
        .env(MEMORY_KEY, "off")
        // #76 promoted `JACK_TRANSCRIPT_DENSE`, and `dense-tier-engaged` FAILs on an armed tier
        // with no embedder to build it from. This session is stated OFF with a cleared env, so
        // every row here must be a SKIP or a PASS -- an outright FAIL is what the test pins as
        // "reported as broken". Decline the tier so its absence stays a stated skip.
        .env("JACK_TRANSCRIPT_DENSE", "0")
        .output()
        .expect("run jack vitals --json");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();

    assert!(
        stdout.contains("memory-mode"),
        "vitals has no memory-mode row, so an OFF tier is invisible (#726):\nstdout: \
         {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("OFF by request"),
        "the memory-mode row must say the tier is off BY REQUEST, not that it is broken:\n{stdout}"
    );
    assert!(
        stdout.contains("choice, not a fault"),
        "the row must say the absence is a choice rather than leaving it to be read as breakage:\n\
         {stdout}"
    );
    // A stated absence must never be a FAIL: that exits non-zero and reddens a CI gate over an
    // operator's decision. This is the half of the issue that a PASS alone would not pin.
    assert!(
        out.status.success(),
        "vitals exited {:?} on a stated JACK_MEMORY=off session, so the tier is being reported as \
         broken:\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert!(
        ledger_lines(&ledger).is_empty(),
        "vitals started an engine on an off session: {:?}",
        ledger_lines(&ledger)
    );
}

/// **#726 acceptance (2)** — with `JACK_JUDGE_URL` naming a judge, the managed judge is never
/// provisioned: the `install-ollama` route is never called.
///
/// This arm keeps `JACK_MEMORY` at its default on purpose. The claim is narrower than arm 1 and
/// must be measured on its own: the node still starts (unchanged behaviour), and the only thing
/// withheld is the route that would download a second engine for a judge the operator already has.
/// The recording node stand-in is the witness, because that route is an HTTP request.
#[test]
fn an_operator_named_judge_is_never_provisioned_locally() {
    let home = scratch("judge-url");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let ledger = home.join("routes.log");
    let node = recording_node(&bin_dir, &ledger);
    // The other two engine names still need a trap, or a stray launch would find nothing on PATH
    // and the test would pass for the wrong reason.
    let engine_ledger = home.join("engines.log");
    for engine in ["ollama", "llama-server"] {
        trap_engine(&bin_dir, engine, &engine_ledger);
    }
    let base_url = serve_model_and_embedder("JUDGE-URL-TURN-726");
    // Without this the turn is refused as untrusted before a node is ever attached, and the empty
    // route log below would be evidence of nothing.
    record_trust(&home, &bin_dir);

    // A judge endpoint that answers nothing: the point is not that it works, but that its being
    // NAMED is what stops Jack from installing its own.
    let mut cmd = jack_command(
        &home,
        &bin_dir,
        &base_url,
        &[
            ("JACK_JUDGE_URL", "http://127.0.0.1:9/"),
            ("JACK_EMBED_URL", "http://127.0.0.1:9/v1/embeddings"),
            ("JACK_EMBED_MODEL", "stub-embed-726"),
            ("JACK_SAGE_BIN", node.to_str().unwrap()),
            // The gate must be ON for the provisioning routes to be reachable at all — with it off
            // the test would pass without exercising the guard. This is what makes the assertion
            // bite.
            (jack_sage::judge_server::GATE_ENV, "1"),
        ],
    );
    let out = run(&mut cmd);
    // The turn's own outcome is NOT the subject: with no judge answering, the gate may hold a
    // write. What must hold is that no local provisioning was attempted.
    let _ = String::from_utf8_lossy(&out.stdout);
    let _ = String::from_utf8_lossy(&out.stderr);

    let routes = ledger_lines(&ledger);
    // The absence below only means something if this run could have produced a presence — hence the
    // control arm that follows, and this flat assertion that the node was consulted at all. Without
    // it, a stand-in that never started (or a session that never attached) would report an empty
    // provisioning list and read as a pass over a run that measured nothing.
    assert!(
        !routes.is_empty(),
        "the node stand-in was never asked anything, so an empty provisioning list is evidence of \
         nothing (#726); jack stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let provisioning: Vec<&String> = routes
        .iter()
        .filter(|r| r.contains("install-ollama") || r.contains("start-ollama"))
        .collect();
    assert!(
        provisioning.is_empty(),
        "JACK_JUDGE_URL names a judge, so the managed engine must never be installed or started \
         (#726); the node saw: {provisioning:?}\nall routes: {routes:?}"
    );
    assert!(
        ledger_lines(&engine_ledger).is_empty(),
        "a local judge engine was launched despite JACK_JUDGE_URL naming one: {:?}",
        ledger_lines(&engine_ledger)
    );
}

/// **#726 control** — the SAME harness with `JACK_JUDGE_URL` absent DOES reach `install-ollama`.
///
/// This arm exists because the test above asserts an ABSENCE, and an absence is only evidence when
/// the machinery could have produced a presence. Every input is identical except the one knob under
/// test, so a green control is what makes the sibling's empty list mean "the guard withheld this"
/// rather than "this harness never got that far".
///
/// The stand-in answers the managed-engine status as "not installed, but installable", which is the
/// one answer whose arm POSTs `install-ollama`. It answers that POST with a 404, so the install path
/// is WITNESSED and then refused — no engine is downloaded, and the run still terminates.
#[test]
fn the_same_harness_reaches_install_ollama_with_no_judge_named() {
    let home = scratch("judge-url-control");
    let bin_dir = home.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let ledger = home.join("routes.log");
    let node = recording_node(&bin_dir, &ledger);
    let engine_ledger = home.join("engines.log");
    for engine in ["ollama", "llama-server"] {
        trap_engine(&bin_dir, engine, &engine_ledger);
    }
    let base_url = serve_model_and_embedder("JUDGE-CONTROL-TURN-726");
    record_trust(&home, &bin_dir);

    let mut cmd = jack_command(
        &home,
        &bin_dir,
        &base_url,
        &[
            // NOTHING names a judge here — that single difference is the whole control.
            ("JACK_EMBED_URL", "http://127.0.0.1:9/v1/embeddings"),
            ("JACK_EMBED_MODEL", "stub-embed-726"),
            ("JACK_SAGE_BIN", node.to_str().unwrap()),
            (jack_sage::judge_server::GATE_ENV, "1"),
        ],
    );
    let out = run(&mut cmd);
    // The turn's outcome is not the subject; reaching the provisioning route is.
    let _ = String::from_utf8_lossy(&out.stdout);
    let routes = ledger_lines(&ledger);
    assert!(
        routes
            .iter()
            .any(|r| r.contains(jack_sage::judge_server::OLLAMA_INSTALL_PATH)),
        "with no judge named this harness must reach {}, or the sibling arm's empty list proves \
         nothing (#726); the node saw: {routes:?}\njack stderr:\n{}",
        jack_sage::judge_server::OLLAMA_INSTALL_PATH,
        String::from_utf8_lossy(&out.stderr)
    );
}
