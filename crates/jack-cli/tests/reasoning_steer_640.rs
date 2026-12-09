//! #640: `JACK_REASONING_STEER` chooses the REGISTER of the recovery steer, end to end.
//!
//! ## Why this test drives the binary and not the settings struct
//!
//! A unit test can prove that `ReasoningSettings::from_get` reads the variable. That says nothing
//! about whether a running `jack --print` ever resolves those settings from the environment, hands
//! them to a live `ReasoningWindow`, and lets the chosen register reach the wire. #640 has already
//! shipped that exact shape of defect once: `Agent::with_reasoning` had no production caller, so
//! `JACK_REASONING_AGENT=1` armed nothing and every arm of the recovery A/B collapsed to "agent off"
//! while looking like a real experiment (see `reasoning_agent_wiring_640.rs`).
//!
//! So the measurement here is the **request body the model is actually sent**. The steer rides the
//! tool round as a meta text block, which means it appears in the *next* request's messages, not in
//! a log line and not in the settings struct. Both arms run the same scripted session over the same
//! mock gateway and differ in one environment variable; the sentence in the captured body is
//! therefore attributable to the switch and to nothing else.
//!
//! ## What each arm must show
//!
//! * `JACK_REASONING_STEER=order` (and the unset default) — the shipped hard sentence, including
//!   "This is a hard instruction for the next call, not a suggestion."
//! * `JACK_REASONING_STEER=advise` — the same picked kind and the same reason, offered as a
//!   recommendation, and **not** carrying the hard-order phrase.
//!
//! Both keep the `[recovery]` prefix, and both arms must actually reach a steer: an arm that
//! produced no line at all would satisfy "does not contain the hard phrase" vacuously, so the
//! `order` arm checks the positive sentence first and the pair is only compared once both are real.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Text only a RECOVERY consultation sends: the domain's decision prompt
/// (`jack_core::reasoning::jack_prompts`, `domain_noun` = "recovery decision").
const DECISION_MARKER: &str = "Choose which open option to take next";

/// Text only a directive (per-lesson) call sends — one call per matched lesson inside `consult`.
const DIRECTIVE_MARKER: &str = "Write the single instruction this memory gives";

/// The marker both registers must carry, so a downstream grep keeps matching either.
const STEER_PREFIX: &str = "[recovery] The last call failed.";

/// The shipped hard-order phrasing. Duplicated deliberately: a test that imported the constant
/// would still pass if the constant itself were softened, which is the exact regression the
/// `order` arm exists to catch.
const HARD_ORDER_PHRASE: &str = "This is a hard instruction for the next call, not a suggestion.";

/// The `order` arm's whole sentence, for the `retry` kind this fixture's decision call answers.
const ORDER_SENTENCE: &str = "[recovery] The last call failed. Take the retry path: run the same \
     call again once. This is a hard instruction for the next call, not a suggestion.";

/// A path that is not there, so the `Read` FAILS and the recovery site is reached.
const FAILING_READ: &str = "/nonexistent-640-steer/absent.txt";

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

