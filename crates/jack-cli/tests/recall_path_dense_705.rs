//! #705 — the recall PATH the shipped binary reports, with a live embedder and with it down.
//!
//! `#675` made the token ledger name the lane that actually served a recall:
//! `RecallPath::Hybrid` when at least one transcript query reached an embedder, and
//! `KeywordOnly` when every query fell back to BM25. `#706` then armed a real dense tier behind
//! `JACK_TRANSCRIPT_DENSE`. Both halves are asserted only by unit tests today, against a hand-built
//! `RecallDeps`. Nothing drives the **shipped binary** far enough to prove that the switch, the two
//! embed knobs and the ledger's `recall_path` field actually agree — and that is the claim an
//! operator makes when they read `keyword_only` off a lane and conclude their embedder is down.
//!
//! So this file runs `-p` twice against the same scripted provider and the same seeded store, and
//! differs in ONE thing: whether an embeddings endpoint is reachable.
//!
//! 1. **Embedder up.** A stub answers `{data:[{embedding:[...]}]}` on localhost, the tier is armed
//!    with `JACK_TRANSCRIPT_DENSE=1`, and the ledger must report `recall_path: "hybrid"` on at
//!    least one row. The stub's hit counter must be non-zero in the same test: an "up" arm that
//!    was never asked would make `hybrid` unexplainable rather than proven.
//! 2. **Embedder down.** The same run with the knobs absent must report `keyword_only` and must
//!    never report `hybrid`. This is the arm an operator's diagnosis rests on.
//!
//! ## Why the cue REPEATS
//!
//! [`jack_core::transcript_dense::TranscriptDense::embed_cue`] **never blocks**: a cold cue starts
//! one background refresh and answers `None` (so that request is honestly `keyword_only`), and the
//! answer is parked for the next look at the SAME cue. A run whose cue changed every round would
//! therefore miss forever and never reach `hybrid` — not because the tier is broken, but because
//! the test never gave it a second look. The scripted tool output below alternates two distinct
//! texts, so each cue is re-asked a few rounds later, once the refresh started for it has landed.
//!
//! `live-transport` is required: without it the binary has no provider and `-p` cannot run.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The store chunk and the tool output share this word, so the mid-turn cue actually recalls it.
const SHARED_TOKEN: &str = "gizmo";

/// The dimension the deployment's embedder answers — gte-Qwen2's 1536, the same space SAGE probes
/// (`jack_sage::embed_tier::EMBED_DIM`). Spelled here rather than imported because `jack-cli`'s
/// tests must not take a dependency on `jack-sage` just for one number; the gate that keeps the two
/// in step is `jack-sage`'s own `real_stub_server_with_1536_dims_is_chosen`.
///
/// It matters that the stub answers the REAL dimension: SAGE's startup probe rejects anything else
/// ("answered a 4-dim vector, expected 1536 (a different embedding space)"), and the transcript tier
/// would then be armed but inert, which is exactly the failure this test has to be able to tell
/// apart from a working embedder.
const EMBED_DIM: usize = 1536;

/// How many tool rounds the script plays before the text turn that ends the run.
///
/// Six, and the cue alternates on `n % 2`, so each of the two cue texts is asked **three** times.
/// One round would be a cold-only run (always `keyword_only`); six is what gives the parked
/// refresh a chance to land before the same cue is looked at again.
const ROUNDS: usize = 6;

/// A fresh scratch dir per run, so no two runs can see each other's store or ledger.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-705-{name}-{}-{nanos}", std::process::id()));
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

