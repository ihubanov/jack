//! #711 S2 acceptance at the **process boundary**: with `JACK_COMPANION=1` and
//! `JACK_COMPANION_MEMORY=1`, a real turn fills the companion's warm set from a recall it already
//! paid for, and that set is **invalidated by a memory write** — and the per-turn counts are
//! printed. With the switches off, every count is zero and nothing else changes.
//!
//! ## Why the shipped binary
//!
//! The duty's unit tests in `jack-core` prove the slot's rules (hit, written, other-turn, contended)
//! against a synthetic caller. They cannot prove the thing S2 actually claims: that the **binary**
//! arms the duty on this switch, that the warm set fills from a recall that really ran, and that a
//! `remember_fact` in the same turn reaches the bus and clears it. That is a wiring claim, and
//! wiring is only observable from outside the process.
//!
//! ## The read-out is the printed counts, not a green tick
//!
//! §7's activation rule is that an inert duty must read as **zero**, never as "no effect". So the
//! assertion is made against the terminal frame's `memory_duty` block, and the measured numbers are
//! echoed by [`report`] — a run that passes because the duty never fired is visible to the operator
//! rather than inferable from green.
//!
//! ## Why three arms and not two
//!
//! `invalidations` alone cannot prove "a write invalidated it". The turn boundary also clears the
//! set (`clear_hot_set` → `invalidate("turn-boundary")`), so an arm that never wrote anything would
//! still tally an invalidation and a two-arm test would pass on the boundary's work. The third arm
//! is the control for exactly that: **same script, same seeds, one fewer `remember_fact`** — and the
//! claim is that the write arm's invalidation count is *strictly greater*. That delta is the only
//! thing here that the turn boundary cannot manufacture.
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the `--print` driver, the turn loop, the tool executor, the dynmem
//! store and its recall, the companion bus and its consumer thread, and the `remember_fact` tool.
//! Stub: the model gateway (a scripted SSE server on loopback). No egress.
//!
//! `live-transport` is required for a real provider; the whole file compiles out of the default
//! build.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The lead's model name; the scripted gateway routes every request to the same script.
const MODEL: &str = "stub-lead-711-s2";

/// A word the seeded chunk and the scripted tool output **share**. Without an overlap the recall
/// comes back empty, the warm set is never filled, and `prefetches` would be zero for a reason that
/// has nothing to do with the wiring under test — a vacuous green.
const SHARED_TOKEN: &str = "gizmo";

/// `Bash` rounds played BEFORE the write round. The fill happens on the first mid-turn recall whose
/// cue overlaps the seeded chunk, so a couple of rounds make "the set was never filled" a real
/// finding rather than one unlucky sample.
const CUE_ROUNDS: usize = 3;

/// `Bash` rounds played AFTER the write round, and the reason this test can be deterministic.
///
/// The invalidation has two paths: the bus consumer (a thread, so observing it here would be a
/// race with process exit) and the **write epoch**, compared on the turn thread at admission
/// (`MemoryDuty::admit` → `DutyAdmit::Written`, which increments `invalidations` inline). Only the
/// second is deterministic, and it fires only when a cue is ADMITTED after the write — so the script
/// must keep cuing past `remember_fact`. A script that ends at the write proves nothing: no
/// admission ever sees the moved epoch.
const AFTER_WRITE_ROUNDS: usize = 3;

/// The fact the write arm records. Distinctive so a log hit is unambiguous.
const FACT: &str = "711 S2 invalidation probe fact";

/// The final answer, present in every arm so "the turn ran to its end" is assertable independently
/// of any counter.
const ANSWER: &str = "ANSWER-711-S2: the probe is done.";

/// How long any single `jack` run may take before the test fails loudly.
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

