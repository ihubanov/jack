//! #699 stage 2 — the memory hot set, witnessed through the SHIPPED binary.
//!
//! The unit tests in `jack-dynmem` prove the set's arithmetic (reuse, replacement, the write epoch,
//! the TTL, the turn boundary, the coverage floor). They cannot prove the things stage 2 actually
//! claims about the *binary*:
//!
//! 1. **The switch arms it.** With `JACK_MEMORY_HOTSET=1` the run emits `jack-hotset: recall …
//!    result=hit`; with it unset it emits no `jack-hotset:` line at all. The OFF arm is the pre-#699
//!    path, so a single line there means the switch is not the control it claims to be.
//! 2. **A different cue is answered from the warm set.** Every scripted round after the first has a
//!    *different* cue text (`round-1` → `round-2`) over the *same* subject tokens. The synchronous
//!    search would run again for each; a hit proves the request was answered from what recall had
//!    already returned this turn.
//! 3. **It is real recalled memory, not something invented.** The hit's `ids=` must name the seeded
//!    chunk, and the block the model receives must contain its text. A hit quoting an id recall
//!    never produced would be a fabricated memory — the one failure worse than a miss.
//!
//! Everything external is a stand-in: a loopback provider that records each request body and plays
//! a script of `Bash` rounds, and a seeded dynmem store whose chunk shares subject tokens with the
//! tool output so the recall — and therefore the set — is non-empty.
//!
//! `live-transport` is required: without it the binary has no provider and `-p` cannot run.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The witness head written by `Agent::admit_hot_set`. Matched on the stable head only, so a change
/// to the stamp formatting cannot quietly make this test vacuous.
const HOTSET_HEAD: &str = "jack-hotset: recall";

/// How many tool rounds the script plays before the text turn that ends the run. One round cannot
/// show reuse (nothing was filled yet); several make "a different cue was served" observable.
const ROUNDS: usize = 8;

/// A word the seeded chunk and the tool output SHARE. Without an overlap the recall is empty, the
/// set is never filled, and "a hit" would be unreachable — a green test proving nothing.
const SHARED_TOKEN: &str = "gizmo";

/// A fresh scratch directory per run.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("jack-699s2-{name}-{}-{nanos}", std::process::id()));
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

/// Read one whole HTTP request off the socket and return its BODY.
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

/// The SSE body for one scripted assistant round: `Bash` until the last, which ends the run.
///
/// Every round prints the same *subject* words with a round-unique number, so the cue TEXT changes
/// between rounds (defeating the cue-unchanged latch, which is what forces a decision) while the
/// subject it is about does not change much — which is exactly the case a hot set exists for.
fn scripted_round(n: usize) -> String {
    if n >= ROUNDS {
        return text_sse("MEMORY-699-S2: done.");
    }
    let command = format!(
        "for i in 1 2 3 4 5 6; do echo '{SHARED_TOKEN}-calibration round-{n} offset-$i'; done"
    );
    let input =
        serde_json::json!({ "command": command, "description": format!("round {n}") }).to_string();
    let input_json = serde_json::to_string(&input).expect("partial_json is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-699s2-{n}\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A per-run scratch config home, removed on the panic path too, so a failed or killed test leaves
/// no directory behind (#644).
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
/// Seeded as a raw `chunks.jsonl` row rather than through the store's API: the subject here is the
/// hot set's reuse of what recall returns, so the store only has to be non-empty and recallable.
/// `sessionId` is the run's own id — the store is session-scoped, so a chunk stamped otherwise
/// would be invisible and every hit would be unreachable.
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
        "id": format!("{session}:seeded699s2"),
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

/// Drive one headless run with the hot set at `switch` and return the recorded request bodies plus
/// the debug log. Everything except that one variable is identical between the arms.
fn run_once(name: &str, session: &str, switch: Option<&str>) -> (Vec<Vec<u8>>, String) {
    let home = seeded_home(name, session);
    let (base_url, records) = recording_provider();
    let debug_path = home.path.join("debug.txt");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        "calibrate the gizmo fixture rig",
        "--output-format",
        "stream-json",
        "--session-id",
        session,
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "40",
        "--model",
        "stub-699s2",
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ])
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    // No SAGE node and no remote embedder: the recall is an in-memory keyword pass over the seeded
    // store, so the two arms cannot differ by what a node happened to remember.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    // Stage 1's prefetch would answer the SAME-cue case and muddy which stage produced a hit.
    // Spelled `0`: prefetch is promoted by #76, so removing the variable leaves it ON and stage 1
    // takes the same-cue request before the hot set ever sees it.
    .env("JACK_MEMORY_PREFETCH", "0")
    // #711 S2 OWNS the hot set when it is armed, and it is promoted by #76 — so a removed switch
    // here hands the set to the companion duty, which returns on the `Some(duty)` branch BEFORE
    // `jack-hotset:` is ever logged. The test's subject is the private #699 set, so the sibling has
    // to be spelled off (all four, since any of them arms the bus that carries the duty).
    .env("JACK_COMPANION_MEMORY", "0")
    .env("JACK_COMPANION", "0")
    .env("JACK_COMPANION_STEER", "0")
    .env("JACK_COMPANION_INTERRUPT", "0")
    .current_dir(&home.path)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    match switch {
        Some(value) => {
            cmd.env("JACK_MEMORY_HOTSET", value);
        }
        // Explicitly UNSET rather than merely not set by this call: a `JACK_MEMORY_HOTSET` in the
        // operator's own environment would turn the control arm into the treatment arm.
        None => {
            cmd.env_remove("JACK_MEMORY_HOTSET");
        }
    }
    let mut child = cmd.spawn().expect("spawn the scripted session");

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
    let log = std::fs::read_to_string(&debug_path).unwrap_or_default();
    assert!(
        all.len() > ROUNDS,
        "the run produced {} request(s); more than {ROUNDS} are needed for a cue change to happen \
         after the set was filled.\nstatus: {:?}\nstderr: {}\nlog:\n{log}",
        all.len(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (all, log)
}

/// The hot-set witness lines in a debug log, in file order.
fn hotset_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|l| l.contains(HOTSET_HEAD))
        .map(|l| l.to_string())
        .collect()
}

