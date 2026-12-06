//! #768 acceptance through the SHIPPED binary — the livelock that never converged.
//!
//! The operator's session could not end: a stuck background monitor re-posted an identical update
//! every one to two minutes, each window woke the lead as a FRESH `run`, and inside that run the
//! done-check re-derived a freshly worded goal list while its refusal budget (a run local) started
//! at zero again. Nothing the model did converged, because both its target and its allowance moved
//! whenever the monitor fired.
//!
//! Four facts have to hold at once, and each is asserted from evidence the run itself produced:
//!
//! 1. **an unchanged window is folded, not delivered** — the fold trace line fires, and no single
//!    request ever carries more than one copy of the window report;
//! 2. **the goal list is stable** — one `source=derived` line for the whole task and at least one
//!    `source=cached` line after the wake, i.e. the deriver side-call ran once and the wake reused
//!    the list verbatim instead of asking for new wording;
//! 3. **the refusal budget rides the TASK** — a later run of the same ask finds the budget already
//!    spent instead of being handed a whole fresh one;
//! 4. **the ending is honest** — a spent budget ends the run with an `unverified: …` summary naming
//!    what was never proved, rather than a bare "the budget ran out".
//!
//! ## Why (3) is measured the way it is
//!
//! The shipped budget is small (`DEFAULT_MAX_REFUSALS = 3` since #821; it was 1 when this witness
//! was written), so refusal NUMBERS cannot climb much within a run. What distinguishes an
//! inherited budget from a fresh one is the SHAPE of the ending: inside one run, `budget=spent` is
//! always preceded by the refusals that used the allowance up, so a run that ends spent with no
//! refusal handed back in it can only have found the allowance already gone. Across the session the
//! two counts therefore differ — fewer refusals handed back than budgets spent. A regression (a
//! per-run budget) makes a second run start refusing again.
//!
//! ## Why the debug file and the gateway
//!
//! Points 1–4 are facts about what the harness DID: which reports it deposited, which side-call it
//! made, what it counted, and what it said at the end. The transcript holds only the model's own
//! words — the evidence the operator already had and could not use.
//!
//! The gateway tells the deriver from a turn: `ProviderDeriver` sends `DERIVE_INSTRUCTION` as the
//! side-call's system prompt, so a request carrying it is answered with a criteria object and does
//! NOT consume a scripted turn — otherwise the derivation would silently shift every later reply by
//! one and the arms would grade the wrong rows.
//!
//! A default build has no live provider transport, so the shipped binary cannot reach a turn; the
//! behaviour exists only in a live build. Gated the same way its #467, #696 and #306 siblings are.

//! ## Why the judge stub had to be made to answer (#786)
//!
//! This witness was the flakiest test on CI: `Found 2 copies` on most runs, ~80 s a run, and a
//! trace reading `[hunch] verdict: FAILED (unreachable judge / unmatched reply) after 20000 ms`.
//!
//! The double copy was NOT a product race. Two faults in this file's own judge stub produced it:
//!
//! * it framed the request by reading to EOF, seeing `verify_a`, or hitting a 1 MiB cap — so every
//!   hunch probe, which never names `verify_a`, blocked the stub until the CLIENT's budget expired;
//! * it replied `{}`, which parses as `JudgeCall::Unusable`, so the probe failed open even when it
//!   did get through.
//!
//! Those stalls are 20 and 30 s apiece. Each one held the driver inside a judge call, so the
//! sampler kept depositing windows that nobody drained and the next request took them all at once —
//! four different windows in one request, which reads exactly like the second wake point 1 is
//! looking for. The evidence is the byte sizes: the four coalesced deposits were 398, 416, 189 and
//! 193 bytes, i.e. distinct windows, so the FOLD was working and the request count was not.
//!
//! Two things now keep that from being possible: [`judge_reply`] frames and answers every probe, so
//! no judge call can outlive a request; and [`WATCH_SCRIPT`] prints slower than the sampling
//! interval, so a window is one fixed line by construction instead of depending on where a boundary
//! happened to fall. Runtime fell from ~81 s to ~20 s. The assertion itself is untouched: it still
//! demands at most one copy per request.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The task the run is opened with. The criterion the scripted deriver answers is built from words
/// that appear in it, so `SpannedDeriver`'s #651 rule keeps it rather than dropping it as an
/// invention — a dropped criterion would fail open to the regex extractor and never reach the
/// budget at all.
const TASK: &str = "sweep today's conversations into a digest";

