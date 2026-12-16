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
//!
//! ## #206: the line's scope is the call, never the task
//!
//! The last test here is the one #206 added, and it is behavioural on purpose: a three-call
//! read-only batch with one failure and one harness refusal then has to go on and make a planned
//! edit. Words alone would not have caught the issue — the old sentence read fine and still ended a
//! seven-item review round — so the run's continuation is asserted on disk as well as in the steer
//! text.
#![cfg(feature = "live-transport")]

mod common;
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
///
/// #206 widened the line: the failure's scope is stated as the CALL's, and the tail says the round's
/// other results stand and the task continues. Both clauses are part of the shipped sentence now, so
/// they are pinned here too — the batch test below measures the same two clauses on a `stop` pick.
const ORDER_SENTENCE: &str = "[recovery] The last call failed. That is the failed CALL's scope, \
     never the task's. Take the retry path: run the same call again once. Whatever else the round \
     answered still stands, and the task continues. This is a hard instruction for the next call, \
     not a suggestion.";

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
    write_seed_preferring(
        home,
        "retry",
        "PREFER retry: retry once before changing approach",
    );
}

/// The same seed with the lesson's declared kind chosen by the caller.
///
/// The kind has to agree with what the mock answers the DIRECTIVE call with: §7.3 check 2 drops a
/// `PREFER` whose label's kind is not the one the lesson declares (`KindMismatch`), and a dropped
/// directive leaves nothing standing — so the decision call is never asked, the record keeps no
/// pick, and no steer is rendered at all. A seed that disagrees with its script therefore fails as
/// an absence rather than as wrong words, which is the failure that is hard to read.
fn write_seed_preferring(home: &std::path::Path, prefer: &str, lesson: &str) {
    let (project, role) = seed_scope(home);
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).expect("lessons dir");
    let generation = serde_json::json!({
        "record": "generation",
        "gen": 1,
        "lessons": [{
            "id": "l1",
            "when": "a call failed on the first ask with budget high",
            "lesson": lesson,
            "prefer": prefer,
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

// ---- #206: one ordinary failure in a read-only batch must not end the task --------------------
//
// The whole reason #206 exists: a lane was handed a 7-item review round, raised the recovery choice
// on ONE guard-refused reconnaissance call out of a four-call batch, was told "Take the stop path:
// stop attempting this path and report what is complete" — and abandoned the review round without a
// single edit. The directive is a next-CALL hint; the task still had work and clock.
//
// "Batch" here means the calls of ONE model round, which is what the model emits and what a user
// sees; the loop executes them one after another and the steer rides every call that failed. So the
// fixture is one round with three `tool_use` blocks, and the recovery seam is reached on the first
// failing one — the in-batch position is the whole point.
//
// So the measurement here is not the pick (D = `stop` is a fine pick for a refused call). It is:
//
// 1. the steer must say whose scope it is — the call's, never the task's — and must say that the
//    batch's other results still stand;
// 2. the run must go on and make a planned EDIT after the failure, proven on disk, not by a log
//    line that a stopped run could also print.
//
// One call in the batch SUCCEEDS for the same reason: a steer that reads as a task stop is only
// wrong here because most of the batch answered.

/// The scope clause the directive must carry, in some wording: it names the call and denies the
/// task.
const SCOPE_DENIES_TASK: &str = "never the task";

/// The clause that lets the model keep going at all.
const TASK_CONTINUES: &str = "the task continues";

/// The clause that keeps a batch's answered calls from being thrown away with the failed one.
const BATCH_RESULTS_STAND: &str = "still stand";

/// The `stop` reason as it must now read: the PATH closes, not the job.
const STOP_PATH_SCOPED: &str = "only this path closes";

/// The old `stop` reason, kept so the regression names what it is correcting.
const STOP_READS_AS_TASK_END: &str = "report what is complete";

/// The file the batch READS successfully. Its body is a marker the next request must carry, which
/// is how "the other results still stand" is measured rather than assumed.
const GOOD_READ: &str = "batch-206-read-me.txt";
const GOOD_READ_BODY: &str = "BATCH-206-CONTENT: this read answered";

/// The file the FOLLOW-UP round edits, to prove the turn survived the failure.
const EDITED_FILE: &str = "batch-206-edited.txt";

/// A tool name the session does not have, so the call is REFUSED by the harness
/// (`No such tool available`) rather than failed by the tool — the BB84 false positive, and the case
/// with no retry that can help. A constant so the assertions can look for it.
const REFUSED_TOOL: &str = "Frobnicate206";

/// One `tool_use` block's SSE frames. Split out because the batch below carries three of them and a
/// hand-copied block per call is where an off-by-one id would hide.
fn tool_use_frames(index: usize, id: &str, name: &str, input: &str) -> String {
    let input_json = serde_json::to_string(input).expect("input is JSON-encodable");
    format!(
        "event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":{index}}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":{index}}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":{index}}}\n\n"
    )
}

/// A TOOL round carrying a THREE-call read-only batch, the shape the issue was filed on:
///
/// * call 1 — a `Read` of a path that is not there: an ordinary FAILURE;
/// * call 2 — a tool the session does not have: a harness REFUSAL, which is the BB84 false positive
///   and the case with no retry that can help;
/// * call 3 — a `Read` that SUCCEEDS, so the round is a real batch and not three failures.
fn read_batch_turn() -> String {
    // RAW argument fragments: `tool_use_frames` JSON-encodes its argument once into
    // `partial_json`, which is itself a JSON string. Encoding here as well would hand the tools a
    // quoted string where they expect an object, and every call in the batch would fail.
    let absent = serde_json::json!({ "file_path": FAILING_READ }).to_string();
    let unknown = String::from("{}");
    let good = serde_json::json!({ "file_path": GOOD_READ }).to_string();
    let mut turn = String::from(
        "event: message_start\n\
         data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
    );
    turn.push_str(&tool_use_frames(0, "read-absent", "Read", &absent));
    turn.push_str(&tool_use_frames(1, "refused-call", REFUSED_TOOL, &unknown));
    turn.push_str(&tool_use_frames(2, "read-good", "Read", &good));
    turn.push_str(
        "event: message_delta\n\
         data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":3}}\n\n\
         event: message_stop\n\
         data: {\"type\":\"message_stop\"}\n\n",
    );
    turn
}

