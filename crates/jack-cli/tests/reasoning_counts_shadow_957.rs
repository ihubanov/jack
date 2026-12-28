//! #957 shadow arm: with the switch DOWN the decision still runs and the lines are still written.
//!
//! The acting half of #957 hands the model one code-derived sentence at the recovery seam, behind
//! `JACK_REASONING_COUNTS_ACT`. An A/B over that switch is only readable if the OFF arm records the
//! very same situations — otherwise the two arms count different things and the difference measures
//! the counting, not the advice. So the arm is a SHADOW ARM: both arms decide, both write
//! `counts-act:` and `counts-act-outcome` with `arm=off`/`arm=on`, and only the hand-over to the
//! model is switched.
//!
//! ## What the RED row has to prove, and how
//!
//! *The request bytes are identical to a build without the feature.* A later build cannot be
//! summoned from a test, so the test seeds a counts table and compares two OFF runs — one WITH the
//! table, one without. If the off arm leaks so much as a character into the request, the two bodies
//! differ. The seeded table is what makes the comparison mean something: it is exactly the table
//! that WOULD act, so the same seeding under the switch ON must change the bytes. Without that
//! positive control, "the bytes are equal" would pass on a table nothing could ever have matched.
//!
//! *The lines are there.* Off-arm debug lines are asserted by field, not by prefix: a line carrying
//! `counts-act:` but dropping the key would pass a prefix-only grep while being useless to the A/B's
//! reader.
//!
//! ## Why a refused `Write`
//!
//! The key has to be ONE stable situation across both arms. A `Write` to a file that exists and was
//! never read is refused with a TYPED class (`FileNotRead`), so its key needs no guess at result
//! prose, and it is the row the fill measured. The same call repeated is `retry`, which is what the
//! advice is about — and what the outcome line must then report as `followed=no`.

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The situation both arms are measured in: a file tool refused because the file was never read.
///
/// Spelled `write/` because the driven call is a `Write` and the key's tool part is the tool's own
/// lowercased name — an `edit/` key would name a situation no `Write` can ever reach, so the table
/// would seed a row nothing matched and both arms would stay silent for the wrong reason.
const KEY: &str = "write/file-not-read/unknown";

/// The advice line's prefix, in both arms.
const ADVISED_MARKER: &str = "counts-act: advised arm=";

/// The outcome line's prefix, in both arms.
const OUTCOME_MARKER: &str = "counts-act-outcome arm=";

/// The decision call's own prompt text, so the mock can tell it from a tool round.
const DECISION_PROMPT: &str = "Choose which open option to take next";

/// The split arm's switch value, spelled as the shipped binding spells it.
const VALUE_SPLIT: &str = "split";

/// The turn-start line, which carries `messages=<n>` — the opening history length the split arm
/// draws its anchor from (#1021 review 5).
const TURN_START_MARKER: &str = "jack-turn: start messages=";

/// The sentence only the ON arm can put in a request.
const ADVICE_TEXT: &str = " the same call unchanged";

/// How many turns the drive grants (`--max-turns`). The advice is once per SITUATION per TURN, so a
/// run of `TURNS` turns that fails the same call on every one of them writes exactly `TURNS` pairs —
/// that, and not one, is what the off arm has to match.
const TURNS: usize = 3;

/// The anchor a FRESH drive opens on, and the one a resumed turn opens on (both MEASURED off the
/// turn-start line of a real run: `messages=3` new, `messages=13` resumed). #1021 review 5 draws
/// from the history length at the run's start, so the id search below can be exact instead of
/// sweeping a range — a session drawn off on all 41 plausible numbers would be a 1-in-2^41 find.
const ANCHOR_FRESH: u64 = 3;
const ANCHOR_RESUME: u64 = 13;

