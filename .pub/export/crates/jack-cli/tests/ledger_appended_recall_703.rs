//! #703 — the appended memory block is priced as **recall**, witnessed through the SHIPPED binary.
//!
//! The defect this closes is a billing one. `#675`'s ledger priced the memory block that the
//! **fold** builds (`shape_request_inner`), but the read side appends a *second* kind of block on
//! every request — the `<mid-turn-recall>` memo, and the `<memory>` tier delta — and nothing priced
//! it. So a non-folded request that carried a real SAGE recall reported `recall: 0` and the same
//! tokens under `other`, which is a measurement that says the attach point did nothing.
//!
//! The unit tests cannot see this: the bug is in the seam between assembly and the snapshot, and
//! only the binary runs the real one. So this file drives `-p` against a scripted provider, with a
//! seeded dynmem store whose chunk shares a token with the scripted tool output — the same
//! construction `memory_prefetch_699.rs` uses, and for the same reason: an empty attachment would
//! make `recall > 0` unprovable rather than true.
//!
//! What is asserted, all three together, because each alone is vacuous:
//!
//! 1. a request **did** carry a `<mid-turn-recall>` block (so the amount below is about real bytes);
//! 2. a ledger row reports `recall > 0` (the fix);
//! 3. that row is `folded: false` (so it is the non-folded path this issue names, not a fold).
//!
//! `live-transport` is required: without it the binary has no provider and `-p` cannot run.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The store chunk and the tool output share this word, so the mid-turn cue actually recalls it.
const SHARED_TOKEN: &str = "gizmo";

/// How many tool rounds the script plays before the text turn that ends the run.
///
/// Three, not ten: the point is a NON-folded request, so the transcript must stay far below the
/// fold budget. One round would leave the cue too short to recall (`MID_TURN_MIN_CUE_CHARS`); three
/// gives the memo a cue that changes between rounds without any history worth folding.
const ROUNDS: usize = 3;

/// A fresh scratch dir per run, so no two runs can see each other's store or ledger.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-703-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The byte offset of `needle` in `hay`, or `None`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Read one whole HTTP request off the socket and return its BODY — what the model would see.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return buf[sep + 4..sep + 4 + need].to_vec();
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// The SSE body for one scripted assistant round: `Bash` for every round but the last, which is the
/// plain text turn that ends the run. Each command prints [`SHARED_TOKEN`] so the mid-turn cue
/// carries it, and a round-unique word so the cue materially changes between rounds.
fn scripted_round(n: usize) -> String {
    if n >= ROUNDS {
        return text_sse("LEDGER-703: done.");
    }
    let command =
        format!("for i in 1 2 3 4; do echo '{SHARED_TOKEN}-calibration round-{n} offset-$i'; done");
    let input =
        serde_json::json!({ "command": command, "description": format!("round {n}") }).to_string();
    let input_json = serde_json::to_string(&input).expect("partial_json is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-703-{n}\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// The SSE body for a plain text assistant turn (the one that ends the run).
fn text_sse(reply: &str) -> String {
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

/// A scripted provider that records every request body and answers with the round of the same index.
fn recording_provider() -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted provider");
    let addr = listener.local_addr().expect("scripted provider addr");
    let records: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&records);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                let body = read_request_body(&mut sock);
                // #838: the judge rides this stub's own base URL when no judge URL is named, so
                // its POST arrives here too. Answer it as JSON and do NOT record it — the round is
                // chosen by recorded index, so a counted judge body fires every arm one turn early.
                if body.trim_ascii_start().starts_with(b"{")
                    && !String::from_utf8_lossy(&body).contains("\"messages\"")
                {
                    let r = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(r);
                    let _ = sock.flush();
                    return;
                }
                let n = {
                    let mut all = sink.lock().expect("recording mutex");
                    all.push(body);
                    all.len() - 1
                };
                let reply = scripted_round(n);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), records)
}