/// The round AFTER the batch: one `Bash` that writes [`EDITED_FILE`].
///
/// `Bash` rather than `Edit` on purpose — `command` is the one argument the tool cannot be
/// mis-scripted on, so a failure here is the RUN stopping and never a malformed fixture.
fn planned_edit_turn() -> String {
    let command = format!("printf 'edited-after-the-batch\\n' > {EDITED_FILE}");
    // RAW fragment, for the same reason as `read_batch_turn`: `tool_use_frames` encodes once.
    let input = serde_json::json!({ "command": command }).to_string();
    let mut turn = String::from(
        "event: message_start\n\
         data: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
    );
    turn.push_str(&tool_use_frames(0, "edit-1", "Bash", &input));
    turn.push_str(
        "event: message_delta\n\
         data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n\n\
         event: message_stop\n\
         data: {\"type\":\"message_stop\"}\n\n",
    );
    turn
}

/// A gateway for the #206 session: the first LEAD call is the batch, the second is the planned edit,
/// anything later is plain text so the run can end. A recovery consult (per-lesson directive, then
/// the decision call) is answered by marker, and the decision call picks **D**, the `stop` kind —
/// the pick that did the damage in the issue.
///
/// The counter is advanced only by a LEAD call. A consult rides the same session and would otherwise
/// consume the planned-edit slot, and the run would be answered with text and end before ever
/// getting to its edit.
fn serve_batch() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        let lead_served = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let lead_served = Arc::clone(&lead_served);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let consult = body.contains(DIRECTIVE_MARKER) || body.contains(DECISION_MARKER);
                if !consult && common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let reply = if consult && body.contains(DIRECTIVE_MARKER) {
                    // A learned lesson that prefers the stop path — the second half of #206: a store
                    // that learned `stop` from earlier runs must not escalate to a task stop either.
                    sse_text("PREFER D: this path is not worth another attempt")
                } else if consult {
                    // D is the `stop` kind (`RECOVERY_KINDS`'s fourth member, labelled `D`).
                    sse_text("D")
                } else {
                    let n = lead_served.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        read_batch_turn()
                    } else if n == 1 {
                        planned_edit_turn()
                    } else {
                        sse_text("206-BATCH-ACK")
                    }
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