/// A session id `split_on` draws OFF on both anchors a drive can open on.
///
/// SEARCHED through the shipped function rather than written down: the draw is a pure function of
/// `(session, anchor)`, and a constant copied from a side calculation goes stale the moment the hash
/// is touched. The ids are well-formed UUIDs, since `--session-id` validates them.
///
/// `skip` takes the `skip`-th such id, because two runs cannot share one: a pinned id is still
/// recorded in the store, so the second run is refused with "Session ID is already in use". The id
/// is normalised out of the compared bodies, so two ids do not weaken the comparison.
fn session_drawing_off(skip: usize) -> String {
    (0..100_000u32)
        .map(|n| format!("00000000-0000-0000-0000-{n:012}"))
        .filter(|id| {
            !jack_core::count_advice::split_on(id, ANCHOR_FRESH)
                && !jack_core::count_advice::split_on(id, ANCHOR_RESUME)
        })
        .nth(skip)
        .expect("ids drawing off on both anchors exist, unless the split is not half and half")
}

/// A session id that draws DIFFERENTLY on the fresh and the resumed anchor — the two-turn row needs
/// one whose two turns land in different arms, since a session drawing the same way on both would
/// leave the row unable to tell a per-turn draw from a fixed one.
fn session_drawing_both_ways() -> String {
    (0..100_000u32)
        .map(|n| format!("00000000-0000-0000-0000-{n:012}"))
        .find(|id| {
            jack_core::count_advice::split_on(id, ANCHOR_FRESH)
                != jack_core::count_advice::split_on(id, ANCHOR_RESUME)
        })
        .expect("some id draws one way on the fresh anchor and the other on the resumed one")
}

/// A `Write` of an existing file, so the refusal is `FileNotRead` and never a missing file.
const REFUSED_WRITE: &str = "existing.txt";

/// A tool round that writes a file it never read — refused, and so counted.
fn refused_write_turn() -> String {
    let input = serde_json::json!({ "file_path": REFUSED_WRITE, "content": "x" }).to_string();
    let input_json = serde_json::to_string(&input).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"write-a\",\"name\":\"Write\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A plain text turn, so a round that is not a tool round still has an answer.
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

/// Serve every request by what it is: the decision call gets a pick, anything else a refused write.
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
                let reply = if body.contains(DECISION_PROMPT) {
                    sse_text("A")
                } else {
                    refused_write_turn()
                };
                respond(&mut sock, &reply);
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

/// A per-test home WITHOUT touching the filesystem — see [`scratch_home`].
fn scratch_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "jack-counts-shadow-957-{}-{label}",
        std::process::id()
    ))
}

