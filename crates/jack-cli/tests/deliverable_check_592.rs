//! #592 acceptance, driven through the SHIPPED binary (`CARGO_BIN_EXE_jack`) over a scripted
//! provider: `JACK_DELIVERABLE_CHECK` extracts the task's EXPLICIT deliverables from the prompt and
//! checks them against the workspace before the final answer.
//!
//! Four arms, each asserting the property the issue names:
//!
//! * **missing** — the prompt names an output path the run never wrote, so the run re-enters ONCE
//!   with the unmet item.
//! * **missing, verify gate at its DEFAULT** — the same, with `JACK_VERIFY_GATE` **unset** (the
//!   shipped default, gate ON). This is #592's second cause: the check used to sit at the pure
//!   accept site, which the verify gate preempts whenever it is on, so the check never ran in the
//!   configuration the product and the bench actually ship.
//! * **all met** — the same prompt with the file written, so no re-entry happens at all.
//! * **off** — the same missing file with the switch unset, so **nothing** happens: no extraction,
//!   no check, no re-entry, and the run ends on the model's own answer.
//!
//! The path is ABSOLUTE, the same shape the benchmark prompt uses (`/app/out.txt`), so this
//! exercises the branch the real harness takes rather than only the relative one. It points into
//! the per-run scratch dir, so two arms differ only by whether the file exists.
//!
//! The discriminator is the REQUEST BODIES, not just the call count. "The run made two calls" is
//! also what an unrelated continuation looks like (a narration nudge, a stop-gate refusal); "the
//! second request carried the deliverable re-entry text" can only be this mechanism. Counting
//! occurrences of that text is also how "exactly one re-entry" is tested as a budget, not a loop.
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
/// reach the accept site as a completion claim, which is exactly the shape #592 is about (a model
/// that says it is done).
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

/// Any text the re-entry message carries (see `deliverable_check::reentry_message`). The phrase is
/// load-bearing: it distinguishes "this mechanism re-entered" from "something else continued the
/// run".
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

/// A scratch config home + cwd, unique per call, TRUSTED exactly as a user records it (#188).
fn scratch(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jack-592-{label}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    dir
}

/// What one `-p` run produced: exit code, stderr, and what the model was sent.
///
/// stdout is deliberately NOT kept: the run's own answer is not what this change is about — the
/// re-entry is decided by the request bodies and reported on stderr, so a field nothing asserts on
/// would be dead weight (and `-D warnings` refuses it).
struct Run {
    code: Option<i32>,
    stderr: String,
    calls: usize,
    requests: Vec<String>,
}

impl Run {
    /// How many requests carried the deliverable re-entry. The budget proof: "exactly one re-entry"
    /// is this number being 1, not 2 or 3.
    fn reentries(&self) -> usize {
        self.requests
            .iter()
            .filter(|request| request.contains(REENTRY_MARKER))
            .count()
    }
}

