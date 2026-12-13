//! #752 candidate 2: the code-side count fill REACHES a real `jack --print` run.
//!
//! The unit tests in `jack-core` (`reasoning.rs`, `mod count_fill_752_tests`) prove the RULE
//! [`apply_count_fill`] applies: which tallies earn a `PREFER`, which do not, and what the give-up
//! mirror refuses. They say nothing about whether a running process ever calls it — and that is the
//! gap #640's stages 3 and 4 fell into, where a correct rule sat behind a switch that no driver ever
//! read. This file closes it for #752 by driving the shipped binary over a mock gateway.
//!
//! ## What is proved, and what is deliberately NOT
//!
//! **Proved:** with `JACK_REASONING_REWRITE_COUNT_FILL=1` and the agent armed, a failed run reaches
//! `apply_count_fill` — its own debug-sink line (`#752 count fill: ... filled=...`) appears in the
//! file `--debug-file` named. With the switch off, the same failing run writes no such line, which
//! is the byte-identity half: the call site is not merely inert, it is unreached.
//!
//! **Not proved here:** that a fill actually ADDS a directive. That needs witnessed steps
//! (`choice_outcome` records for a recovery choice), and a witness is only written for a choice the
//! loop actually consulted — which requires a live lesson set from an earlier run. That end-to-end
//! path is what the queue A/B measures, and its rule is what the `jack-core` unit tests pin. The
//! line this test reads is therefore the ACTIVATION witness, and its shape when there was nothing to
//! count is the honest `no witnessed steps filled=none`, not a claim that the fill fired.
//!
//! Both arms run the same fixture, the same `--max-turns` wall and the same mock replies, so the
//! only difference between them is the one switch.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Text only the RECOVERY REWRITE call sends (`DomainPrompts::rewrite`), so the mock can answer the
/// one call that produces a lesson set instead of feeding it a tool frame.
const REWRITE_MARKER: &str = "rewrite your COMPLETE set of lessons";

/// A `Read` of a path that is not there, so every tool round fails and the run cannot finish.
const FAILING_READ: &str = "/nonexistent-752cf/absent.txt";

/// The marker `apply_count_fill` writes to the debug sink, quoted verbatim (trailing colon
/// included) so a reworded line in the product surfaces here as a test that stops recognising it
/// rather than as one that silently passes.
const FILL_MARKER: &str = "#752 count fill:";

/// The switch under test (crates/jack-core/src/reasoning.rs, `ENV_REASONING_REWRITE_COUNT_FILL`).
const COUNT_FILL_SWITCH: &str = "JACK_REASONING_REWRITE_COUNT_FILL";

/// #752 candidate 3's switch (crates/jack-core/src/reasoning.rs, `ENV_REASONING_EXPLORE`).
///
/// Quoted rather than imported: `jack-core`'s constant is in the library this test binary links,
/// but naming it here keeps the test's removal list greppable beside the driver that uses it, and
/// a renamed product constant then fails to match here rather than silently arming the wrong key.
const EXPLORE_SWITCH: &str = "JACK_REASONING_EXPLORE";

/// #788's explicit training switch (crates/jack-core/src/reasoning.rs, `ENV_REASONING_TRAINING`).
///
/// Exploration is gated on it: the default run kind is now `Interactive`, which still writes lessons
/// but is never steered, so the positive explore arm has to say training and the arm without it is
/// the #788 safety case. Quoted for the same reason as its sibling above.
const TRAINING_SWITCH: &str = "JACK_REASONING_TRAINING";

/// The marker exploration writes to the debug sink, quoted verbatim from the forcing site in
/// `consult` (crates/jack-core/src/reasoning.rs) so a reworded line surfaces as a test that stops
/// recognising it rather than one that silently passes.
const EXPLORE_MARKER: &str = "#752 explore:";

