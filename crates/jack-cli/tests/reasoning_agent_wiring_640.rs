//! #640 items 1 and 3: the reasoning switch is armed by the SHIPPED CLI, not only by tests.
//!
//! The unit tests in `jack-core` arm a `ReasoningWindow` directly and call `consult`. That proves
//! the mechanism works and says nothing about whether a running `jack --print` ever builds one —
//! which is exactly the gap the architect's note found: `Agent::with_reasoning` was called only
//! from tests, `ReasoningSettings::from_env` had no production caller, and so `JACK_REASONING_AGENT=1`
//! armed nothing. Every arm of the recovery A/B would have collapsed to "agent off" while looking
//! like a real experiment.
//!
//! These tests drive the real binary over a mock gateway. The measurement is a **request that only
//! a consultation makes**: the recovery domain's decision prompt. Nothing else in a `-p` run sends
//! that text, so one such request proves the switch reached a live window and a consult was spent.
//!
//! ## Why every arm needs its negative twin
//!
//! "A decision request was sent" is not evidence that the switch caused it, and "no decision
//! request" is not evidence of anything on its own. Each claim below is therefore paired:
//!
//! * the switch ON with a live seed **does** consult;
//! * the same seed with the switch OFF does **not** — the shipped default, which must stay
//!   byte-identical;
//! * a seed missing its pointer line is **announced** rather than loading as empty (item 3). Before
//!   the fix it loaded as the empty set, so the run spent nothing and read exactly like "the switch
//!   is off" — the silent no-op an experiment cannot distinguish from a null result.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Text only a RECOVERY consultation sends. It is the domain's decision prompt
/// (`jack_core::reasoning::jack_prompts`, `domain_noun` = "recovery decision").
const DECISION_MARKER: &str = "Choose which open option to take next";

/// Text only a directive (per-lesson) call sends — one call per matched lesson inside `consult`.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// The lead's opening turn: a `Read` of a path that does not exist, so the tool call FAILS and the
/// recovery choice is raised. The failure class itself does not matter for the wiring — any failed
/// call reaches the site — but a missing file is deterministic and needs no shell.
const FAILING_READ: &str = "/nonexistent-640/absent.txt";

/// A TOOL round whose call will fail: `Read` on a path that is not there.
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

/// A plain text turn, so the lead can end once the tool round is over.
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

/// A loopback gateway: the opening turn is the failing `Read`, and every later request is answered
/// by what it IS — a directive call gets an instruction naming a recovery kind, a decision call gets
/// a label, anything else gets plain text so the lead terminates.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        let served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let consult = body.contains(DIRECTIVE_MARKER) || body.contains(DECISION_MARKER);
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too and must not take the one-shot first turn. But a RECOVERY
                // CONSULT is also a `/v1/judge` call, and the reply below is chosen by body
                // marker — so a consult keeps the scripted path, and only a generic judge is
                // answered with an empty verdict here (it must still be pushed to `log`).
                if !consult && common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                let reply = if n == 0 {
                    failing_read_turn()
                } else if body.contains(DIRECTIVE_MARKER) {
                    // A well-formed directive: names a label from the closed four.
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_MARKER) {
                    sse_text("A")
                } else {
                    sse_text("640-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-reasoning-640-{}-{label}", std::process::id()));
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

/// The `(project, role)` the CLI computes for `home`.
///
/// Project is the workspace directory's name and role is `actor` when the fleet exported no lane —
/// both are read off the fixture rather than restated, so this cannot silently disagree with
/// `turn::reasoning_scope`.
fn seed_scope(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed the experiment installs by hand: one generation, then its pointer.
///
/// `with_pointer: false` writes ONLY the generation — the malformed seed item 3 is about.
fn write_seed(home: &Path, with_pointer: bool) {
    let (project, role) = seed_scope(home);
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).expect("lessons dir");
    let generation = serde_json::json!({
        "record": "generation",
        "gen": 1,
        "lessons": [{
            "id": "l1",
            "when": "a call failed on the first ask with budget high",
            "lesson": "PREFER retry: retry once before changing approach",
            "prefer": "retry",
            "avoid": null,
            "stored_rank": 0,
        }],
        "from_failure": null,
        "trial": { "successes": 0, "tasks": 0, "matched_tasks": 0 },
    });
    let pointer = serde_json::json!({
        "record": "pointer",
        "scope": { "project": project, "role": role, "domain": "recovery" },
        "live": 1,
        "best": 1,
    });
    let mut body = format!("{}\n", serde_json::to_string(&generation).unwrap());
    if with_pointer {
        body.push_str(&format!("{}\n", serde_json::to_string(&pointer).unwrap()));
    }
    // The file name is the store's own injective `{project}~{role}~{domain}` scheme, which for
    // these fixtures contains no byte the encoder escapes.
    std::fs::write(
        dir.join(format!("{project}~{role}~recovery.lessons.jsonl")),
        body,
    )
    .expect("write seed");
}