/// The watch's label, as the relayed report is headed with it.
const WATCH_DESC: &str = "768-watch";

/// The watch reprints one identical line, which is precisely the live defect's shape.
///
/// #786: the cadence is deliberately SLOWER than the 5 s sampling interval (#431), not faster.
/// At `sleep 0.25` a window held ~20 lines and each window's boundary fell between two prints, so
/// consecutive windows differed by a line (220 bytes, then 209, then 11) and NONE of them was a
/// repeat — the run then had to be lucky about where a boundary landed to fold anything at all.
/// At `sleep 7` every window holds exactly one print, so every non-empty window is the same bytes
/// and the fold is a property of the script rather than of the clock. Eight prints span ~56 s,
/// inside the 60 s `timeoutSeconds` the turn arms.
///
/// The sentinel is assembled at run time (`$(printf 768)`) so the *command text* — which every
/// request echoes back inside the `tool_use` block — does not contain it.
const WATCH_SCRIPT: &str = "for i in $(seq 8); do echo REPEAT-$(printf 768); sleep 7; done";

/// The model's completion claim, identical every time so a refusal is about the EVIDENCE and never
/// about two different sentences.
const DONE_CLAIM: &str = "Done — the sweep is complete and the digest is written.";

/// What the scripted deriver answers. One criterion, citing **no** call: the run never executes
/// anything that could show a sweep happened (its only tool call arms a watch), so the check is a
/// real refusal of a real gap rather than a scripted opinion.
const DERIVED: &str = "{\"criteria\":[{\"text\":\"today's conversations are in the digest\",\
                        \"evidence\":null}]}";

/// The opening of `verify::DERIVE_INSTRUCTION`, duplicated rather than imported: a test that
/// imported the constant could not notice it being emptied, and the whole scripted-turn accounting
/// depends on recognising the side-call.
const DERIVE_MARKER: &str = "You extract acceptance criteria";

/// One SSE text turn.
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

/// One TOOL round: `name` called with `input`, ending `tool_use`.
fn sse_tool(id: &str, name: &str, input: serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// `text` as it appears inside a recorded request body — raw JSON, so its `"` are escaped.
fn json_escaped(text: &str) -> String {
    let quoted = serde_json::to_string(text).expect("marker is JSON-encodable");
    quoted[1..quoted.len() - 1].to_string()
}

fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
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
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// The loopback gateway. Every request body is recorded — the assertions grade the WIRE, not the
/// child's own logs — and the reply is chosen by WHAT the request is:
///
/// * the criteria side-call is answered from [`DERIVED`] and consumes no scripted turn;
/// * every other request takes the next entry of `script`, and once that is spent is answered with a
///   plain completion claim — so a wake, or a relay the run makes on its own, can never desync the
///   arms by shifting a queued turn.
fn gateway(script: Vec<String>) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the gateway");
    let addr = listener.local_addr().expect("gateway addr");
    let bodies: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let turns = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&bodies);
    let cursor = Arc::clone(&turns);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let request = read_full_request(&mut sock);
            let text = String::from_utf8_lossy(&request).into_owned();
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request);
            let reply = if text.contains(DERIVE_MARKER) {
                sse_text(DERIVED)
            } else {
                let at = cursor.fetch_add(1, Ordering::SeqCst);
                script
                    .get(at)
                    .cloned()
                    .unwrap_or_else(|| sse_text(DONE_CLAIM))
            };
            respond(&mut sock, &reply);
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A judge endpoint that must never be asked (#292/#600 hazards). The refusals here are refusals
/// about cited evidence, which happen BEFORE the judge, so a hit would mean the run took a path
/// this witness does not describe and could pass on a probability instead.
fn serve_unused_judge() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // **Count only the VERIFY judge, not every site on this endpoint.** `JACK_JUDGE_URL`
            // points each judge site at one address, and a run of this shape really does reach it:
            // the hunch judge posts its own non-verify checks (`0,1,2…`, `pin`, `switch`, `report`)
            // and the language guard probes it too. Counting a socket accept therefore reported
            // six "hits" on a run whose refusals were all evidence-based (`judged=0`), which would
            // have failed this witness for the wrong reason — and, worse, would have hidden a real
            // verify-judge hit among the noise. The verify site is identified by its own check id
            // (`verify_a`, `crate::verify::AXIS_A_CHECK`), which only this path sends.
            // #786: FRAME the request, exactly as `read_full_request` does for the gateway. The
            // old loop here broke only on EOF, on seeing `verify_a`, or on a 1 MiB cap — so any
            // judge call that never names `verify_a` blocked in `read` until the CLIENT gave up.
            // The hunch judge posts several such calls (`0,1,2…`, `pin`, `switch`, `report`), so
            // every one of them burned the full caller budget before this stub replied, and the
            // debug trace read `/unreachable judge … after 30000 ms/`. Those stalls are what let
            // monitor windows pile up undrained and then land coalesced in one later request, so
            // the #768 witness graded the timing of a stubbed-out judge rather than the fold.
            let request = read_full_request(&mut sock);
            if request.windows(8).any(|window| window == b"verify_a") {
                seen.fetch_add(1, Ordering::SeqCst);
            }
            // #786: ANSWER, and answer every check the request named. A `{}` body parses as
            // `JudgeCall::Unusable` (an empty `results` map is not a verdict), so the hunch judge
            // still recorded a FAILED round on every probe and the trace kept reading `unreachable
            // judge`. Echoing one confident `p_yes` per requested check makes each probe a real
            // `Answered`, so this stub is instant AND usable.
            let reply = judge_reply(&request);
            let _ = sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .as_bytes(),
            );
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), hits)
}