/// A TOOL round whose call will fail: the F3 wall the lesson write is triggered by.
fn failing_read_turn() -> String {
    let input = format!(
        "{{\"file_path\":{}}}",
        serde_json::to_string(FAILING_READ).unwrap()
    );
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"read-a\",\"name\":\"Read\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A plain text turn, so a run told to stop early still has an answer to print.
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

/// A set the domain accepts strictly: one instruction, one declared kind from the closed four.
///
/// It already `PREFER`s `retry`, which matters for the fill's duplicate rule: an armed run must not
/// append a second `PREFER retry`, and this is the fixture that would catch a fill which ignored the
/// writer's own set.
const REWRITE_REPLY: &str = r#"[{"when":"a call failed on the first ask","lesson":"PREFER retry: retry once before changing approach","prefer":"retry","avoid":null}]"#;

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

/// Serve the failing tool round for every ordinary request and a valid set for the rewrite call.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                log.lock().unwrap().push(body.clone());
                let reply = if body.contains(REWRITE_MARKER) {
                    sse_text(REWRITE_REPLY)
                } else {
                    failing_read_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A scratch config home, trusted once so the workspace gate does not refuse the run.
fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-reasoning-752cf-{}-{label}",
        std::process::id()
    ));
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

/// The store path the CLI writes for `home`, using the store's own injective file scheme.
fn store_path(home: &Path) -> PathBuf {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name");
    home.join("lessons")
        .join(format!("{project}~actor~recovery.lessons.jsonl"))
}

/// Seed a LIVE generation: one lesson that names no kind on the recovery table.
///
/// Exploration is only reachable with a non-empty live set — an armed window against an empty
/// pointer SKIPS the consultation entirely (`decision kind=skipped reason=no-live-lessons`), so no
/// forcing site is ever entered and a cold run would read as "exploration did not fire" for a reason
/// that has nothing to do with the switch. That is the premise the first cut of this test got wrong.
///
/// The lesson must also name **no kind the recovery domain offers**. It carries an `AVOID stop`
/// (keep trying while budget remains) and no `PREFER`: a lesson preferring `retry`, `narrow` or
/// `change-approach` would be strong evidence for an option actually on the table, and
/// `exploration_pick` would correctly decline to force anything — the opposite of what this test
/// needs to observe.
///
/// Written by hand in the store's two-record JSONL form because the point is a chosen starting
/// state, not a run's output: a seeding run would have to have its own opinion about the set.
fn seed_live_generation(home: &Path) {
    let project = home
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the scratch home has a name")
        .to_string();
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).expect("lessons dir");
    let generation = serde_json::json!({
        "record": "generation",
        "gen": 1,
        "lessons": [{
            "id": "l1",
            "when": "a call failed on the first ask",
            "lesson": "AVOID stop: keep trying while budget remains",
            "prefer": null,
            "avoid": "stop",
            "stored_rank": 0,
        }],
        "from_failure": null,
        "trial": { "successes": 0, "tasks": 0, "matched_tasks": 0 },
    });
    let pointer = serde_json::json!({
        "record": "pointer",
        "scope": { "project": project, "role": "actor", "domain": "recovery" },
        "live": 1,
        "best": 1,
    });
    let body = format!(
        "{}\n{}\n",
        serde_json::to_string(&generation).expect("generation is JSON-encodable"),
        serde_json::to_string(&pointer).expect("pointer is JSON-encodable")
    );
    std::fs::write(store_path(home), body).expect("write seed");
}