/// A per-run scratch config home, removed on the panic path too, so a failed test leaves nothing.
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Create a trusted scratch home and seed its dynmem store with one chunk that shares
/// [`SHARED_TOKEN`] with the scripted tool output.
///
/// Seeded as a `chunks.jsonl` row in the shape the store itself writes, stamped with THIS run's
/// session id (the store is session-scoped by default), so the recall is non-empty and the block
/// priced by the ledger is a real one.
fn seeded_home(name: &str, session: &str) -> ScratchHome {
    let dir = scratch(name);
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");

    let store = dir.join("dynmem");
    std::fs::create_dir_all(&store).expect("create the dynmem store");
    let row = serde_json::json!({
        "id": format!("{session}:seeded703"),
        "text": format!(
            "{SHARED_TOKEN} calibration notes: the fixture rig reads gizmo offsets in millimetres \
             and the earlier run had them in inches"
        ),
        "vec": [],
        "meta": { "sessionId": session },
    });
    std::fs::write(store.join("chunks.jsonl"), format!("{row}\n")).expect("seed the dynmem store");
    ScratchHome { path: dir }
}

/// Drive one headless run and return its recorded request bodies, the ledger lines, and the run's
/// config home path (the caller reads nothing else, but a failure message benefits from it).
fn run_once(name: &str, session: &str) -> (Vec<Vec<u8>>, Vec<String>) {
    let home = seeded_home(name, session);
    let (base_url, records) = recording_provider();

    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "calibrate the gizmo fixture rig",
            "--output-format",
            "stream-json",
            "--session-id",
            session,
            "--permission-mode",
            "bypassPermissions",
            "--max-turns",
            "20",
            "--model",
            "stub-703",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The scripted provider has no judge, so the shipped gate default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        // No SAGE node and no remote embedder: the recall is an in-memory keyword pass over the
        // seeded store. A live node would make the recall depend on what it happened to remember.
        .env_remove("JACK_SAGE_URL")
        .env_remove("JACK_EMBED_URL")
        // The ledger is default-ON, but an operator's own `JACK_TOKEN_LEDGER=0` in the environment
        // would turn the very sink this test reads off, and the test would then fail for a reason
        // that has nothing to do with the code under test.
        .env_remove("JACK_TOKEN_LEDGER")
        .current_dir(&home.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the scripted session");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        match child.try_wait().expect("poll the scripted session") {
            Some(_) => break,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    let out = child.wait_with_output().expect("collect the run output");
    let all = records.lock().expect("recording mutex").clone();

    let ledger = home.path.join("ledger").join(format!("{session}.jsonl"));
    let text = std::fs::read_to_string(&ledger).unwrap_or_default();
    assert!(
        !text.is_empty(),
        "no ledger was written at {} — the run wrote none, so nothing can be priced. status: {:?}\
         \nstderr: {}\nrequests: {}",
        ledger.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr),
        all.len()
    );
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    (all, lines)
}

/// The one test this file exists for.
///
/// Three findings must hold together; any one alone would pass on a build that measures nothing.
#[test]
fn a_non_folded_request_with_an_appended_memory_block_reports_recall() {
    const SESSION: &str = "70370370-3703-4703-8703-703703703703";

    let (requests, lines) = run_once("priced", SESSION);

    // ---- 1. A request actually carried the appended block --------------------------------
    let carried = requests
        .iter()
        .filter(|body| find(body, b"<mid-turn-recall>").is_some())
        .count();
    assert!(
        carried > 0,
        "no request carried a <mid-turn-recall> block, so the amount below would be asserted about \
         text that never reached the wire. The seeded chunk or the scripted tool output is not \
         reaching the recall.\n\nrequests:\n{}",
        requests
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );

    // ---- 2 and 3. A ledger row prices it, on the NON-folded path -------------------------
    let rows: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("each ledger line is one JSON object"))
        .collect();
    let priced: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|row| row["recall"].as_u64().unwrap_or(0) > 0)
        .collect();
    assert!(
        !priced.is_empty(),
        "no ledger row reported recall>0, so the appended <mid-turn-recall> block was never counted \
         as recall — it fell into `other`, which is the #703 defect. Rows:\n{}",
        lines.join("\n")
    );
    for row in &priced {
        assert_eq!(
            row["folded"], false,
            "the row that prices the appended block must be the NON-folded path this issue names, \
             not a fold: {row}"
        );
    }

    // The witness, printed rather than inferred from green: the block, and the row that priced it.
    let example = priced[0];
    eprintln!(
        "WITNESS #703: requests={} carried_block={carried} rows={} priced_rows={} \
         first priced row: {example}",
        requests.len(),
        rows.len(),
        priced.len(),
    );
}
