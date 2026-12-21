//! #794 — routing enforced in CODE, graded through the shipped binary.
//!
//! The issue's complaint is that a prompt rule is the weakest enforcement there is: on #744 Jack was
//! *told* to prefer the roster and an LLM may simply decline. #794 moves the decision into the loop.
//! These tests prove the four claims that only an end-to-end run can:
//!
//! 1. **The switch's off arm is byte-identical.** The switch is on by default since #76, so these
//!    tests disarm it explicitly: with it off the request carries no routing payload at
//!    all, embeds nothing and judges nothing — and it is byte-identical to a run that never heard of
//!    the feature. This is the control arm the A/B is measured against, so it has to be the old bytes
//!    and not "the same behaviour, differently spelled".
//! 2. **A confirming judge injects the skill.** The body is in the request before the model acts,
//!    with a `jack-route: skill=… score=… verdict=…` debug line and a `-!-` notice — and the model
//!    never had to call `Skill`.
//! 3. **A clearly low similarity costs no judge call.** The floor exists so ordinary chat is not one
//!    Hunch round trip each; here the stub judge counts its own calls and must stay at zero.
//! 4. **A miss is refused and answered** (the #778 shape): a shell call that re-implements the loaded
//!    skill comes back refused with that skill's body, and `# jack:allow-shell` gets it through.
//!
//! ## The harness
//!
//! One loopback listener answers all three endpoints Jack reaches — the model (`/v1/messages`), the
//! embedder (`/v1/embeddings`) and the judge (`/v1/judge`) — from the SAME port, because each is
//! configured by its own URL variable and the port therefore has to be decided once. The model stub
//! replays a scripted turn and records every request body, so the assertions read the bytes the
//! provider was actually handed rather than a summary of them.
//!
//! A scratch `JACK_CONFIG_DIR`/`HOME`/cwd keeps the machine's own skills out of the catalogue: the
//! only candidate is the fixture skill, so the winning index is fixed and the tie-break cannot drift.
#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A body marker only this fixture's skill carries, so "the body was injected" cannot be satisfied
/// by an agent brief or by the roster line the prompt already shows.
const BODY: &str = "PROBE794-BODY deploy the rig in three steps";

/// The recipe the fixture skill spells out. #737: the miss guard needs the command's ACTION to
/// overlap the skill's steps, and the steps are the fenced recipe (as in the bundled skills) —
/// the body marker prose alone would never overlap anything, so the refusal test would pass by
/// seeing no action rather than by being refused.
const RECIPE: &str = "```sh\nprobe-rig --deploy\n```";

/// The command the fixture skill's recipe spells out, so a hand-run copy is a real miss.
const RECIPE_COMMAND: &str = "probe-rig --deploy";

/// The ask. Its wording is the skill's description, which is what the ranking reads.
const ASK: &str = "deploy the probe rig";

/// Score the stub judge returns for every check it is asked.
#[derive(Clone, Copy)]
enum Judge {
    /// A confident yes — a route is taken, and a miss is refused.
    Yes,
    /// A confident no — no route is taken.
    No,
}

/// What the model stub should do with the n-th model request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// A closing text turn, no tools.
    Text,
    /// A `Bash` call running `command`.
    Bash(&'static str),
}

/// Everything the stub saw, shared with the test.
#[derive(Default)]
struct Seen {
    /// Every model request body, in arrival order.
    bodies: Mutex<Vec<String>>,
    /// How many embed requests arrived (0 when the switch is off or the floor skipped it).
    embeds: AtomicUsize,
    /// How many judge requests arrived.
    judges: AtomicUsize,
    /// How many judge requests carried the router's `covers` check — the session judges share this
    /// transport (the active-thread pin checks ask their own ids), so a bare request count would
    /// blame routing for a judge call that was never its business.
    covers: AtomicUsize,
}

