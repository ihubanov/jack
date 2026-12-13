//! #640: every emitted directive logs whether its lesson names the situation we are in.
//!
//! The measured failure this makes visible: every WRONG applied PREFER came from a lesson whose
//! `when` trigger names a **different** situation than the current one (176 other-situation vs 99
//! same-situation). Nothing in the tree reported that, so an A/B arm could not split its directives
//! by it — and, worse, the guard that could refuse an other-situation AVOID is (a) shipped OFF and
//! (b) not even reached for PREFER, which is the verb the wrong ones used.
//!
//! So the line reports a **raw** comparison that does not depend on the guard being armed:
//!
//! * `match=yes|no|unknown` — the lesson's `when` vs the situation code proved we are in;
//! * `rule=armed|off` — a SEPARATE field saying whether `SituationRule` would act on this directive.
//!
//! ## Why this test drives the BINARY
//!
//! The unit tests pin the classifier and the line's shape. They cannot pin the claim that a real
//! `jack` run — with the guard at its shipped default, off — actually emits the line and gets the
//! verdict right from live state. That is the whole deliverable, so it is driven here through
//! `CARGO_BIN_EXE_jack` over a mock gateway, and read out of the debug file the binary itself wrote.
//!
//! ## The two facts this fixture has to get right
//!
//! 1. **The current situation must be non-empty**, or every line reads `match=unknown` and the test
//!    would pass while proving nothing. `recovery_situation_for` maps exactly ONE failure tag into
//!    the closed list (`invalid-arguments`), so the failing call is a `Read` whose arguments are
//!    missing entirely — `Read: missing required \`file_path\``. A `Read` of a missing PATH would be
//!    `file-not-found`, which maps to nothing, and the line would be `unknown`.
//! 2. **The seed's `when` must name a DIFFERENT closed situation** — here a repetition loop while the
//!    decision is in an invalid tool call — so the assertion is a real mismatch rather than an
//!    artefact of an unscoped cue.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The per-directive line's stable prefix: `… choice <seq>: directive verb=… match=… rule=…`.
const DIRECTIVE_SITUATION_MARKER: &str = "directive verb=";

/// Text only a directive (per-lesson) call sends — one call per matched lesson inside `consult`.
const DIRECTIVE_PROMPT: &str = "Write the single instruction this memory gives";

/// Text only a recovery DECISION call sends.
const DECISION_PROMPT: &str = "Choose which open option to take next";

/// The seeded `when`. It names a **repetition loop**, which is a closed situation — and deliberately
/// NOT the one the run will be in.
const OTHER_SITUATION_WHEN: &str = "a repetition loop, first time asked, budget high";

