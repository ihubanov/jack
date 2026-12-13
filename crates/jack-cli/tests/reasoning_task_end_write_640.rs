//! #640 stage 5: a failed task WRITES a lesson generation, and the next run READS it.
//!
//! Stage 4 gave the harness a durable store; stage 5 is the half that puts something in it. The
//! unit tests in `jack-core` prove [`jack_core::reasoning::record_task_end`] walks the ladder and
//! commits a generation, and say nothing about whether a running `jack --print` ever calls it —
//! which is the gap that made stages 3 and 4 inert while looking finished.
//!
//! These tests drive the real binary over a mock gateway, twice, in ONE config home:
//!
//! 1. a run that ends unproved (it exhausts `--max-turns`) with the switch on — the F3 wall;
//! 2. the store on disk afterwards carries a generation and a live pointer;
//! 3. a second run in the SAME home spends a recovery consult, which is only reachable when a live
//!    set exists. That request is the proof the write is readable by the next trial.
//!
//! ## Why every arm needs its negative twin
//!
//! "A file exists" is not evidence the write path ran, and "no file" proves nothing on its own. Each
//! claim is paired: the same failing run with the switch OFF must leave no store at all, which is
//! the shipped default and the byte-identity guarantee. A third arm pins the §5.1 exclusion: a run
//! whose ending is an abort/wire fault teaches nothing, and that is a different word in the trace
//! from "the trigger did not fire".
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Text only the RECOVERY REWRITE call sends (`DomainPrompts::rewrite`). Distinguishes the one call
/// that writes a set from the directive and decision calls a consult spends.
const REWRITE_MARKER: &str = "rewrite your COMPLETE set of lessons";

/// Text only a RECOVERY consultation sends (the domain's decision prompt).
const DECISION_MARKER: &str = "Choose which open option to take next";

/// Text only a directive (per-lesson) call sends — one per matched lesson inside `consult`.
///
/// This matters for the read half: a directive answered with a tool frame instead of an
/// instruction yields no usable directive, and `consult` then abstains before the decision call. A
/// mock that answered every consultation call the same way would make the read arm look inert when
/// it is the FIXTURE that was wrong.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// A `Read` of a path that is not there, so every tool round fails and the run cannot finish.
const FAILING_READ: &str = "/nonexistent-640s5/absent.txt";