/// The SSE body for one scripted assistant round: `Bash` for every round but the last, which is the
/// plain text turn that ends the run.
///
/// The command echoes [`SHARED_TOKEN`] (so the seeded chunk is recalled) and the round's *flavour*
/// (so consecutive cues differ) — but NOT the round number, so the same flavour recurs verbatim and
/// its cue is looked at a second and third time.
fn scripted_round(n: usize) -> String {
    if n >= ROUNDS {
        return text_sse("RECALL-PATH-705: done.");
    }
    let flavour = if n % 2 == 0 { "alpha" } else { "beta" };
    // The output must be big enough that the history crosses the fold trigger, because
    // `recall_path` is stamped ONLY where a fold builds its attachment (`agent.rs:8805`); a
    // below-budget run reports the `ShapeFacts` default `"none"` no matter what recall did.
    //
    // The size is bounded on BOTH sides. At `JACK_CONTEXT_WINDOW=60000` the fold trigger is 20025
    // tokens (50% of the 40000 effective window) and the hard blocking limit is 37000, so one round
    // must land between them once a prior round is already in the history. 1000 lines of ~61 bytes
    // is ~61 KB, and `estimate_text` bills 4 bytes per token, so a round is ~15000 tokens: round 1
    // stays under the trigger, round 2 crosses it (30000) and still clears the 37000 blocking limit.
    // A bigger round would be REFUSED rather than folded, which would look like a recall bug.
    let command = format!(
        "for i in $(seq 1 1000); do echo '{SHARED_TOKEN}-calibration {flavour} offset-$i \
         paddings-paddings-paddings'; done"
    );
    let input =
        serde_json::json!({ "command": command, "description": format!("round {n}") }).to_string();
    let input_json = serde_json::to_string(&input).expect("partial_json is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-705-{n}\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A scripted provider on localhost: each request is recorded (body only — that is what the model
/// sees) and answered with the next SSE round. The recorded bodies let a test prove a request
/// really carried an appended memory block.
fn recording_provider() -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the scripted provider");
    let addr = listener.local_addr().expect("provider addr");
    let records: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&records);
    std::thread::spawn(move || {
        let mut nth = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let body = read_request_body(&mut sock);
            if body.is_empty() {
                continue;
            }
            // #838: the judge rides this stub's own base URL when no judge URL is named, so its POST
            // arrives here too. Answer it as JSON and do NOT record it — the scripted round is
            // indexed by count, and a judge body would consume a round and shift every later turn.
            if body.trim_ascii_start().starts_with(b"{")
                && !String::from_utf8_lossy(&body).contains("\"messages\"")
            {
                let r = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(r);
                let _ = sock.flush();
                continue;
            }
            sink.lock().expect("records mutex").push(body);
            let sse = scripted_round(nth);
            nth += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), records)
}

/// A stub embeddings endpoint, in the shape [`jack_dynmem::embed::decode_embeddings`] reads.
///
/// Returns its URL and a live hit counter. The counter is what makes the "embedder up" arm honest:
/// a run that reported `hybrid` while this endpoint was never called would be reporting a lane
/// nothing measured (#217's defect class, one layer down).
fn embedding_stub() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the embed stub");
    let addr = listener.local_addr().expect("embed stub addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let body = read_request_body(&mut sock);
            if body.is_empty() {
                continue;
            }
            counter.fetch_add(1, Ordering::Relaxed);
            // One vector PER INPUT, at the dimension the deployment's embedder really answers
            // (`jack_sage::embed_tier::EMBED_DIM`, gte-Qwen2 = 1536). Both details are load
            // bearing: `embed_many` refuses any reply whose vector count differs from the batch
            // (`transcript_dense.rs:446`), so a single fixed vector would fail every multi-text
            // backfill, and a 4-dim answer is a different embedding space — SAGE's startup probe
            // rejects it outright as "answered a 4-dim vector, expected 1536".
            let inputs = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("input").and_then(|i| i.as_array().map(|a| a.len())))
                .unwrap_or(1);
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|_| serde_json::json!({ "embedding": vec![0.125_f32; EMBED_DIM] }))
                .collect();
            let payload = serde_json::json!({ "data": data }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}/v1/embeddings"), hits)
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
        "id": format!("{session}:seeded705"),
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

/// What one run produced: the request bodies the model was sent, and the ledger rows it wrote.
struct Run {
    requests: Vec<Vec<u8>>,
    rows: Vec<serde_json::Value>,
    stderr: String,
}