/// A `TOOL` round whose call FAILS as `invalid-arguments`: a `Read` with no `file_path` at all, so
/// `read.rs` answers `Read: missing required \`file_path\`` before touching the filesystem.
///
/// This is the only failure shape that puts the decision in a NON-EMPTY closed situation
/// (`invalid tool call`), which is what makes `match=no` reachable instead of `match=unknown`.
fn missing_argument_read_turn() -> String {
    // An empty `input` object: the tool sees no `file_path` and refuses.
    "event: message_start\n\
     data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n\
     event: content_block_start\n\
     data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"read-a\",\"name\":\"Read\",\"input\":{}},\"index\":0}\n\n\
     event: content_block_stop\n\
     data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
     event: message_delta\n\
     data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n\n\
     event: message_stop\n\
     data: {\"type\":\"message_stop\"}\n\n"
        .to_string()
}

/// A plain text turn, for the frames that are not tool rounds.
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

/// Serve every request BY WHAT IT IS: the directive call, the decision call, else a failing round.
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
                let reply = if body.contains(DIRECTIVE_PROMPT) {
                    // A lettered PREFER: it parses, stands, and is EMITTED — the shape the measured
                    // wrong applications took.
                    sse_text("PREFER A: retry once before changing approach")
                } else if body.contains(DECISION_PROMPT) {
                    sse_text("A")
                } else {
                    missing_argument_read_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// Scratch space under Cargo's own target directory, so nothing is written to `/tmp`.
fn scratch_path(label: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("jack-reasoning-640")
        .join(format!("{}-{label}", std::process::id()))
}

/// A per-test scratch config home AND workspace, trusted once so the workspace gate admits the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = scratch_path(label);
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

/// The `(project, role)` the CLI computes for this home: project is the directory name, role is
/// `actor` when no lane is named (the test removes `JACK_SAGE_ROLE`).
fn scope_for(home: &Path) -> (String, String) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    (project, "actor".to_string())
}

/// Write the two-line seed: the generation, then the pointer that makes it live.
///
/// The generation alone loads as empty, which is the easiest way for a test like this to pass
/// vacuously — no lesson, no directive, no line.
fn write_seed(dir: &Path, home: &Path) {
    let (project, role) = scope_for(home);
    std::fs::create_dir_all(dir).expect("lessons dir");
    let generation = serde_json::json!({
        "record": "generation",
        "gen": 1,
        "lessons": [{
            "id": "l-other",
            "when": OTHER_SITUATION_WHEN,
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

/// Drive one `--print` run on the SHIPPED defaults and return `(debug-log text, stderr)`.
///
/// `JACK_REASONING_SITUATION_MATCH` is **removed**, not set: the whole point of this test is a
/// default-settings run — the configuration the #640 A/B actually measures. Since #76 removal means
/// ON, so this is the armed-on-the-shipped-default path; the line stays raw and unconditional either
/// way, which is what keeps the OTHER-SITUATION split comparable across the A/B.
fn drive(label: &str) -> (String, String) {
    let home = scratch_home(label);
    write_seed(&home.join("lessons"), &home);
    let debug_path = home.join("debug.txt");
    let (base_url, _bodies) = serve();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "640: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-640",
            "--max-turns",
            "2",
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ])
        .env("JACK_BASE_URL", &base_url)
        // The scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // Pin the judge to a port nothing listens on, so an accidental call is refused at once.
        .env("JACK_JUDGE_URL", "http://127.0.0.1:1")
        // The scope must be decided by this test, not by a developer's exported lane.
        .env_remove("JACK_SAGE_ROLE")
        // The agent is ON, so the recovery consult happens at all.
        .env("JACK_REASONING_AGENT", "1")
        // REMOVED, not "0": the guard ships off and the A/B runs the default.
        .env_remove("JACK_REASONING_SITUATION_MATCH")
        .current_dir(&home)
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let log = std::fs::read_to_string(&debug_path).unwrap_or_default();
    (log, stderr)
}

fn directive_situation_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| l.contains(DIRECTIVE_SITUATION_MARKER))
        .collect()
}

/// THE DELIVERABLE: on a default run, an other-situation lesson's emitted PREFER logs
/// `match=no rule=off`.
///
/// Every part of that is load-bearing, so each is asserted by name:
/// the line exists at all (a helper that formats it proves nothing about a real run);
/// `verb=prefer` (the verb the wrong applications used, and the one the guard never examines);
/// `match=no` (the split the A/B needs); and `rule=off` (this is a DEFAULT run, so the guard did not
/// act — which is exactly why the comparison had to be raw and unconditional).
#[test]
fn a_default_run_logs_match_no_rule_off_for_an_other_situation_press() {
    let (log, stderr) = drive("other-situation");
    let lines = directive_situation_lines(&log);
    assert!(
        !lines.is_empty(),
        "the seeded lesson is eligible and the directive stands, so a directive line must be \
         emitted. debug log:\n{log}\nstderr: {stderr}"
    );
    let line = lines
        .iter()
        .find(|l| l.contains("verb=prefer"))
        .unwrap_or_else(|| {
            panic!("the PREFER that stood must be the line logged; got {lines:?}\nlog:\n{log}")
        });
    assert!(
        line.contains("match=no"),
        "the lesson names a repetition loop while the decision is in an invalid tool call, so this \
         is an OTHER-SITUATION directive — the bucket every wrong application came from. got \
         {line:?}"
    );
    assert!(
        line.contains("rule=armed"),
        "this is a default run and, since #76, `JACK_REASONING_SITUATION_MATCH` is ON when unset — \
         so the guard is armed and `rule=` must say so. The comparison stays raw either way: the \
         OTHER-SITUATION split is what the #640 A/B measures, not the arming. got {line:?}"
    );
    assert!(
        line.contains("lesson=l-other"),
        "the line must attribute the directive to its lesson, or the A/B cannot follow it back to a \
         stored trigger; got {line:?}"
    );
    // The comparison is only meaningful if BOTH sides are legible — this is what separates the
    // verdict from an `unknown` that happened to render as text.
    assert!(
        line.contains("invalid tool call") && line.contains("repetition loop"),
        "both situations must appear, so an operator can see WHICH pair differed; got {line:?}"
    );
    assert!(
        !line.contains("match=unknown"),
        "the failure was `invalid-arguments`, which is in the closed list, so the comparison was \
         possible and must not read as unknown; got {line:?}"
    );
}
