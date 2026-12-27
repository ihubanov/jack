//! #611 Stage 2: the branch-triggered planner split actually fires in a SHIPPED CLI run.
//!
//! The unit tests in `jack-core` arm the seam through `#[cfg(test)]` setters, which proves the loop
//! honours a planner but says nothing about whether production ever arms one — the exact gap that
//! made a rerun preflight report the feature "not armed". These tests drive the real binary instead:
//! a mock gateway scripts every turn, and the ONLY thing under test is whether a planner inference
//! was actually requested by the running process.
//!
//! ## Why the first scripted turn is a TOOL round
//!
//! `apply_planner_split` refuses at `turns == 0` **by design**: a steer on the opening request would
//! become the request itself and hijack the bootstrap chain. A test whose first turn is `EndTurn`
//! therefore never completes a tool round, never reaches `turns > 0`, and would pass vacuously while
//! proving nothing. Every arm here opens with a `TodoWrite` call (a tool round) and then observes
//! the requests that follow.
//!
//! ## Why every arm has a NEGATIVE twin
//!
//! A gate that never fires is indistinguishable from a gate that fires correctly if the only
//! assertion is "a planner turn was spent". The negative arms are what pin the discriminator:
//!
//! * `a_linear_frontier_spends_no_planner_turn` — the same scripted run with a ONE-item list, so the
//!   frontier collapses. The planner must not be called, even though it is armed and the graph has a
//!   seeded goal.
//! * `a_falsy_graph_switch_is_off` and `a_falsy_deprecated_alias_still_opts_out` — `JACK_GRAPH=0`,
//!   or either pre-#609 name set falsy. No planner call and no goal node on disk: the opt-out run is
//!   byte-identical to the pre-#611 one. (`without_a_switch_the_pilot_still_runs` is the contrast
//!   arm: unset is ON since #609, so the same branching list does plan.)
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

/// The planner's own system prompt, from `jack_core::planner_spend`. Matching on it is how a test
/// tells "a planner inference was spent" from "the lead was asked again" — both are POSTs to the
/// same gateway, and only the system prompt separates them.
const PLANNER_SYSTEM_MARKER: &str = "You are the planning half of an agent";

/// What the planner replies. Distinctive so a steer in a later request is traceable to it.
const PLAN_TEXT: &str = "PLAN-611: do the first row before the second";

/// The two items a branching run writes. Two subtasks **in progress** off one goal is the split
/// trigger; two merely `pending` rows are a queue and collapse.
const ITEM_ONE: &str = "PLANNER-611 row one";
const ITEM_TWO: &str = "PLANNER-611 row two";

/// The rows a genuinely multi-step LINEAR run writes: several queued items, exactly one in
/// progress — a `TodoWrite` list as the pinned tool contract actually allows it ("Exactly ONE task
/// must be in_progress at any time"). This is the shape the A/B lost on: before the fix its four
/// queued rows counted as four competing choices and bought a planner inference on every turn.
const LINEAR_ROWS: [(&str, &str); 4] = [
    ("PLANNER-611 step one", "in_progress"),
    ("PLANNER-611 step two", "pending"),
    ("PLANNER-611 step three", "pending"),
    ("PLANNER-611 step four", "pending"),
];

/// A plain text turn.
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

/// A TOOL round: the model calls `TodoWrite` with the given `(content, status)` rows and stops on
/// `tool_use`.
///
/// The status is part of the fixture rather than always `pending`, because the frontier counts rows
/// that are **in progress** — the pinned tool contract is "Exactly ONE task must be in_progress at
/// any time". A list of all-`pending` rows is a serial chain and collapses regardless of its length,
/// so an arm that means "this branches" has to write the two `in_progress` rows it claims to have.
///
/// This is the shape `apply_planner_split` requires to reach `turns > 0` at all.
fn todo_turn(items: &[(&str, &str)]) -> String {
    let todos: Vec<serde_json::Value> = items
        .iter()
        .map(|(content, status)| {
            serde_json::json!({
                "content": content,
                "status": status,
                "activeForm": format!("Doing {content}"),
            })
        })
        .collect();
    let input = serde_json::json!({ "todos": todos }).to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"todo-a\",\"name\":\"TodoWrite\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A loopback gateway that records every request body and answers from a script.
///
/// `first` is the opening TOOL round (the `TodoWrite` call that gets the run past `turns == 0`).
/// Every later request is answered by `later`: a planner request gets a plan, everything else gets
/// plain text — so the lead cannot loop forever on tool calls, and a planner that IS called returns
/// something a later request can be checked for.
///
/// The planner's reply is chosen by the caller. #655's decompose path pins a JSON schema, so a
/// planner that honours it answers with NODES rather than a paragraph. Without that the only shape
/// ever proven to reach a later request is the prose one, and the decompose path's whole claim —
/// that a decomposition still steers the turn — would go unwitnessed.
fn serve(first: String, planner_reply: String) -> (String, Arc<Mutex<Vec<String>>>) {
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
            let first = first.clone();
            let planner_reply = planner_reply.clone();
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. `n == 0` selects the one-shot first turn, so a judge taking
                // index 0 hands that arm to the judge and the real first call gets the fallback.
                // Answer it as JSON and take no index.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let n = served.fetch_add(1, Ordering::SeqCst);
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                // The planner request is answered with the plan; every other request gets an
                // ordinary end-turn reply so the loop terminates.
                let reply = if n == 0 {
                    first
                } else if body.contains(PLANNER_SYSTEM_MARKER) {
                    planner_reply
                } else {
                    sse_text("PLANNER-611-ACK")
                };
                log.lock().unwrap().push(body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the turn is not refused by the workspace gate.
fn scratch_home(label: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("jack-planner-611-{}-{label}", std::process::id()));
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

/// Every `<id>.graph.ndjson` under the scratch home's project dirs.
fn graph_journals(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(dirs) = std::fs::read_dir(home.join("projects")) else {
        return found;
    };
    for entry in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".graph.ndjson"))
            {
                found.push(path);
            }
        }
    }
    found
}