/// A TOOL round whose call will fail.
fn failing_read_turn() -> String {
    let input = format!(
        "{{\"file_path\":{}}}",
        serde_json::to_string(FAILING_READ).unwrap()
    );
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"read-a\",\"name\":\"Read\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A plain text turn, so a run told to stop early still has an answer to print.
fn sse_text(reply: &str) -> String {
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

fn respond(sock: &mut std::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// A set the domain accepts strictly: one instruction, one declared kind from the closed four.
const REWRITE_REPLY: &str = r#"[{"when":"a call failed on the first ask","lesson":"PREFER retry: retry once before changing approach","prefer":"retry","avoid":null}]"#;

/// A directive reply in one of the three forms the directive prompt allows: `PREFER <label>`.
///
/// It names the LABEL `A`, not the kind `retry`. The directive prompt says "Use only labels from
/// the list", so a directive that named a kind is refused by the parse, no proposal survives the
/// join, and `consult` abstains **before** the decision call — which reads exactly like "the next
/// run found nothing" when the fixture is what was wrong.
const DIRECTIVE_REPLY: &str = "PREFER A: retry once before changing approach";

/// Serve the failing tool round for every ordinary request and a valid set for the rewrite call.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().unwrap().push(body.clone());
                // Each consultation call is answered AS WHAT IT IS. The directive call is
                // answered first and deliberately: it is the per-lesson call `consult` makes
                // before the decision, so a mock that fed it a tool frame would make the read arm
                // abstain at the directive — and the test would report "the next run reads
                // nothing" while the mechanism was never reached.
                let reply = if body.contains(REWRITE_MARKER) {
                    sse_text(REWRITE_REPLY)
                } else if body.contains(DIRECTIVE_MARKER) {
                    sse_text(DIRECTIVE_REPLY)
                } else if body.contains(DECISION_MARKER) {
                    sse_text("A")
                } else {
                    failing_read_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-reasoning-640s5-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// The store path the CLI writes for `home`, using the store's own injective file scheme.
fn store_path(home: &Path) -> PathBuf {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name");
    home.join("lessons")
        .join(format!("{project}~actor~recovery.lessons.jsonl"))
}

/// Drive one `--print` run in an EXISTING home and return `(request bodies, stderr)`.
///
/// The home is a parameter rather than created here because the whole point is two runs sharing one
/// store; a fresh home per run would make the second run a cold start and prove nothing.
fn drive_in(home: &Path, gate: Option<&str>) -> (Vec<String>, String) {
    drive_in_env(home, gate, &[])
}

/// [`drive_in`] with additional environment, so a test can arm a switch of its own (#752) without
/// every existing caller having to name it.
fn drive_in_env(home: &Path, gate: Option<&str>, extra: &[(&str, &str)]) -> (Vec<String>, String) {
    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "640: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640",
            // One tool round, then the cap: the run ends UNPROVED, which is the F3 wall stage 5
            // learns from. A run allowed to finish cleanly would write nothing by design.
            "--max-turns",
            "2",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(home);
    match gate {
        Some(value) => {
            command.env("JACK_REASONING_AGENT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_AGENT");
        }
    }
    // Removed FIRST, then armed by `extra`: a switch this test does not name must never be inherited
    // from the shell running the suite, or a local export would silently change what it measures.
    // Since #76 the switch is promoted, so REMOVING it leaves the off arm armed — the opt-out has
    // to be spelled, and `extra` still overrides it for the on arm.
    command.env("JACK_REASONING_REWRITE_OUTCOME_GROUNDED", "0");
    for (key, value) in extra {
        command.env(key, value);
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // Bound before returning: the lock guard is a temporary, and letting it drop at the end of the
    // block would drop the `MutexGuard` after `bodies` — E0597.
    let rows = bodies.lock().unwrap().clone();
    (rows, stderr)
}

fn has_marker(rows: &[String], marker: &str) -> bool {
    rows.iter().any(|row| row.contains(marker))
}

/// THE HEADLINE: a failed task writes a generation, and the NEXT run in the same home reads it.
///
/// The second run's decision request is the observable: `consult_recovery` returns before matching
/// unless a live set loaded, so one decision call proves the generation written by the first run is
/// live and readable. Without the write path the second run is a cold start and spends nothing.
#[test]
fn a_failed_task_writes_a_generation_the_next_run_reads() {
    let home = scratch_home("write-read");

    // 1. The failing run. Cold scope, gate on: it must spend the rewrite and commit generation 1.
    let (rows1, stderr1) = drive_in(&home, Some("1"));
    assert!(
        has_marker(&rows1, REWRITE_MARKER),
        "the run ended unproved with the switch on, so the rewrite must have been attempted. \
         stderr: {stderr1}"
    );
    assert!(
        !has_marker(&rows1, DECISION_MARKER),
        "a COLD scope has no live set, so the first run consults nothing and only writes"
    );

    // 2. The store now carries a generation AND the pointer that makes it live. A generation with
    //    no pointer is the malformed seed the stage-4 note calls the easiest way to lose a day.
    let path = store_path(&home);
    let body = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!("the failed run wrote no store at {path:?}: {err}\nstderr: {stderr1}")
    });
    assert!(
        body.contains("\"record\":\"generation\"") || body.contains("\"record\": \"generation\""),
        "the write must number a generation. store: {body}"
    );
    assert!(
        body.contains("\"record\":\"pointer\"") || body.contains("\"record\": \"pointer\""),
        "a generation with no pointer is invisible to every later run. store: {body}"
    );

    // 3. The NEXT run in the same home READS it: one decision call is only reachable with a live
    //    set, so this is the proof the two trials are connected through the store.
    let (rows2, stderr2) = drive_in(&home, Some("1"));
    let seen: Vec<String> = rows2
        .iter()
        .map(|row| row.chars().take(110).collect())
        .collect();
    assert!(
        has_marker(&rows2, DECISION_MARKER),
        "the second run has a live set, so it must spend a recovery decision. \
         requests made: {} {seen:?}\nstore: {body}\nstderr: {stderr2}",
        rows2.len()
    );
}

/// THE NEGATIVE TWIN: the same failing run with the switch OFF writes nothing at all.
///
/// This is the shipped default. The assertion is on the absence of the store FILE rather than on its
/// contents, because an ordinary launch must not create the directory, read the pointer or make a
/// rewrite call — that is the byte-identity guarantee, and it is stronger than "wrote no lessons".
#[test]
fn the_switch_off_writes_no_store() {
    let home = scratch_home("gate-off");
    // #76: the switch is on by default, so "off" spells the opt-out rather than omitting it.
    let (rows, stderr) = drive_in(&home, Some("0"));
    assert!(
        !has_marker(&rows, REWRITE_MARKER),
        "with the switch off no rewrite may be spent. stderr: {stderr}"
    );
    assert!(
        !store_path(&home).exists(),
        "an ordinary launch must not create a lesson store at all. stderr: {stderr}"
    );
}

/// #752 candidate 1, ARMED: the rewrite request carries the outcome-grounded block.
///
/// The observable is the REQUEST the process actually sent, not a unit-call return: the switch has
/// to survive `from_env`, the window, `record_task_end` and the renderer to appear here. A unit test
/// that built the input by hand would prove none of that — which is the gap #640 stage 3/4 taught.
///
/// The failing run is the same `--max-turns` wall the other tests here use, so the ending is a real
/// failure and `failure_detail` has a sentence to contribute.
#[test]
fn the_outcome_grounded_switch_reaches_the_writer() {
    let home = scratch_home("og-armed");
    let (rows, stderr) = drive_in_env(
        &home,
        Some("1"),
        &[("JACK_REASONING_REWRITE_OUTCOME_GROUNDED", "1")],
    );
    let rewrite = rows
        .iter()
        .find(|row| row.contains(REWRITE_MARKER))
        .unwrap_or_else(|| {
            panic!(
                "the run ended unproved with the gate on, so a rewrite must have been requested. \
                 requests made: {}\nstderr: {stderr}",
                rows.len()
            )
        });
    assert!(
        rewrite.contains("Outcome-grounded evidence:"),
        "an armed run must show the writer the outcome block. request: {rewrite}"
    );
    assert!(
        rewrite.contains("what the failure said:"),
        "the block must carry the ending's own sentence, which is the error text this arm adds. \
         request: {rewrite}"
    );
    assert!(
        rewrite.contains("names the trigger of that step"),
        "the block must ask for a concrete trigger — that is the behaviour change. request: {rewrite}"
    );
}

/// #752 candidate 1, THE NEGATIVE TWIN: the same run with the switch unset shows none of it.
///
/// This is the shipped default. Asserted on the request body rather than on stderr, because the
/// claim is "the writer was shown what it was shown before" — a stricter statement than "the switch
/// was not logged".
#[test]
fn the_outcome_grounded_switch_off_shows_the_writer_nothing_new() {
    let home = scratch_home("og-off");
    let (rows, stderr) = drive_in_env(&home, Some("1"), &[]);
    let rewrite = rows
        .iter()
        .find(|row| row.contains(REWRITE_MARKER))
        .unwrap_or_else(|| {
            panic!(
                "the gate is still on, so the rewrite must still be requested — the outcome switch \
                 is a separate arm. requests made: {}\nstderr: {stderr}",
                rows.len()
            )
        });
    assert!(
        !rewrite.contains("Outcome-grounded evidence:"),
        "the default-off arm must render none of the block. request: {rewrite}"
    );
    assert!(!rewrite.contains("names the trigger of that step"));
}
