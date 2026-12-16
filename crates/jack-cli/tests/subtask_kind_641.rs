//! #641 end-to-end: a subtask written by the SHIPPED binary carries a code-assigned kind.
//!
//! The unit tests prove `SubtaskKind::assign` and prove `TodoWrite`'s write-through sets the field.
//! Neither proves the two are wired together **in the real process**: the write-through only runs
//! when a journal is installed, and `--invoke-tool` registers the journal-less `default_set()`, so a
//! single-tool call would exercise a path that never writes a graph at all. This test therefore
//! drives a real `--print` turn against a scripted gateway, over a scratch config home, and reads
//! the graph journal the session persisted.
//!
//! # Why these four items
//!
//! Four rules, not one: a `CHECK`, an `EDIT` by its own verb, an `INVESTIGATE` and an `ASK`. Two of
//! them (~check~, ~ask~) are NOT the residual, so a stubbed or partial `assign` cannot pass by
//! returning `investigate` for everything, and the `EDIT` item is worded so only rule 4's own
//! vocabulary reaches it. Each item's expected kind is asserted by name, so deleting the assignment
//! line, dropping a rule arm, or reordering two rules all surface as a wrong kind rather than as a
//! suspiciously plausible one.
//!
//! The kinds are asserted from the JOURNAL rather than from the tool's reply: the reply echoes the
//! list the model sent, while the journal is what a resumed session and #640's validation read.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The items the model writes, each paired with the kind its own wording must assign.
///
/// `check` and `ask` are deliberately not the rule-8 residual, and `edit` is reachable only through
/// rule 4's verb list, so no single rule can satisfy this table.
const ITEMS: [(&str, &str); 4] = [
    ("Run the acceptance script for #641", "check"),
    ("Edit the parser to accept a bare dash", "edit"),
    ("Grep for the caller of this field", "investigate"),
    ("Ask the user which crate owns this", "ask"),
];

const PROMPT: &str = "record the plan for #641";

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

/// A turn in which the model calls `TodoWrite` once with every witness item.
fn todo_turn() -> String {
    let todos: Vec<serde_json::Value> = ITEMS
        .iter()
        .map(|(content, _)| {
            serde_json::json!({
                "content": content,
                "status": "pending",
                "activeForm": format!("Working: {content}"),
            })
        })
        .collect();
    let input = serde_json::json!({ "todos": todos }).to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"todo-641\",\"name\":\"TodoWrite\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A loopback gateway: the FIRST request gets the `TodoWrite` turn, every later one plain text, so
/// the run cannot loop on tool calls. Returns the base URL and the request bodies it saw.
fn serve(first: String) -> (String, Arc<Mutex<Vec<String>>>) {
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
                log.lock().unwrap().push(body);
                if n == 0 {
                    respond(&mut sock, &first);
                } else {
                    respond(&mut sock, &sse_text("KIND-641-ACK"));
                }
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test scratch config home, trusted once so the turn is not refused by the workspace gate.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-kind-641-{}-{label}", std::process::id()));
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

#[test]
fn every_written_subtask_carries_a_kind_from_the_closed_set() {
    let home = scratch_home("assign");
    let (base_url, _bodies) = serve(todo_turn());
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            PROMPT,
            "--session-id",
            "64164164-6416-4641-8641-641641641641",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-641",
        ])
        .env("JACK_BASE_URL", &base_url)
        // The scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print");
    let stderr = String::from_utf8_lossy(&out.stderr);

    let journals = graph_journals(&home);
    assert_eq!(
        journals.len(),
        1,
        "one graph journal per session: {journals:?}\nstderr: {stderr}"
    );
    let graph = jack_graph::Journal::new(&journals[0])
        .replay()
        .unwrap_or_else(|err| panic!("the journal replays: {err}\nstderr: {stderr}"));

    // Index the written subtasks by content, so a missing or extra record is a distinct failure
    // from a wrong kind.
    //
    // Only `todo-` ids are counted. The graph pilot is ON by default, so the planner or the #612
    // pool may write `Subtask` nodes of their own (`plan-…` ids) and an exact count over ALL
    // subtasks would fail for a reason that has nothing to do with the write-through. `todo-` is
    // the only prefix `TodoWrite` mints, so it is exactly the set this test is about.
    let written: Vec<(String, Option<String>)> = graph
        .nodes()
        .filter(|node| node.kind == jack_graph::NodeKind::Subtask && node.id.starts_with("todo-"))
        .map(|node| {
            (
                node.fields["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                node.fields["kind"].as_str().map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        written.len(),
        ITEMS.len(),
        "every item is written, once: {written:?}"
    );

    let mut wrong = Vec::new();
    for (content, expected) in ITEMS {
        let actual = written
            .iter()
            .find(|(written_content, _)| written_content == content)
            .unwrap_or_else(|| panic!("{content:?} was never written: {written:?}"));
        match actual.1.as_deref() {
            Some(kind) if kind == expected => {}
            other => wrong.push(format!("{content:?}: expected {expected}, got {other:?}")),
        }
    }
    assert!(
        wrong.is_empty(),
        "every subtask must carry the kind its own wording assigns:\n{}\nwritten: {written:?}",
        wrong.join("\n")
    );
}