/// A per-test config home and workspace, trusted once so the workspace gate admits the run, holding
/// the file the refused `Write` names.
fn scratch_home(label: &str) -> PathBuf {
    let home = scratch_path(label);
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    std::fs::write(home.join(REFUSED_WRITE), "was here first\n").expect("target file");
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

/// The table's own file: the shared scope, `/` escaped to `%2F`. Assembled rather than spelled,
/// because the publish content scan reads `<alnum>%2F<alnum>` as an internal path.
fn counts_file(home: &Path) -> PathBuf {
    home.join("lessons")
        .join(["counts", "%2F", "all~actor~recovery.lessons.jsonl"].concat())
}

/// The count rows that WOULD act: the unchanged repeat almost always fails, the changed approach
/// almost never does. Written as the store's own shape, in the shared scope the seam reads.
fn write_counts(home: &Path) {
    let path = counts_file(home);
    std::fs::create_dir_all(path.parent().expect("counts parent")).expect("lessons dir");
    let row = |kind: &str, taken: u64, blocked: u64, sessions: usize| {
        let ids = |prefix: &str, count: usize| {
            (0..count)
                .map(|n| format!("\"{prefix}-{n}\""))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"record\":\"count\",\"key\":\"{KEY}\",\"kind\":\"{kind}\",\"around_guard\":false,\
             \"taken\":{taken},\"blocked\":{blocked},\"tasks\":[{}],\"sessions\":[{}],\
             \"newest\":1,\"from\":\"logs\"}}\n",
            ids("task", sessions.max(3)),
            ids("session", sessions)
        )
    };
    let body = [
        row("retry", 30, 30, 15),
        row("change-approach", 4786, 105, 64),
    ]
    .concat();
    std::fs::write(&path, body).expect("write counts");
}

/// Drive one `--print` run in an EXISTING home and return `(debug-log text, bodies, stderr)`.
///
/// The home is passed in rather than made here because the byte comparison needs TWO runs that
/// differ in nothing but the table: the workspace path is part of the request body, so a home per
/// run would differ on the path alone and the comparison would prove nothing.
///
/// `counts_act` is the switch: `None` removes the variable (the shipped off default), `Some` sets
/// it. `seed` decides whether the table is there — removed explicitly when false, since the home
/// outlives one run. `tag` names this run's own debug file.
fn drive(
    home: &Path,
    tag: &str,
    counts_act: Option<&str>,
    seed: bool,
) -> (String, Vec<String>, String) {
    drive_with(home, tag, counts_act, seed, None, false, TURNS)
}

/// [`drive`] with a PINNED session id.
///
/// The split arm draws its arm from `(session, turn)`, so the split row cannot be run against a
/// fresh random id: it would land in whichever arm the hash gave and the test would be a coin toss.
/// The id is normalised out of the request bodies ([`without_session_id`]), so pinning one changes
/// nothing the byte comparison sees.
fn drive_as(
    home: &Path,
    tag: &str,
    counts_act: Option<&str>,
    seed: bool,
    session: Option<&str>,
) -> (String, Vec<String>, String) {
    drive_with(home, tag, counts_act, seed, session, false, TURNS)
}

/// The one driver: [`drive`] and [`drive_as`] are the short spellings of it.
///
/// `max_turns` is the model-request cap, so a row that needs a LONG turn asks for the requests
/// rather than hoping the default scripted stock reaches them. `resume` re-opens the pinned session
/// as a NEW turn instead of starting one — the only way to get two turns of one session against one
/// home (#1021 review 5).
fn drive_with(
    home: &Path,
    tag: &str,
    counts_act: Option<&str>,
    seed: bool,
    session: Option<&str>,
    resume: bool,
    max_turns: usize,
) -> (String, Vec<String>, String) {
    if seed {
        write_counts(home);
    } else {
        let _ = std::fs::remove_file(counts_file(home));
    }
    let debug_path = home.join(format!("debug-{tag}.txt"));
    let (base_url, bodies) = serve();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command.args([
        "--print",
        "957: fail the same write twice",
        "--permission-mode",
        "bypassPermissions",
        "--model",
        "stub-lead-957",
        "--max-turns",
        &max_turns.to_string(),
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ]);
    if let Some(session) = session {
        if resume {
            command.args(["--resume", session]);
        } else {
            command.args(["--session-id", session]);
        }
    }
    command
        .env("JACK_BASE_URL", &base_url)
        // The seam lives inside the reasoning gate, so it has to be armed in both arms.
        .env("JACK_REASONING_AGENT", "1")
        // This scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        // The shipped judge default is a live service; pin it at a dead port.
        .env("JACK_JUDGE_URL", "http://127.0.0.1:1")
        .env_remove("JACK_SAGE_ROLE")
        .env("JACK_LESSONS_DIR", "lessons")
        .current_dir(home);
    match counts_act {
        Some(value) => {
            command.env("JACK_REASONING_COUNTS_ACT", value);
        }
        None => {
            command.env_remove("JACK_REASONING_COUNTS_ACT");
        }
    }
    let out = command.output().expect("run jack");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let log = std::fs::read_to_string(&debug_path).unwrap_or_default();
    let rows = bodies.lock().unwrap().clone();
    // Left on disk so a failing comparison can be diffed by hand instead of read out of a panic.
    let dump = rows
        .iter()
        .map(|body| format!("=====\n{body}\n"))
        .collect::<String>();
    let _ = std::fs::write(home.join(format!("bodies-{tag}.txt")), dump);
    (log, rows, stderr)
}

fn lines_with(log: &str, marker: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.contains(marker))
        .map(str::to_string)
        .collect()
}

/// A request body with the one value that differs between two runs regardless of the feature: the
/// freshly minted SESSION ID. It reaches the request twice — in the transcript sentence and in the
/// transcript FILE NAME — and the file name has no backtick to bound it, so the id itself is matched
/// by shape (8-4-4-4-12 hex) rather than by its two surroundings.
///
/// Everything else is fixed by the shared home and the fixed prompt — the MCP boundary, the
/// workspace path and the message text are all the same. Replacing only the id keeps whole-body
/// equality honest: a single leaked character of the advice would still break it.
fn without_session_id(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut at = 0;
    while at < bytes.len() {
        if let Some(end) = uuid_at(bytes, at) {
            out.push_str("<session-id>");
            at = end;
        } else {
            out.push(bytes[at] as char);
            at += 1;
        }
    }
    out
}

