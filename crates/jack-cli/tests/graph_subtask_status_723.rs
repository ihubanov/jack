//! #723 acceptance: the four ways a graph subtask lied about what it did.
//!
//! Each test drives the **shipped binary** (`CARGO_BIN_EXE_jack`) against a scripted loopback
//! gateway, so what is under test is the real turn loop, the real pool and the real journal — not a
//! `#[cfg(test)]` seam that only proves a setter was called.
//!
//! ## The four claims, and how each one can fail
//!
//! * (a) a child that spends its read budget with **zero** edits ends the subtask `Exhausted`, and
//!   the parent's NEXT request carries the reason. Before the fix the row read `Done` and the parent
//!   was told nothing, which is how a lane looked busy for 35 minutes with no edit to show for it.
//! * (b) a `moved to the background` placeholder is never journalled as the subtask's result. The
//!   placeholder says the work is STILL RUNNING; recording it as a finding lets a successor derive
//!   from text that explicitly is not one.
//! * (c) the child's FIRST request contains its own task text. A todo-derived row carries `content`
//!   rather than `summary`, and reading only `summary` fell through to the opaque id — one real
//!   subtask grepped its parent's transcript to find out what it had been asked to do.
//! * (d) the parent gets a turn BETWEEN two subtasks. Before the fix the pool drained the whole
//!   frontier in one call, so the parent's first chance to look at anything came after every
//!   serialised child had finished. The assertion is the discriminator: a lead request must appear
//!   BETWEEN the first child request and the second.
//!
//! ## Telling the lead from the child
//!
//! The pool's child is a normal spawn with no model override, so both sides talk to the same
//! gateway. They are told apart by the one thing that is fixed: the child's system prompt carries
//! `You are a sub-agent of the CLI`, and the lead's does not.
//!
//! The feature gate is the same one every scripted-gateway test carries: without `live-transport`
//! the binary has no HTTP client, so `JACK_BASE_URL` could never reach this loopback stub and every
//! arm below would be vacuous rather than failing honestly.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The substring that only a sub-agent's request carries.
///
/// Deliberately the part BEFORE the product name: `prompt::apply_voice` rewrites `the CLI` to `Jack`
/// at assembly time (`VOICE_SUBSTITUTIONS`), so matching the document's wording byte-for-byte would
/// find nothing in a shipped prompt and every arm here would silently see zero children.
const SUBAGENT_MARKER: &str = "You are a sub-agent of";

/// The task text a `TodoWrite` row carries, and the marker a child's brief must contain.
const TASK_TEXT: &str = "723-WITNESS: add the regression test for the status report";

/// The child's own words once the harness has stopped letting it read.
const CHILD_REPORTED: &str = "723-CHILD: I ran out of reads and could not write anything.";

/// A plain text SSE turn.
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