/// Drive one `--print` run over the mocked gateway and return every request body it sent, in order.
///
/// `graph` is the value the graph pilot's single switch `JACK_GRAPH` gets (#609): `Some("1")` arms
/// the pilot explicitly, `None` leaves it unset — which since #609 means **ON**, the shipped
/// default — and any other value is passed through. `alias` sets one deprecated pre-#609 variable
/// by name (with the value), for the arm that proves the old opt-out still works; every other
/// pre-#609 variable is cleared, so a developer's exported `JACK_GRAPH_PLANNER` cannot decide what
/// these tests see.
fn drive(
    label: &str,
    items: &[(&str, &str)],
    graph: Option<&str>,
    alias: Option<(&str, &str)>,
    session_id: &str,
) -> (Vec<String>, PathBuf) {
    drive_with_planner_reply(label, items, graph, alias, session_id, sse_text(PLAN_TEXT))
}

/// The same run, with the planner's reply under the test's control.
///
/// #655's decompose path answers in a pinned JSON schema, so its nodes arrive as an object rather
/// than a paragraph. The witness that a decomposition still steers the turn has to script that exact
/// form — the prose arm cannot stand in for it.
fn drive_with_planner_reply(
    label: &str,
    items: &[(&str, &str)],
    graph: Option<&str>,
    alias: Option<(&str, &str)>,
    session_id: &str,
    planner_reply: String,
) -> (Vec<String>, PathBuf) {
    let home = scratch_home(label);
    let (base_url, bodies) = serve(todo_turn(items), planner_reply);
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "PLANNER-611: split the work",
            "--session-id",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-611",
            // The run must end even if the model keeps calling tools; the assertion is about the
            // requests already sent.
            "--max-turns",
            "6",
        ])
        .env("JACK_BASE_URL", &base_url)
        // #445: these scripted stubs have no judge, and the gate's default-on would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        // #609: the pre-#609 names are no longer product knobs. Clear them so whatever a developer
        // happens to have exported cannot decide what these arms observe; the deprecated paths get
        // their own arm below, which sets one deliberately.
        .env_remove("JACK_GRAPH_PLANNER")
        .env_remove("JACK_GRAPH_WORKERS")
        .current_dir(&home);
    match graph {
        Some(value) => {
            command.env("JACK_GRAPH", value);
        }
        None => {
            command.env_remove("JACK_GRAPH");
        }
    }
    if let Some((name, value)) = alias {
        command.env(name, value);
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "the run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows, home)
}

/// How many planner inferences the run asked for.
///
/// This is the measurement, not a proxy: `ModelPlanner` is the only caller of the planner system
/// prompt, and it is reached exactly once per spent planner turn.
fn planner_requests(rows: &[String]) -> usize {
    rows.iter()
        .filter(|body| body.contains(PLANNER_SYSTEM_MARKER))
        .count()
}