/// Drive one `--print` run and return `(request bodies, debug sink, stderr)`.
///
/// `--debug-file` is passed by the TEST rather than inherited from the environment: it is CLI-only
/// (there is no `JACK_DEBUG_FILE`), and the fill's line is written through it, so a run without it
/// would leave the switch unobservable however correctly it was armed.
///
/// `explore` arms #752 candidate 3 ([`EXPLORE_SWITCH`]) beside the fill, because that candidate's
/// own activation witness is also a sink line. It is a separate parameter rather than folded into
/// `fill`: the two switches are distinct arms, and a driver that could only set both would make the
/// fill's negative twin untestable.
///
/// `training` is #788's second half: exploration runs ONLY in a training run, so arming `explore`
/// without it is now the safety case (an ordinary interactive session) rather than the armed one.
fn drive_in(
    home: &Path,
    fill: Option<&str>,
    explore: Option<&str>,
    training: Option<&str>,
) -> (Vec<String>, String, String) {
    let (base_url, bodies) = serve();
    let debug_log = home.join("jack-debug.log");
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "752: recover from a failed read",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-lead-752",
            // One tool round, then the cap: the run ends UNPROVED, which is the wall the lesson
            // write is triggered by. A run allowed to finish cleanly writes nothing by design.
            "--max-turns",
            "2",
            "--debug-file",
        ])
        .arg(&debug_log)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env_remove("JACK_SAGE_ROLE")
        .env("JACK_REASONING_AGENT", "1")
        .current_dir(home);
    // Removed FIRST, then armed by the argument: a switch this test does not name must never be
    // inherited from the shell running the suite, or a local export would silently change what it
    // measures. `JACK_REASONING_REWRITE_OUTCOME_GROUNDED` is removed too — it is #752's OTHER
    // candidate, and leaving it set would make this test measure a different arm.
    for key in [
        "JACK_REASONING_REWRITE_COUNT_FILL",
        "JACK_REASONING_REWRITE_OUTCOME_GROUNDED",
        EXPLORE_SWITCH,
        // Both run-kind switches are removed, because either inherited would change what the explore
        // arms mean: `JACK_REASONING_EVAL=1` would make every forcing impossible (nothing writes,
        // nothing is steered) and `JACK_REASONING_TRAINING=1` would make the #788 negative arm pass
        // vacuously by supplying the very flag it exists to withhold.
        "JACK_REASONING_EVAL",
        TRAINING_SWITCH,
    ] {
        command.env_remove(key);
    }
    if let Some(value) = fill {
        command.env(COUNT_FILL_SWITCH, value);
    }
    if let Some(value) = explore {
        command.env(EXPLORE_SWITCH, value);
    }
    if let Some(value) = training {
        command.env(TRAINING_SWITCH, value);
    }
    let out = command
        .output()
        .expect("run jack --print over the mock gateway");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let debug = std::fs::read_to_string(&debug_log).unwrap_or_default();
    // Bound before returning: the lock guard is a temporary, and letting it drop at the end of the
    // block would drop the `MutexGuard` after `bodies` — E0597.
    let rows = bodies.lock().unwrap().clone();
    (rows, debug, stderr)
}

fn has_marker(rows: &[String], marker: &str) -> bool {
    rows.iter().any(|row| row.contains(marker))
}

/// THE HEADLINE: with the switch on, a failed run REACHES the fill and says so in the debug sink.
///
/// The observable is the sink's own line, not a unit return: the switch has to survive `from_env`,
/// the window, `record_task_lessons` and the accepted-set branch to be legible here. That is the
/// exact chain #640's stages 3 and 4 broke, where a correct rule was never called by a live process.
#[test]
fn the_count_fill_switch_reaches_a_real_run() {
    let home = scratch_home("cf-armed");
    let (rows, debug, stderr) = drive_in(&home, Some("1"), None, None);
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the run ended unproved with the gate on, so the rewrite must have been attempted. \
         requests made: {}\nstderr: {stderr}",
        rows.len()
    );
    assert!(
        store_path(&home).exists(),
        "the accepted set must still be written; the fill only ever ADDS to it. stderr: {stderr}"
    );
    assert!(
        debug.contains(FILL_MARKER),
        "the switch is on and a set was accepted, so `apply_count_fill` must have run and logged. \
         debug sink: {debug}\nstderr: {stderr}"
    );
    // A cold scope consults nothing, so there are no witnessed steps to count. The line must say
    // that rather than claim a fill: `filled=none` with `no witnessed steps` is the honest reading,
    // and a line that claimed a directive here would be the fill inventing evidence.
    assert!(
        debug.contains("filled="),
        "the line must always state what was filled, even when nothing was. sink: {debug}"
    );
}

/// THE NEGATIVE TWIN: the same failing run with the switch explicitly off writes no line at all.
///
/// This is the opt-out arm — since #76 the fill is ON when the variable is absent, so the arm spells
/// `0` rather than omitting it — and the claim is stronger than "the fill added nothing": with the
/// switch off `apply_count_fill` is never CALLED, so no line can exist. Asserted on the sink rather
/// than on the store because a `filled=none` line would be indistinguishable from a run that counted
/// and declined — and that ambiguity is what this arm exists to remove.
#[test]
fn the_count_fill_switch_off_never_reaches_the_fill() {
    let home = scratch_home("cf-off");
    let (rows, debug, stderr) = drive_in(&home, Some("0"), None, None);
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the agent gate is still on, so the rewrite must still be spent — the fill is a separate \
         arm. requests made: {}\nstderr: {stderr}",
        rows.len()
    );
    assert!(
        !debug.contains(FILL_MARKER),
        "with the switch off the fill must not be reached at all. debug sink: {debug}\n\
         stderr: {stderr}"
    );
    assert!(
        store_path(&home).exists(),
        "the off arm still writes the writer's own set — only the fill is off. stderr: {stderr}"
    );
}