/// A TOOL round calling `name` with `input` and stopping on `tool_use`.
fn sse_tool(name: &str, input: &serde_json::Value) -> String {
    let input = input.to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-1\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A `TodoWrite` turn carrying `rows`.
fn todo_turn(rows: &[(&str, &str)]) -> String {
    let todos: Vec<serde_json::Value> = rows
        .iter()
        .map(|(content, status)| {
            serde_json::json!({
                "content": content,
                "status": status,
                "activeForm": format!("Doing {content}"),
            })
        })
        .collect();
    sse_tool("TodoWrite", &serde_json::json!({ "todos": todos }))
}

/// A `TodoWrite` turn whose rows declare an EMPTY write set — "I write nothing".
///
/// [`todo_turn`] omits `files` entirely, so `jack-tools` writes no `write_set` key at all and the
/// row is indistinguishable from a writer that never declared. A declared reader must carry
/// `"files": []` explicitly: `TodoWrite` persists that as `write_set: []` (#609), and that empty
/// array is what makes the item a declared reader in `ChildFactory::build`.
fn todo_turn_declaring_nothing(rows: &[(&str, &str)]) -> String {
    let todos: Vec<serde_json::Value> = rows
        .iter()
        .map(|(content, status)| {
            serde_json::json!({
                "content": content,
                "status": status,
                "activeForm": format!("Doing {content}"),
                "files": [],
            })
        })
        .collect();
    sse_tool("TodoWrite", &serde_json::json!({ "todos": todos }))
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

/// One request as the gateway saw it: was it a child, and what was the body.
#[derive(Clone, Debug)]
struct Request {
    child: bool,
    body: String,
}

/// A loopback gateway that records every request and answers from `script`.
///
/// `script` is given `(is_child, which_of_that_class, body)` so a test can say "the child's first
/// request does X, its second does Y" without threading mutable counters through the test body.
fn serve(
    script: impl Fn(bool, usize, &str) -> String + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let log: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(script);
    let (lead_n, child_n) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let recorder = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let recorder = Arc::clone(&recorder);
            let script = Arc::clone(&script);
            let (lead_n, child_n) = (Arc::clone(&lead_n), Arc::clone(&child_n));
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge borrows this stub's own base URL. Answered and NOT counted or
                // recorded — both the lead and child scripts are indexed by their own call number,
                // so a judge taking an index serves the next real turn one reply early and the row
                // ends in the wrong state. Read from the request LINE (which also catches the
                // absolute-form target a proxy-configured client sends), so a prompt merely quoting
                // `/v1/judge` is not mistaken for the judge.
                let is_judge = text
                    .lines()
                    .next()
                    .is_some_and(|_| common::is_judge_request(&text));
                if is_judge {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({ "data": [{ "id": "stub-723" }] }).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        list.len(),
                        list
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let child = body.contains(SUBAGENT_MARKER);
                let nth = if child {
                    child_n.fetch_add(1, Ordering::SeqCst)
                } else {
                    lead_n.fetch_add(1, Ordering::SeqCst)
                };
                recorder.lock().expect("log").push(Request {
                    child,
                    body: body.clone(),
                });
                let reply = script(child, nth, &body);
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), log)
}

/// A per-test scratch config home, trusted once so the turn is not refused by the workspace gate.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-723-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    // A real file for the child's reads: the budget counts tool NAMES, but a read that errors would
    // put an error in the child's transcript for the wrong reason.
    std::fs::write(home.join("witness.txt"), "readable\n").expect("witness file");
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

fn spawn_print(home: &Path, base_url: &str, session_id: &str, extra: &[(&str, &str)]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "record the plan for #723",
            "--session-id",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-723",
        ])
        .env("JACK_BASE_URL", base_url)
        // #445: these scripted stubs have no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        // The pool is the subject: an unset width leaves `pool_workers` at 1 and no pool runs at
        // all, which would make every test below vacuous.
        .env("JACK_GRAPH_MAX_WORKERS", "2")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra {
        command.env(key, value);
    }
    command.spawn().expect("spawn jack --print")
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

/// The session's graph, taken from whichever journal under the home holds the most subtasks.
///
/// It is a `Journal::replay`, not a re-application of node events: replay folds the STATE records
/// too, and a hand-rolled merge that copied only nodes silently reported every row `Open` — which
/// would make the "ends Exhausted, never Done" claim below unfalsifiable in both directions.
fn merged_graph(home: &Path) -> Option<jack_graph::Graph> {
    let mut best: Option<(usize, jack_graph::Graph)> = None;
    for path in graph_journals(home) {
        let Ok(graph) = jack_graph::Journal::new(path).replay() else {
            continue;
        };
        let subtasks = graph
            .nodes()
            .filter(|node| node.kind == jack_graph::NodeKind::Subtask)
            .count();
        if best.as_ref().is_none_or(|(seen, _)| subtasks > *seen) {
            best = Some((subtasks, graph));
        }
    }
    best.map(|(_, graph)| graph)
}

