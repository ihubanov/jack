//! #640 / #721: the reasoning agent's directive counts ride the terminal `result` frame.
//!
//! The counts existed only on the `jack: reasoning: turn-summary` debug line. A scored bench trial
//! never collects that line, so an A/B run could see its scores and not whether the agent had done
//! anything at all — the same "inert treatment" trap that made two earlier blocks unreadable. This
//! test pins the fix at the process boundary: the counts are on the frame, where the scorer looks.
//!
//! ## The three states, and why they are three
//!
//! * **Armed** — the block is PRESENT, zeros included. An armed agent that asked for nothing must
//!   read as five zeros; that is a measurement.
//! * **Off** — the key is ABSENT. No directive call is ever made with the switch off, so five zeros
//!   would claim a measurement nobody took, and "the agent was off" would become indistinguishable
//!   from "the agent was on and silent".
//! * **Armed and unreached** (a refused or killed turn) — still PRESENT, still zeros. Covered by the
//!   emitter, whose comment says so; asserted here only through the armed arm's zero tolerance.
//!
//! The OFF arm is therefore a test of ABSENCE, not of zero. That is the asymmetry with the #711
//! companion counters (always attached) and it is deliberate — see `jack_tui::stream_json::
//! DirectiveCounts`.
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the `--print` driver, the turn loop, the failed `Read`, the lesson
//! load, the directive call, and the terminal emitter. Stub: the model gateway (a scripted SSE
//! server on loopback). No egress.
//!
//! `live-transport` is required for a real provider; the whole file compiles out of the default
//! build.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Text only a per-lesson directive call sends (one call per matched lesson inside `consult`).
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// Text only a RECOVERY consultation sends, so the directive path is reached at all.
const DECISION_MARKER: &str = "Choose which open option to take next";

/// A `Read` of a path that is not there, so the tool call FAILS and the recovery choice is raised.
const FAILING_READ: &str = "/nonexistent-640-counts/absent.txt";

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

/// A loopback gateway: the opening turn is the failing `Read`, then every request is answered by
/// what it IS — a directive call gets a usable instruction, a decision call gets a label, anything
/// else gets plain text so the lead terminates.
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
                    // A well-formed directive: names a label from the closed four, so it parses as
                    // `applied` rather than falling into `malformed` or `not_relevant`.
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_MARKER) {
                    sse_text("A")
                } else {
                    sse_text("640-COUNTS-ACK")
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
    let home = std::env::temp_dir().join(format!(
        "jack-counts-frame-640-{}-{label}",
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

/// The `(project, role)` the CLI computes for `home`, read off the fixture rather than restated so
/// this cannot disagree with `turn::reasoning_scope`.
fn seed_scope(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed: one generation, then its pointer. Both are required — a generation with
/// no pointer loads as nothing, and the armed arm would then spend no directive call at all.
fn write_seed(home: &Path) {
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
    let body = format!(
        "{}\n{}\n",
        serde_json::to_string(&generation).unwrap(),
        serde_json::to_string(&pointer).unwrap()
    );
    std::fs::write(
        dir.join(format!("{project}~{role}~recovery.lessons.jsonl")),
        body,
    )
    .expect("write seed");
}

/// The terminal `result` frame of a `stream-json` run.
fn result_frame(stdout: &str, label: &str) -> serde_json::Value {
    stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        .unwrap_or_else(|| {
            panic!("arm {label} emitted no terminal `result` frame\nstdout:\n{stdout}")
        })
}

/// Drive one `--print` run and return `(request bodies, terminal frame)`.
fn drive(label: &str, switch: Option<&str>) -> (Vec<String>, serde_json::Value) {
    let home = scratch_home(label);
    write_seed(&home);
    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "640: recover from a failed read",
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640-counts",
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
        .env_remove("JACK_SAGE_URL")
        .env_remove("JACK_EMBED_URL")
        .current_dir(&home);
    match switch {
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    (rows, result_frame(&stdout, label))
}

/// ARMED: the frame carries all five counts, and they are real numbers rather than zeros-on-trust.
///
/// The seed matches one lesson, so exactly one directive call is spent and it gets a well-formed
/// reply — which is why `applied` must be at least one. A frame that carried only zeros would let
/// this test pass while the agent did nothing, so the assertion is on a non-zero `applied`.
#[test]
fn armed_run_carries_the_directive_counts_on_the_result_frame() {
    let (rows, frame) = drive("armed", Some("1"));
    let block = frame.get("reasoning_directives").unwrap_or_else(|| {
        panic!(
            "an ARMED run must attach `reasoning_directives` to the terminal frame, zeros \
             included — otherwise a scored trial cannot tell the agent was on.\nframe: {frame}"
        )
    });
    for key in ["asked", "applied", "not_relevant", "malformed", "mapped"] {
        assert!(
            block.get(key).and_then(|v| v.as_u64()).is_some(),
            "the block must carry `{key}` as an unsigned count\nblock: {block}"
        );
    }
    assert!(
        rows.iter().any(|r| r.contains(DIRECTIVE_MARKER)),
        "the seeded lesson must actually be consulted, or the counts below mean nothing"
    );
    let applied = block["applied"].as_u64().unwrap();
    assert!(
        applied >= 1,
        "a consulted lesson with a well-formed reply must count as applied; got {block}"
    );
    assert!(
        block["asked"].as_u64().unwrap() >= applied,
        "`asked` counts at dispatch, so it can never be below `applied`\nblock: {block}"
    );
    assert!(
        block["mapped"].as_u64().unwrap() <= applied,
        "`mapped` is a SUBSET of `applied`, never a fifth bucket\nblock: {block}"
    );
}

/// OFF: the key is ABSENT, which is a different claim from five zeros.
///
/// This is the arm that keeps the A/B readable. If the field were attached with zeros while the
/// agent was off, an OFF trial and an armed-but-silent trial would be identical on the frame — and
/// the activation gate could not tell "the switch never reached the process" from "it reached it
/// and did nothing", which is the failure this whole change exists to prevent.
#[test]
fn unarmed_run_omits_the_directive_counts_entirely() {
    let (rows, frame) = drive("unarmed", None);
    assert!(
        frame.get("reasoning_directives").is_none(),
        "with the agent OFF no directive call is ever made, so the field must be ABSENT — five \
         zeros would claim a measurement nobody took.\nframe: {frame}"
    );
    assert!(
        !rows.iter().any(|r| r.contains(DIRECTIVE_MARKER)),
        "the off arm must spend no directive call at all"
    );
    // The run still reached its terminal emitter, so the absence above is the field's policy and
    // not a run that died before emitting.
    assert_eq!(
        frame.get("type").and_then(|t| t.as_str()),
        Some("result"),
        "the OFF arm still emits a terminal result frame"
    );
    // A falsy value is off too, and must not arm the field.
    let (_rows, zero) = drive("unarmed-zero", Some("0"));
    assert!(
        zero.get("reasoning_directives").is_none(),
        "an explicit falsy `JACK_REASONING_AGENT=0` is off, so the field stays absent\nframe: {zero}"
    );
}
