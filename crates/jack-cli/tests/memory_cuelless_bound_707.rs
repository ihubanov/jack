//! #707 — the **cue-less over-budget** request, witnessed through the SHIPPED binary.
//!
//! When a history is over the fold budget and no user text resolves to a cue, the recall has nothing
//! to search for, so the fold is skipped and the request goes out as the whole history. That is the
//! one growth path with no bound on it: `--resume` into a long tool-only session and the request
//! climbs to the window with no recall to replace what it drops.
//!
//! The unit tests in `jack-dynmem` cover the arithmetic ([`jack_dynmem::bound_without_cue`]). What
//! they cannot show is that the binary takes the path at all, and that the old turns actually leave
//! the wire — so this drives a real `-p` run against a scripted provider that records the request
//! body, and asserts on the bytes the model would have received:
//!
//! 1. **The switch is the only difference.** Both arms are the same seeded transcript and the same
//!    scripted provider. Unset, the run logs `no-fold … why=no-cue` and no `none-cue-bound` line;
//!    armed, it logs `none-cue-bound` with `older=` above zero.
//! 2. **The oldest rounds are really gone.** The seeded fixture stamps each round with its own
//!    marker, `ROUND-<n>-MARK`. The control request carries `ROUND-0-MARK`; the treatment request
//!    does not, and its earliest surviving marker is a later round.
//!
//! Everything external is a stand-in: a loopback provider and a seeded transcript. The transcript is
//! the *only* cue-less way in — with a real prompt the prompt itself is the cue, so the seed carries
//! a meta row and tool rounds and the run is given an empty prompt, which records a text-bearing row
//! that `live_ask_index` skips for being empty. The dynmem store is left empty for the same reason:
//! nothing must be recallable, or the fold would simply run.
//!
//! `live-transport` is required: without it the binary has no provider and `-p` cannot run.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The `#707` heads. The armed one is matched with its trailing space so a change to the stamp
/// cannot quietly turn the assertion vacuous.
const BOUND_HEAD: &str = "jack-fold: #707 none-cue-bound ";
const NOFOLD_HEAD: &str = "jack-fold: #707 no-fold ";

/// Tool rounds in the seeded transcript. Each round below carries ~12,000 characters of result, so
/// twenty rounds are ~60,000 tokens against a budget of 20,000 — clear of it by 3×.
const ROUNDS: usize = 20;

/// The window the run is pinned to.
///
/// Three constraints set this, and they pull against each other:
///
/// * **Above ~22k or nothing is sent at all.** The system prompt, skills and tool definitions are
///   ~22k tokens of fixed overhead, and a request whose window cannot hold even that is refused
///   before it reaches the wire — a 1,000-token window fails with "fixed overhead alone exceeds the
///   context window" and the request under test never exists.
/// * **Low enough that the fixture clears the budget.** That threshold budget derives to roughly a
///   third of the window (the §5.1 threshold is `min`-ed with the tail cap), so it has to stay well
///   under the ~60k the rounds cost or the switch never engages.
/// * **High enough that the CONTROL arm is not itself cut.** #838 added a last-line
///   `fit_request_to_window`, which bounds a request that does not fit `window - max_tokens` (the
///   reserve is `min(32_000, window / 4)`). At the original 60,000 the reserve was 15,000, so only
///   45,000 was allowed against ~60k of history and the control — the arm whose whole contract is
///   "sent WHOLE" — was silently folded to round 15 by the net, not by the switch under test.
///   110,000 leaves 82,500 allowed against that same ~60k, so the net is inert here and the control
///   really is whole, while the budget still derives far below the fixture.
const WINDOW: &str = "110000";

/// A fresh scratch directory per run.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-707-{name}-{}-{nanos}", std::process::id()));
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

/// Read one request body off the socket: headers, then `content-length` bytes.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    while header_end.is_none() {
        match sock.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                header_end = find(&buf, b"\r\n\r\n").map(|i| i + 4);
            }
            Err(_) => break,
        }
    }
    let Some(head_end) = header_end else {
        return buf;
    };
    let headers = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
    let want = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < head_end + want {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    buf
}