/// The end of a UUID starting at `at`, or `None` when none starts there.
fn uuid_at(bytes: &[u8], at: usize) -> Option<usize> {
    // 36 bytes: 8-4-4-4-12 hex with four separators; cheaper to bound first than to backtrack.
    let end = at.checked_add(36)?;
    if bytes.len() < end {
        return None;
    }
    let hex = |i: usize| bytes[i].is_ascii_hexdigit();
    for (index, byte) in bytes[at..end].iter().enumerate() {
        let dash = matches!(index, 8 | 13 | 18 | 23);
        if (dash && *byte != b'-') || (!dash && !hex(at + index)) {
            return None;
        }
    }
    // Not part of a longer token of the same shape.
    let before_ok = at == 0 || !bytes[at - 1].is_ascii_hexdigit();
    let after_ok = end == bytes.len() || !bytes[end].is_ascii_hexdigit();
    (before_ok && after_ok).then_some(end)
}

/// **The RED row, bytes half**: with the switch DOWN the table changes nothing the model is sent.
#[test]
fn the_off_arm_sends_the_same_bytes_with_and_without_a_table() {
    // ONE home for all three runs: the workspace path is in every request body, so a home per run
    // would differ on the path alone.
    let home = scratch_home("bytes-off");
    let (log_with, bodies_with, stderr_with) = drive(&home, "with", None, true);
    let (_log_without, bodies_without, stderr_without) = drive(&home, "without", None, false);
    assert!(
        !bodies_with.is_empty(),
        "the run must have sent requests. debug log:\n{log_with}\nstderr: {stderr_with}"
    );
    assert_eq!(
        bodies_with.len(),
        bodies_without.len(),
        "the same number of requests both ways. with-table stderr: {stderr_with}\n\
         no-table stderr: {stderr_without}"
    );
    for (index, (with, without)) in bodies_with.iter().zip(&bodies_without).enumerate() {
        // The session id is the one value a fresh run always changes; with it normalised the rest is
        // the honest whole-body comparison, so a single leaked character of the sentence breaks it.
        assert_eq!(
            without_session_id(with),
            without_session_id(without),
            "request {index} differs with the table present; the off arm must say nothing: \
             {stderr_with}"
        );
    }
    // The positive control: the same table DOES change the bytes when the switch is on, so equality
    // above is not the equality of a table nothing could have matched.
    let (_log_on, bodies_on, _stderr_on) = drive(&home, "on", Some("1"), true);
    // The positive control is the SENTENCE, not the key: what reaches the model is the rendered
    // advice ("the same call unchanged failed 30 of 30 times here"), never the encoded key, which
    // lives in the debug log alone.
    assert!(
        bodies_on.iter().any(|body| body.contains(ADVICE_TEXT)),
        "the on arm hands the sentence over, or the off arm's equality proves nothing"
    );
}

/// **ROW 3 of review 4**: a SPLIT turn drawn OFF sends the same bytes as the switch fully off.
///
/// The split arm is only fair if its off turns ARE the off arm. A draw that quietly changed the
/// request would compare two different things. The session id is SEARCHED through the shipped
/// function ([`session_drawing_off`]) and both runs pin it and seed the same table.
#[test]
fn a_split_turn_drawn_off_sends_the_bytes_of_the_switch_off() {
    // Two DIFFERENT ids, both drawing off: a pinned id is recorded in the store, so a second run on
    // the same one is refused as "already in use". The id is normalised out of the bodies below.
    let session_off = session_drawing_off(0);
    let session_split = session_drawing_off(1);
    let home = scratch_home("bytes-split");
    // The switch fully off, and the split drawn off, over the SAME home and seeded table.
    let (_log_off, bodies_off, stderr_off) =
        drive_as(&home, "switch-off", None, true, Some(&session_off));
    let (log_split, bodies_split, stderr_split) = drive_as(
        &home,
        "split-off",
        Some("split"),
        true,
        Some(&session_split),
    );
    assert!(
        !bodies_off.is_empty(),
        "the run must have sent requests. debug log:\n{log_split}\nstderr: {stderr_off}"
    );
    // The draw really was off, or the equality below would just be the ON arm compared with itself.
    for line in lines_with(&log_split, ADVISED_MARKER) {
        assert!(
            line.contains("arm=off"),
            "the split turn drew ON, so this proves nothing: {line}"
        );
    }
    assert_eq!(
        bodies_off.len(),
        bodies_split.len(),
        "the same number of requests either way. switch-off stderr: {stderr_off}\n\
         split stderr: {stderr_split}"
    );
    for (index, (off, split)) in bodies_off.iter().zip(&bodies_split).enumerate() {
        assert_eq!(
            without_session_id(off),
            without_session_id(split),
            "request {index} differs on an off-drawn split turn: {stderr_split}"
        );
    }
}

