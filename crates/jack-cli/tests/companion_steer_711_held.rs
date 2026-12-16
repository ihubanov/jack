//! #727 regression at the **process boundary**: the HELD driver (`--input-format stream-json`)
//! must feed the companion's steer desk, so its terminal `result` frame reports a NON-ZERO
//! `companion_steer` block when the stage is armed.
//!
//! ## The defect this pins
//!
//! `prepare` arms the steer desk on the agent for both drivers, but the desk is fed only by what
//! the bus records, and the `CompanionTap` that records it was built in `run_turn` alone. So
//! `run_held` passed a bare `StreamJsonObserver` to `agent.run_with(...)`: every tool call and
//! result went unrecorded, the desk sat armed with nothing to judge, and the frame read three
//! zeros. Measured on the fleet host against the same binary and the same provoking prompt: `-p`
//! recorded 4 companion events and read `steers=1`, `repeat_steers=1`; the held driver recorded 0
//! and read three zeros. That is the driver the benchmark adapter and the #711/#640 smoke gate
//! use, so the gate refused an ON arm that had never been shown any evidence.
//!
//! ## Why the process boundary and not the desk's unit tests
//!
//! The desk's own tests (`crates/jack-core/src/companion_steer.rs`) prove the triggers, the latch
//! and the downgrade against hand-built events. None of them can prove which OBSERVER the held
//! driver passes into the turn, because that is a wiring fact and wiring is only observable from
//! outside the process. This file drives the shipped binary exactly as the benchmark adapter does
//! (`bench/tbench2-adapter/jack_agent.py:549-557`, which builds
//! `jack --print ... --input-format stream-json --output-format stream-json`) and reads the frame
//! the harness reads.
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the held driver (`--input-format stream-json` → `main.rs:2034` →
//! `turn::run_held`), the turn loop, the tool executor (the failure is a real `exit 1`), the
//! companion bus, its consumer thread and the steer desk on it. Stub: the model gateway, a
//! scripted SSE server on loopback. No egress.
//!
//! ## The two arms
//!
//! The ON arm arms the desk (`JACK_COMPANION_STEER=1`, which is also one of the four switches that
//! arm the bus — `turn.rs:3126-3129`) and scripts T1, the repeated failure: the SAME failing `Bash`
//! command twice, with a failing `Read` between them so T2's repeat arm cannot claim the second
//! call first. T1 fires on the second error of the same tool (`companion_steer.rs:963-968`), and
//! its fixed action is `Steer` (`companion_steer.rs:146`), so an armed-and-fed desk MUST count at
//! least one action here. On pre-#727 code it counted zero.
//!
//! The OFF arm removes every companion switch and asserts the same frame carries four zeros. It is
//! the control: without it, a non-zero count in the ON arm could be something on by default rather
//! than the switch. It is expected to be green before AND after the fix, which is the point.
//!
//! `live-transport` is required — the held branch of `main.rs` is itself `#[cfg(feature =
//! "live-transport")]` and a build without it refuses the run by name (`main.rs:2084`) — so the
//! whole file compiles out of the default build.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The model name this gateway answers for. The script is keyed on the request order, not the
/// model, because this file spawns no child agent.
const MODEL: &str = "stub-727-held";

/// A `Bash` command that always fails, so the repeated failure is real rather than stubbed.
///
/// Byte-identical on both invocations: T1 counts failures per TOOL name, but T2's identity desk is
/// what the separating `Read` exists to keep quiet, and an identical command keeps the evidence
/// unambiguous for a reader too.
const ALWAYS_FAIL: &str =
    "test -f /nonexistent-727-held/fixture && echo ok || { echo 'no such fixture' >&2; exit 1; }";

/// A path that cannot exist, so the `Read` between the two failures fails for a real reason.
const MISSING: &str = "/nonexistent-727-held/witness.txt";

/// The final answer. Present so "the turn ran to its end" is assertable independently of any
/// counter: a silent death must not read as "the trigger never fired".
const ANSWER: &str = "ANSWER-727-HELD: the calibrate step is done.";

/// How long the held run may take before the test fails loudly.
const RUN_DEADLINE: Duration = Duration::from_secs(180);

// --------------------------------------------------------------------------------------------
// The scripted model gateway
// --------------------------------------------------------------------------------------------

/// One text-only SSE turn.
fn text_turn(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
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
/// `call_id` is per-call and unique: the desk attributes a result to its call BY ID, so a script
/// that reused one id would overwrite its own attribution table.
fn tool_use_turn(call_id: &str, name: &str, input: &serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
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

/// The lead's model turn at index `i`.
///
/// 0 `Bash` fails, 1 `Read` fails (a different tool, so T2's repeat arm cannot match and steal the
/// turn's one steer), 2 the IDENTICAL `Bash` fails again — that second error of the same tool is
/// T1 — then 3 answers.
fn turn(i: usize) -> String {
    match i {
        0 => tool_use_turn(
            "toolu-727-held-0",
            "Bash",
            &serde_json::json!({
                "command": ALWAYS_FAIL,
                "description": "calibrate attempt 1",
            }),
        ),
        1 => tool_use_turn(
            "toolu-727-held-1",
            "Read",
            &serde_json::json!({ "file_path": MISSING }),
        ),
        2 => tool_use_turn(
            "toolu-727-held-2",
            "Bash",
            &serde_json::json!({
                "command": ALWAYS_FAIL,
                "description": "calibrate attempt 2",
            }),
        ),
        _ => text_turn(ANSWER),
    }
}

/// Read one whole HTTP request (headers + `Content-Length` body) off `sock`.
fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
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
    buf
}

/// Serve the script above on loopback.
///
/// A `GET /v1/models` is answered as the JSON list it asks for and does NOT consume a turn: a run
/// that names a model primes the catalogue first (#674).
fn serve_gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let n = std::sync::Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let n = std::sync::Arc::clone(&n);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too and would burn `turn(n)` — every turn then ran one step ahead
                // of the model, the companion never saw the failure it watches for, and all four
                // counters read zero. Answer it as JSON and consume no turn.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if text.starts_with("GET ") && text.contains("/v1/models") {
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
                let sse = turn(n.fetch_add(1, Ordering::SeqCst));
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
    format!("http://{addr}")
}

// --------------------------------------------------------------------------------------------
// The scratch home, the frame reader and the arm runner
// --------------------------------------------------------------------------------------------

/// A per-arm scratch config home, removed on the panic path too (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A per-arm scratch home with trust recorded, so the run reaches the turn instead of stopping at
/// the workspace gate. Unique per arm: tests in a binary run concurrently (#605).
fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "jack-727-held-{label}-{}-{seq}-{nanos}",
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

/// The steer stage's counters, as the held run's terminal frame reported them.
///
/// `suppressed` is carried because it is the latch's read-out: an armed stage that matched and held
/// back is a different finding from one that was never fed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Counts {
    advises: u64,
    steers: u64,
    interrupts: u64,
    suppressed: u64,
}