/// Drive one headless run. `embed_url` arms the dense tier when it is `Some`; `None` is the
/// documented "no embedding tier" state, with both knobs removed from the environment.
fn run_once(name: &str, session: &str, embed_url: Option<&str>) -> Run {
    let home = seeded_home(name, session);
    let (base_url, records) = recording_provider();

    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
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
            "stub-705",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The scripted provider has no judge, so the shipped gate default would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        // #705: `recall_path` is stamped ONLY by the fold (`agent.rs:8805`), so the run must fold to
        // observe `hybrid` / `keyword_only` at all. At 60000 the trigger is 20000 tokens against a
        // 15000-token tail cap, so the fold can actually free something — the same window the #573
        // fold gate measured on. The default (200000) would never fold this fixture.
        .env("JACK_CONTEXT_WINDOW", "60000")
        // No SAGE node: the recall is the in-memory store seeded above, not what a node remembered.
        .env_remove("JACK_SAGE_URL")
        // The ledger is default-ON, but an operator's own `JACK_TOKEN_LEDGER=0` would turn off the
        // very sink this test reads.
        .env_remove("JACK_TOKEN_LEDGER");

    match embed_url {
        Some(url) => {
            command
                .env("JACK_TRANSCRIPT_DENSE", "1")
                .env("JACK_EMBED_URL", url)
                .env("JACK_EMBED_MODEL", "stub-embed-705")
                .env_remove("JACK_EMBED_API_KEY");
        }
        None => {
            command
                .env_remove("JACK_TRANSCRIPT_DENSE")
                .env_remove("JACK_EMBED_URL")
                .env_remove("JACK_EMBED_MODEL")
                .env_remove("JACK_EMBED_API_KEY");
        }
    }

    let mut child = command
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
    let requests = records.lock().expect("recording mutex").clone();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    let ledger = home.path.join("ledger").join(format!("{session}.jsonl"));
    let text = std::fs::read_to_string(&ledger).unwrap_or_default();
    assert!(
        !text.is_empty(),
        "no ledger was written at {} — the run wrote none, so no path can be asserted. status: \
         {:?}\nstderr: {stderr}\nrequests: {}",
        ledger.display(),
        out.status,
        requests.len()
    );
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("each ledger line is one JSON object"))
        .collect();
    Run {
        requests,
        rows,
        stderr,
    }
}

/// Every `recall_path` value a run's ledger rows report, in order.
fn paths(run: &Run) -> Vec<String> {
    run.rows
        .iter()
        .map(|row| {
            row["recall_path"]
                .as_str()
                .unwrap_or("<absent>")
                .to_string()
        })
        .collect()
}

/// The one test this file exists for: the SAME binary reports `hybrid` with an embedder answering
/// and `keyword_only` with none, which is the distinction the `recall_path` field exists to make.
#[test]
fn the_binary_reports_hybrid_with_an_embedder_and_keyword_only_without_one() {
    let (embed_url, embed_hits) = embedding_stub();

    // ---- 1. Embedder up: the ledger must name the hybrid lane ------------------------------
    let up = run_once(
        "up",
        "70570570-5705-4705-8705-705705705705",
        Some(&embed_url),
    );
    let carried = up
        .requests
        .iter()
        .filter(|body| find(body, b"<mid-turn-recall>").is_some())
        .count();
    assert!(
        carried > 0,
        "no request carried a <mid-turn-recall> block, so no recall ran and the path below would \
         be asserted about nothing. The seeded chunk or the scripted tool output is not reaching \
         the recall.\n\nstderr: {}\nrequests:\n{}",
        up.stderr,
        up.requests
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
    let asked = embed_hits.load(Ordering::Relaxed);
    assert!(
        asked > 0,
        "the embeddings stub was never called, so `hybrid` below could not be explained by a \
         working embedder. requests: {}, paths: {:?}\nstderr: {}",
        up.requests.len(),
        paths(&up),
        up.stderr
    );
    let up_paths = paths(&up);
    assert!(
        up_paths.iter().any(|p| p == "hybrid"),
        "the embedder answered {asked} embedding request(s) but no ledger row reported \
         `recall_path: \"hybrid\"`. The dense tier is armed and answering, so the path should name \
         it. paths: {up_paths:?}\nstderr: {}",
        up.stderr
    );

    // ---- 2. Embedder down: the same run must degrade, honestly -----------------------------
    let down = run_once("down", "70570570-5705-4705-8705-705705705706", None);
    let down_paths = paths(&down);
    assert!(
        down_paths.iter().any(|p| p == "keyword_only"),
        "with no embedder at all, no ledger row reported `recall_path: \"keyword_only\"`. paths: \
         {down_paths:?}\nstderr: {}",
        down.stderr
    );
    assert!(
        !down_paths.iter().any(|p| p == "hybrid"),
        "no embedder was reachable, yet a row claimed the hybrid lane — the field is asserting a \
         lane nothing measured (#217's defect class). paths: {down_paths:?}\nstderr: {}",
        down.stderr
    );

    // The witness, printed rather than inferred from green.
    eprintln!(
        "WITNESS #705: embed_hits={asked} requests_up={} paths_up={up_paths:?} \
         requests_down={} paths_down={down_paths:?}",
        up.requests.len(),
        down.requests.len(),
    );
}