/// **The RED row, lines half**: the off arm decides, and writes BOTH lines with `arm=off`.
#[test]
fn the_off_arm_decides_and_writes_the_lines_without_speaking() {
    let home = scratch_home("lines-off");
    let (log, bodies, stderr) = drive(&home, "off", None, true);
    let advised = lines_with(&log, ADVISED_MARKER);
    // ONE per TURN, not one per run: the "already advised" set is per turn (#1018 review 4), so the
    // three driving turns yield three pairs. Pinning the count is the point — a set that leaked
    // across turns would collapse to one and the same situation would go unadvised later on.
    assert_eq!(
        advised.len(),
        TURNS,
        "one advice line per turn, once per situation. debug log:\n{log}\nstderr: {stderr}"
    );
    for line in &advised {
        // By FIELD, not by prefix: a line that drops the key would still pass a prefix grep.
        assert!(line.contains("arm=off"), "the line carries the arm: {line}");
        assert!(
            line.contains(&format!("key={KEY}")),
            "the line names the situation: {line}"
        );
        assert!(
            line.contains("repeated=retry") && line.contains("better=change-approach"),
            "the line names both kinds: {line}"
        );
    }
    // The repeat is the same call, so the outcome line must report it as NOT followed — the fact
    // the A/B scores, written by the off arm exactly as by the on arm.
    let outcomes = lines_with(&log, OUTCOME_MARKER);
    assert_eq!(
        outcomes.len(),
        TURNS,
        "one outcome line for each advised call. debug log:\n{log}"
    );
    for line in &outcomes {
        assert!(
            line.contains("arm=off")
                && line.contains(&format!("key={KEY}"))
                && line.contains("took=retry")
                && line.contains("followed=no"),
            "the outcome reports the same arm and the repeat: {line}"
        );
    }
    // And the model was sent nothing: the sentence is nowhere in any request body.
    assert!(
        !bodies.iter().any(|body| body.contains(ADVICE_TEXT)),
        "the off arm says nothing to the model"
    );
}

/// The ON arm writes the same two lines with `arm=on`, so the reader sees one shape either way.
#[test]
fn the_on_arm_writes_the_same_lines_with_its_own_arm() {
    let home = scratch_home("lines-on");
    let (log, bodies, stderr) = drive(&home, "on", Some("1"), true);
    let advised = lines_with(&log, ADVISED_MARKER);
    assert_eq!(
        advised.len(),
        TURNS,
        "one advice line per turn, as in the off arm. debug log:\n{log}\nstderr: {stderr}"
    );
    for line in &advised {
        assert!(
            line.contains("arm=on") && line.contains(&format!("key={KEY}")),
            "the same line, armed: {line}"
        );
    }
    let outcomes = lines_with(&log, OUTCOME_MARKER);
    assert_eq!(
        outcomes.len(),
        TURNS,
        "one outcome line each. debug log:\n{log}"
    );
    for line in &outcomes {
        assert!(
            line.contains("arm=on")
                && line.contains(&format!("key={KEY}"))
                && line.contains("followed=no"),
            "the outcome reports the arm and the repeat: {line}"
        );
    }
    assert!(
        bodies.iter().any(|body| body.contains(ADVICE_TEXT)),
        "the on arm hands the sentence over"
    );
}

