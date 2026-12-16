//! #610 Stage 1: a killed session's TODO list survives, and the resumed lead reads it back.
//!
//! The Stage 1 criterion in RFC #609 §0 is "kill + restart mid-task resumes from the graph with
//! **zero transcript replay**, recovering at least the last committed observation". This test
//! witnesses the part the unit tests cannot: a REAL process death.
//!
//! Both arms drive the SHIPPED binary in two separate processes over one scratch config home:
//!
//! 1. **Process 1** (`--print`): the model calls `TodoWrite` with a two-item list, then the
//!    process is **SIGKILLed** while it is still running. A SIGKILL runs no destructor and gives
//!    the process no chance to flush, so anything the journal still holds afterwards was durable
//!    at append time — which is exactly the claim being made.
//! 2. **Process 2** (`--resume`): the FIRST request it sends must carry the restored list. The
//!    token is checked in the lead's request body rather than in a transcript, because "zero
//!    transcript replay" is the promise: if the list only arrived via replayed messages, the
//!    journal did nothing.
//!
//! Arm B is the control: the journal is deleted before the restart, so the same request carries
//! no list. Without it, arm A could pass on a transcript that happened to contain the items.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The two items the model writes in process 1. Distinctive so a transcript match cannot be
/// confused with the journal's.
const ITEM_ONE: &str = "GRAPH-610: wire the write-through";
const ITEM_TWO: &str = "GRAPH-610: prove the kill";

/// The prompt process 2 types. The lead's own request is the only one that carries it, so it is
/// what identifies the request under test among every request the resumed run makes.
const RESUME_PROMPT: &str = "what is left to do?";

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