impl Counts {
    /// The action total the smoke gate reads. Interrupts are INCLUDED: the gate asks whether the
    /// desk acted, and an interrupt is an action. (With S4's switch off — as both arms run here —
    /// `Action::Interrupt` degrades to `Steer`, `companion_steer.rs:530`, so the expected shape is
    /// `steers=1` and `interrupts=0`.)
    fn total(self) -> u64 {
        self.advises + self.steers + self.interrupts
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "advises={} steers={} interrupts={} suppressed={}",
            self.advises, self.steers, self.interrupts, self.suppressed
        )
    }
}

/// The `companion_steer` block from the terminal `result` frame.
///
/// The block is asserted PRESENT first: §7's rule is that an inert stage must read as zero, never
/// as a missing key, so an absent block means the emitter changed and this test must not pass
/// silently on it — nor fail later on a field that was never there.
fn counts_from(stdout: &str, label: &str) -> Counts {
    let frame = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        .unwrap_or_else(|| {
            panic!("arm {label} emitted no terminal `result` frame\nstdout:\n{stdout}")
        });
    let block = frame.get("companion_steer").unwrap_or_else(|| {
        panic!(
            "arm {label} emitted a terminal frame with NO `companion_steer` block. §7 requires the \
             count on every CLI emitter, zeros included — an absent key turns \"never armed\" into \
             an indistinguishable absence.\nframe: {frame}"
        )
    });
    let get = |k: &str| {
        block.get(k).and_then(|v| v.as_u64()).unwrap_or_else(|| {
            panic!("arm {label}: companion_steer has no `{k}` counter\nframe: {frame}")
        })
    };
    Counts {
        advises: get("advises"),
        steers: get("steers"),
        interrupts: get("interrupts"),
        suppressed: get("suppressed"),
    }
}