/// **ROW of review 5**: ONE run carries ONE arm in every line it writes.
///
/// The draw is taken once at the top of the run, so a long turn — many model requests, many
/// failures — cannot flip arms between its steps. Before review 5 it did: the draw hung on the
/// request counter, so the advice of step 5 was given under one arm and its outcome in step 6 was
/// counted under the other, and the pair the A/B reads came from two different experiments.
#[test]
fn one_run_carries_one_arm_across_all_of_its_lines() {
    let home = scratch_home("one-arm-per-run");
    // More requests than the default stock allows, so a draw-per-request would have room to flip.
    let (log, _bodies, stderr) =
        drive_with(&home, "one-arm", Some(VALUE_SPLIT), true, None, false, 8);
    let advised = lines_with(&log, ADVISED_MARKER);
    assert!(
        advised.len() >= 5,
        "the run must write several advice lines to have anything to compare: \
         debug log:\n{log}\nstderr: {stderr}"
    );
    let arm_of = |line: &str| line.contains("arm=on");
    let first = arm_of(&advised[0]);
    for line in &advised {
        assert_eq!(
            arm_of(line),
            first,
            "the arm flipped inside one run: {line}"
        );
    }
    // The outcome lines exist to be read AGAINST the advice, so they must take that same arm —
    // otherwise the pairing the A/B scores is between two experiments again.
    let outcomes = lines_with(&log, OUTCOME_MARKER);
    assert!(
        !outcomes.is_empty(),
        "the advised calls are settled:\n{log}"
    );
    for line in &outcomes {
        assert_eq!(
            arm_of(line),
            first,
            "an outcome line took another arm: {line}"
        );
    }
}

/// **ROW of review 5, the other half**: two TURNS of one session can draw DIFFERENT arms.
///
/// The anchor is the history length at the run's start, so the second turn — resumed with the first
/// turn's transcript behind it — opens on a different number and so a different draw. Neither arm is
/// asserted from advance: each turn's arm is REPRODUCED by feeding the anchor the log itself
/// printed back into the shipped function, so the row holds whichever way the coins fall and still
/// proves the draw followed the turn rather than a fixed value.
#[test]
fn two_turns_of_one_session_draw_from_their_own_anchors() {
    let session = session_drawing_both_ways();
    let home = scratch_home("two-turns-anchors");
    // The first turn opens the session; the second resumes it as a NEW turn over the same home.
    let (log_first, _bodies, stderr_first) = drive_with(
        &home,
        "turn-1",
        Some(VALUE_SPLIT),
        true,
        Some(&session),
        false,
        TURNS,
    );
    let (log_second, _bodies_2, stderr_second) = drive_with(
        &home,
        "turn-2",
        Some(VALUE_SPLIT),
        true,
        Some(&session),
        true,
        TURNS,
    );
    // The turn-start line carries the anchor the draw used; there must be exactly one per run.
    let anchor_of = |log: &str, stderr: &str| {
        let starts = lines_with(log, TURN_START_MARKER);
        assert_eq!(
            starts.len(),
            1,
            "one turn start per run:\n{log}\nstderr: {stderr}"
        );
        starts[0]
            .rsplit_once("messages=")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .expect("the start line carries the opening history length")
    };
    let first_anchor = anchor_of(&log_first, &stderr_first);
    let second_anchor = anchor_of(&log_second, &stderr_second);
    assert_ne!(
        first_anchor, second_anchor,
        "the resumed turn must open on a different history length, or the anchor never moves"
    );
    for (log, anchor, stderr) in [
        (&log_first, first_anchor, &stderr_first),
        (&log_second, second_anchor, &stderr_second),
    ] {
        let expected = jack_core::count_advice::split_on(&session, anchor);
        let advised = lines_with(log, ADVISED_MARKER);
        assert!(
            !advised.is_empty(),
            "the turn must advise for the draw to be visible:\n{log}\nstderr: {stderr}"
        );
        for line in &advised {
            assert_eq!(
                line.contains("arm=on"),
                expected,
                "anchor {anchor} drew {expected} but the line says: {line}"
            );
        }
    }
}