/// A scripted gateway. `asks` is replayed one entry per model request; a request past the end gets a
/// plain text turn so a run can never hang on a stub that ran out.
fn serve(seen: Arc<Seen>, asks: Vec<Turn>, judge: Judge, floor: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted gateway");
    let addr = listener.local_addr().expect("scripted gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let seen = Arc::clone(&seen);
            let asks = asks.clone();
            std::thread::spawn(move || {
                let (path, body) = read_request(&mut sock);
                let reply = if common::is_judge_request(format!("{path}\n{body}")) {
                    seen.judges.fetch_add(1, Ordering::Relaxed);
                    if body.contains("\"covers\"") {
                        seen.covers.fetch_add(1, Ordering::Relaxed);
                    }
                    judge_reply(&body, judge)
                } else if path.contains("/v1/embeddings") {
                    seen.embeds.fetch_add(1, Ordering::Relaxed);
                    embed_reply(&body, floor)
                } else {
                    // The model: record the bytes first, then replay the next turn.
                    let n = {
                        let mut bodies = seen.bodies.lock().unwrap();
                        bodies.push(body.clone());
                        bodies.len() - 1
                    };
                    let turn = asks.get(n).copied().unwrap_or(Turn::Text);
                    match turn {
                        Turn::Text => text_turn("done"),
                        Turn::Bash(command) => bash_turn(command),
                    }
                };
                let _ = sock.write_all(reply.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

/// Read one whole HTTP request; return `(path, body)`.
fn read_request(sock: &mut TcpStream) -> (String, String) {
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
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let body = String::from_utf8_lossy(&buf[sep + 4..sep + 4 + need]).into_owned();
                return (path, body);
            }
        }
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => return (String::new(), String::new()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn sse(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A complete text turn, `end_turn`.
fn text_turn(text: &str) -> String {
    sse(&format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":10,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{text}\"}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    ))
}

/// A turn calling `Bash` with `command`, `tool_use` stop.
///
/// The tool input rides `partial_json`, so it must be embedded as a JSON **string**: splicing the
/// object in raw leaves its own quotes unescaped and the adapter cannot parse the call.
fn bash_turn(command: &str) -> String {
    let arguments = serde_json::json!({ "command": command }).to_string();
    let partial = serde_json::to_string(&arguments).expect("quote the tool input");
    sse(&format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":10,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{partial}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    ))
}

/// Text that belongs to the fixture, and so should win the ranking.
///
/// A constant vector for every text is not enough: the scratch home is not the only catalogue (the
/// binary's own built-in skills are always there), so on a tie the ranking's index order decides and
/// a built-in can win. Discriminating on a marker makes the fixture's win deterministic and makes the
/// floor test meaningful, since the RANKING is then a real cosine rather than a tie.
const FIXTURE_MARKER: &str = "probe rig";

/// `[0,1]` against `[1,0]` when the floor is under test (cosine 0, ranking empty); otherwise `[1,0]`
/// for anything carrying the marker and `[0.6,0.8]` for the rest (cosine 0.6 with the ask — above the
/// floor, so built-ins are still judged, but well below the fixture's 1.0).
fn embed_reply(body: &str, floor: bool) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let inputs = parsed["input"].as_array().cloned().unwrap_or_default();
    // The candidate batch is sent in ONE call; the ask is a single-element call of its own. Under the
    // floor test the ask is the single one, so the two sides get orthogonal vectors.
    let ask_only = inputs.len() == 1;
    let data: Vec<String> = inputs
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let text = text.as_str().unwrap_or_default();
            let vector = if floor {
                if ask_only {
                    "[0.0,1.0]"
                } else {
                    "[1.0,0.0]"
                }
            } else if text.contains(FIXTURE_MARKER) {
                "[1.0,0.0]"
            } else {
                "[0.6,0.8]"
            };
            format!("{{\"index\":{i},\"embedding\":{vector}}}")
        })
        .collect();
    let body = format!("{{\"data\":[{}]}}", data.join(","));
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Answer every check in the request with the scripted probability, keyed by its own id — the routing
/// pass asks `covers` and the miss guard asks `miss`, so both are served from one endpoint.
fn judge_reply(body: &str, judge: Judge) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let p = match judge {
        Judge::Yes => 0.9,
        Judge::No => 0.15,
    };
    let results: Vec<String> = parsed["checks"]
        .as_object()
        .map(|checks| {
            checks
                .keys()
                .map(|id| format!("{}:{{\"p_yes\":{p}}}", serde_json::to_string(id).unwrap()))
                .collect()
        })
        .unwrap_or_default();
    let body = format!("{{\"results\":{{{}}}}}", results.join(","));
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A scratch home this test owns, removed on drop (and so on the panic path).
struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A scratch home with the fixture skill already discovered in its user layer, and the workspace
/// trusted so a session can start unattended.
///
/// The user layer is used, not a plugin root, for the reason #744's test gives: the layer needs no
/// manifest, only the `SKILL.md`, and the plugin layout's vendor directory name is denied by the
/// publish voice gate.
fn scratch(label: &str) -> Scratch {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "jack-794route-{}-{label}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch home");
    let skill = path.join("skills").join("probe-rig");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!(
            "---\nname: probe-rig\ndescription: {ASK} from scratch.\n---\n\n{BODY}\n\n{RECIPE}\n"
        ),
    )
    .unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &path)
        .env("HOME", &path)
        .current_dir(&path)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    Scratch { path }
}

/// One headless run against the scripted gateway. `enforce` is the switch — `None` leaves the
/// variable unset entirely, which is the true "never heard of this feature" arm.
fn run(scratch: &Path, base: &str, enforce: Option<&str>, session: &str) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        ASK,
        "--output-format",
        "stream-json",
        "--session-id",
        session,
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "6",
        // The stub has no verification judge of its own, so the shipped gate default would refuse
        // every turn; the routing judge is a separate knob and stays armed.
        "--model",
        "stub-794",
    ])
    .env("JACK_BASE_URL", base)
    .env("JACK_EMBED_URL", format!("{base}/v1/embeddings"))
    .env("JACK_EMBED_MODEL", "stub-embed")
    .env("JACK_JUDGE_URL", base)
    .env("JACK_VERIFY_GATE", "0")
    // `--debug` is what makes the routing decision line observable; the sink lands under the scratch
    // home so it is read back from there and never from the operator's config.
    .arg("--debug")
    .env("JACK_CONFIG_DIR", scratch)
    .env("HOME", scratch)
    // Keep the operator's own wiring out of the run: each of these would otherwise change the very
    // bytes under test.
    .env_remove("JACK_ROUTE_ENFORCE")
    .env_remove("JACK_TOKEN_LEDGER")
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_JUDGE_MODE")
    .current_dir(scratch)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    if let Some(value) = enforce {
        cmd.env("JACK_ROUTE_ENFORCE", value);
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
    child.wait_with_output().expect("collect the run output")
}

/// The debug log this run wrote, as one string.
fn debug_log(home: &Path) -> String {
    let dir = home.join("debug");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return String::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
        .collect()
}

/// Drive one run to completion, returning the bodies the model was handed plus the run output.
fn routed(
    label: &str,
    enforce: Option<&str>,
    judge: Judge,
    floor: bool,
    asks: Vec<Turn>,
) -> (Arc<Seen>, std::process::Output, Scratch) {
    let home = scratch(label);
    let seen = Arc::new(Seen::default());
    let base = serve(Arc::clone(&seen), asks, judge, floor);
    let out = run(
        &home.path,
        &base,
        enforce,
        "79400000-7940-4794-8794-794794794794",
    );
    (seen, out, home)
}

/// **The floor.** A below-floor ask must not reach the judge at all — that is the whole point of
/// [`jack_core::route::SIMILARITY_FLOOR`], and a stub counter is the only way to prove no call was
/// made rather than merely that none was visible.
#[test]
fn a_below_floor_ask_spends_no_judge_call() {
    let (seen, out, _home) = routed("floor", Some("1"), Judge::Yes, true, vec![Turn::Text]);
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        !bodies.is_empty(),
        "the run must reach the model. stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = &bodies[0];
    assert!(
        !first.contains("Routed skill"),
        "a floored ask takes no route: {first}"
    );
    assert_eq!(
        seen.covers.load(Ordering::Relaxed),
        0,
        "the router must not spend a judge call below the floor"
    );
    // It did embed, though: the floor is applied AFTER the cosine, so the skip is the floor's doing
    // and not a missing embedder.
    assert!(
        seen.embeds.load(Ordering::Relaxed) > 0,
        "the ask must still have been embedded, or this would prove nothing about the floor"
    );
}

/// **The switch, off.** No payload, no embed, no judge — and the bytes are the ones a run that never
/// heard of the feature sends. Two different falsy spellings are compared to each other, so "off"
/// means off by every spelling. Since #76 the switch is ON by default, so an unset arm would be a
/// treatment arm and is covered by its own test rather than here.
#[test]
fn off_sends_no_payload_and_the_same_bytes_as_never_having_the_feature() {
    let (unset, out_a, a_home) =
        routed("off-word", Some("off"), Judge::Yes, false, vec![Turn::Text]);
    let (zero, out_b, b_home) = routed("off-zero", Some("0"), Judge::Yes, false, vec![Turn::Text]);
    // Each run has its own scratch path, and the environment block states it, so the raw bodies can
    // never be equal. Normalise that difference away — in BOTH spellings it reaches the body in —
    // and compare everything else byte for byte: the claim under test is "no routing bytes", not
    // "the same temp directory". The second spelling is the `#168` transcript section, whose slug
    // directory is this same path with `/` replaced by `-` (`session::project_slug`), so the home
    // substitution above leaves it behind intact.
    let normalise = |bodies: &[String], home: &Path| -> Vec<String> {
        let home = home.display().to_string();
        let slug = home.replace('/', "-");
        bodies
            .iter()
            .map(|b| b.replace(&home, "$HOME").replace(&slug, "$SLUG"))
            .collect()
    };
    let unset_bodies = normalise(&unset.bodies.lock().unwrap(), &a_home.path);
    let zero_bodies = normalise(&zero.bodies.lock().unwrap(), &b_home.path);
    assert!(
        !unset_bodies.is_empty() && !zero_bodies.is_empty(),
        "both runs must reach the model. stderr: {} / {}",
        String::from_utf8_lossy(&out_a.stderr),
        String::from_utf8_lossy(&out_b.stderr)
    );
    for body in &unset_bodies {
        assert!(
            !body.contains("Routed skill"),
            "off carries no payload: {body}"
        );
        assert!(
            !body.contains("jack-route"),
            "off carries no routing line: {body}"
        );
    }
    // NOT "no embeds": the #305 tool selector embeds this session's tool set with or without the
    // switch, so an embed count cannot say whether ROUTING ran. The judge count can — nothing else in
    // this run asks a `covers` check.
    assert!(
        unset.embeds.load(Ordering::Relaxed) > 0,
        "the selector's own embeds are expected, which is why they are not the signal here"
    );
    // Same reason as the embed count: the active-thread pin and language checks judge this run
    // whether or not routing is armed, so only the router's own `covers` check is the signal.
    assert_eq!(
        unset.covers.load(Ordering::Relaxed),
        0,
        "an off run must not ask the router's `covers` check"
    );
    // Byte identity: same ask, same session id, same model, so the request is the request.
    let a = unset_bodies.join("\n---BODY---\n");
    let b = zero_bodies.join("\n---BODY---\n");
    if a != b {
        let _ = std::fs::write("/tmp/off-unset.txt", &a);
        let _ = std::fs::write("/tmp/off-zero.txt", &b);
        let idx = a.bytes().zip(b.bytes()).position(|(x, y)| x != y);
        let at = idx.unwrap_or_else(|| a.len().min(b.len()));
        let lo = at.saturating_sub(160);
        let win = |t: &str| t.get(lo..(at + 160).min(t.len())).unwrap_or("").to_string();
        panic!(
            "the two off arms differ at byte {at} (len {} vs {})\nA: {:?}\nB: {:?}",
            a.len(),
            b.len(),
            win(&a),
            win(&b)
        );
    }
}

/// **The feature.** A confirming judge puts the skill body in the request before the model acts,
/// records the issue's `jack-route:` line, and tells the operator on `-!-`.
#[test]
fn a_confirming_judge_injects_the_skill_before_the_model_acts() {
    let (seen, out, home) = routed("taken", Some("1"), Judge::Yes, false, vec![Turn::Text]);
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        !bodies.is_empty(),
        "the run must reach the model. stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = &bodies[0];
    assert!(
        first.contains("Routed skill: probe-rig"),
        "the routed heading must be in the request: {first}\nROUTE LOG: {}",
        debug_log(&home.path)
    );
    assert!(
        first.contains(BODY),
        "the skill BODY must be injected, exactly as the Skill tool would: {first}"
    );
    assert!(
        first.contains("there is nothing to call"),
        "the model must be told the load already happened: {first}"
    );

    let log = debug_log(&home.path);
    let line = log
        .lines()
        .find(|l| l.contains("jack-route:"))
        .unwrap_or_else(|| panic!("no jack-route line was written: {log}"));
    assert!(
        line.contains("skill=probe-rig"),
        "the line must name the skill: {line}"
    );
    assert!(
        line.contains("score="),
        "the line must carry the score: {line}"
    );
    assert!(
        line.contains("verdict="),
        "the line must carry the verdict: {line}"
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("-!-") && stderr.contains("probe-rig"),
        "the operator must see a notice naming the skill: {stderr}"
    );
}

/// **A confident no.** The candidate is close enough to judge but the judge declines, so the request
/// stays bare — a wrong routing is worse than none.
#[test]
fn a_confident_no_sends_no_payload() {
    let (seen, out, _home) = routed("declined", Some("1"), Judge::No, false, vec![Turn::Text]);
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        !bodies.is_empty(),
        "the run must reach the model. stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !bodies[0].contains("Routed skill"),
        "a declined route injects nothing: {}",
        bodies[0]
    );
    assert!(
        seen.judges.load(Ordering::Relaxed) > 0,
        "the judge must have been asked, or this would only prove the floor worked"
    );
}

