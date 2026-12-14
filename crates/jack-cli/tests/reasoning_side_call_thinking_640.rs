//! #640: the reasoning agent's side calls state their OWN thinking mode ON THE WIRE.
//!
//! The directive and decision calls run thinking **off** (spec `dynmem/reasoning-agent.md`
//! §9.1/§9.2) because each is capped at 32/4 output tokens: a thinking reply spends the whole cap
//! on reasoning content and returns EMPTY content, which `parse_directive` then reads as
//! `NotRelevant`. The session's own turn carries whatever `JACK_THINKING` says. The two must
//! therefore appear as DIFFERENT values in the SAME run.
//!
//! ## Why this is graded on the shipped binary and not in-process
//!
//! `jack_core::reasoning`'s own tests drive a stub provider and assert the `CallOptions` the call
//! half builds. That proves the decision is correct and says nothing about whether it survives the
//! trip to the transport — and once it did not: `subagents::SharedProvider` is the wrapper every
//! `-p` and TUI turn goes through, and a wrapper that does not forward `stream_with` makes the
//! trait's default call `stream`, dropping the options. The request then carried NO thinking field
//! and the endpoint's default (reasoning ON) ran, so the sub-call spent its 32 tokens on hidden
//! reasoning and answered nothing.
//!
//! That failure is silent and reads as a product verdict — "the reasoning agent is inert here" —
//! rather than as a wiring bug. So the assertion here is on the request BODIES the process
//! actually sent, never on a log line and never on the options struct.
//!
//! ## The claim, in both states
//!
//! Each arm is paired, because either half alone proves nothing:
//!
//! * arm `on`: `JACK_THINKING=enabled` — the MAIN turn states `enabled` on the wire while the
//!   directive and decision calls in that SAME run state `disabled`;
//! * arm `off`: `JACK_THINKING=disabled` — the main turn states `disabled` too, so the side call's
//!   value is not merely "whatever the environment happened to say";
//! * arm `unset`: no `JACK_THINKING` at all — the main turn emits NO thinking field (the
//!   pre-existing wire, byte for byte) and the side calls still state `disabled`.
//!
//! If the side call inherited the session's mode, arm `on` would read `enabled` on all three
//! bodies. If the options were dropped in the wrapper, the side calls would read `None` (no field)
//! in every arm while the main turn still followed `JACK_THINKING`.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Text only a per-lesson DIRECTIVE call sends (`jack_core::reasoning::jack_prompts`).
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// Text only the recovery DECISION call sends. Distinct from the directive prompt, so a run that
/// spent both calls can be told apart from one that spent only the first.
const DECISION_MARKER: &str = "Choose which open option to take next";

/// The lead's opening turn reads a path that is not there, so the tool call FAILS and the recovery
/// choice is raised. A missing file is deterministic and needs no shell.
const FAILING_READ: &str = "/nonexistent-640-thinking/absent.txt";