/// One SSE turn that calls `name` with `input`. `stop_reason: tool_use`, as the wire requires.
fn tool_use_turn(name: &str, input: &serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"toolu-711-s2\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// Serve the scripted gateway on loopback.
///
/// The lead's turns: **0..CUE_ROUNDS** run `Bash`, each printing [`SHARED_TOKEN`] so the mid-turn cue
/// overlaps the seeded chunk and the warm set actually fills. Then, **only when `write`**, one
/// `remember_fact` — the write whose epoch bump the next admissions must see. Then
/// [`AFTER_WRITE_ROUNDS`] more `Bash` rounds, which are what actually observe it. Finally the plain
/// text turn that ends the run.
///
/// The control arm issues **the same number of model calls** — it spends the write's slot on another
/// `Bash` — so the arms differ in the write and nothing else.
///
/// A `GET /v1/models` is answered as the JSON list it asks for and does not consume a turn: a run
/// that names a model primes the catalogue first (#674).
fn serve_gateway(write: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let n = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let n = Arc::clone(&n);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. The script counts BASH calibration rounds, so a judge request
                // must not take one: it would shift every later round's cue by one and the fill
                // window this test grades would move with it. Answer it as JSON, take no round.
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
                let sse = {
                    let i = n.fetch_add(1, Ordering::SeqCst);
                    let bash = |k: usize| {
                        tool_use_turn(
                            "Bash",
                            &serde_json::json!({
                                "command": format!(
                                    "for i in 1 2 3 4; do echo '{SHARED_TOKEN}-calibration round-{k} offset-$i'; done"
                                ),
                                "description": format!("calibration round {k}"),
                            }),
                        )
                    };
                    // The SAME total number of model calls in both arms: the write arm spends its
                    // `CUE_ROUNDS`-th request on `remember_fact`, the control spends that same
                    // request on another `Bash`. Only the write differs, so a difference in the
                    // counts is attributable to it and nothing else.
                    let answer_at = CUE_ROUNDS + 1 + AFTER_WRITE_ROUNDS;
                    if i < CUE_ROUNDS {
                        bash(i)
                    } else if write && i == CUE_ROUNDS {
                        tool_use_turn("remember_fact", &serde_json::json!({ "fact": FACT }))
                    } else if i < answer_at {
                        bash(i)
                    } else {
                        text_turn(ANSWER)
                    }
                };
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
// The scratch home and the arm runner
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

/// Create a trusted scratch home, seeding its dynmem store with one chunk that shares
/// [`SHARED_TOKEN`] with the scripted tool output.
///
/// The row is written in the shape the store itself writes (`RowOut` in
/// `crates/jack-dynmem/src/vector.rs`: `{"id","text","vec"[,"model"]…[,"meta"]}`) rather than
/// through the store's API: the subject here is whether the BINARY fills and clears the warm set,
/// so the store only has to be non-empty and recallable. `meta.sessionId` is the run's own session
/// id, because the store is session-scoped by default and a row stamped with any other session is
/// invisible — which would make `prefetches` zero for a reason unrelated to the duty.
fn seeded_home(label: &str, session: &str) -> ScratchHome {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "jack-711-s2-{label}-{}-{nanos}",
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

    let store = dir.join("dynmem");
    std::fs::create_dir_all(&store).expect("create the dynmem store");
    let row = serde_json::json!({
        "id": format!("{session}:seeded711s2"),
        "text": format!(
            "{SHARED_TOKEN} calibration notes: the fixture rig reads gizmo offsets in millimetres \
             and the earlier run had them in inches"
        ),
        "vec": [],
        "meta": { "sessionId": session },
    });
    std::fs::write(store.join("chunks.jsonl"), format!("{row}\n")).expect("seed the dynmem store");
    ScratchHome { path: dir }
}

/// The duty's counters, as the terminal frame reported them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Counts {
    prefetches: u64,
    hits: u64,
    invalidations: u64,
    misses: u64,
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "prefetches={} hits={} invalidations={} misses={}",
            self.prefetches, self.hits, self.invalidations, self.misses
        )
    }
}

/// A distinct, **valid** session id per arm.
///
/// `--session-id` is UUID-checked (`jack_core::session`: `Uuid::parse_str` plus a length check), so
/// the human arm label cannot be the id — passing one fails the run before any turn happens.
/// Distinct per arm because the store is session-scoped: an id shared with a sibling would let one
/// arm recall the other's seed and make the control no control at all.
fn session_id_for(label: &str) -> &'static str {
    match label {
        "on-write" => "71152001-0000-4000-8000-000000000001",
        "on-nowrite" => "71152002-0000-4000-8000-000000000002",
        "off" => "71152003-0000-4000-8000-000000000003",
        other => panic!("arm {other} has no session id"),
    }
}