/// What one arm produced.
struct Ran {
    stdout: String,
    counts: Counts,
}

/// Drive ONE held turn with `steer` as the only varying switch and return what the frame carried.
///
/// The invocation is the benchmark adapter's: `--print --input-format stream-json
/// --output-format stream-json`. Held-specific flag: `--messaging-socket-path`, because the peer
/// socket is per-PID by default and two held tests in one binary would otherwise fight for the
/// same path.
///
/// One user frame on stdin, then stdin is closed: EOF is a held session's task end, so the run
/// exits 0 and the frame is on stdout rather than needing a signal to release it.
///
/// Every neighbouring switch is removed in BOTH arms — an operator's own `JACK_COMPANION*` must
/// not turn a control into a treatment, nor add companion events this arm would be blamed for.
fn run_arm(label: &str, session: &str, steer: Option<&str>) -> Ran {
    let base_url = serve_gateway();
    let home = scratch_home(label);
    // NOT under `home`: a unix `sun_path` is 108 bytes INCLUDING the NUL, and the CI runner's
    // scratch root is long. Measured on the runner, this arm's home is
    // `<home>/Documents/gh-runner/jack-internal/tmp/jack-727-held-on-21167-0-<nanos>` (99 bytes),
    // and `held-727-on.sock` pushed the socket past the limit. `peer.bind` then failed, `run_held`
    // returns `ExitCode::from(1)` BEFORE it reads a single stdin frame, and the run emitted the
    // startup `init` and nothing else — no turn, so no terminal `result`. Both arms died
    // identically (the OFF arm shares no code with the switch under test, so it went red with the
    // ON arm), in a quarter of a second, reporting only `init`.
    //
    // The temp dir keeps the path far under the limit. The pid and label keep this binary's two
    // arms — and any concurrent run — off each other's socket, which is what the per-arm home
    // used to do implicitly.
    let socket = std::env::temp_dir().join(format!("j727-{label}-{}.sock", std::process::id()));
    // Fail HERE, by name, if a future TMPDIR is long enough to hit the same wall: the symptom
    // otherwise is an `init`-only stream that reads like a broken driver, not a path bug.
    assert!(
        socket.as_os_str().len() < 100,
        "socket path is {} bytes, too close to the 108-byte `sun_path` limit: {}",
        socket.as_os_str().len(),
        socket.display()
    );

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
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    .env("JACK_MODEL", MODEL)
    // No SAGE node and no remote embedder: with neither configured the recall is an in-memory
    // pass, so no arm waits on a network it did not ask for.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_SAGE_ROLE")
    .env_remove("JACK_REASONING_AGENT")
    // The #699 pair would move the hot set for a different component.
    .env("JACK_MEMORY_PREFETCH", "0")
    .env("JACK_MEMORY_HOTSET", "0")
    // S1's and S2's switches are off in every arm: `JACK_COMPANION_STEER` alone arms the bus
    // (`turn.rs:3126-3129`), so the tap is still installed without them, and leaving them off
    // keeps the observation tap from being attributed to the switch under test.
    //
    // SET to `0` rather than removed: every one of these is promoted since #76, so an absent
    // variable is an ON sibling — and S4's interrupt switch arms the same desk, so leaving it out
    // entirely would let the interrupt stage answer for the steer stage.
    .env("JACK_COMPANION", "0")
    .env("JACK_COMPANION_MEMORY", "0")
    .env("JACK_COMPANION_INTERRUPT", "0")
    .current_dir(&home.path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Spelled `0` even in the `None` arm: since #76 the switch is promoted, so removing the
    // variable leaves it ON — and the desk arms on `STEER || INTERRUPT`, so an unset interrupt would
    // keep the stage armed under a steer-off arm and the "zeros" arm would measure its neighbour.
    match steer {
        Some(v) => cmd.env("JACK_COMPANION_STEER", v),
        None => cmd.env("JACK_COMPANION_STEER", "0"),
    };
    // Same rule for S4's switch: with it on, T1's steer could escalate to an interrupt and the
    // totals would no longer describe S3 alone.
    cmd.env("JACK_COMPANION_INTERRUPT", "0");

    let mut child = cmd.spawn().expect("spawn jack in held stream-json mode");
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        stdin
            .write_all(
                format!(
                    "{}\n",
                    user_line("calibrate the fixture rig with Bash and report the offsets")
                )
                .as_bytes(),
            )
            .expect("write the user frame");
        stdin.flush().expect("flush the user frame");
    }
    // EOF ends the held session, so the run finishes on its own.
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
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // The block FIRST, before the exit status: the frame is where the diagnosis is.
    let counts = counts_from(&stdout, label);
    let status = out.status;
    assert!(
        status.success(),
        "jack exited {status:?} (arm {label})\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains(ANSWER),
        "arm {label} never produced the model's answer, so the turn did not run to its end — the \
         counters below describe a truncated run.\ncounts: {counts}\nstdout:\n{stdout}"
    );
    Ran { stdout, counts }
}