/// #752 candidate 3's activation witness: with BOTH the explore switch and #788's explicit training
/// switch on, a live run FORCES a never-taken kind and says so in the debug sink.
///
/// The point is reachability, the same one the fill's positive arm makes: the switches have to
/// survive `from_env`, the armed window and the `RunKind::Training` gate to be legible here. #788
/// makes the training flag load-bearing — an interactive run is never steered — so arming `explore`
/// alone is now a different (negative) case, tested below. The scope is seeded with a LIVE generation
/// whose lesson names no on-table kind — the only state in which a consultation happens at all and
/// yet nothing has strong evidence, which is exactly the situation exploration exists for.
#[test]
fn the_explore_switch_forces_a_pick_in_a_real_run() {
    let home = scratch_home("exf-armed");
    seed_live_generation(&home);
    let (rows, debug, stderr) = drive_in(&home, None, Some("1"), Some("1"));
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the run must end unproved for a recovery choice to open at all. requests made: {}\n\
         stderr: {stderr}",
        rows.len()
    );
    assert!(
        debug.contains(EXPLORE_MARKER),
        "the switch is on, the run kind is training and no lesson names an offered kind, so \
         `exploration_pick` must have forced one and logged it. debug sink: {debug}\n\
         stderr: {stderr}"
    );
    assert!(
        debug.contains("forced="),
        "the forcing line must name the option it forced. sink: {debug}"
    );
}

/// THE NEGATIVE TWIN for exploration: the SAME seeded fixture, explore switch unset, forces nothing.
///
/// The seed matters here as much as in the positive arm: without it both arms would skip the
/// consultation, and "no forcing happened" would be true for the wrong reason. With the same live
/// set on both sides the only difference is the switch, so the absence of the line is the switch's
/// doing. A line saying "forced nothing" would be indistinguishable from a run that considered
/// forcing and declined, so the claim is unreachability, not silence about a decision.
#[test]
fn the_explore_switch_off_forces_nothing() {
    let home = scratch_home("exf-off");
    seed_live_generation(&home);
    let (rows, debug, stderr) = drive_in(&home, None, None, None);
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the agent gate is still on, so the same failing run still writes lessons — exploration is \
         a separate arm. requests made: {}\nstderr: {stderr}",
        rows.len()
    );
    assert!(
        !debug.contains(EXPLORE_MARKER),
        "with the switch absent `exploration_pick` returns before it can force anything. debug \
         sink: {debug}\nstderr: {stderr}"
    );
}

/// #788 THE SAFETY CASE, end to end: `JACK_REASONING_EXPLORE=1` in an ordinary interactive session
/// with NO training flag forces NOTHING.
///
/// This is the bug as reported: a real interactive task was being steered onto a never-tried option
/// because the run kind silently defaulted to training. The arm is byte-identical to the positive
/// test above except that `JACK_REASONING_TRAINING` is unset, and the seeded set is the same, so the
/// absent forcing line can only be the run kind's doing. The run must still be REACHABLE — the
/// rewrite is spent and the store written — or "no forcing" would be true for the wrong reason.
#[test]
fn an_interactive_session_with_explore_armed_never_forces() {
    let home = scratch_home("exf-interactive");
    seed_live_generation(&home);
    let (rows, debug, stderr) = drive_in(&home, None, Some("1"), None);
    assert!(
        has_marker(&rows, REWRITE_MARKER),
        "the run must end unproved for a recovery choice to open at all. requests made: {}\n\
         stderr: {stderr}",
        rows.len()
    );
    assert!(
        !debug.contains(EXPLORE_MARKER),
        "explore is armed but this run never said training, so a real task must keep the pick it \
         decided and `#752 explore: forced=` must not appear. debug sink: {debug}\nstderr: {stderr}"
    );
    assert!(
        !debug.contains("forced="),
        "and no forcing line at all, for the same reason. sink: {debug}"
    );
    // The safety half #788 must not trade away: an interactive run still LEARNS.
    assert!(
        store_path(&home).exists(),
        "an interactive run still writes its lesson set — only the steering waited for training. \
         stderr: {stderr}"
    );
    assert!(
        debug.contains("kind=interactive"),
        "the summary must SAY the run was interactive, so the negative read is legible. \
         sink: {debug}"
    );
}