/// One SSE turn that issues the failing `Read`.
fn failing_read_turn() -> String {
    let input = format!(
        "{{\"file_path\":{}}}",
        serde_json::to_string(FAILING_READ).expect("path is JSON-encodable")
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

/// Read one whole HTTP request (head + `Content-Length` bytes of body).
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

/// A loopback gateway. The first request gets the failing `Read`; every later one is answered by
/// what it IS — a directive call gets a well-formed instruction naming a recovery kind, a decision
/// call gets a label, anything else gets plain text so the lead terminates.
///
/// Answering the directive correctly matters: an unusable directive reply is a spent call, so a
/// stub that answered everything with text would leave the decision call unreached and the side
/// call's thinking mode unobserved.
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
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_MARKER) {
                    sse_text("A")
                } else {
                    sse_text("640-THINKING-ACK")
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
        "jack-reasoning-side-thinking-640-{}-{label}",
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

/// The `(project, role)` the CLI computes for `home`.
///
/// Project is the workspace directory's name; role is `actor` when the fleet exported no lane.
/// Both are read off the fixture rather than restated so this cannot silently disagree with
/// `turn::reasoning_scope`.
fn seed_scope(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed an experiment installs by hand: one generation, then its pointer.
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
    // The file name is the store's own injective `{project}~{role}~{domain}` scheme.
    std::fs::write(
        dir.join(format!("{project}~{role}~recovery.lessons.jsonl")),
        body,
    )
    .expect("write seed");
}

/// Drive one `--print` run and return `(request bodies, stderr)`.
///
/// The reasoning agent is armed in EVERY arm: the variable is what makes the two side calls exist
/// at all, and this file is about what those calls put on the wire — not about the switch, which
/// `reasoning_agent_wiring_640` already grades. `think` is the only difference between the arms,
/// along with `JACK_THINK_POLICY` removed so Lever B's per-round policy cannot add a second
/// override to the same run.
fn drive(label: &str, think: Option<&str>) -> (Vec<String>, String) {
    let home = scratch_home(label);
    write_seed(&home);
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
        // The arm this file is about: one live consult per failed call.
        .env("JACK_REASONING_AGENT", "1")
        // The role is part of the seed's scope; a developer's exported lane must not move it.
        .env_remove("JACK_SAGE_ROLE")
        // Stage 4's arm renames the role slot, which would move the seed out of scope.
        .env_remove("JACK_REASONING_ARM")
        // #680 Lever B states its own mode per ROUND on the main turn. Present, it would decide the
        // main turn's thinking and make the contrast in this file measure the wrong lever.
        .env_remove("JACK_THINK_POLICY")
        .current_dir(&home);
    match think {
        Some(value) => {
            command.env("JACK_THINKING", value);
        }
        None => {
            command.env_remove("JACK_THINKING");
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

/// The `thinking.type` value a request body carries, or `None` when it states no field.
///
/// The default adapter is the Messages wire, where a mode is spelled `{"thinking":{"type":…}}`.
/// An absent field is NOT the same as `disabled`: absent is the endpoint's own default, which is
/// reasoning ON — the silent fail-open this file exists to catch — so the two must stay
/// distinguishable and the type is returned rather than coerced to a bool.
fn thinking_of(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).expect("a request body is JSON");
    value
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// The bodies a marker matched, in arrival order.
fn carrying<'a>(rows: &'a [String], marker: &str) -> Vec<&'a String> {
    rows.iter().filter(|row| row.contains(marker)).collect()
}

/// The lead's own turn: the FIRST request, which matches neither side-call marker.
fn main_turn(rows: &[String]) -> &String {
    rows.first().expect("the run made at least one request")
}

/// Assert the two side calls ran and each stated `disabled`, given the arm's label.
///
/// Written once and called from every arm because the claim is identical in all three; what differs
/// is only what the main turn says, and that stays at the call site where the arm is visible.
fn assert_side_calls_state_disabled(rows: &[String], label: &str, stderr: &str) {
    let directives = carrying(rows, DIRECTIVE_MARKER);
    let decisions = carrying(rows, DECISION_MARKER);
    assert!(
        !directives.is_empty(),
        "{label}: the seed's one lesson must be asked, or there is no directive call to read. \
         stderr: {stderr}"
    );
    assert!(
        !decisions.is_empty(),
        "{label}: the recovery decision must be asked. stderr: {stderr}"
    );
    for body in directives {
        assert_eq!(
            thinking_of(body).as_deref(),
            Some("disabled"),
            "{label}: a directive call must state thinking off — its 32-token cap is spent on \
             hidden reasoning otherwise and the reply is empty. body: {body}"
        );
    }
    for body in decisions {
        assert_eq!(
            thinking_of(body).as_deref(),
            Some("disabled"),
            "{label}: a decision call must state thinking off — a 4-token cap leaves nothing once \
             reasoning takes it. body: {body}"
        );
    }
}

/// THE CLAIM: in ONE run with `JACK_THINKING=enabled`, the main turn says `enabled` and both side
/// calls say `disabled`.
///
/// This is the whole contrast in a single process, which is what makes it evidence rather than two
/// separate observations: same binary, same run, same gateway, two different values. An inherited
/// mode would read `enabled` throughout; a dropped `CallOptions` would read `None` on the side
/// calls while the main turn still read `enabled`.
#[test]
fn the_main_turn_states_the_session_mode_while_both_side_calls_state_disabled() {
    let (rows, stderr) = drive("on", Some("enabled"));
    assert_eq!(
        thinking_of(main_turn(&rows)).as_deref(),
        Some("enabled"),
        "the main turn must carry the session's JACK_THINKING, or the contrast is between two \
         wrong values. stderr: {stderr}"
    );
    assert_side_calls_state_disabled(&rows, "on", &stderr);
}

/// The mirror arm: with `JACK_THINKING=disabled` the main turn also says `disabled`, and the side
/// calls still do.
///
/// Without this arm, the `on` case above could pass on a build where every call hard-codes
/// `disabled` and the session variable is ignored — the side call would be right for the wrong
/// reason and the main turn's `enabled` would be the only thing standing between the test and a
/// false pass. Paired with its twin the session mode is shown to MOVE the main turn.
#[test]
fn the_side_calls_state_disabled_even_when_the_session_does_too() {
    let (rows, stderr) = drive("off", Some("disabled"));
    assert_eq!(
        thinking_of(main_turn(&rows)).as_deref(),
        Some("disabled"),
        "the main turn must follow the session mode. stderr: {stderr}"
    );
    assert_side_calls_state_disabled(&rows, "off", &stderr);
}

/// The shipped default: no `JACK_THINKING` at all.
///
/// The main turn emits NO field (the endpoint's default, byte for byte the pre-existing wire) and
/// the side calls still state `disabled`. This is the arm that catches the silent fail-open
/// directly: with no env to inherit, a side call that never received its options sends nothing, the
/// endpoint reasons by default, and the log is indistinguishable from a working consult.
#[test]
fn with_no_session_mode_the_side_calls_still_state_disabled() {
    let (rows, stderr) = drive("unset", None);
    assert_eq!(
        thinking_of(main_turn(&rows)),
        None,
        "an unconfigured session must send no thinking field. stderr: {stderr}"
    );
    assert_side_calls_state_disabled(&rows, "unset", &stderr);
}
