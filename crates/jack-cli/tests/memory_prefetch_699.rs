//! #699 stage 1 — the memory prefetch, witnessed through the SHIPPED binary.
//!
//! The unit tests in `jack-core` prove the slot's logic (hit, stale, other-cue, miss, fallback) on
//! a synthetic `RecallDeps`. They cannot prove the thing this stage actually claims: that the
//! **binary** arms the prefetch, that a real recall runs on a real thread at the round boundary,
//! and that the request that follows carries the SAME memory block either way.
//!
//! WHY THE EQUALITY IS THE CONTRACT. Stage 1 is latency-only by design: same cue, same anchors,
//! same deps, same options, so a prefetched answer and a synchronous one are the same answer. A
//! test that only checked "the switch does something" would pass on a build that silently changed
//! what memory reaches the model. So the read-out is a PAIR of runs over the same scripted
//! transcript — switch off, then switch on — and the assertion is that EVERY corresponding request
//! is byte-identical in the block it carries. The prefetch line is the second half: with the switch
//! on the log must show `result=hit` (the produce ran off the assembly path and was admitted), and
//! with it off the line must be ABSENT entirely ("nothing changes" has to hold on the log too, not
//! only on the wire).
//!
//! THE WITNESS IS THE LOG LINE, not a green test. The read-out prints the hit line and the block it
//! admitted, so a run that passes because no request ever carried a block is visible to the
//! operator rather than inferable from green.
//!
//! Everything here is a stand-in for the two external services: a loopback provider that records
//! every request body and plays a script of [`ROUNDS`] `Bash` calls followed by the text turn that
//! ends the run, and a seeded dynmem store whose one chunk shares tokens with the tool output so the
//! recall is NON-EMPTY and the block compared is a real `<mid-turn-recall>`, not an empty string.
//!
//! `live-transport` is required: without it the binary has no provider at all and `-p` cannot run.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The debug line the prefetch's activation witness writes (`companion_witness` in
/// `crates/jack-core/src/agent.rs`). Matched on the stable head only, so a change to the stamp
/// formatting cannot quietly make this test vacuous: a run that stops emitting the line must fail
/// here rather than pass on a technicality.
const PREFETCH_HEAD: &str = "jack-prefetch: recall";

/// A fresh scratch config home per run: the store, the debug file and the workspace all live here,
/// so no two runs of this file can see each other's memory.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-699-{name}-{}-{nanos}", std::process::id()));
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

