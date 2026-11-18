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
        let mut served = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            // The inner `move` closure owns everything it touches, so `first` would be moved on
            // its FIRST connection and the loop could never serve a second (E0382). Clone it per
            // connection: the fan-out is one SSE turn per request, so the copy is trivial.
            let first = first.clone();
            let n = served;
            served += 1;
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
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
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .env("JACK_BASE_URL", base_url)
        // #445: these scripted stubs have no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack --print")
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

    // Poll for the journal to appear with the second item in it, then kill immediately. The
    // journal's own `sync_data`-before-return contract means its presence implies durability; this
    // wait is only for the append to have happened at all.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut saw_item = false;
    while Instant::now() < deadline {
        if let Some(child_status) = child.try_wait().expect("try_wait") {
            panic!(
                "process 1 exited before the kill ({child_status:?}); the test means to SIGKILL it"
            );
        }
        let journals = graph_journals(home);
        if journals.iter().any(|path| {
            std::fs::read_to_string(path)
                .map(|text| text.contains(ITEM_TWO))
                .unwrap_or(false)
        }) {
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
        "the list never reached the journal before the kill; the write-through did not append"
    );
}

/// Process 2: resume and return the FIRST request body it sends.
fn resume_and_capture_first_request(home: &Path, session_id: &str) -> (String, Vec<String>) {
    let (base_url, bodies) = serve(sse_text("GRAPH-610-RESUMED"), Duration::ZERO);
    let out = spawn_print(
        home,
        &base_url,
        &[
            "--print",
            "what is left to do?",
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
    let rows = bodies.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "the resumed run made no request. status: {:?}\nstderr: {stderr}",
        out.status
    );
    (rows[0].clone(), rows)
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