/// The SSE body for a plain text assistant turn — one call answers the pending tool result and the
/// run ends, so exactly one request is recorded.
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

/// A scripted provider that records every request body and always answers with the closing text.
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
                // #838: the judge borrows this provider's own base URL. Answered and NOT recorded —
                // the assertions read `records.last()`, so a judge body pushed last would be taken
                // for the model's request and carry no round markers at all. Read from the request
                // LINE, so a prompt merely quoting `/v1/judge` is not mistaken for the judge.
                let is_judge = body
                    .split(|b| *b == b'\n')
                    .next()
                    .map(|line| String::from_utf8_lossy(line).to_string())
                    .and_then(|line| line.split_whitespace().nth(1).map(str::to_string))
                    .is_some_and(|path| common::is_judge_request(&path));
                if is_judge {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                sink.lock().expect("recording mutex").push(body);
                let reply = text_sse("CUE-LESS-707: done.");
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

/// A per-run scratch config home, removed on the panic path too (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The `projects/<slug>` directory for `cwd`, spelled the way `jack_core::session::project_slug`
/// spells it: the path with every `/` replaced.
fn project_dir(home: &std::path::Path) -> PathBuf {
    home.join("projects")
        .join(home.to_string_lossy().replace('/', "-"))
}

/// Trust the scratch workspace and seed its transcript with the cue-less, over-budget shape: one
/// meta row and `ROUNDS` tool rounds, each result carrying its own `ROUND-<n>-MARK`.
///
/// The rounds are `tool_use`/`tool_result` pairs with nothing else: no non-meta user text anywhere,
/// so `resolve_cue` finds nothing and returns empty. The store is left empty so no recall is even
/// attempted. `id` must already be a canonical UUID — `--resume` validates it.
fn seeded_home(name: &str, id: &str) -> ScratchHome {
    let dir = scratch(name);
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");

    let mut transcript = String::new();
    transcript.push_str(
        &serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": "background work finished", "is_meta": true },
            "uuid": "11111111-1111-4111-8111-111111111111",
        })
        .to_string(),
    );
    transcript.push('\n');
    for n in 0..ROUNDS {
        let use_id = format!("call-707s2-{n}");
        // ~12,000 characters of result per round. The estimator charges 4 bytes/token for text, so
        // this is ~3,000 tokens a round and `ROUNDS` of them is ~60,000 against a 20,000 budget.
        // A short result (the 690-character first cut) is ~170 tokens a round and twenty of them are
        // ~3,500 — under the budget, so the fold never engages and every assertion passes vacuously.
        let result = format!("ROUND-{n}-MARK {}", "offset-in-millimetres ".repeat(520));
        for record in [
            serde_json::json!({
                "type": "assistant",
                "message": { "role": "assistant", "content": [
                    { "type": "tool_use", "id": use_id, "name": "Bash", "input": { "command": "true" } }
                ]},
                "uuid": format!("22222222-2222-4222-8222-0000000000{n:02}"),
            }),
            serde_json::json!({
                "type": "user",
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": use_id, "content": result }
                ]},
                "uuid": format!("33333333-3333-4333-8333-0000000000{n:02}"),
            }),
        ] {
            transcript.push_str(&record.to_string());
            transcript.push('\n');
        }
    }
    let dir_path = project_dir(&dir);
    std::fs::create_dir_all(&dir_path).expect("create the project dir");
    std::fs::write(dir_path.join(format!("{id}.jsonl")), transcript).expect("seed the transcript");
    ScratchHome { path: dir }
}

/// A canonical, fixed session id — `--resume` requires a UUID and the seeded file has to match.
const SESSION: &str = "44444444-4444-4444-8444-444444444444";