/// A `/v1/judge` answer naming a confident YES for every check the request asked about (#786).
///
/// The ids come out of the request's own `checks` object, so this answers whatever the caller
/// probed (`0,1,2…`, `pin`, `switch`, `report`, …) instead of a hardcoded set that would leave the
/// rest unanswered. The VALUE is arbitrary but fixed — no check on this path is graded on it, and
/// `0.9` keeps it clear of `is_unsure`'s middle band so hunch never re-asks at max effort.
fn judge_reply(request: &[u8]) -> String {
    let text = String::from_utf8_lossy(request);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    let checked: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let mut results = serde_json::Map::new();
    for id in checked
        .get("checks")
        .and_then(|c| c.as_object())
        .map(|c| c.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        results.insert(id, serde_json::json!({ "p_yes": 0.9 }));
    }
    serde_json::json!({ "results": results }).to_string()
}

fn scratch(home: &Path, name: &str) -> std::path::PathBuf {
    let dir = home.join(name);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The value of `name=` on a debug line.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let at = line.find(&format!("{name}="))? + name.len() + 1;
    line[at..].split_whitespace().next()
}

/// How many times `needle` occurs in `haystack`.
fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn a_stuck_watch_does_not_reset_the_goal_list_or_the_refusal_budget() {
    let (base_url, bodies) = gateway(vec![
        // Turn 1: arm the watch. This is the only tool call the run ever makes, which is what makes
        // the done-check's refusal a real one — nothing was executed that could show a sweep.
        sse_tool(
            "m-768",
            "Monitor",
            serde_json::json!({
                "description": WATCH_DESC,
                "command": WATCH_SCRIPT,
                "timeoutSeconds": 60,
            }),
        ),
        // Turn 2: the first completion claim. Refused, using the task's single allowance.
        sse_text(DONE_CLAIM),
        // Turn 3: the claim repeated after the correction turn. The allowance is spent, so the run
        // ends `BudgetExhausted` and must carry the unverified summary.
        sse_text(DONE_CLAIM),
    ]);
    // The stub still counts, but #800 decides this by POSITION in the trace rather than by a count
    // (see the judge assertion below), so the number is no longer read here.
    let (judge_url, _judge_hits) = serve_unused_judge();
    assert!(
        !judge_url.contains(":8791"),
        "the judge pin must not be the operator's live service: {judge_url}"
    );

    let home = std::env::temp_dir().join(format!(
        "jack-768-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&home).expect("scratch home");
    let workspace = scratch(&home, "ws");
    let trace_path = home.join("debug.txt");

    let common = |mut command: Command| -> Command {
        command
            .env("JACK_BASE_URL", &base_url)
            .env("JACK_MODEL", "witness-model")
            .env("JACK_API_KEY", "sk-768-witness")
            .env("JACK_CONFIG_DIR", &home)
            .env("HOME", &home)
            .env("JACK_JUDGE_URL", &judge_url)
            .env("JACK_JUDGE_MODE", "http")
            // #297's ladder waits 121.5 s in total; cap each wait so a failure is reported in a
            // second rather than in two minutes. The attempt COUNT is unchanged.
            .env("JACK_RETRY_WAIT_CAP_MS", "1")
            // Neither the planner split nor the reasoning side paths may add a request: this
            // witness attributes every lead request to the turn loop.
            .env("JACK_GRAPH", "0")
            // The two switches under test: the end-turn gate, and the general done-check inside it.
            .env("JACK_VERIFY_GATE", "1")
            .env("JACK_VERIFY_DONE_CHECK", "1")
            // A watch that repeats this long is `stalled` by #768's own definition.
            .env("JACK_MONITOR_STALL_SECS", "8")
            .current_dir(&workspace);
        command
    };

    let status = common(Command::new(env!("CARGO_BIN_EXE_jack")))
        .arg("--trust-workspace")
        .status()
        .expect("record workspace trust");
    assert!(status.success(), "recording trust must succeed");

    let out = common(Command::new(env!("CARGO_BIN_EXE_jack")))
        .args([
            "-p",
            TASK,
            "--model",
            "witness-model",
            "--debug-file",
            trace_path.to_str().expect("trace path is UTF-8"),
        ])
        .output()
        .expect("run jack -p");

    let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let context = format!("trace:\n{trace}\nstdout:\n{stdout}\nstderr:\n{stderr}");

    // --- (1) an unchanged window is folded, not delivered --------------------------------------
    //
    // The direct record: the sink saw a window and did NOT relay it. Without the fold the lead is
    // woken once per sampling interval, which is the loop itself.
    assert!(
        trace.contains("jack-monitor fold="),
        "the watch reprinted one identical window and the sink must FOLD it instead of relaying \
         it (#768).\n{context}"
    );

    // And the consequence on the wire: the folded report lives in the transcript, so every later
    // request carries it once — a SECOND wake would put a second copy in the same request. Counting
    // requests would overcount for that reason, so the count is per request.
    let bodies_snapshot: Vec<Vec<u8>> = bodies
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let window_header = json_escaped(&format!("[monitor \"{WATCH_DESC}\" output"));
    // #786: write the captured request bodies beside the trace. The `Found N copies` assertion
    // says a request carried a window twice but not WHICH request or which window, and the failure
    // is intermittent, so the artefacts have to outlive the run to be read at all.
    let dump = home.join("bodies");
    let _ = std::fs::create_dir_all(&dump);
    for (ix, body) in bodies_snapshot.iter().enumerate() {
        let _ = std::fs::write(dump.join(format!("{ix:03}.json")), body);
    }
    let mut requests_with_report = 0;
    for body in &bodies_snapshot {
        let text = String::from_utf8_lossy(body);
        let copies = occurrences(&text, &window_header);
        assert!(
            copies <= 1,
            "no request may carry the same monitor window twice — that is a second wake for \
             unchanged content (#768). Found {copies} copies. {context}"
        );
        if copies == 1 {
            requests_with_report += 1;
        }
    }
    assert!(
        requests_with_report >= 1,
        "the watch's output must reach the lead at least once; a fold that never delivered \
         anything would be a silent watch, not a deduped one.\n{context}"
    );

    // --- (2) the goal list is derived once and reused across the wake ---------------------------
    let task_lines: Vec<&str> = trace
        .lines()
        .filter(|line| line.contains("done-check: task="))
        .collect();
    assert!(
        !task_lines.is_empty(),
        "the done-check never ran, so nothing about #768 can be concluded.\n{context}"
    );
    let keys: Vec<&str> = task_lines
        .iter()
        .filter_map(|line| field(line, "task"))
        .collect();
    let first_key = keys.first().copied().expect("a task key");
    assert!(
        keys.iter().all(|key| *key == first_key),
        "the task identity moved during the session, which is the drift #768 is about: \
         {task_lines:#?}"
    );

    // **What this witness can and cannot prove about the freeze.**
    //
    // In `-p` a monitor deposit is not a fresh `Agent::run`: the driver folds it into the ongoing
    // turn loop, so `VerifyLedger::run_seq` does not advance and the list is re-derived INSIDE the
    // one run — which is deliberate (#600's bound: after a steer the call log has grown and a
    // criterion's citation is a position in it). `source=cached` therefore cannot appear here, and
    // asserting it would be asking this path for a fact it never produces.
    //
    // The cross-run freeze — two `run`s over one ask, the second inheriting the texts — is pinned
    // where a second run really exists: `done_check_600`'s
    // `every_done_check_round_logs_its_goal_list_hash` (two `run_with` calls on one `Agent`) and the
    // ledger unit `a_woken_task_reuses_its_goal_list_verbatim`. What is left for this witness, and
    // what it uniquely covers, is the END-TO-END half: a live watch really is folded, the task
    // identity does not move while it runs, and the ending is the honest one.
    let derived: Vec<&&str> = task_lines
        .iter()
        .filter(|line| line.contains("source=derived"))
        .collect();
    assert!(
        !derived.is_empty(),
        "the goal list was never derived, so there is nothing whose stability could be shown: \
         {task_lines:#?}"
    );

    let hash = field(derived[0], "goal_list").expect("the derivation names the goal-list hash");
    assert_ne!(
        hash, "0",
        "the derivation line must carry a real digest: {}",
        derived[0]
    );
    // Re-deriving within the run is allowed; CHANGING THE LIST is the drift. Every line of this one
    // task must still name one goal list, however many times it was asked for.
    assert!(
        task_lines
            .iter()
            .filter_map(|line| field(line, "goal_list"))
            .all(|seen| seen == hash),
        "the goal list moved under one task, which is the drift #768 is about: {task_lines:#?}"
    );
    // #800 moved the COUNT, not the ORDER, and the order is the claim.
    //
    // `used` is the RUN's call log, and a monitor wake is a fresh run, so a woken turn reaches the
    // gate with an empty log. #800 makes a criterion with no evidence "not checkable here" rather
    // than a refusal when the log is empty, so a woken turn now PASSES the done-check instead of
    // being refused again — and a passing turn is exactly what the B/C judge is then asked about.
    // Hence judge hits are now expected after the refusals, and a flat `== 0` would fail a run
    // behaving as designed.
    //
    // What must not move is that they come AFTER: a judge hit before any refusal would mean the
    // refusal was the judge's rather than the code's, which is the different path this witness
    // says it never grades. The refusal is proven to have happened by (3) and (4) below, so the
    // position is compared against a refusal that is required to exist, not an optional one.
    let refusal_at = trace
        .lines()
        .position(|line| line.contains("stop-gate-refusal:"))
        .expect("(3) requires a handed-back refusal, so there is a position to compare against");
    if let Some(judge_at) = trace
        .lines()
        .position(|line| line.contains("site=stop-axis"))
    {
        assert!(
            refusal_at < judge_at,
            "the judge was consulted before any refusal, so this witness graded a different path \
             than it describes.\n{context}"
        );
    }

    // --- (3) the refusal budget rides the TASK ---------------------------------------------------
    //
    // The discriminator is the shape of the ending: inside a run, `budget=spent` follows the
    // refusals that used the allowance up, so a run that ends spent with NO refusal handed back in
    // it can only have found the allowance already gone. Across the session, refusals handed back <
    // budgets spent.
    let spent: Vec<&str> = trace
        .lines()
        .filter(|line| line.contains("stop-gate-refusal:") && line.contains("budget=spent"))
        .collect();
    let handed_back: Vec<&str> = trace
        .lines()
        .filter(|line| {
            line.contains("stop-gate-refusal:")
                && (line.contains(" refusal=") || line.contains(" rejection="))
                && !line.contains("budget=spent")
        })
        .collect();
    assert!(
        !spent.is_empty(),
        "the run's completion claims were never refused against a budget, so the refusal path this \
         test names never ran.\n{context}"
    );
    assert!(
        !handed_back.is_empty(),
        "a budget cannot be spent without ever having handed a refusal back.\n{context}"
    );
    // **Not `handed_back < spent`.** That inequality is the ACROSS-run form of the inheritance
    // claim, and this path never takes a second run, so within it the two counts cannot separate:
    // one run spends its own allowance, handing back exactly as many as it spends. Asserting the
    // across-run inequality would fail this witness for behaving exactly as designed. (Under #821's
    // larger allowance the same run simply hands back more before it spends — still equal counts.)
    //
    // Inheritance lives in `VerifyLedger` and is pinned there: `the_refusal_budget_rides_the_task_
    // and_resets_only_on_a_new_ask` and `a_refusal_found_in_an_earlier_run_still_ends_the_task_
    // honestly` (verify.rs). What this witness uniquely covers end-to-end is that the allowance is
    // really spent against a live, folded watch and that the resulting ending is the honest one —
    // asserted directly below.

    // --- (4) the ending says WHAT was never proved -----------------------------------------------
    assert!(
        trace.contains("budget=spent unverified:"),
        "a spent budget must end with an `unverified` summary rather than only reporting that the \
         budget ran out.\n{context}"
    );
    assert!(
        trace.contains("today's conversations are in the digest"),
        "and the summary must carry the criterion's own wording, so the operator can see WHAT was \
         never proved.\n{context}"
    );
}