/// The `<mid-turn-recall>` block exactly as it appears in one recorded body, if it has one.
///
/// Returned as the ESCAPED bytes, because that is what the model receives — "the same block" means
/// the same bytes on the wire.
fn mid_turn_block(body: &[u8]) -> Option<String> {
    let at = find(body, b"<mid-turn-recall>")?;
    let mut backslashes = 0usize;
    for (i, byte) in body[at..].iter().enumerate() {
        match byte {
            b'\\' => backslashes += 1,
            b'"' if backslashes % 2 == 0 => {
                return Some(String::from_utf8_lossy(&body[at..at + i]).into_owned());
            }
            _ => backslashes = 0,
        }
    }
    None
}

/// The one test this file exists for.
///
/// #699 stage 2 claims that behind `JACK_MEMORY_HOTSET` (on by default since #76; the tests set it
/// explicitly where they want the off arm) a turn keeps a warm,
/// re-scored set of what recall already returned, and answers a **different** cue inside the same
/// turn from it instead of paying the search again — and that what it injects is real recalled
/// memory, never anything recall did not produce.
///
/// The three assertions map one-to-one onto that: the line must exist only in the ON arm, it must
/// say `result=hit`, and its ids and the block on the wire must carry the seeded chunk.
#[test]
fn the_hot_set_arms_the_binary_and_answers_a_different_cue() {
    const SESSION: &str = "69999999-6999-4999-8999-699999999999";

    // #76: the switch is on by default, so the control arm must spell the opt-out — `None` would
    // now be the treatment arm.
    let (off_requests, off_log) = run_once("off", SESSION, Some("0"));
    let (on_requests, on_log) = run_once("on", SESSION, Some("1"));

    // ---- 1. The switch is the control --------------------------------------------------------
    let off_lines = hotset_lines(&off_log);
    assert!(
        off_lines.is_empty(),
        "with JACK_MEMORY_HOTSET=0 the hot set must be silent — it emitted {off_lines:?}. The \
         OFF arm is the pre-#699 path, so even one line here means the switch is not the control it \
         claims to be.\nlog:\n{off_log}"
    );

    let on_lines = hotset_lines(&on_log);
    assert!(
        !on_lines.is_empty(),
        "with JACK_MEMORY_HOTSET=1 the hot set emitted no line at all, so the binary never armed it \
         (`with_memory_hotset` has to be called by the CLI, and `JACK_MEMORY_HOTSET` must resolve at \
         construction). Every request was built by the synchronous path.\nlog:\n{on_log}"
    );

    // ---- 2. A hit happened, i.e. a different cue was answered from the warm set ----------------
    let hits: Vec<String> = on_lines
        .iter()
        .filter(|l| l.contains("result=hit"))
        .cloned()
        .collect();
    assert!(
        !hits.is_empty(),
        "the hot set ran but never ADMITTED an answer (lines: {on_lines:?}). A run whose lines are \
         all `no-match`/`written`/`stale` is a set that costs the work of filling and returns \
         nothing — `result=hit` is the whole claim of stage 2."
    );

    // ---- 3. What a hit injects is real recalled memory ----------------------------------------
    let seeded_id = format!("{SESSION}:seeded699s2");
    let quoted = hits.iter().filter(|l| l.contains(&seeded_id)).count();
    assert!(
        quoted > 0,
        "no `result=hit` line names the seeded chunk `{seeded_id}` (hit lines: {hits:?}). A hit that \
         quotes ids recall never produced would be a fabricated memory — worse than a miss.\nlog:\n{on_log}"
    );

    // The block on the wire must carry the seeded text, not merely the id in the log: the log is a
    // claim about the request, and this checks the request.
    let carried = on_requests
        .iter()
        .filter_map(|body| mid_turn_block(body))
        .find(|block| block.contains(SHARED_TOKEN))
        .expect(
            "no request in the ON arm carried a <mid-turn-recall> block containing the seeded \
             chunk's own words, so whatever the hit admitted never reached the model",
        );

    // The OFF arm must also have carried a block, or \"unchanged\" would be comparing two nothings.
    let off_carried = off_requests
        .iter()
        .filter_map(|body| mid_turn_block(body))
        .any(|block| block.contains(SHARED_TOKEN));
    assert!(
        off_carried,
        "the OFF arm never carried the seeded memory either, so the ON arm proves nothing about \
         reuse of a recall — recall was simply empty in both arms.\nOFF log:\n{off_log}"
    );

    let first_hit = hits.first().cloned().unwrap_or_default();
    eprintln!(
        "WITNESS #699 stage-2: off_lines={} on_lines={} hits={} requests off/on={}/{}\n\
         first hit line: {first_hit}\n\
         block on the wire (ON arm):\n{carried}",
        off_lines.len(),
        on_lines.len(),
        hits.len(),
        off_requests.len(),
        on_requests.len()
    );
}