/// Read one whole HTTP request off the socket and return its BODY — what the model would see, and
/// therefore what the two arms are compared on. A `Content-Length` that never arrives leaves the
/// read short: the caller then compares what was actually sent rather than a fabricated length.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    // Keep reading until the WHOLE body is in hand. A single `read` may deliver half a header block
    // or half a body, and bailing on the first partial read would compare truncated prefixes — the
    // one failure mode this file cannot afford, because two truncations of equal length compare
    // equal by accident.
    loop {
        // The separator and the declared length decide whether the body is complete; both are
        // recomputed each pass because the header may only now have arrived. The only exit from
        // this scan that carries data is the early `return`, so the loop needs no flag.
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

/// How many tool rounds the script plays before the text turn that ends the run.
///
/// This is the number of INDEPENDENT launch events, and the hit is a race: the worker must publish
/// before the next request asks. One round would make the witness a coin flip reported as a verdict.
/// Ten rounds make "no hit at all" vanishingly unlikely while keeping the transcript far below the
/// fold budget — a folded transcript would drop the very block this file compares (the #201
/// no-duplication rule drops items the cached prefix already carries), so length here would defeat
/// the equality half of the test.
const ROUNDS: usize = 10;

/// A word the seeded chunk and the tool output SHARE. Without an overlap the recall is empty, and
/// an empty `<mid-turn-recall>` would make "the same block" a comparison between two nothings —
/// the exact vacuous-green shape this file exists to avoid.
const SHARED_TOKEN: &str = "gizmo";

/// The SSE body for one scripted assistant round: `Bash` for every round but the last, which is
/// the plain text turn that ends the run. Each command prints [`SHARED_TOKEN`] so the mid-turn cue
/// carries it, and a round-unique word so the cue materially changes between rounds.
fn scripted_round(n: usize) -> String {
    if n >= ROUNDS {
        return text_sse("MEMORY-699: done.");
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
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-699-{n}\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A scripted provider that records every request body and answers with the round of the same
/// index. Both arms run the SAME script, so their request sequences are comparable position by
/// position — which is what makes "the same memory block" a like-for-like comparison rather than
/// two runs that happened to differ elsewhere.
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

/// Create a trusted scratch home under `name`, seeding its dynmem store with one chunk that shares
/// [`SHARED_TOKEN`] with the scripted tool output.
///
/// The chunk is written as a `chunks.jsonl` row in the shape the store itself writes (`RowOut` in
/// `crates/jack-dynmem/src/vector.rs`: `{"id","text","vec"[,"model"]…[,"meta"]}`), NOT through the
/// store's own API. That is deliberate: seeding through `DynmemStore::record` would prove the
/// write seam, which is not what this test is about — the subject is whether the READ that already
/// exists is moved off the assembly path, so the store only has to be non-empty and recallable.
///
/// `sessionId` in the chunk's `meta` is the run's own session id: the store is session-scoped by
/// default (`RecallScope::session`), so a chunk stamped with any other session is invisible to the
/// fold and the recall would come back empty — which would make the block comparison vacuous.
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
        "id": format!("{session}:seeded699"),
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

/// Drive one headless run with the prefetch at `switch` (`Some("1")` or `None`) and return the
/// recorded request bodies plus the debug log.
///
/// Everything except that one variable is identical between the arms — same script, same seeded
/// store, same session id, same flags — because the claim under test is that the switch changes
/// *when* the recall runs and nothing else. The judge is pinned to a stub that is never meant to be
/// consulted: with it unreachable no pins are judged, so the only memory block in either request is
/// the one this test is comparing.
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
        "stub-699",
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ])
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    // No SAGE node and no remote embedder: both tiers are opt-in, and with neither configured the
    // recall is an in-memory keyword pass over the seeded store. That is deliberate — a live node
    // would make the two arms differ by what it happened to remember, and a remote embedder would
    // put a network timeout inside the very race this test measures.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    // #76 promoted `JACK_MEMORY_HOTSET` to default-ON, and stage 2 ANSWERS the recall before the
    // prefetch slot is ever read (`admit_hot_set` returns true and the reader returns). Left on, the
    // warm set answered 10 of 11 recalls and stage 1 was never exercised at all — stage 1's own A/B
    // has to decline stage 2 in BOTH arms, or it silently measures nothing.
    .env("JACK_MEMORY_HOTSET", "0")
    // …and #711's companion memory DUTY answers through the same slot (`hotset_live` is satisfied by
    // `JACK_COMPANION_MEMORY` alone, which #76 also promoted). Declining the hot set switch without
    // this one still leaves the warm set live.
    .env("JACK_COMPANION_MEMORY", "0")
    .current_dir(&home.path)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    match switch {
        Some(value) => {
            cmd.env("JACK_MEMORY_PREFETCH", value);
        }
        // Explicitly UNSET rather than merely not set by this call: a `JACK_MEMORY_PREFETCH` in the
        // operator's own environment would otherwise turn the control arm into the treatment arm,
        // and the difference being measured would vanish while the test still passed.
        // The OFF arm declines EXPLICITLY, and #76 is why it can no longer be `env_remove`: the
        // switch was promoted, so an UNSET value now means ON and the control arm silently became
        // the treatment arm — the difference measured vanished while "with the switch off this line
        // must not appear" failed on a `result=fallback` line. A falsy spelling keeps it the
        // pre-#699 path whatever the operator's own environment says.
        None => {
            cmd.env("JACK_MEMORY_PREFETCH", "0");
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
        "the run produced {} request(s); more than {ROUNDS} are needed for the round boundary to \
         have been crossed.\nstatus: {:?}\nstderr: {}\nlog:\n{log}",
        all.len(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (all, log)
}

/// The prefetch lines in a debug log, in file order.
fn prefetch_lines(log: &str) -> Vec<&str> {
    log.lines().filter(|l| l.contains(PREFETCH_HEAD)).collect()
}

/// The `<mid-turn-recall>` block exactly as it appears in one recorded body, if it has one.
///
/// The body is JSON, so the block is found by its opening tag and taken to the end of the string
/// that carries it. Returning the ESCAPED bytes is the point: they are what the model receives, so
/// "the same block" means the same bytes on the wire rather than the same text after a round trip
/// through another parser.
fn mid_turn_block(body: &[u8]) -> Option<String> {
    let at = find(body, b"<mid-turn-recall>")?;
    // Walk to the closing quote of the JSON string that carries the block. The walk skips an
    // ESCAPED quote (`\"`), because a backslash in the text would otherwise end the scan early and
    // compare two truncated prefixes — equal by accident, which is the one failure this test must
    // not have. An even run of backslashes means the quote is a real terminator.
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
/// #699 stage 1 claims exactly two things at once, and each is worthless without the other:
///
/// 1. **Quality is unchanged.** The request that follows a tool round carries the same
///    `<mid-turn-recall>` block whichever way the recall was produced. So the two runs are compared
///    request by request, and every request that carries a block in the OFF arm must carry the
///    identical bytes in the ON arm.
/// 2. **The produce left the assembly path.** With the switch on, the debug log must show a
///    `result=hit`: an answer produced on the worker and admitted at the slot, with `t0`/`t1`
///    filled (the produce's own timestamps) and `t2` after them (the reader's). With the switch off
///    the line must not appear AT ALL — "nothing changes" has to be true of the log, not only of the
///    wire, or a dead prefetch and a working one would be indistinguishable on an operator's
///    machine (the #690 lesson).
///
/// The read-out is printed, not merely asserted: a hit line quoting the stamps, and the block it
/// admitted, so the operator can see the produce actually ran rather than inferring it from green.
#[test]
fn the_prefetch_arms_the_binary_and_the_request_is_unchanged() {
    const SESSION: &str = "69969969-6996-4699-8699-699699699699";

    let (off_requests, off_log) = run_once("off", SESSION, None);
    let (on_requests, on_log) = run_once("on", SESSION, Some("1"));

    // ---- 2. The activation witness, before any number counts --------------------------------
    let off_lines = prefetch_lines(&off_log);
    assert!(
        off_lines.is_empty(),
        "with JACK_MEMORY_PREFETCH unset the prefetch must be silent — it emitted {off_lines:?}. \
         The OFF arm is the pre-#699 path, so even a `skip` line here means the arm is not the control it \
         claims to be.\nlog:\n{off_log}"
    );

    let on_lines = prefetch_lines(&on_log);
    assert!(
        !on_lines.is_empty(),
        "with JACK_MEMORY_PREFETCH=1 the prefetch emitted no line at all, so the binary never armed \
         it (the switch resolves at construction, and `with_memory_prefetch` has to be called by the \
         CLI for the arm to be reachable). Every request was built by the synchronous path.\nlog:\n{on_log}"
    );
    // Owned copies: the lines are formatted into failure messages and the witness below, so a
    // borrow chain through `on_lines` buys nothing.
    let hits: Vec<String> = on_lines
        .iter()
        .filter(|l| l.contains("result=hit"))
        .map(|l| (*l).to_string())
        .collect();
    assert!(
        !hits.is_empty(),
        "the prefetch ran but never ADMITTED an answer (lines: {on_lines:?}). A fallback-only log is a \
         prefetch that costs a thread and a store query and saves nothing — `result=hit` with t0/t1 \
         filled is the whole claim of stage 1.\nlog:\n{on_log}"
    );
    // `t0=…` and `t1=…` are the produce's own stamps; a hit that shows them as `-` would be a hit
    // with no evidence a worker ran, which is the shape that must never pass.
    for line in &hits {
        assert!(
            !line.contains("t0=-") && !line.contains("t1=-"),
            "a `result=hit` line must carry the produce's stamps (t0/t1), not dashes: {line}"
        );
    }

    // ---- 1. The request is unchanged --------------------------------------------------------
    let compare = off_requests.len().min(on_requests.len());
    assert!(
        compare > ROUNDS,
        "the arms produced {compare} comparable request(s) after taking the shorter of \
         {} and {}; more than {ROUNDS} are needed",
        off_requests.len(),
        on_requests.len()
    );
    let mut compared_blocks = 0usize;
    let mut example: Option<String> = None;
    for (i, (off_body, on_body)) in off_requests
        .iter()
        .zip(on_requests.iter())
        .take(compare)
        .enumerate()
    {
        let off = mid_turn_block(off_body);
        let on = mid_turn_block(on_body);
        assert_eq!(
            off, on,
            "request {i} differs between the arms: the prefetch changed WHAT the model is told, and \
             stage 1 is latency-only. OFF carried {off:?} and ON carried {on:?}.\n\nOFF body:\n{}\n\nON body:\n{}",
            String::from_utf8_lossy(off_body),
            String::from_utf8_lossy(on_body)
        );
        if let Some(block) = off {
            compared_blocks += 1;
            example.get_or_insert(block);
        }
    }
    // The comparison above is worth nothing if neither arm ever carried a block: two `None`s are
    // equal. The seed + the shared token exist precisely so this cannot happen.
    assert!(
        compared_blocks > 0,
        "NEITHER arm carried a <mid-turn-recall> block in any of the {compare} compared requests, so \
         the equality asserted above compared nothing to nothing. The seeded chunk or the scripted \
         tool output is not reaching the recall.\n\nOFF requests:\n{}",
        off_requests
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );

    let hit_line = hits.first().cloned().unwrap_or_default();
    eprintln!(
        "WITNESS #699 stage-1: requests_compared={compare} blocks_compared={compared_blocks} \
         off_lines={} on_lines={} hits={} switch=JACK_MEMORY_PREFETCH(default off)\n\
         first hit line: {hit_line}\n\
         admitted block (identical in both arms):\n{}",
        off_lines.len(),
        on_lines.len(),
        hits.len(),
        example.unwrap_or_default()
    );
}
