//! #592 acceptance, driven through the SHIPPED binary (`CARGO_BIN_EXE_jack`) over a scripted
//! provider: the task's EXPLICIT deliverables are extracted from the prompt and checked against the
//! workspace when the turn ends.
//!
//! **#822 removed the re-entry and the switch that armed it.** What is left, and what this file now
//! pins, is the enforcement: the stop gate's axis (E) arm reads the same disk fact, blocks the
//! ending on it, and hands the turn back through the run's one refusal budget. So a missing named
//! file now ends the run *without* `ok` rather than buying a turn ahead of the claim.
//!
//! Three arms, each asserting the property the issue names:
//!
//! * **missing** — the prompt names an output path the run never wrote, so axis (E) blocks every
//!   turn-end up to the refusal budget and the run ends unverified.
//! * **missing, verify gate at its DEFAULT** — the same, with `JACK_VERIFY_GATE` **unset** (the
//!   shipped default, gate ON). This is #592's second cause: the check used to sit at the pure
//!   accept site, which the verify gate preempts whenever it is on, so the check never ran in the
//!   configuration the product and the bench actually ship. Axis (E) sits ahead of the gate.
//! * **all met** — the same prompt with the file written, so nothing blocks and the run is the
//!   one-call path.
//!
//! There is no switch arm any more: #822 found zero firings for it across seven days of real logs,
//! so the check is the shipped behaviour of every headless run. The arms therefore set no
//! `JACK_DELIVERABLE_CHECK` at all — the shipped state *is* the armed state — and `run_once` scrubs
//! any inherited value so a developer's exported variable cannot change what is measured.
//!
//! The path is ABSOLUTE, the same shape the benchmark prompt uses (`/app/out.txt`), so this
//! exercises the branch the real harness takes rather than only the relative one. It points into
//! the per-run scratch dir, so two arms differ only by whether the file exists.
//!
//! The discriminator is the REQUEST BODIES, not just the call count. "The run made two calls" is
//! also what an unrelated continuation looks like (a narration nudge); "a later request carried the
//! unmet-item text" can only be this mechanism, and counting occurrences of it is how the budget,
//! rather than a loop, is tested.
//!
//! `live-transport` is required for a real provider; without it the whole file compiles out.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A normal text answer with a clean stop reason. Deliberately carries NO tool call: the run must
/// reach the turn-end as a completion claim, which is exactly the shape #592 is about (a model that
/// says it is done).
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-592\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":24290,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n",
    "\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\
     \"usage\":{\"input_tokens\":24290,\"output_tokens\":3,\"cache_creation_input_tokens\":0,\
     \"cache_read_input_tokens\":2560}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// Any text the unmet-item message carries (see `deliverable_check::reentry_message`). The phrase is
/// load-bearing: it distinguishes "this mechanism blocked" from "something else continued the run".
const REENTRY_MARKER: &str = "not on disk";

/// The deliverable the prompt names, as an absolute path in the scratch dir — `/app/out.txt`'s
/// shape, with the extension the extractor recognises and an output verb in the same clause.
fn prompt_for(dir: &Path) -> String {
    format!("Save the report to {}", dir.join("out.txt").display())
}

/// A provider that answers every request with `TEXT_TURN` and RECORDS each request's bytes, so the
/// test can assert on what the model was actually sent.
fn scripted_provider() -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted provider");
    let addr = listener.local_addr().expect("scripted provider addr");
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::clone(&calls);
    let recorded = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            // The body arrives in pieces and the client then WAITS for the answer, so "read until
            // empty" would block forever. A short read timeout is the end-of-request signal; a
            // single `read` would truncate a large prompt and silently pass the assertions below.
            let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
            let mut request: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 16384];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
            recorded
                .lock()
                .expect("request log")
                .push(String::from_utf8_lossy(&request).into_owned());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{TEXT_TURN}",
                TEXT_TURN.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), calls, requests)
}