/// A turn in which the model calls `TodoWrite` with the two witness items.
fn todo_turn() -> String {
    let input = serde_json::json!({
        "todos": [
            { "content": ITEM_ONE, "status": "completed", "activeForm": "Wiring the write-through" },
            { "content": ITEM_TWO, "status": "in_progress", "activeForm": "Proving the kill" }
        ]
    })
    .to_string();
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

/// A loopback gateway that records every request body and answers with a scripted SSE turn.
///
/// `first` is the turn the FIRST request gets (process 1's `TodoWrite` call). Every later request
/// is answered with plain text, so the run cannot loop on tool calls forever.
///
/// `hold_after_first` is slept BEFORE answering any later request. `write_then_kill` passes a long
/// hold so process 1 stays blocked in that second round trip and the SIGKILL is deterministic: the
/// `TodoWrite` append is already durable at that point, and without the hold the process finishes
/// the turn and exits 0 first, which races the kill and proved to be the flake CI hit at :235.
/// Process 2 (`--resume`) passes `Duration::ZERO` and never sees it.
fn serve(first: String, hold_after_first: Duration) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            let served = Arc::clone(&served);
            // The inner `move` closure owns everything it touches, so `first` would be moved on
            // its FIRST connection and the loop could never serve a second (E0382). Clone it per
            // connection: the fan-out is one SSE turn per request, so the copy is trivial.
            let first = first.clone();
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
                // here too. Answer it as JSON and keep it OUT of the `bodies` log, which is a
                // per-model-turn record — a judge body in it would sit where a turn is expected.
                // For the same reason it must not take a `served` index: that would answer the
                // first real turn with the ACK and leave `first` for a later one.
                if common::is_judge_request(&text) {
                    respond(&mut sock, "{}");
                    return;
                }
                let n = served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().unwrap().push(body);
                if n == 0 {
                    respond(&mut sock, &first);
                } else {
                    std::thread::sleep(hold_after_first);
                    respond(&mut sock, &sse_text("GRAPH-610-ACK"));
                }
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the turn is not refused by the workspace gate.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-graph-610-{}-{label}", std::process::id()));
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

fn spawn_print(home: &Path, base_url: &str, args: &[&str]) -> Child {
    spawn_print_env(home, base_url, args, &[])
}

/// [`spawn_print`] with extra environment, for an arm that needs its own switch pinned.
fn spawn_print_env(home: &Path, base_url: &str, args: &[&str], extra: &[(&str, &str)]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args(args)
        .env("JACK_BASE_URL", base_url)
        // #445: these scripted stubs have no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        // #652: the #612 worker pool is deliberately NOT pinned off here. Pinning its width to one
        // would disable the pool rather than shrink it, which is exactly the path this test now has
        // to tolerate: a ready subtask left `in_progress` by the killed process 1 can be claimed and
        // issue its own sub-agent model call before the lead's. The lead is found by the prompt this
        // test typed, so that traffic is absorbed — and keeping it is the point, because it is what
        // failed on `main` (job 265741).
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

/// Whether `path` replays to a graph where the in-progress item is actually **`Running`**.
///
/// This is deliberately the SAME read the resume performs, not a byte scan: `TodoWrite` appends
/// SEVERAL records per call and a `write_all` can be observed mid-line, so a substring test can be
/// true while the line it matched is a torn final line, which `Journal::replay` DROPS.
///
/// #246: both items merely being present is NOT enough to make the kill meaningful either.
/// `TodoWrite` appends the node records first and the `running` state after, so a kill in that
/// window leaves a row that is legitimately `Open` — which the reclaim then (correctly) leaves
/// alone, so the test failed for a race in the fixture rather than over the behaviour it pins.
/// Waiting for the state closes the window: the append contract makes a returned write durable,
/// and the state is what the reclaim keys off.
fn item_two_is_running(path: &Path) -> bool {
    let Ok(graph) = jack_graph::Journal::new(path).replay() else {
        return false;
    };
    let running = graph.nodes().any(|node| {
        node.kind == jack_graph::NodeKind::Subtask
            && node.fields["content"].as_str() == Some(ITEM_TWO)
            && graph.state(&node.id) == Some(jack_graph::NodeState::Running)
    });
    running
}

/// Process 1: drive a `TodoWrite` call, then SIGKILL the process as soon as the journal shows the
/// list. The kill is the test's whole point — a graceful exit would let the process flush on the
/// way out and prove nothing about durability at append time.
fn write_then_kill(home: &Path, session_id: &str) {
    let (base_url, _bodies) = serve(todo_turn(), Duration::from_secs(120));
    let mut child = spawn_print(
        home,
        &base_url,
        &[
            "--print",
            "record the plan for #610",
            "--session-id",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-610",
        ],
    );

    // Poll until the journal REPLAYS to a graph where the in-progress row is actually `Running`,
    // then kill immediately.
    //
    // Neither a bare sleep nor a byte scan will do. `Journal::append` holds the
    // `write_all`/`flush`/`sync_data`-before-return contract (`crates/jack-graph/src/lib.rs`), so
    // once a record's append has RETURNED the SIGKILL cannot lose it — the remaining question is
    // only whether the append happened at all, and whether the file is readable as a graph. The
    // replay answers both, and it is the same read the resume side performs.
    //
    // #246: the wait is on the STATE, not merely on both item contents. `TodoWrite` writes the node
    // records before the state, and a kill in that window leaves a row that is still legitimately
    // `Open` — which the reclaim leaves alone, so the test would fail over a race in the fixture
    // rather than over the behaviour it exists to pin.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut saw_item = false;
    while Instant::now() < deadline {
        if let Some(child_status) = child.try_wait().expect("try_wait") {
            panic!(
                "process 1 exited before the kill ({child_status:?}); the test means to SIGKILL it"
            );
        }
        if graph_journals(home)
            .iter()
            .any(|path| item_two_is_running(path))
        {
            saw_item = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // The kill happens whether or not the item was seen, so a failure reports which arm broke.
    let killed = child.kill();
    let _ = child.wait();
    assert!(killed.is_ok(), "SIGKILL the first process");
    assert!(
        saw_item,
        "the list never became a replayable graph record before the kill; the write-through did \
         not append"
    );
}

/// Process 2: resume and return the LEAD's first request body, plus every request the run made.
///
/// The lead's request is identified by the prompt this test typed, **not** by position. The resumed
/// run is not guaranteed to open with the lead's request: a journal that still holds a ready subtask
/// (`ITEM_TWO` is `in_progress`, and `ready_subtasks` filters only `done`/`exhausted`) is claimed by
/// the #612 worker pool, whose sub-agent child issues its own model call **before** the lead's first
/// one. Whether that child runs at all depends on whether the SIGKILLed process 1 had already
/// written its 90 s claim, so `rows[0]` is sometimes the child.
///
/// That is exactly what failed on `main` (pipeline 10871, job 265741): the offending body's only
/// user turn was `todo-6254335c2ac14af8-0` — `todo_id(ITEM_TWO)` — under the sub-agent system
/// prompt, with no lead history in it at all. Position was the race; the restore had run correctly.
///
/// `wait_with_output` is the signal this waits on: the process has exited, so every request it will
/// ever make has been SENT, and the selection below is over that set rather than a guess about
/// ordering. Sent is not quite the same as logged, though: `serve` pushes a body from its handler
/// thread, which can still be between reading the socket and taking the mutex when the process
/// exits. So the body is awaited rather than snapshotted once — a real condition with a deadline,
/// not a fixed delay.
fn resume_and_capture_first_request(home: &Path, session_id: &str) -> (String, Vec<String>) {
    let (base_url, bodies) = serve(sse_text("GRAPH-610-RESUMED"), Duration::ZERO);
    let out = spawn_print(
        home,
        &base_url,
        &[
            "--print",
            RESUME_PROMPT,
            "--resume",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-610",
        ],
    )
    .wait_with_output()
    .expect("run jack --print --resume");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Await the body instead of snapshotting once. `wait_with_output` proves every request was
    // SENT, but `serve` logs a body from its handler thread, which can still be between reading the
    // socket and taking the mutex when the child exits — so the parent can observe an empty (or
    // short) log for a request that really was made. This waits on that condition, not on a guess
    // about how long the log should take.
    let deadline = Instant::now() + Duration::from_secs(10);
    let rows = loop {
        let seen = bodies.lock().unwrap().clone();
        if seen.iter().any(|body| body.contains(RESUME_PROMPT)) || Instant::now() >= deadline {
            break seen;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        !rows.is_empty(),
        "the resumed run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    // The lead's own request is the only one carrying the typed prompt; a pool child's carries its
    // subtask id instead. Take the FIRST such body, which is the lead's first request — the one the
    // graph restore has to have reached.
    let first = rows
        .iter()
        .find(|body| body.contains(RESUME_PROMPT))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "the resumed run made {} request(s) but none was the lead's (no body carried the \
                 prompt {RESUME_PROMPT:?}), so the lead never ran. status: {:?}\nstderr: {stderr}\n\
                 bodies: {rows:?}",
                rows.len(),
                out.status
            )
        });
    (first, rows)
}

#[test]
fn a_killed_session_resumes_from_the_persisted_graph() {
    let home = scratch_home("arm-a");
    let session_id = "22222222-2222-4222-8222-222222222222";
    write_then_kill(&home, session_id);

    // The kill happened, so the journal on disk IS the durability witness — check it before the
    // restart, exactly as the report-restart test checks the log before resuming.
    let journals = graph_journals(&home);
    assert_eq!(
        journals.len(),
        1,
        "one graph journal per session: {journals:?}"
    );
    let journal_text = std::fs::read_to_string(&journals[0]).expect("read the graph journal");
    assert!(
        journal_text.contains(ITEM_ONE) && journal_text.contains(ITEM_TWO),
        "the list was not durable across the kill; journal: {journal_text}"
    );

    let (first, rows) = resume_and_capture_first_request(&home, session_id);
    // Key on the restored-note header, NOT on ITEM_TWO: the items also ride the replayed
    // transcript's own TodoWrite turn, so an ITEM_TWO check would pass on transcript replay alone —
    // the very thing this test exists to rule out. The header is only ever produced by the graph
    // restore.
    assert!(
        first.contains(jack_graph::RESTORED_TODOS_HEADER),
        "the resumed lead's first request carries no restored-list note, so the plan did not \
         survive the kill. request: {first}"
    );
    assert!(
        first.contains(ITEM_TWO),
        "the restored note is present but does not carry the killed session's list. request: {first}"
    );
    // #120: the row must not come back reported as LIVE. `TodoWrite` wrote ITEM_TWO `in_progress`,
    // so the journal says `running` — and the process that wrote that is the one just SIGKILLed.
    // A `~` marker would tell the resumed model the subtask is being worked on right now, and the
    // CAS would refuse it for the rest of a 90 s lease. The restore derives the stale state instead.
    //
    // #246: the derived state is `Paused` (marker `-`), not `Open` — listed to the model as
    // pending, but deliberately NOT offered to the frontier so it cannot start behind a new brief.
    // `an_interrupted_subtask_does_not_restart_until_resumed` is the arm that proves the second
    // half; this one keeps proving it is not reported live.
    let note_line = first
        .lines()
        .find(|line| line.contains(ITEM_TWO))
        .expect("the note carries the second item");
    assert!(
        note_line.contains("- [-]"),
        "the killed process's `in_progress` row came back as a live subtask; it must be Paused. \
         line: {note_line}"
    );
    // The note is a meta turn, so it must appear ONCE, not once per resume.
    let carrying = rows
        .iter()
        .filter(|body| body.contains(jack_graph::RESTORED_TODOS_HEADER))
        .count();
    assert_eq!(
        carrying, 1,
        "the restored list must ride exactly one request, not {}: {rows:?}",
        carrying
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// The control: with the journal removed, the same resume carries no list. Without this, arm A
/// could pass on a transcript that happened to retain the items.
#[test]
fn without_the_journal_the_resume_carries_no_list() {
    let home = scratch_home("arm-b");
    let session_id = "33333333-3333-4333-8333-333333333333";
    write_then_kill(&home, session_id);

    for path in graph_journals(&home) {
        std::fs::remove_file(&path).expect("delete the journal");
    }

    let (first, _rows) = resume_and_capture_first_request(&home, session_id);
    // The discriminator is the restored-note header, not ITEM_TWO. The items live in the replayed
    // transcript's TodoWrite turn, so `!first.contains(ITEM_TWO)` is unsatisfiable with the journal
    // deleted — it asserted transcript replay, not graph restore, and could never pass.
    assert!(
        !first.contains(jack_graph::RESTORED_TODOS_HEADER),
        "the journal is gone, so the resume must not claim to have restored the list. \
         request: {first}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// #120 criterion 1: a SECOND resume must still reclaim. The idempotency guard suppresses the
/// restored note once the transcript carries it — and the reclaim used to sit behind that guard, so
/// only the first resume ever swept. A row the second kill left `running` then survived: reported to
/// the model as live work, and CAS-refused for the rest of its lease.
///
/// The stale lease here is written EXPIRED with a LIVE pid (1), so the reclaim is proven to be
/// driven by the expiry rather than by a lazy `!pid_is_alive` check.
#[test]
fn a_second_resume_still_reclaims_a_stale_subtask() {
    let home = scratch_home("arm-c");
    let session_id = "44444444-4444-4444-8444-444444444444";
    write_then_kill(&home, session_id);

    // First resume: this is the one that carries the note, and the one a guard would let through.
    let (_first, _rows) = resume_and_capture_first_request(&home, session_id);

    let journal = graph_journals(&home).into_iter().next().expect("a journal");
    let graph = jack_graph::Journal::new(&journal).replay().expect("replay");
    let subtask = graph
        .nodes()
        .find(|node| {
            node.kind == jack_graph::NodeKind::Subtask
                && node.fields["content"].as_str() == Some(ITEM_TWO)
        })
        .map(|node| node.id.clone())
        .expect("the journalled second item");

    // Hold it again, as a killed worker would have: the state goes back to `running` and an
    // EXPIRED lease names a process that is still alive.
    jack_graph::Journal::new(&journal)
        .append(&jack_graph::GraphEvent::State {
            id: subtask.clone(),
            state: jack_graph::NodeState::Running,
            ts: 1,
        })
        .expect("mark the subtask running");
    let claims = jack_graph::claims::Claims::new(journal.with_extension("claims"));
    let stale = claims.path_for(&subtask);
    std::fs::create_dir_all(stale.parent().expect("claims dir")).expect("claims dir");
    std::fs::write(
        &stale,
        "{\"token\":\"dead\",\"pid\":1,\"expires_at_ms\":0}\n",
    )
    .expect("write the stale lease");

    // Count the records BEFORE the second resume. Neither "the state is paused" nor "the claim file
    // is gone" stays true for long — but neither can a later record ERASE an earlier one, so the
    // durable witness is a state RECORD for this subtask appearing after this point.
    let before = std::fs::read_to_string(&journal)
        .expect("journal")
        .lines()
        .count();

    // Second resume. The transcript already carries the note, so the guard fires; the reclaim must
    // still run and take the row off `running`.
    let (_second, _rows2) = resume_and_capture_first_request(&home, session_id);

    let text = std::fs::read_to_string(&journal).expect("journal after");
    // #246: the reclaim derives `paused` now (the default; JACK_RESUME_PLAN would make it `open`).
    // Either is a reclaim — what must NOT survive is `running`.
    let reclaimed = text
        .lines()
        .skip(before)
        .any(|line| line.contains(&subtask) && (line.contains("paused") || line.contains("open")));
    assert!(
        reclaimed,
        "the second resume skipped the reclaim, so a dead worker's row stayed live. Nothing was \
         re-opened; records written after the second resume:\n{}",
        text.lines().skip(before).collect::<Vec<_>>().join("\n")
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// Run a resume with a NEW brief and return every request body it sent.
///
/// `extra` is the env pin, so the same driver serves both arms below.
fn resume_with_new_brief(home: &Path, session_id: &str, extra: &[(&str, &str)]) -> Vec<String> {
    let (base_url, bodies) = serve(sse_text("GRAPH-610-RESUMED"), Duration::ZERO);
    let out = spawn_print_env(
        home,
        &base_url,
        &[
            "--print",
            RESUME_PROMPT,
            "--resume",
            session_id,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-610",
        ],
        extra,
    )
    .wait_with_output()
    .expect("run jack --print --resume");
    assert!(
        out.status.success(),
        "the resumed run failed: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    // Await the lead's body rather than snapshotting: the handler thread can still be between
    // reading the socket and logging when the child exits.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = bodies.lock().unwrap().clone();
        if seen.iter().any(|body| body.contains(RESUME_PROMPT)) || Instant::now() >= deadline {
            break seen;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// #246, the defect: after a resume the interrupted subtask must NOT run on its own.
///
/// The kill left ITEM_TWO `running`. Before this fix the reclaim returned it to `Open`, so the
/// frontier handed it to the pool on the first loop iteration — the recovered plan restarted in
/// the background AT THE SAME TIME as the brief the operator had just typed, and the two pushed
/// conflicting commits to one branch. It now derives `Paused`, which the frontier skips.
///
/// A pool child's request is identified by the SUB-AGENT system prompt, not by the item content:
/// the item content also rides the lead's own request inside the restored note, so content alone
/// cannot tell them apart. `You are a sub-agent of Jack` is written only into a child's system
/// block, so a body carrying it is a subtask that actually started.
///
/// Arm B is the control. Without it, arm A would pass just as well if the pool could never start
/// here at all — the assertion has to be shown able to fire.
#[test]
fn an_interrupted_subtask_does_not_restart_until_resumed() {
    fn children(rows: &[String]) -> usize {
        // The sub-agent system prompt alone is not enough: the lead's own system prompt carries the
        // same wording, so it would count the lead too. A child is the one that carries the
        // sub-agent block and does NOT carry the prompt the operator typed.
        rows.iter()
            .filter(|b| b.contains("You are a sub-agent of Jack") && !b.contains(RESUME_PROMPT))
            .count()
    }

    let home = scratch_home("arm-d");
    let session_id = "55555555-5555-4555-8555-555555555555";
    write_then_kill(&home, session_id);

    // Arm A — the default: paused, so no child may speak.
    let rows = resume_with_new_brief(&home, session_id, &[]);
    assert_eq!(
        children(&rows),
        0,
        "the interrupted subtask restarted on its own behind the new brief, so a recovered plan \
         runs in parallel with what was just asked for"
    );

    // The lead itself must still have run — otherwise "no children" could just mean "nothing ran".
    assert!(
        rows.iter().any(|body| body.contains(RESUME_PROMPT)),
        "the lead never made its first request, so the arm proves nothing: {rows:?}"
    );

    // Arm B — the control: `JACK_RESUME_PLAN=1` asks for the plan to be continued, and the row
    // comes back `Open`, so a child must now appear.
    let rows_b = resume_with_new_brief(&home, session_id, &[("JACK_RESUME_PLAN", "1")]);
    assert!(
        children(&rows_b) > 0,
        "with JACK_RESUME_PLAN=1 the paused row was never resumed, so arm A could be passing on a \
         pool that simply cannot run here: {:?}",
        rows_b
            .iter()
            .map(|b| &b[..b.len().min(160)])
            .collect::<Vec<_>>()
    );

    let _ = std::fs::remove_dir_all(&home);
}