/// Drive one headless turn under the given switch values and return `(stdout, debug log, counts)`.
///
/// `switches` is the ONLY difference between the arms. Every other variable — script, seeds,
/// session id, flags — is identical, so a difference in the counts is attributable to the switches.
fn run_arm(
    label: &str,
    write: bool,
    companion: Option<&str>,
    companion_memory: Option<&str>,
) -> (String, String, Counts) {
    let session = session_id_for(label);
    let home = seeded_home(label, session);
    let base_url = serve_gateway(write);
    let debug_path = home.path.join("debug.txt");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        "calibrate the gizmo fixture rig",
        "--output-format",
        "stream-json",
        "--session-id",
        session,
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "24",
        "--model",
        MODEL,
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ])
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    // No SAGE node and no remote embedder: both are opt-in, and with neither configured the recall
    // is an in-memory keyword pass over the seeded store. A live node would make the arms differ by
    // what it happened to remember; a remote embedder would put a network timeout inside the run.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    // #699's pair must stay shut: this test is about S2's owner, and leaving either open would let
    // the #699 hot set fill instead and report the same word for a different component.
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    // The recovery arm and the reasoning agent would add their own consults and companion events.
    .env_remove("JACK_SAGE_ROLE")
    .env_remove("JACK_REASONING_AGENT")
    .current_dir(&home.path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Both switches are set EXPLICITLY in every arm — including `env_remove` in the off arm — so an
    // operator's own `JACK_COMPANION_MEMORY` cannot silently turn the control into the treatment.
    match companion {
        Some(v) => cmd.env("JACK_COMPANION", v),
        None => cmd.env_remove("JACK_COMPANION"),
    };
    match companion_memory {
        Some(v) => cmd.env("JACK_COMPANION_MEMORY", v),
        None => cmd.env_remove("JACK_COMPANION_MEMORY"),
    };
    // The turn arms the companion bus on ANY of the four stages' switches (`turn.rs`), so the two
    // later stages must be pinned too: #76 made all four default-ON, and with them merely unset the
    // OFF arm still armed a bus through S3/S4 and logged a `memory_write`. This test is about S2, so
    // they are forced off in every arm.
    cmd.env("JACK_COMPANION_STEER", "0")
        .env("JACK_COMPANION_INTERRUPT", "0");

    let mut child = cmd.spawn().expect("spawn jack");
    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the jack run ({label}) exceeded {RUN_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = child.wait_with_output().expect("collect jack output");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?} (arm {label})\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    let log = std::fs::read_to_string(&debug_path).expect("--debug-file wrote a log");
    let counts = counts_from(&stdout, label);
    (stdout, log, counts)
}