/// Drive one `--print` run and return `(request bodies, stderr)`.
fn drive(label: &str, gate: Option<&str>, seed: bool, with_pointer: bool) -> (Vec<String>, String) {
    let home = scratch_home(label);
    if seed {
        write_seed(&home, with_pointer);
    }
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
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        // These stubs have no judge, and the verify gate is default-on and fails closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // The role is part of the seed's scope; a developer's exported lane must not move it.
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home);
    match gate {
        Some(value) => {
            command.env("JACK_REASONING_AGENT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_AGENT");
        }
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "{label}: the run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows, stderr)
}

/// How many recovery decision calls the run spent. This is the measurement, not a proxy: only the
/// recovery domain's decision prompt is matched, and only `consult` sends it.
fn decision_requests(rows: &[String]) -> usize {
    rows.iter()
        .filter(|row| row.contains(DECISION_MARKER))
        .count()
}

/// ITEM 1, the positive arm: with `JACK_REASONING_AGENT` on and a live seed, a failed tool call in
/// the SHIPPED `--print` path reaches a consultation.
///
/// Before the wiring this was zero no matter what the switch said, which is the defect.
#[test]
fn the_switch_on_consults_the_recovery_domain_after_a_failed_call() {
    let (rows, stderr) = drive("on", Some("1"), true, true);
    assert_eq!(
        decision_requests(&rows),
        1,
        "the gate is on and a seed is live, so exactly one recovery decision must be spent. \
         stderr: {stderr}"
    );
    // The consult is only reached after the tool call actually failed, so the run must show the
    // failing Read and the directive call that precedes the decision.
    assert!(
        rows.iter().any(|row| row.contains(DIRECTIVE_MARKER)),
        "a consult spends one directive call per matched lesson before the decision"
    );
    assert!(
        !stderr.contains("no pointer"),
        "a completed seed must not be reported as missing its pointer. stderr: {stderr}"
    );
}

/// ITEM 1, the negative arm: the same seed with the switch OFF spends no consult at all.
///
/// Unset is the shipped default, and this is what keeps every ordinary run byte-identical.
#[test]
fn the_switch_off_spends_no_consult_even_with_a_live_seed() {
    let (rows, stderr) = drive("off", None, true, true);
    assert_eq!(
        decision_requests(&rows),
        0,
        "with the switch off no recovery choice is raised, so no consult request exists. \
         stderr: {stderr}"
    );
    // A falsy value is also off, so an exported `JACK_REASONING_AGENT=0` cannot arm it either.
    let (rows_zero, _) = drive("zero", Some("0"), true, true);
    assert_eq!(
        decision_requests(&rows_zero),
        0,
        "an explicit falsy switch is off"
    );
}

/// ITEM 3: a seed holding a generation and NO pointer is announced at launch instead of loading as
/// empty.
///
/// This is the failure the note calls the easiest way to lose a day: with the pointer line missing,
/// the run spends zero calls and looks exactly like "no lessons". The assertion is on the message,
/// because the whole defect is that silence was indistinguishable from a null result.
#[test]
fn a_seed_without_a_pointer_is_announced_and_loads_nothing() {
    let (rows, stderr) = drive("nopointer", Some("1"), true, false);
    assert!(
        stderr.contains("no pointer"),
        "a seed missing its pointer line must be reported loudly, not read as an empty set. \
         stderr: {stderr}"
    );
    assert_eq!(
        decision_requests(&rows),
        0,
        "with no pointer nothing is live, so no consult is spent — which is why the message matters"
    );
}

/// The contrast that keeps item 3 honest: an EMPTY scope is the ordinary cold start and must be
/// silent. A launch that shouted on every first run would be worse than the silence it replaced.
#[test]
fn an_empty_scope_is_silent() {
    let (_rows, stderr) = drive("cold", Some("1"), false, false);
    assert!(
        !stderr.contains("no pointer"),
        "a scope that has never learned anything is not a fault. stderr: {stderr}"
    );
}