/// A judge stub that answers NOTHING (an empty object), so no check is ever answered.
///
/// Load-bearing: the shipped judge default is the operator's LIVE `127.0.0.1:8791` service, so an
/// unpinned spawned-binary test could POST there.
fn deaf_judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A fresh, TRUSTED scratch dir. A fresh directory is untrusted by design (#188), and an untrusted
/// cwd refuses the session before any provider is reached — so the trust is recorded the way a user
/// records it, with the same binary.
fn scratch(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("jack-592-{label}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("HOME", &dir)
        .env("JACK_CONFIG_DIR", &dir)
        .current_dir(&dir)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    dir
}

/// What one `-p` run produced: exit code, stderr, and what the model was sent.
///
/// stdout is deliberately NOT kept: the run's own answer is not what this change is about — the
/// block is decided by the request bodies and the exit code, so a field nothing asserts on would be
/// dead weight (and `-D warnings` refuses it).
struct Run {
    code: Option<i32>,
    stderr: String,
    calls: usize,
    requests: Vec<String>,
}

impl Run {
    /// How many requests carried the unmet-item text. The budget proof: the block is handed back
    /// `bound` times, so this number being 0 is "the check never ran" and a single occurrence is
    /// the old one-shot latch.
    fn reentries(&self) -> usize {
        self.requests
            .iter()
            .filter(|request| request.contains(REENTRY_MARKER))
            .count()
    }
}

/// Run one `-p` turn over the scripted gateway.
///
/// `verify_gate` is `JACK_VERIFY_GATE`: `None` leaves it UNSET, which is the **shipped default (the
/// gate is ON)**. #592's second cause lived exactly here — with the gate at its default the old
/// accept-site placement was unreachable.
///
/// #822 removed the `JACK_DELIVERABLE_CHECK` switch, so there is nothing to scrub: the armed
/// state is the shipped state and no inherited value can change what the measurement means.
fn run_once(label: &str, verify_gate: Option<&str>, precreate_report: bool) -> (Run, PathBuf) {
    let (base_url, calls, requests) = scripted_provider();
    let judge_url = deaf_judge();
    let home = scratch(label);
    let prompt = prompt_for(&home);

    if precreate_report {
        std::fs::write(home.join("out.txt"), b"# report\n").expect("precreate deliverable");
    }

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .arg("-p")
        .arg(&prompt)
        .args(["--model", "witness-592"])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_MODEL", "witness-592")
        // A scripted gateway needs a credential-shaped value but never checks it.
        .env("JACK_API_KEY", "sk-592-witness")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_JUDGE_URL", &judge_url)
        .env("JACK_JUDGE_MODE", "http")
        // Keep every call attributable to the deliverable check alone.
        .env("JACK_GRAPH", "0")
        .current_dir(&home);
    match verify_gate {
        Some(value) => {
            command.env("JACK_VERIFY_GATE", value);
        }
        None => {
            command.env_remove("JACK_VERIFY_GATE");
        }
    }
    let out = command.output().expect("run jack -p");

    let run = Run {
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        calls: calls.load(Ordering::SeqCst),
        requests: requests.lock().expect("request log").clone(),
    };
    (run, home)
}

/// Acceptance: a named output file that was never written ⇒ the turn is blocked, up to the run's ONE
/// refusal budget, and the run does not end verified.
///
/// **#509 (2)**: the budget is `verify.max_refusals` (default 3), not a one-shot latch. The bound is
/// a budget, not a loop: `reentries() == BOUND` is the whole assertion, and a single extra
/// occurrence would mean the bound was not read.
///
/// **#822**: this is the arm the removed switch used to gate. Same disk fact, same bound, but the
/// turn is now *refused at its end* rather than re-entered ahead of it, so the run ends unverified
/// instead of on the model's own `ok`.
#[test]
fn a_missing_named_file_blocks_every_turn_end_up_to_the_budget() {
    let bound = jack_core::verify::DEFAULT_MAX_REFUSALS as usize;
    let (run, home) = run_once("missing", Some("0"), false);

    // #822: the ladder, derived rather than counted by hand. `refusals < budget` hands a block back
    // (`agent.rs`'s stop-gate arm); the block that finds the budget SPENT instead spends a regrant,
    // which pushes its own block and re-arms. So one grant buys `bound + 1` blocks, and the regrant
    // ladder (`REFUSAL_REGRANTS_UNDECLARED`) buys `bound + 1` MORE grants' worth — the last of
    // which ends instead of regranting, losing its final block to the ending.
    let regrants = jack_core::REFUSAL_REGRANTS_UNDECLARED as usize;
    let ladder = bound * (1 + regrants) + regrants;

    assert_eq!(
        run.reentries(),
        ladder,
        "a missing deliverable must block up to the run's whole refusal ladder — a budget, not a \
         loop. {ladder} = {bound} per grant over {regrants} regrants, plus the block each regrant \
         pushes. calls={} stderr={}\nrequests={:#?}",
        run.calls,
        run.stderr,
        run.requests
    );
    assert_eq!(
        run.calls,
        ladder + 1,
        "one ask plus one handed-back block per unit of ladder, and then it stops: the ladder must \
         bound a run that never writes the file. stderr={}",
        run.stderr
    );
    assert!(
        run.requests
            .iter()
            .any(|request| request.contains("out.txt")),
        "the block must name the concrete path that is missing, not just say something was \
         missing: {:#?}",
        run.requests
    );
    // The first request is clean: a block that fired before the model had a chance to answer would
    // be refusing a task nobody had attempted yet.
    assert!(
        !run.requests[0].contains(REENTRY_MARKER),
        "the FIRST request must never carry the block: {:#?}",
        run.requests[0]
    );
    let _ = std::fs::remove_dir_all(&home);
    assert_ne!(
        run.code,
        Some(0),
        "the run ends unverified, not `ok`, over a file the task named and nobody wrote: stderr={}",
        run.stderr
    );
}

/// Acceptance, and **the arm that makes this test worth its keep**: the same missing deliverable
/// with `JACK_VERIFY_GATE` at its DEFAULT (unset ⇒ ON, which is what a normal install and the bench
/// run). This is #592's second cause.
///
/// Before the fix the check sat at the pure accept site, past `stop_verify`. With the gate at its
/// default that site is never reached — the gate refuses, defers or continues first — so the check
/// never fired at all, and it appeared to work only with the gate switched off.
///
/// The gate is ON here and the judge stub answers nothing, so the gate must not be able to hide the
/// check: axis (E) is ordered ahead of it. **#509 (2)**: the block is bounded by the run's refusal
/// budget, so the assertion is "it blocked, at least a full budget's worth".
///
/// The EXACT count is deliberately not asserted in this arm. With the gate ON the gate's own refusal
/// spends the same budget, and #821's regrant (`REFUSAL_REGRANTS_UNDECLARED`) hands it back. The
/// exact bound is pinned by the gate-OFF arm above, where no gate refusal competes for it.
#[test]
fn a_missing_named_file_blocks_with_the_verify_gate_at_its_default() {
    let bound = jack_core::verify::DEFAULT_MAX_REFUSALS as usize;
    let (run, home) = run_once("missing-default-gate", None, false);

    assert!(
        run.reentries() >= bound,
        "with JACK_VERIFY_GATE UNSET (the shipped default, gate ON) the check must still block, at \
         least a full refusal budget's worth — zero means the verify gate preempted the accept site \
         again. reentries={} bound={} calls={} stderr={}\nrequests={:#?}",
        run.reentries(),
        bound,
        run.calls,
        run.stderr,
        run.requests
    );
    assert!(
        run.requests
            .iter()
            .any(|request| request.contains("out.txt")),
        "the block must name the concrete path: {:#?}",
        run.requests
    );
    let _ = std::fs::remove_dir_all(&home);
    assert_ne!(
        run.code,
        Some(0),
        "the gate-on run is unverified for the same reason: stderr={}",
        run.stderr
    );
}

/// Acceptance, and the control: every named deliverable is on disk ⇒ nothing blocks and the run is
/// the plain one-call path that still ends `ok`.
///
/// Without this arm the assertions above would also pass for a check that blocked unconditionally.
#[test]
fn an_all_met_task_never_blocks() {
    let (run, home) = run_once("met", Some("0"), true);

    assert_eq!(
        run.reentries(),
        0,
        "a met deliverable must never spend a turn. calls={} stderr={}\nrequests={:#?}",
        run.calls,
        run.stderr,
        run.requests
    );
    assert_eq!(
        run.calls, 1,
        "an all-met run is the one-call path: the check adds nothing. stderr={}",
        run.stderr
    );
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(
        run.code,
        Some(0),
        "the all-met run still ends on the model's own answer: stderr={}",
        run.stderr
    );
}