// --------------------------------------------------------------------------------------------
// The arms
// --------------------------------------------------------------------------------------------

/// #727: the HELD driver feeds the steer desk, so T1 is counted and reaches the frame.
///
/// This is the arm that is RED before the fix. `run_held` built no `CompanionTap`, so nothing the
/// turn did reached the bus: the desk stayed armed and empty, and this frame read
/// `advises=0 steers=0 interrupts=0`. The assertion below cannot be satisfied by a desk that was
/// merely armed (that is the OFF arm's state) and cannot be satisfied by the `-p` driver either
/// (this invocation never takes it) — only by the HOLD path recording the turn.
#[test]
fn held_driver_feeds_the_steer_desk() {
    let ran = run_arm("on", "72700001-0000-4000-8000-000000000001", Some("1"));
    eprintln!("held ON  {}", ran.counts);

    assert!(
        ran.counts.total() >= 1,
        "the held driver counted NO companion action ({}), so the steer desk was armed with \
         nothing to judge: the tap that feeds it is missing from `run_held`, which is the #727 \
         defect. The same script on the `-p` driver reports steers=1 \
         (`companion_steer_711.rs::t1_repeated_failure_steers_once`).\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );

    // The scripted evidence is T1 (the same failing tool twice), whose fixed action is `Steer`
    // (`companion_steer.rs:146`), and S4's switch is off so nothing could have escalated it to an
    // interrupt (`companion_steer.rs:530`). So a non-zero total here is a STEER, not an advise.
    assert!(
        ran.counts.steers >= 1,
        "the held driver recorded an action but not a steer ({}), so the evidence that reached the \
         desk was not the repeated failure this arm scripts.\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );
}

/// The control: with every companion switch off the same frame carries FOUR ZEROS.
///
/// Expected green before AND after the fix — and that is the point. It proves the ON arm's count is
/// produced by the switch rather than by something that is on by default, and it pins the rule that
/// an unarmed stage reads as zero rather than as an absent key.
#[test]
fn held_driver_with_the_switch_off_reports_zeros() {
    // #76: `JACK_COMPANION_STEER` is on by default, so the off arm spells the opt-out.
    let ran = run_arm("off", "72700002-0000-4000-8000-000000000002", Some("0"));
    eprintln!("held OFF {}", ran.counts);

    assert_eq!(
        ran.counts,
        Counts::default(),
        "with `JACK_COMPANION_STEER` off the held driver still reported counters, so something \
         armed the stage without the switch.\nstdout:\n{}",
        ran.stdout
    );
}