/// The `memory_duty` block from the terminal `result` frame of a `stream-json` run.
///
/// The block is **always attached** by the CLI, zeros included (§7), so an absent block means the
/// emitter changed and this test must not pass silently on it.
fn counts_from(stdout: &str, label: &str) -> Counts {
    let frame = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        .unwrap_or_else(|| {
            panic!("arm {label} emitted no terminal `result` frame\nstdout:\n{stdout}")
        });
    let duty = frame.get("memory_duty").unwrap_or_else(|| {
        panic!(
            "arm {label} emitted a terminal frame with NO `memory_duty` block. §7 requires the \
             count to be attached on every CLI emitter, zeros included — an absent key turns \
             \"never armed\" into an indistinguishable absence.\nframe: {frame}"
        )
    });
    let get = |k: &str| {
        duty.get(k).and_then(|v| v.as_u64()).unwrap_or_else(|| {
            panic!("arm {label}: memory_duty has no `{k}` counter\nframe: {frame}")
        })
    };
    Counts {
        prefetches: get("prefetches"),
        hits: get("hits"),
        invalidations: get("invalidations"),
        misses: get("misses"),
    }
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

/// Print the measured counts so a reader grades the numbers, not the colour of the test.
fn report(arm: &str, counts: Counts) {
    eprintln!("{arm:22} {counts}");
}

#[test]
fn the_duty_fills_and_a_write_invalidates_it_and_the_counts_are_printed() {
    // A FRESH gateway and a FRESH home per arm: the script is per-connection-counter state, so
    // sharing one would let a later arm resume at the text turn and never fill anything.
    let (on_stdout, on_log, on) = run_arm("on-write", true, Some("1"), Some("1"));
    let (_, _, on_no_write) = run_arm("on-nowrite", false, Some("1"), Some("1"));
    // #76 promoted both switches to ON-by-default, so the control arm can no longer be "unset" —
    // that now means ON. The OFF arm passes an explicit falsy, which is the opt-out the promotion
    // defines; `run_arm`'s doc comment already required both switches to be set explicitly.
    let (off_stdout, off_log, off) = run_arm("off", true, Some("0"), Some("0"));

    report("ON  (write)", on);
    report("ON  (no write)", on_no_write);
    report("OFF", off);

    // --- the turn ran to its end in both directions. Without this a silent failure would read as
    // "the duty never fired", which is the opposite conclusion.
    assert!(
        on_stdout.contains(ANSWER),
        "the ON arm never produced the model's answer, so the turn did not run to its end.\nstdout:\n{on_stdout}"
    );
    assert!(
        off_stdout.contains(ANSWER),
        "the OFF arm never produced the model's answer.\nstdout:\n{off_stdout}"
    );

    // --- claim 1: OFF is inert, AND reads as zero rather than as an absent block.
    assert_eq!(
        off,
        Counts::default(),
        "with both switches off every duty counter must be zero — §7's activation rule is that an \
         inert duty reads as zero, not \"no effect\". Got: {off}"
    );
    assert!(
        !off_log.contains("event=memory_write"),
        "with the switches off the companion still logged a memory_write event, so a bus was armed \
         by something other than JACK_COMPANION; off must be the pre-S2 chain exactly.\nlog tail:\n{}",
        off_log.lines().rev().take(20).collect::<Vec<_>>().join("\n")
    );

    // --- claim 2: with the switches on, the warm set was FILLED from a recall that really ran.
    assert!(
        on.prefetches >= 1,
        "the ON arm never filled the warm set (prefetches={}). The duty holds only what recall \
         already returned, so either the binary did not arm it or the seeded recall came back \
         empty — both are findings, not a neutral result. Counts: {on}\nlog:\n{on_log}",
        on.prefetches
    );

    // --- claim 3: the write reached the bus. This is the first half of "invalidated after a memory
    // write" and it is asserted separately, because an invalidation count alone cannot say what
    // caused it.
    assert!(
        on_log.contains("event=memory_write"),
        "the ON arm's log carries no memory_write event, so `remember_fact` never reached the bus \
         and the invalidation claim below would have nothing to invalidate it.\nlog tail:\n{}",
        on_log.lines().rev().take(25).collect::<Vec<_>>().join("\n")
    );

    // --- claim 4: THE DELTA. The turn boundary also clears the set, so `invalidations >= 1` alone
    // would pass on the boundary's work. The arms differ by exactly one `remember_fact`, so a
    // strictly greater count in the write arm is the only thing that attributes the clear to the
    // write.
    assert!(
        on.invalidations > on_no_write.invalidations,
        "the write arm did not invalidate the warm set beyond what the turn boundary does anyway. \
         This means the bus event did NOT clear the set, which is the staleness §4 says is worse \
         than a cold set.\n  with write:    {on}\n  without write: {on_no_write}"
    );

    // --- claim 5: admission was actually attempted, so "hits" is a measurement rather than a
    // number that is zero because nothing ever asked. A hit is not required — whether the cue covers
    // the set is the store's business, not this wiring's — but silence is.
    assert!(
        on.hits + on.misses > 0,
        "the ON arm never attempted an admission (hits=0 misses=0), so no cue ever asked the warm \
         set for anything and the counts above describe a set nobody consulted. Counts: {on}"
    );

    // The duty is a log sink and a frame field, never a transcript: nothing it writes may appear in
    // the turn's own output beyond the counts block.
    assert!(
        !on_stdout.contains("jack-companion:"),
        "a companion log line leaked into the turn's stdout; the duty observes, it does not speak:\n{on_stdout}"
    );
}