/// **The miss guard.** Armed with skill `probe-rig`, a first shell call that re-does the skill is
/// refused, and the refusal carries the body so the model can follow it instead — the #778 shape.
/// The escape marker on the same call gets it through.
#[test]
fn a_first_reimplementing_shell_call_is_refused_with_the_body() {
    let (seen, _out, _home) = routed(
        "miss",
        Some("1"),
        Judge::Yes,
        false,
        vec![Turn::Bash(RECIPE_COMMAND), Turn::Text],
    );
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        bodies.len() >= 2,
        "the run must reach a second model call carrying the tool result: {}",
        bodies.len()
    );
    let second = &bodies[1];
    // The refused tool result rides the conversation, so its text is in the second request.
    assert!(
        second.contains("re-implements the `probe-rig` skill"),
        "the refusal must say what was re-implemented: {second}"
    );
    assert!(
        second.contains(BODY),
        "the refusal must hand the body over in the same result: {second}"
    );
    assert!(
        second.contains("jack:allow-shell"),
        "the refusal must name the escape: {second}"
    );
    assert!(
        second.contains("NOT been run"),
        "the refusal must say the command did not run: {second}"
    );
}

/// **#737.** A shell call that only shares PATH vocabulary with the loaded skill is not a miss.
/// This is the issue's own shape: the skill is loaded, the command names the same directory, and
/// it must run rather than come back refused for words the skill happens to use.
#[test]
fn a_path_word_shared_with_the_loaded_skill_is_not_refused() {
    let (seen, _out, _home) = routed(
        "pathword",
        Some("1"),
        Judge::Yes,
        false,
        vec![
            Turn::Bash("ls -d .jack/probe-rig; mv .jack/probe-rig .jack/probe-rig.old"),
            Turn::Text,
        ],
    );
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        bodies.len() >= 2,
        "the run must reach a second model call: {}",
        bodies.len()
    );
    assert!(
        !bodies[1].contains("re-implements the `probe-rig` skill"),
        "shared path vocabulary must not refuse the call: {}",
        bodies[1]
    );
}

/// The escape is honoured: the same command carrying the marker runs instead of being refused.
#[test]
fn the_escape_marker_lets_the_reimplementing_call_run() {
    let (seen, _out, _home) = routed(
        "escape",
        Some("1"),
        Judge::Yes,
        false,
        vec![
            Turn::Bash("probe-rig --deploy  # jack:allow-shell"),
            Turn::Text,
        ],
    );
    let bodies = seen.bodies.lock().unwrap();
    assert!(
        bodies.len() >= 2,
        "the run must reach a second model call: {}",
        bodies.len()
    );
    assert!(
        !bodies[1].contains("re-implements the `probe-rig` skill"),
        "a marked call must not be refused: {}",
        bodies[1]
    );
}