/// The states of every subtask in the home's graph, by id.
fn subtask_states(home: &Path) -> Vec<(String, jack_graph::NodeState)> {
    merged_graph(home)
        .map(|graph| {
            graph
                .nodes()
                .filter(|node| node.kind == jack_graph::NodeKind::Subtask)
                .map(|node| {
                    (
                        node.id.clone(),
                        graph.state(&node.id).unwrap_or(jack_graph::NodeState::Open),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The full text of every observation in the home's graph — what a successor would derive from.
fn observations(home: &Path) -> Vec<String> {
    merged_graph(home)
        .map(|graph| {
            graph
                .nodes()
                .filter(|node| node.kind == jack_graph::NodeKind::Observation)
                .map(|node| {
                    node.fields
                        .get("summary")
                        .and_then(|s| s.as_str())
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Run the process to completion, returning its stdout and stderr. The gateway always terminates
/// the run with a plain text turn, so this cannot hang on a scripted script — but a run that
/// ignores the script would, so the wait is bounded.
fn finish(mut child: Child) -> (String, String) {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("jack --print did not exit within 120s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    (stdout, stderr)
}

/// (a) A child that spends its read budget with **no edit** ends the row `Exhausted`, and the
/// parent's next request is told — with the reason.
#[test]
fn a_subtask_on_its_read_budget_ends_failed_and_the_parent_is_told_why() {
    let home = scratch_home("budget");
    let witness = home.join("witness.txt");
    let (base_url, log) = serve(move |child, nth, _body| {
        if child {
            // The budget is 1 (below), so the first read runs and the SECOND is refused. The child
            // then reports instead of hanging, which is what the harness asks it to do.
            match nth {
                0 | 1 => sse_tool("Read", &serde_json::json!({ "file_path": witness })),
                _ => sse_text(CHILD_REPORTED),
            }
        } else {
            match nth {
                0 => todo_turn(&[(TASK_TEXT, "in_progress")]),
                _ => sse_text("723-LEAD-ACK"),
            }
        }
    });

    // A budget of ONE makes the exhaustion cheap and unambiguous: one read runs, the next is
    // refused, so `exhausted_without_edits` sees a refusal and no edit.
    let child = spawn_print(
        &home,
        &base_url,
        "00000000-0000-4000-8000-000000000723",
        &[("JACK_READ_BUDGET", "1")],
    );
    let (stdout, stderr) = finish(child);

    let states = subtask_states(&home);
    assert!(
        states
            .iter()
            .any(|(_, state)| *state == jack_graph::NodeState::Exhausted),
        "the row must end Exhausted, never Done: {states:?}\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !states
            .iter()
            .any(|(_, state)| *state == jack_graph::NodeState::Done),
        "a subtask that wrote nothing must not read as finished work: {states:?}"
    );

    // The parent's next request carries the reason. The lead's second request is the one made
    // AFTER the pool ran, which is the turn this issue says never saw anything.
    let bodies = log.lock().expect("log");
    let lead_bodies: Vec<&str> = bodies
        .iter()
        .filter(|request| !request.child)
        .map(|request| request.body.as_str())
        .collect();
    assert!(
        lead_bodies.len() >= 2,
        "the parent must get another turn after the subtask ended: {lead_bodies:?}"
    );
    let after = lead_bodies[1];
    assert!(
        after.contains("ended without completing"),
        "the parent is told a subtask failed: {after}"
    );
    assert!(
        after.to_lowercase().contains("read budget"),
        "and it is told WHY — the reason is the actionable half: {after}"
    );
}

/// (b) A `moved to the background` placeholder is never recorded as the subtask's result.
#[test]
fn a_background_placeholder_is_not_stored_as_a_result() {
    let home = scratch_home("placeholder");
    let (base_url, _log) = serve(|child, _nth, _body| {
        if child {
            // The child outlives the promotion threshold, so the SPAWN returns the placeholder
            // while the work is still running — exactly the shape #723 reports.
            std::thread::sleep(Duration::from_secs(3));
            sse_text("723-CHILD: still working")
        } else {
            sse_text("723-LEAD-ACK")
        }
    });

    let child = spawn_print(
        &home,
        &base_url,
        "00000000-0000-4000-8000-000000000724",
        &[
            // Promote after one second, so a three-second child is handed back as a placeholder.
            ("JACK_CHILD_PROMOTE_SECS", "1"),
            ("JACK_GRAPH_MAX_WORKERS", "1"),
        ],
    );
    let (stdout, stderr) = finish(child);

    let stored = observations(&home);
    assert!(
        !stored.iter().any(|text| text.contains("moved to the background")),
        "a placeholder is the opposite of a result — it must never be journalled: {stored:?}\nstdout={stdout}\nstderr={stderr}"
    );
}

/// (c) The child's FIRST request contains its own task text.
#[test]
fn a_subtask_brief_carries_its_own_task_text() {
    let home = scratch_home("brief");
    let (base_url, log) = serve(|child, nth, _body| {
        if child {
            match nth {
                0 => sse_text("723-CHILD: understood"),
                _ => sse_text("723-CHILD: done"),
            }
        } else {
            match nth {
                0 => todo_turn(&[(TASK_TEXT, "in_progress")]),
                _ => sse_text("723-LEAD-ACK"),
            }
        }
    });

    let child = spawn_print(
        &home,
        &base_url,
        "00000000-0000-4000-8000-000000000725",
        &[],
    );
    let (stdout, stderr) = finish(child);

    let bodies = log.lock().expect("log");
    let first_child = bodies
        .iter()
        .find(|request| request.child)
        .unwrap_or_else(|| panic!("no sub-agent request at all\nstdout={stdout}\nstderr={stderr}"));
    assert!(
        first_child.body.contains(TASK_TEXT),
        "the child's first request must carry its own task text, not an opaque id: {}",
        first_child.body
    );
}

/// (d) The parent gets a turn BETWEEN two serialised subtasks — it does not idle behind the chain.
#[test]
fn the_parent_resumes_between_serialised_subtasks() {
    let home = scratch_home("resume");
    let witness = home.join("witness.txt");
    let (base_url, log) = serve(move |child, nth, _body| {
        if child {
            sse_text(&format!("723-CHILD: finished (request {nth})"))
        } else {
            match nth {
                // Two rows. They declare no write set, so each is a non-isolated writer and the
                // pool may run only ONE per round — the serialised chain of the issue.
                0 => todo_turn(&[
                    (TASK_TEXT, "in_progress"),
                    ("723-WITNESS: second row of the same chain", "pending"),
                ]),
                // A harmless read keeps the parent's loop going for one more iteration, which is
                // what gives the pool its second round. Without it the run ends after round one.
                1 => sse_tool("Read", &serde_json::json!({ "file_path": witness })),
                _ => sse_text("723-LEAD-ACK"),
            }
        }
    });

    let child = spawn_print(
        &home,
        &base_url,
        "00000000-0000-4000-8000-000000000726",
        &[],
    );
    let (stdout, stderr) = finish(child);

    let bodies = log.lock().expect("log");
    let first_child = bodies
        .iter()
        .position(|request| request.child)
        .unwrap_or_else(|| panic!("no child request\nstdout={stdout}\nstderr={stderr}"));
    let last_child = bodies
        .iter()
        .rposition(|request| request.child)
        .expect("a child request");
    assert!(
        first_child < last_child,
        "both chain rows must have run: {bodies:?}\nstdout={stdout}\nstderr={stderr}"
    );
    // THE discriminator: a lead request between the first child's last request and the second
    // child's first. Draining the whole frontier in one pool call leaves this window empty, which
    // is precisely the "parent idles while the footer looks busy" defect.
    let between = bodies[first_child..=last_child]
        .iter()
        .filter(|request| !request.child)
        .count();
    assert!(
        between > 0,
        "the parent must resume between subtasks, not after the whole chain: {bodies:?}\nstdout={stdout}\nstderr={stderr}"
    );
}

/// The child's findings once it has spent past its read budget — the audit's answer, and the thing
/// that must survive as the subtask's observation.
const DECLARED_READER_FINDINGS: &str =
    "723-D2-FINDINGS: the audit read the witness and found the review needs no edit.";

/// (e) A subtask that declared `write_set: []` and spends past its read budget returning findings
/// is **not** a failed subtask.
///
/// This is the shape the incident's graph journal carried: a `kind: "investigate"` row with
/// `write_set: []`, a declared reader. `ChildFactory::build` derives `read_only = true` and hands
/// it a `TodoWrite` with no write surface, but the graph pool spawns with `subagent_type: None`,
/// so the allowlist resolves to `All` and no write tool is removed from the child's set. The read
/// budget then still sees `has_write_tool(&self.tools()) == true`, refuses reads after the budget,
/// and `exhausted_without_edits` marks the run `is_error`, so the pool ends the row `Exhausted` —
/// killing an audit that was doing exactly its declared job.
///
/// The claim: the declared reader's findings must land as the subtask's observation, and the row
/// must not end `Exhausted` (nor any other failure state) for the sin of having made no edit.
#[test]
fn a_declared_reader_past_its_read_budget_is_not_a_failed_subtask() {
    let home = scratch_home("reader");
    let witness = home.join("witness.txt");
    let (base_url, _log) = serve(move |child, nth, _body| {
        if child {
            // The budget is 1 (below). The FIRST read runs, the SECOND is refused. Then the child
            // reports its findings instead of hanging — the declared reader's whole job.
            match nth {
                0 | 1 => sse_tool("Read", &serde_json::json!({ "file_path": witness })),
                _ => sse_text(DECLARED_READER_FINDINGS),
            }
        } else {
            match nth {
                // `"files": []` — a declared EMPTY write set, persisted as `write_set: []`, which
                // is what makes this row a declared reader rather than an undeclared writer.
                0 => todo_turn_declaring_nothing(&[(TASK_TEXT, "in_progress")]),
                _ => sse_text("723-LEAD-ACK"),
            }
        }
    });

    // A budget of ONE makes the over-spend cheap: one read runs, the next is refused, and the
    // child's findings follow. On a declared reader nothing should refuse its reads at all.
    let child = spawn_print(
        &home,
        &base_url,
        "00000000-0000-4000-8000-000000000727",
        &[("JACK_READ_BUDGET", "1")],
    );
    let (stdout, stderr) = finish(child);

    let states = subtask_states(&home);
    assert!(
        !states.is_empty(),
        "the declared-reader row must be on the graph: {states:?}\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !states
            .iter()
            .any(|(_, state)| *state == jack_graph::NodeState::Exhausted),
        "a declared reader that spent past its read budget must not end Exhausted — it made no edit \
         because it declared none: {states:?}\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !states
            .iter()
            .any(|(_, state)| *state == jack_graph::NodeState::Blocked),
        "and it must not be failed for having no edit: {states:?}\nstdout={stdout}\nstderr={stderr}"
    );

    // Its findings must reach the graph — as the subtask's observation, or at least the lead's next
    // request body. The findings are the whole product of a read-only audit.
    let stored = observations(&home);
    assert!(
        stored
            .iter()
            .any(|text| text.contains(DECLARED_READER_FINDINGS)),
        "the declared reader's findings must land as an observation: {stored:?}\nstdout={stdout}\nstderr={stderr}"
    );
}