/// Drive one run against the seeded transcript and return the recorded request bodies plus the
/// debug log. Everything except the switch is identical between the arms.
fn run_once(name: &str, switch: Option<&str>) -> (Vec<Vec<u8>>, String) {
    let home = seeded_home(name, SESSION);
    let (base_url, records) = recording_provider();
    let debug_path = home.path.join("debug.txt");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        // An EMPTY prompt is the point: a real one would be the cue.
        "-p",
        "",
        "--output-format",
        "stream-json",
        "--resume",
        SESSION,
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "4",
        "--model",
        "stub-707s2",
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ])
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The window is what puts the history over the fold budget; without it the fold never comes up.
    // (At any window under ~40k the derived trigger clamps to the base limits, so this is also the
    // only window where the budget is reachable by a fixture this size.)
    .env("JACK_CONTEXT_WINDOW", WINDOW)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    // No SAGE node and no remote embedder, and an empty store: nothing must be recallable, or the
    // cue-less arm would be reached with a store that could have answered a fold.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    .env_remove("JACK_MEMORY_PREFETCH")
    .env_remove("JACK_MEMORY_HOTSET")
    .env_remove("JACK_DYN_MEM_SUFFICIENCY_GATE")
    .current_dir(&home.path)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    match switch {
        Some(value) => {
            cmd.env("JACK_DYN_MEM_CUELESS_BOUND", value);
        }
        // Explicitly UNSET, not merely unset by this call: a value in the operator's own
        // environment would turn the control arm into the treatment arm.
        None => {
            cmd.env_remove("JACK_DYN_MEM_CUELESS_BOUND");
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
        !all.is_empty(),
        "the run recorded no request at all.\nstatus: {:?}\nstderr: {}\nlog:\n{log}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (all, log)
}

/// The `<n>` of the **earliest** `ROUND-<n>-MARK` in a body — how far back the request reaches.
fn earliest_round(body: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(body);
    text.match_indices("ROUND-")
        .filter_map(|(at, _)| text[at + "ROUND-".len()..].split('-').next()?.parse().ok())
        .min()
}

/// The deviation goes OUT with no cue, so `fold_history` refuses the fold and the whole history is
/// sent; with the switch the tail is capped and only the recent rounds survive.
#[test]
fn an_over_budget_cue_less_request_is_sent_whole_until_the_switch_caps_it() {
    // #76: the switch is on by default, so the control arm spells the opt-out rather than omitting it.
    let (control_bodies, control_log) = run_once("control", Some("0"));
    let (armed_bodies, armed_log) = run_once("armed", Some("1"));

    // (1) The switch is the only difference, and each arm names its own outcome.
    assert!(
        control_log.contains(NOFOLD_HEAD),
        "the control run must log the cue-less refusal.\nlog:\n{control_log}"
    );
    assert!(
        !control_log.contains(BOUND_HEAD),
        "the control run must not bound anything.\nlog:\n{control_log}"
    );
    let armed_line = armed_log
        .lines()
        .find(|l| l.contains(BOUND_HEAD))
        .unwrap_or_else(|| {
            panic!("the armed run must log the bound but never did.\nlog:\n{armed_log}")
        });
    let older: usize = armed_line
        .split_whitespace()
        .find_map(|f| f.strip_prefix("older="))
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("the bound line must report `older=`:\n{armed_line}"));
    assert!(
        older > 0,
        "the bound released nothing — the fixture no longer clears the budget:\n{armed_line}"
    );

    // (2) The oldest rounds are really off the wire. This is the assertion a marker-less test would
    // miss: "a fold happened" is not "the model stopped receiving round 0".
    let control_first = earliest_round(control_bodies.last().expect("control request"))
        .expect("the control request carries the seeded round markers");
    let armed_first = earliest_round(armed_bodies.last().expect("armed request"))
        .expect("the armed request still carries its recent round markers");
    assert_eq!(
        control_first, 0,
        "the control request must reach back to the oldest seeded round"
    );
    assert!(
        armed_first > control_first,
        "the armed request must start later than the control's round {control_first}, \
         found round {armed_first}"
    );
}