#[test]
fn a_failure_and_a_refusal_in_a_read_only_batch_do_not_end_the_turn() {
    let home = scratch_home("batch-206");
    // `stop` (label `D`), because the mock's directive answer below prefers `D`: a lesson declaring
    // any other kind fails the §7.3 kind check and nothing would stand to steer by.
    write_seed_preferring(
        &home.path,
        "stop",
        "PREFER D: only this path closes - carry on with the rest",
    );
    std::fs::write(home.path.join(GOOD_READ), GOOD_READ_BODY).expect("write the good read");
    let (base_url, bodies) = serve_batch();
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "206-BATCH: a review round whose reconnaissance partly failed",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-206-batch",
            "--max-turns",
            "8",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        .env("JACK_REASONING_AGENT", "1")
        .env_remove("JACK_SAGE_ROLE")
        .current_dir(&home.path)
        .output()
        .expect("run jack --print over the mock gateway");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let rows = bodies.lock().unwrap().clone();
    // LEAD requests only. A consult rides the same session, so counting every body would let a run
    // that stopped inside the batch still show two rows off the recovery consult alone — the count
    // has to be of ROUNDS the model was actually handed.
    let rounds: Vec<&String> = rows
        .iter()
        .filter(|row| !row.contains(DIRECTIVE_MARKER) && !row.contains(DECISION_MARKER))
        .collect();
    assert!(
        rounds.len() >= 2,
        "the run stopped inside the failed batch: it sent {} model round(s), so the round after it \
         was never sent.\nstdout: {stdout}\nstderr: {}",
        rounds.len(),
        String::from_utf8_lossy(&out.stderr)
    );

    // The follow-up round ran: the planned edit is on disk. This is the behavioural half — a steer
    // worded better but still ending the turn fails here.
    let edited = std::fs::read_to_string(home.path.join(EDITED_FILE)).unwrap_or_default();
    assert!(
        edited.contains("edited-after-the-batch"),
        "the turn must go on to its next planned edit after one failed and one refused call out of \
         three. {EDITED_FILE} holds {edited:?}; stdout: {stdout}"
    );
    // And the run did not fall over on the way: a turn that ends on an empty or degenerate verdict
    // exits 1 (#193, §4.4). This is the half `stdout` cannot carry — the `-p` surface prints plain
    // text, so there is no "BLOCKED" banner to look for on it (that string belongs to libtest's own
    // harness gate, not to jack).
    assert!(
        out.status.code() == Some(0),
        "a turn that survived the batch and made its edit must end cleanly, not on a failure \
         verdict; got {:?}\nstdout: {stdout}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    // The batch SUCCESS still stands in the transcript the model was sent: the failing call did
    // not take the round's other results with it.
    assert!(
        rows.iter().any(|row| row.contains(GOOD_READ_BODY)),
        "the successful read's result must survive in the next request's transcript.\nbodies: {}",
        rows.len()
    );

    // Non-vacuity of the batch itself: the round really did carry the failure AND the refusal, so
    // the recovery seam was reached by both shapes and not by some other call. Without this the
    // run could pass on a batch of three good reads and still be called a regression test.
    assert!(
        rows.iter().any(|row| row.contains(FAILING_READ)),
        "the batch's failed read must appear in the transcript.\nbodies: {}",
        rows.len()
    );
    assert!(
        rows.iter().any(|row| row.contains(REFUSED_TOOL)),
        "the batch's refused call must appear in the transcript — the case with no retry that can \
         help, which is what the issue was filed on.\nbodies: {}",
        rows.len()
    );

    // The wording half. A steer WAS raised (the decision call answered D), and it is scoped to the
    // call: it says the task continues, says the batch's other results still stand, and no longer
    // gives `report what is complete` as the whole instruction.
    let lines = steer_lines(&rows);
    assert!(
        !lines.is_empty(),
        "the window must actually reach a steer here, or every assertion below is vacuous.\
         \nbodies: {}",
        rows.len()
    );
    let stop_line = lines
        .iter()
        .find(|line| line.contains(STOP_PATH_SCOPED) || line.contains(STOP_READS_AS_TASK_END))
        .unwrap_or_else(|| panic!("no stop steer was sent.\nlines: {lines:#?}"));
    // The old reason verbatim, so the find above cannot go looking for it and stop there: the pick
    // must be worded as a PATH closing now, or this test would pass against the pre-#206 sentence.
    assert!(
        stop_line.contains(STOP_PATH_SCOPED),
        "the `stop` pick must now say the PATH closes (`{STOP_PATH_SCOPED}`) rather than only \
         `report what is complete`.\nline: {stop_line}"
    );
    assert!(
        stop_line.contains(SCOPE_DENIES_TASK),
        "the directive must say its scope is the call and never the task — #206 was filed because \
         it read as the task.\nline: {stop_line}"
    );
    assert!(
        stop_line.contains(TASK_CONTINUES),
        "the directive must say the task continues, not merely stop being about the task.\n\
         line: {stop_line}"
    );
    assert!(
        stop_line.contains(BATCH_RESULTS_STAND),
        "one refused call out of a batch is not the round: the steer must say the other results \
         stand, or the model discards findings it already has.\nline: {stop_line}"
    );
}