/// **The positive arm.** With `JACK_GRAPH=1`, a run whose graph branches spends a real
/// planner inference — the planner request is on the wire, carries the branchy frontier, and its
/// plan is folded into the turn that follows.
#[test]
fn a_branching_frontier_spends_a_planner_inference() {
    let (rows, home) = drive(
        "branch",
        &[(ITEM_ONE, "in_progress"), (ITEM_TWO, "in_progress")],
        Some("1"),
        None,
        "44444444-4444-4444-8444-444444444444",
    );

    // The root goal was seeded from the task prompt — without it a frontier has no goals at all and
    // the trigger can never fire. This is the precondition the caveat turned on, asserted directly.
    let journals = graph_journals(&home);
    assert_eq!(journals.len(), 1, "one graph journal: {journals:?}");
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        journal_text.contains("\"goal\"") && journal_text.contains("PLANNER-611: split the work"),
        "the root goal was not seeded from the task prompt; journal: {journal_text}"
    );

    let spent = planner_requests(&rows);
    assert_eq!(
        spent, 1,
        "exactly one planner inference on a branchy frontier, got {spent}. requests: {rows:?}"
    );

    // The planner asked about THIS graph: two subtasks in progress off the seeded goal.
    let planner_body = rows
        .iter()
        .find(|body| body.contains(PLANNER_SYSTEM_MARKER))
        .expect("a planner request");
    assert!(
        planner_body.contains("subtasks in progress in total: 2"),
        "the planner must see BOTH in-progress subtasks: {planner_body}"
    );

    // The plan came back and was folded into a subsequent request as the steer.
    let steered = rows.iter().any(|body| body.contains(PLAN_TEXT));
    assert!(
        steered,
        "the planner's plan never reached a later request; the inference was spent and discarded: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// **The decompose path's steer witness (#655).** Same branching run, but the planner answers in the
/// pinned JSON schema — nodes, not a paragraph. The decomposition still has to reach a later request.
///
/// This is the arm the prose test above cannot cover: `decompose` and `plan` are different seams, and
/// a regression in one leaves the other green. It is exactly the hole that let a spent decomposition
/// inference be discarded while `a_branching_frontier_spends_a_planner_inference` still passed on a
/// gateway that happened to reply in prose.
#[test]
fn a_decomposition_spends_its_inference_and_steers_the_next_request() {
    // The nodes a schema-pinned planner sends: summaries plus the files each will write. Two READERS:
    // since #973 a writer and a reader are two rounds, which is a serial chain and stays with the
    // main thread, so a mixed pair would never be handed out.
    let reply = r#"{"nodes":[{"summary":"DECOMP-655 first node","files":[]},
                              {"summary":"DECOMP-655 second node","files":[]}]}"#;
    let (rows, home) = drive_with_planner_reply(
        "decomposition",
        &[(ITEM_ONE, "in_progress"), (ITEM_TWO, "in_progress")],
        Some("1"),
        None,
        "66666666-6666-4666-8666-666666666666",
        sse_text(reply),
    );

    let spent = planner_requests(&rows);
    assert_eq!(
        spent, 1,
        "exactly one planner inference, decompose path included, got {spent}: {rows:?}"
    );

    // The plan the inference bought has to be visible to the worker. Both node summaries must
    // appear on a LATER request — a decomposition whose nodes nobody is told about is the #611
    // failure this arm exists to catch.
    let steered = rows.iter().any(|body| {
        body.contains("DECOMP-655 first node") && body.contains("DECOMP-655 second node")
    });
    assert!(
        steered,
        "the decomposition never reached a later request; the inference was spent and discarded: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// **The negative arm that makes the positive one mean something.** The same scripted run, the same
/// armed switch, the same seeded goal — but a ONE-item list, so the frontier collapses to a single
/// ready subtask and §3's collapse rule says the worker inference advances the graph instead.
#[test]
fn a_linear_frontier_spends_no_planner_turn() {
    let (rows, home) = drive(
        "linear",
        &[(ITEM_ONE, "in_progress")],
        Some("1"),
        None,
        "55555555-5555-4555-8555-555555555555",
    );

    // The goal IS seeded here too — so the absence of a planner call cannot be explained by an
    // unseeded graph. That is what isolates the frontier shape as the discriminator.
    let journals = graph_journals(&home);
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        journal_text.contains("\"goal\""),
        "the linear arm must still have its goal, or this proves nothing; journal: {journal_text}"
    );

    let spent = planner_requests(&rows);
    assert_eq!(
        spent, 0,
        "a frontier of one ready subtask must not spend a planner turn, got {spent}: {rows:?}"
    );
    assert!(
        rows.len() > 1,
        "the run must reach at least a second request, else it never got past turns == 0: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// **The case #611 actually lost on.** A genuinely multi-step linear task — four rows, the first in
/// progress and the rest queued — must spend ZERO planner inferences, even though it is "multi-step"
/// and the switch is armed and the goal is seeded.
///
/// This is the arm the A/B evidence demanded (note 33216: 13–45 planner inferences per task). The
/// one-item arm above could never have caught it: it collapses because there is only one row at all,
/// so it passes for a reason that has nothing to do with serial work. Here the row count is four,
/// which under the old "not-yet-done counts as ready" rule read as four competing subtasks and
/// bought an inference on every turn. The distinction being pinned is exactly TodoWrite's: a queue
/// is not a choice.
#[test]
fn a_multi_step_linear_task_spends_no_planner_turn() {
    let (rows, home) = drive(
        "multistep",
        &LINEAR_ROWS,
        Some("1"),
        None,
        "88888888-8888-4888-8888-888888888888",
    );

    // The goal was seeded, so a collapse here is the frontier's doing and not a missing graph: the
    // precondition that makes this arm mean something.
    let journals = graph_journals(&home);
    assert_eq!(journals.len(), 1, "one graph journal: {journals:?}");
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        journal_text.contains("\"goal\""),
        "the goal must be seeded or the collapse proves nothing; journal: {journal_text}"
    );

    // All four rows reached the graph, so the collapse is not explained by a short list.
    for (content, _) in LINEAR_ROWS {
        assert!(
            journal_text.contains(content),
            "row `{content}` was not written to the graph: {journal_text}"
        );
    }

    let spent = planner_requests(&rows);
    assert_eq!(
        spent, 0,
        "a serial multi-step task must spend NO planner inference, got {spent}: {rows:?}"
    );
    assert!(
        rows.len() > 1,
        "the run must get past turns == 0, else the zero is vacuous: {rows:?}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// **The shipped-default arm.** Since #609 the graph pilot is ON when nothing is set, so an unset
/// run seeds its goal and IS allowed to plan — but the frontier here branches, and §3's collapse
/// rule still keeps the planner quiet on a *linear* list (the arms above pin that separately).
///
/// What this arm proves is the half of #609 that could regress silently: unset no longer means "off".
/// A run that never opted out now writes the goal node it used to omit.
#[test]
fn without_a_switch_the_pilot_still_runs() {
    let (rows, home) = drive(
        "unset",
        &[(ITEM_ONE, "in_progress"), (ITEM_TWO, "in_progress")],
        None,
        None,
        "66666666-6666-4666-8666-666666666666",
    );

    // The branching frontier spends one planner inference precisely because the pilot defaulted ON.
    // Asserting the positive here is what makes the contrast with `a_falsy_switch_is_off` real: the
    // only difference between the two arms is the value of the switch.
    let spent = planner_requests(&rows);
    assert_eq!(
        spent, 1,
        "unset is ON since #609, so a branching frontier plans: {rows:?}"
    );

    // And the goal seed, which is gated on the same switch, now happens by default.
    let journals = graph_journals(&home);
    assert_eq!(journals.len(), 1, "one graph journal: {journals:?}");
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        journal_text.contains(ITEM_ONE),
        "the write-through arms regardless of the switch: {journal_text}"
    );
    assert!(
        journal_text.contains("\"kind\":\"goal\""),
        "an unset switch is ON since #609 and must seed its goal: {journal_text}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// `JACK_GRAPH=0` is the one opt-out, and it turns off BOTH halves of the pilot at once — no
/// planner inference *and* no goal seed, so the graph is the pre-#611 one.
#[test]
fn a_falsy_graph_switch_is_off() {
    let (rows, home) = drive(
        "falsy",
        &[(ITEM_ONE, "in_progress"), (ITEM_TWO, "in_progress")],
        Some("0"),
        None,
        "77777777-7777-4777-8777-777777777777",
    );
    assert_eq!(planner_requests(&rows), 0, "JACK_GRAPH=0 is off: {rows:?}");
    let journals = graph_journals(&home);
    assert_eq!(journals.len(), 1, "one graph journal: {journals:?}");
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        !journal_text.contains("\"kind\":\"goal\""),
        "the opt-out must suppress the goal seed too, or the pilot only half-stopped: {journal_text}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// The deprecated pre-#609 opt-out still works, because a lane that pinned `JACK_GRAPH_PLANNER=0`
/// must not silently start running the pilot under it. Either old name, set falsy, turns the whole
/// pilot off — and can never turn it on.
#[test]
fn a_falsy_deprecated_alias_still_opts_out() {
    for name in ["JACK_GRAPH_PLANNER", "JACK_GRAPH_WORKERS"] {
        let (rows, home) = drive(
            "alias",
            &[(ITEM_ONE, "in_progress"), (ITEM_TWO, "in_progress")],
            None,
            Some((name, "0")),
            "99999999-9999-4999-8999-999999999999",
        );
        assert_eq!(
            planner_requests(&rows),
            0,
            "{name}=0 must turn the whole pilot off: {rows:?}"
        );
        let journals = graph_journals(&home);
        let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
        assert!(
            !journal_text.contains("\"kind\":\"goal\""),
            "{name}=0 must suppress the goal seed as well: {journal_text}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