/// A loopback gateway answering by what each request IS: a directive call gets a well-formed
/// instruction naming a closed-list kind, a decision call gets a label, anything else gets plain
/// text so the lead terminates.
///
/// The decision call answers `A` in both arms. The pick is therefore identical, which is the point:
/// the two arms may differ only in the register the pick is written in, never in the pick.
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
                if !consult && text.contains("/v1/judge") {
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
                    sse_text("640-STEER-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the workspace gate does not refuse the run.
///
/// Removed on drop, including on the panic path: a failing or killed test must not leave a
/// directory behind (#644 — nothing of ours accumulates on the root disk). The name carries a
/// counter as well as the pid because this test builds one per arm, and a recycled pid must not
/// inherit a stale trust record.
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-reasoning-steer-640-{}-{label}-{seq}",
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
    ScratchHome { path: home }
}

/// The `(project, role)` the CLI computes for `home` — read off the fixture rather than restated,
/// so this cannot silently disagree with `turn::reasoning_scope`.
fn seed_scope(home: &std::path::Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed the experiment installs by hand: one generation, then its pointer.
fn write_seed(home: &std::path::Path) {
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

/// Drive one `--print` run whose only variable is `JACK_REASONING_STEER`, and return every request
/// body the mock gateway saw.
///
/// `JACK_REASONING_AGENT` is on in both arms: with the window off no consult happens at all, so
/// there would be no steer for the switch to word and the pair would compare two absences.
fn drive(label: &str, steer: Option<&str>) -> Vec<String> {
    let home = scratch_home(label);
    write_seed(&home.path);
    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "640-STEER: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640-steer",
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        // These stubs have no judge, and the verify gate is default-on and fails closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The window must be armed in BOTH arms, or neither can render a steer.
        .env("JACK_REASONING_AGENT", "1")
        // The role is part of the seed's scope; a developer's exported lane must not move it.
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home.path);
    match steer {
        Some(value) => {
            command.env("JACK_REASONING_STEER", value);
        }
        None => {
            command.env_remove("JACK_REASONING_STEER");
        }
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "{label}: the run made no request. status: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    rows
}

/// The steer lines the model was actually sent, harvested from every request body.
///
/// The line rides the tool round as a meta text block, so it shows up on the wire from the NEXT
/// request onward. Reading it out of the bodies is what makes this a measurement of the prompt
/// rather than of a struct.
fn steer_lines(rows: &[String]) -> Vec<String> {
    rows.iter()
        .flat_map(|row| row.split(STEER_PREFIX).skip(1))
        .map(|tail| format!("{STEER_PREFIX}{tail}"))
        .collect()
}

#[test]
fn the_steer_switch_changes_what_the_model_is_sent_and_the_pick_it_names() {
    // The shipped wording, both explicitly and by default: the default is what every ordinary run
    // gets, so it has to be measured and not merely documented.
    let order_rows = drive("order", Some("order"));
    let default_rows = drive("default", None);
    let advise_rows = drive("advise", Some("advise"));

    let order_lines = steer_lines(&order_rows);
    assert!(
        !order_lines.is_empty(),
        "the order arm must actually reach a steer, or the advise arm's negative assertion below \
         would pass vacuously. bodies: {}",
        order_rows.len()
    );
    assert!(
        order_lines.iter().any(|line| line.contains(ORDER_SENTENCE)),
        "the order arm must send the shipped sentence byte for byte.\nlines: {order_lines:#?}"
    );

    let default_lines = steer_lines(&default_rows);
    assert!(
        default_lines
            .iter()
            .any(|line| line.contains(ORDER_SENTENCE)),
        "the UNSET switch must be byte-identical to `order`: that is the shipped default.\n\
         lines: {default_lines:#?}"
    );

    let advise_lines = steer_lines(&advise_rows);
    assert!(
        !advise_lines.is_empty(),
        "the advise arm must also reach a steer — the switch changes the wording, not whether the \
         window consults. bodies: {}",
        advise_rows.len()
    );
    assert!(
        advise_lines
            .iter()
            .all(|line| !line.contains(HARD_ORDER_PHRASE)),
        "in the advise arm the model must never be handed the hard order.\nlines: {advise_lines:#?}"
    );
    assert!(
        advise_lines.iter().any(|line| {
            line.contains("Take the retry path") || line.contains("Consider the retry path")
        }) && advise_lines
            .iter()
            .any(|line| line.contains("run the same call again once")),
        "the advice must name the SAME pick and reason the order does, or the arms differ in \
         substance rather than register.\nlines: {advise_lines:#?}"
    );
    assert!(
        advise_lines
            .iter()
            .any(|line| line.contains("Consider the retry path")),
        "the advise arm must word the pick as a recommendation.\nlines: {advise_lines:#?}"
    );
}