/// Run one `-p` turn over the scripted gateway.
///
/// `switch` is the `JACK_DELIVERABLE_CHECK` value: `Some("1")` arms the check, `None` leaves the
/// variable UNSET — which is the default-off arm, and must be set by *absence* rather than by `"0"`
/// so it is the shipped configuration being tested. `None` also REMOVES any inherited value, so a
/// developer who exported it cannot accidentally turn the OFF arm on.
///
/// `verify_gate` is the same shape for `JACK_VERIFY_GATE`: `None` leaves it UNSET, which is the
/// **shipped default (the gate is ON)**. `#592`'s second cause lived exactly here — with the gate
/// at its default the old accept-site placement was unreachable, so the check never ran in the
/// configuration the product and the bench actually ship.
fn run_once(
    label: &str,
    switch: Option<&str>,
    verify_gate: Option<&str>,
    precreate_report: bool,
) -> (Run, PathBuf) {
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
    match switch {
        Some(value) => {
            command.env("JACK_DELIVERABLE_CHECK", value);
        }
        None => {
            command.env_remove("JACK_DELIVERABLE_CHECK");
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

/// Acceptance: a named output file that was never written ⇒ the re-entry names it, bounded by the
/// run's ONE refusal budget.
///
/// **#509 (2)**: the budget is `verify.max_refusals` (default 3), not the old one-shot latch. The
/// latch let the run end on `ok` over a missing file after a single hand-back; the bound is a
/// budget, not a loop: `reentries() == BOUND` is the whole assertion, and a single extra re-entry
/// would mean the bound was not read.
#[test]
fn a_missing_named_file_triggers_exactly_one_reentry() {
    let bound = jack_core::verify::DEFAULT_MAX_REFUSALS as usize;
    let (run, home) = run_once("missing", Some("1"), Some("0"), false);

    assert_eq!(
        run.reentries(),
        bound,
        "a missing deliverable must re-enter exactly up to the run's refusal budget — a budget, \
         not a loop. calls={} stderr={}\nrequests={:#?}",
        run.calls,
        run.stderr,
        run.requests
    );
    assert_eq!(
        run.calls,
        bound + 1,
        "one ask plus one re-entry per unit of budget, and then it stops: the budget must bound a \
         run that never writes the file. stderr={}",
        run.stderr
    );
    assert!(
        run.requests
            .iter()
            .any(|request| request.contains("out.txt")),
        "the re-entry must name the concrete path that is missing, not just say something was \
         missing: {:#?}",
        run.requests
    );
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        run.code.is_some(),
        "the run still ends on the model's own answer rather than hanging: stderr={}",
        run.stderr
    );
}

/// Acceptance, and **the arm that makes this test worth its keep**: the same missing deliverable
/// with `JACK_VERIFY_GATE` at its DEFAULT (unset ⇒ ON, which is what a normal install and the bench
/// run). This is #592's second cause.
///
/// Before the fix the check sat at the pure accept site, past `stop_verify`. With the gate at its
/// default that site is never reached — the gate refuses, defers or continues first — so the check
/// never fired at all, and it appeared to work only with the gate switched off. The marker was
/// therefore absent in exactly the configuration the product ships.
///
/// The gate is ON here and the judge stub answers nothing, so the gate must not be able to hide the
/// re-entry: the check is ordered ahead of it. **#509 (2)**: the re-entry is bounded by the run's
/// refusal budget (`verify.max_refusals`, default 3), so the assertion is "it re-entered, at least a
/// full budget's worth": zero would mean the gate preempted the accept site again.
///
/// The EXACT count is deliberately not asserted in this arm. With the gate ON the gate's own refusal
/// spends the same budget, and #821's regrant (`REFUSAL_REGRANTS_UNDECLARED`, agent.rs:2606) hands
/// it back — the witness run logged `grant 1 of 3`, `2 of 3`, `3 of 3`, giving 12 re-entries and
/// `calls=16`. The exact bound is pinned by the gate-OFF arm above (`reentries() == BOUND`,
/// `calls == BOUND + 1`), where no gate refusal competes for the budget.
#[test]
fn a_missing_named_file_reenters_with_the_verify_gate_at_its_default() {
    let bound = jack_core::verify::DEFAULT_MAX_REFUSALS as usize;
    let (run, home) = run_once("missing-default-gate", Some("1"), None, false);

    assert!(
        run.reentries() >= bound,
        "with JACK_VERIFY_GATE UNSET (the shipped default, gate ON) the deliverable check must \
         still re-enter, at least a full refusal budget's worth — zero means the verify gate \
         preempted the accept site again. reentries={} bound={} calls={} stderr={}\nrequests={:#?}",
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
        "the re-entry must name the concrete path: {:#?}",
        run.requests
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// Acceptance: every named deliverable is on disk ⇒ no re-entry at all.
#[test]
fn an_all_met_task_triggers_no_reentry() {
    let (run, home) = run_once("met", Some("1"), Some("0"), true);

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
}

/// Acceptance: the switch UNSET (the shipped default) ⇒ nothing happens, even with the file absent.
#[test]
fn the_switch_off_does_nothing() {
    // #76: the switch is on by default, so "off" spells the opt-out rather than omitting it.
    let (run, home) = run_once("off", Some("0"), Some("0"), false);

    assert_eq!(
        run.reentries(),
        0,
        "with JACK_DELIVERABLE_CHECK=0 there is no extraction and no check. calls={} \
         stderr={}\nrequests={:#?}",
        run.calls,
        run.stderr,
        run.requests
    );
    assert_eq!(
        run.calls, 1,
        "the default path is byte-identical to the pre-#592 run. stderr={}",
        run.stderr
    );
    let _ = std::fs::remove_dir_all(&home);
}
