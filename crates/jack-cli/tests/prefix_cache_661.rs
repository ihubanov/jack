//! #661 suspect 1, measured without a benchmark: how much of each request a server-side prefix
//! cache could actually reuse, turn to turn.
//!
//! WHY THIS EXISTS. A request tail that is rebuilt on every round defeats the server's prefix
//! cache: the shared leading bytes stop at the first difference, and everything after it is
//! prefill the cache cannot serve. That cost is invisible in a trial's wall clock because it is
//! paid by the endpoint, so it needs its own observation rather than an inference from timings.
//!
//! WHAT THIS DOES. It drives a real headless run through the SHIPPED binary against a scripted
//! provider that RECORDS every request body verbatim, then reports, for each consecutive pair of
//! requests:
//!
//!   * total bytes of each request,
//!   * the length of the longest common PREFIX in bytes,
//!   * that prefix as a share of the earlier request,
//!   * where the first difference falls, named as a block: the system text, the tool list, an
//!     early message, or the rebuilt tail.
//!
//! The script makes `TURNS` model rounds, each issuing one `Bash` call, and every second one FAILS
//! (`exit 3`), so the failing-call path is inside the measured window rather than beside it.
//!
//! THE SETTINGS ARE A BENCHMARK TRIAL'S, not a test's convenience settings: a plain `--print` run
//! with the default adapter, the default system prompt, the full default tool list, the default
//! window and token cap, and no `--system-prompt` override. A measurement taken under a special
//! configuration would not answer the question asked.
//!
//! THE ONE INVARIANT THIS PINS. The shared leading bytes between consecutive requests must never
//! fall below
//!
//!     previous_request_bytes - (blocks the code documents as REBUILT on every request)
//!
//! The rebuilt set is taken from the code, not invented here:
//!
//!   * [`RESEAT_FRAME_BYTES`] — the #470 re-seat frame, pushed as its own message immediately
//!     before the moved live ask on every non-opening request (`RESEAT_ALREADY_DELIVERED_FRAME` in
//!     `crates/jack-core/src/agent.rs`). Its length is not trusted: the test measures the block in
//!     the request it actually observed and refuses if the literal has drifted.
//!   * [`LANGUAGE_DIRECTIVE_BYTES`] — the #615 `<response-language>` block appended to the tail of
//!     the last user message on every request (`response_language_directive`, same file). Measured
//!     the same way, and refused if it has drifted.
//!   * the injected memory block and the per-turn ledgers equally document themselves as rebuilt per
//!     request, but they carry no fixed size, so they are not sized here.
//!
//! The allowance is therefore derived STRUCTURALLY rather than by summing those blocks: both named
//! blocks live in the last two messages of the assembled request (the re-seat frame, and the ask the
//! directive is appended to), so [`rebuilt_allowance`] takes the bytes from the start of the
//! second-to-last message to the end of the body. A difference EARLIER than that is not something
//! the code documents as rebuilt, and is what the pin catches. This deliberately does not fit the
//! bound to today's numbers — a bound chosen to pass is not a bound.
//!
//! IF THIS IS RED, DO NOT RE-FIT IT HERE. The numbers are the finding: they belong on #661. The
//! smallest change that would make the tail append-only is one where nothing already sent is
//! rewritten in place — the re-seat frame and the language directive are injected as NEW tail
//! messages instead of being spliced ahead of the ask, so every earlier message keeps its bytes and
//! the cache keeps everything up to the previous request's end.
//!
//! Run it where a compile is allowed (Jetson or CI — never the dev laptop):
//!
//! ```text
//! cargo test -p jack-cli --features live-transport --test prefix_cache_661 -- --nocapture
//! ```
//!
//! `--nocapture` matters: the table goes to stdout, and libtest swallows it otherwise.
#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// How many model rounds the scripted provider drives. Twelve is the brief's "about 12 turns": long
/// enough that a per-round rebuild shows up as a trend, short enough to stay a CI-sized run.
const TURNS: usize = 12;

/// `RESEAT_ALREADY_DELIVERED_FRAME` is 416 bytes — the literal in `crates/jack-core/src/agent.rs`
/// with its `\`-continuations folded out. Restated rather than imported because the constant is
/// private to `jack-core`; [`reseat_frame_len_in`] re-derives it from an observed request and the
/// test refuses if the two disagree, so a drift in the source turns this RED instead of silently
/// widening the allowance.
const RESEAT_FRAME_BYTES: usize = 416;

/// The `<response-language>` block for the name "English" is 302 bytes: `<response-language>`, the
/// language name, the fixed framing sentence, the same name again, and the close tag. Same
/// restatement rule as above, and the same self-check: [`directive_len_in`] measures the block in a
/// request body and the test refuses if it is not this size.
const LANGUAGE_DIRECTIVE_BYTES: usize = 302;

/// How many messages the code RELOCATES rather than appends on each request: exactly one, the live
/// ask, which `reseat_live_ask` (`crates/jack-core/src/agent.rs`) removes and re-pushes after the
/// #470 re-seat frame. It is not a fitted number: every other message in the transcript keeps its
/// bytes, so a pair that loses more than this one is rewriting history, not re-seating the ask.
const RELOCATED_TAIL: usize = 1;

/// Read one whole HTTP request (head + `Content-Length` body) off the socket.
///
/// Returns the BODY bytes only: those are what a server-side prefix cache sees, so measuring them is
/// the point. A partial read is not fatal — the caller's byte count is then honestly short rather
/// than a fabricated length.
fn read_request_body(sock: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if let Some(sep) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                return buf[sep + 4..sep + 4 + need].to_vec();
            }
        } else {
            break;
        }
    }
    match find(&buf, b"\r\n\r\n") {
        Some(sep) => buf[sep + 4..].to_vec(),
        None => Vec::new(),
    }
}

/// Index of the first occurrence of `needle` in `hay`, or `None`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Longest common prefix of two byte slices, in bytes.
fn lcp(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// The SSE body for one scripted assistant round.
///
/// Round `n` issues a `Bash` call named `call-661-{n}`; every second round's command fails with
/// `exit 3`, so the failing-call path is measured rather than avoided. The final round is a plain
/// `end_turn` message, which ends the run.
fn scripted_round(n: usize) -> String {
    if n >= TURNS - 1 {
        return text_sse("PREFIX-661: done.");
    }
    let (command, description) = if n % 2 == 0 {
        (format!("echo tick-{n}"), format!("probe ok {n}"))
    } else {
        (
            format!("echo boom-{n} >&2; exit 3"),
            format!("probe fail {n}"),
        )
    };
    let input = serde_json::json!({ "command": command, "description": description }).to_string();
    let input_json = serde_json::to_string(&input).expect("partial_json is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"call-661-{n}\",\"name\":\"Bash\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// A per-test scratch config home, removed when the test ends — on the panic path too, so a failing
/// or killed test leaves no directory behind (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch_home(label: &str) -> ScratchHome {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!(
        "jack-prefix661-{}-{label}-{seq}",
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
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");
    ScratchHome { path: home }
}

/// A scripted provider that RECORDS every request body it receives and answers with the next
/// scripted round. Returns the base URL and the shared recording.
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
                // The index is assigned under the lock, so the recording order is the order the
                // requests were ANSWERED — the order a prefix cache would see them.
                let n = {
                    let mut all = sink.lock().expect("recording mutex");
                    all.push(body);
                    all.len() - 1
                };
                let reply = scripted_round(n.min(TURNS - 1));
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

/// Drive one headless run at a benchmark trial's default settings and return every request body.
fn drive_and_record(label: &str) -> Vec<Vec<u8>> {
    let home = scratch_home(label);
    let (base_url, records) = recording_provider();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            "measure the request tail",
            "--output-format",
            "stream-json",
            "--session-id",
            "66166166-6616-4661-8661-661661661661",
            "--permission-mode",
            "bypassPermissions",
            "--max-turns",
            "40",
            // A model id must be configured or the run refuses to start; the name itself is
            // irrelevant to the measurement, so a stub id keeps the run at default settings.
            "--model",
            "stub-661",
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        // The scripted provider has no judge, so the shipped gate default would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .current_dir(&home.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the scripted session");

    // Wait for the run to finish, but never hang the suite on a wedged child: a test that blocks
    // forever is worse than one that reports fewer pairs than it wanted.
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
    assert!(
        all.len() >= 3,
        "the run produced {} request(s); at least 3 are needed to report even one pair.\
         \nstatus: {:?}\nstderr: {}",
        all.len(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    all
}

/// Byte spans of the three top-level blocks that decide where a prefix diverges, plus the span of
/// every individual message.
///
/// Built by re-serialising each sub-value and locating those exact bytes in the recorded body: the
/// body was produced by the same serialiser, so a sub-value's own encoding appears verbatim. This
/// is deliberately NOT a "the system block is first" assumption — the whole question being measured
/// is WHERE the blocks actually sit, and this must report the observed order rather than a believed
/// one.
struct Layout {
    system: Option<(usize, usize)>,
    tools: Option<(usize, usize)>,
    messages: Option<(usize, usize)>,
    message_spans: Vec<(usize, usize)>,
}

fn layout(body: &[u8], value: &serde_json::Value) -> Layout {
    let locate = |key: &str, from: usize| -> Option<(usize, usize)> {
        // Only a key that is actually PRESENT is located. The absent case must return `None`:
        // `serde_json::to_vec(&Value::Null)` is the four bytes `null`, which would otherwise be
        // "found" somewhere in any body and report a span that does not exist.
        let field = value.get(key).filter(|v| !v.is_null())?;
        let encoded = serde_json::to_vec(field).ok()?;
        let at = find(&body[from..], &encoded)? + from;
        Some((at, at + encoded.len()))
    };
    let system = locate("system", 0);
    let tools = locate("tools", 0);
    let messages = locate("messages", 0);
    let mut message_spans = Vec::new();
    if let (Some((start, _)), Some(list)) = (messages, value["messages"].as_array()) {
        let mut cursor = start;
        for message in list {
            let Ok(encoded) = serde_json::to_vec(message) else {
                break;
            };
            match find(&body[cursor..], &encoded) {
                Some(at) => {
                    let at = at + cursor;
                    message_spans.push((at, at + encoded.len()));
                    cursor = at + encoded.len();
                }
                None => break,
            }
        }
    }
    Layout {
        system,
        tools,
        messages,
        message_spans,
    }
}

/// How far `offset` is past the START of the span, or `None` when it lies inside it.
fn within(span: Option<(usize, usize)>, offset: usize) -> Option<usize> {
    let (start, end) = span?;
    (offset >= start && offset < end).then(|| offset - start)
}

/// The name of the block the first difference falls in — the column that says WHICH block a prefix
/// cache loses everything after.
fn classify(offset: usize, l: &Layout) -> String {
    if let Some(into) = within(l.system, offset) {
        return format!("system text (+{into})");
    }
    if let Some(into) = within(l.tools, offset) {
        return format!("tool list (+{into})");
    }
    if let Some(into) = within(l.messages, offset) {
        let total = l.message_spans.len();
        for (index, span) in l.message_spans.iter().enumerate() {
            if let Some(into) = within(Some(*span), offset) {
                let from_end = total - 1 - index;
                let where_ = if from_end <= 1 {
                    // The last two messages are the documented-rebuilt region (re-seat frame +
                    // the ask the #615 directive is appended to), so a difference here is the
                    // tail being rebuilt, not the transcript moving.
                    "rebuilt tail".to_string()
                } else {
                    "early message".to_string()
                };
                return format!("{where_} m{index}/{total} from_end={from_end} (+{into})");
            }
        }
        return format!("between messages (+{into})");
    }
    "after the last block".to_string()
}

/// The bytes the code documents as REBUILT on every request, as an allowance for one pair.
///
/// Derived structurally from the same source the doc comment cites: [`RESEAT_REPROBE`] is pushed as
/// its own message immediately before the live ask, and the #615 directive is appended to the tail
/// of that ask. Both therefore live in the final two messages of the assembled request, so the
/// documented-rebuilt region is the last two messages and its byte size is this pair's allowance.
///
/// A difference anywhere EARLIER than that region is not a documented rebuild — it is the tail
/// rebuild defeating the cache one block too far upstream, which is exactly what the pin catches.
fn rebuilt_allowance(body: &[u8], l: &Layout) -> usize {
    let total = l.message_spans.len();
    if total < 2 {
        return body.len();
    }
    let start = l.message_spans[total - 2].0;
    body.len() - start
}

/// The probe text a re-seat frame is recognised by, and the length its literal has in
/// `crates/jack-core/src/agent.rs` (see [`RESEAT_FRAME_BYTES`]).
const RESEAT_REPROBE: &str = "[harness] The message directly below";

/// The JSON-string bytes of one rebuilt block inside a recorded body, if present.
///
/// The slice is still ESCAPED: the body is JSON, so a newline in the block costs two bytes here
/// (`\` + `n`). Use [`decoded_len`] before comparing against a restated constant, which is written
/// as the block's raw text length.
fn block_span<'a>(body: &'a [u8], marker: &str) -> Option<&'a [u8]> {
    let at = find(body, marker.as_bytes())?;
    // Walk back to just past the opening quote of this JSON string, then forward to its closing
    // quote, so the measurement is the BLOCK's bytes rather than everything to the end of the body.
    let open = body[..at].iter().rposition(|b| *b == b'"')? + 1;
    let mut escaped = false;
    for (step, byte) in body[at..].iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'"' => return Some(&body[open..at + step]),
            _ => {}
        }
    }
    None
}

/// The JSON-string bytes from `marker` to the END of the string containing it, if present.
///
/// Needed for a block appended to the TAIL of a message that already had text: the #615 directive
/// rides after the user's ask inside the same string, so the whole-string slice [`block_span`]
/// returns would include the ask and never equal the directive's own length. Measuring from the
/// marker forward is exactly the appended block, because it is appended at the end.
fn tail_span_from<'a>(body: &'a [u8], marker: &str) -> Option<&'a [u8]> {
    let at = find(body, marker.as_bytes())?;
    let mut escaped = false;
    for (step, byte) in body[at..].iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'"' => return Some(&body[at..at + step]),
            _ => {}
        }
    }
    None
}

/// The length a JSON-escaped slice has once its escapes are undone. Every escape sequence here is a
/// backslash plus one character, so the decoded length is the encoded length minus the backslash
/// count. The two blocks this test measures contain no `\u` surrogate pairs, so this is exact.
fn decoded_len(span: &[u8]) -> usize {
    span.len() - span.iter().filter(|b| **b == b'\\').count()
}

/// The rendered prompt a server-side prefix cache actually keys on, in the order the wire renders
/// it. Note 34528 on #661: the cache works on the RENDERED text (system, then tool definitions,
/// then messages), not on the JSON bytes, so the alphabetical key order is irrelevant and a byte
/// measurement alone would mislead. These three are compared as VALUES, per field.
struct Rendered {
    system: String,
    tools: String,
    messages: Vec<String>,
}

fn rendered(body: &[u8]) -> Rendered {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Rendered {
            system: String::new(),
            tools: String::new(),
            messages: Vec::new(),
        };
    };
    // The system text is either a top-level `system` field or a leading `role: system` message,
    // depending on the adapter. Both are read so the comparison is adapter-agnostic — but on the
    // message form the leading system message is then EXCLUDED from `messages` below, because it is
    // reported in the system column. Counting it twice would shift every later message index and
    // make the "how many leading messages are unchanged" figure read one too high.
    let mut system = value
        .get("system")
        .map(|s| match s.as_str() {
            Some(text) => text.to_string(),
            None => s.to_string(),
        })
        .unwrap_or_default();
    let mut list: Vec<String> = Vec::new();
    for (index, message) in value["messages"]
        .as_array()
        .map(|a| a.iter().enumerate())
        .into_iter()
        .flatten()
    {
        if index == 0 && message["role"] == "system" && system.is_empty() {
            system = message["content"].as_str().unwrap_or_default().to_string();
            continue;
        }
        list.push(message.to_string());
    }
    Rendered {
        system,
        tools: value
            .get("tools")
            .map(ToString::to_string)
            .unwrap_or_default(),
        messages: list,
    }
}

/// The first differing byte between two strings, and a short readable excerpt of each around it.
fn first_diff(a: &str, b: &str) -> (usize, String, String) {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let at = lcp(ab, bb);
    let window = |bytes: &[u8]| {
        let from = at.saturating_sub(24);
        let to = (at + 24).min(bytes.len());
        String::from_utf8_lossy(&bytes[from..to]).replace('\n', "\\n")
    };
    (at, window(ab), window(bb))
}

#[test]
fn consecutive_requests_report_their_reusable_prefix() {
    let bodies = drive_and_record("table");
    let values: Vec<serde_json::Value> = bodies
        .iter()
        .map(|b| serde_json::from_slice(b).unwrap_or(serde_json::Value::Null))
        .collect();

    // Self-check on the two restated constants before they are used as an allowance. A drift in
    // either source literal must fail HERE, loudly, rather than quietly widening what counts as a
    // documented rebuild.
    if let Some(span) = bodies.iter().find_map(|b| block_span(b, RESEAT_REPROBE)) {
        assert_eq!(
            decoded_len(span),
            RESEAT_FRAME_BYTES,
            "the re-seat frame literal in jack-core has changed size; update RESEAT_FRAME_BYTES \
             so the allowance is measured from the code, not guessed"
        );
    }
    let directive_marker = "<response-language>";
    if let Some(span) = bodies
        .iter()
        .find_map(|b| tail_span_from(b, directive_marker))
    {
        assert_eq!(
            decoded_len(span),
            LANGUAGE_DIRECTIVE_BYTES,
            "the #615 directive is not the restated {LANGUAGE_DIRECTIVE_BYTES} bytes; update \
             LANGUAGE_DIRECTIVE_BYTES so the allowance is measured from the code, not guessed"
        );
    }

    println!(
        "\n=== #661 prefix-cache measurement: {} requests ===\n",
        bodies.len()
    );

    // Rendered-order verdict FIRST, before any per-pair detail. Note 34528 on #661 is explicit that
    // a cache keys on the rendered prompt (system, then tools, then messages), and that if the
    // system text changes every turn "that alone loses the whole cache every turn: say so first".
    // So the three verdicts are computed, then printed as a headline, then the evidence below.
    let rendered_pairs: Vec<(Rendered, Rendered)> = bodies
        .windows(2)
        .map(|pair| (rendered(&pair[0]), rendered(&pair[1])))
        .collect();
    let system_changed = rendered_pairs
        .iter()
        .filter(|(a, b)| a.system != b.system)
        .count();
    let tools_changed = rendered_pairs
        .iter()
        .filter(|(a, b)| a.tools != b.tools)
        .count();
    let total_pairs = rendered_pairs.len();

    println!("--- rendered prompt, in the order the wire renders it ---\n");
    if total_pairs > 0 && system_changed == total_pairs {
        println!(
            "SYSTEM TEXT CHANGES ON EVERY ONE OF THE {total_pairs} PAIRS. That alone loses the \
             entire prefix cache every turn, whatever the tail does, so it dominates every other \
             number in this report."
        );
    } else if system_changed > 0 {
        println!("SYSTEM TEXT changes on {system_changed} of {total_pairs} pairs.");
    } else {
        println!("SYSTEM TEXT is byte-identical on all {total_pairs} pairs — the cache is not lost here.");
    }
    if tools_changed > 0 {
        println!(
            "TOOL LIST changes on {tools_changed} of {total_pairs} pairs — deferred stubs being \
             re-decided per request would show up exactly here."
        );
    } else {
        println!("TOOL LIST is byte-identical on all {total_pairs} pairs.");
    }
    println!();

    // Then the per-pair evidence for those verdicts.
    for (step, (a, b)) in rendered_pairs.iter().enumerate() {
        let index = step + 1;
        let system_same = a.system == b.system;
        let tools_same = a.tools == b.tools;
        let shared_msgs = a
            .messages
            .iter()
            .zip(b.messages.iter())
            .take_while(|(x, y)| x == y)
            .count();
        if !system_same {
            let (at, left, right) = first_diff(&a.system, &b.system);
            println!(
                "pair {index:>2}: SYSTEM text DIFFERS at byte {at} of {} (next {} B)",
                a.system.len(),
                b.system.len()
            );
            println!("          prev: {left}");
            println!("          next: {right}");
        } else {
            println!(
                "pair {index:>2}: system text byte-identical ({} B)",
                a.system.len()
            );
        }
        println!(
            "          tools {} ({} B) | leading messages unchanged: {shared_msgs}/{} then {}",
            if tools_same {
                "byte-identical"
            } else {
                "DIFFER"
            },
            a.tools.len(),
            a.messages.len(),
            b.messages.len()
        );
    }

    // The byte table: total, longest common prefix, share, and the block the divergence lands in.
    println!("\n--- bytes (JSON body as sent) ---\n");
    println!(
        "{:<6} {:>10} {:>10} {:>10} {:>8}  {}",
        "pair", "prev B", "next B", "prefix B", "% prev", "first difference in"
    );
    let mut violations: Vec<String> = Vec::new();
    for (step, pair) in bodies.windows(2).enumerate() {
        let (prev, next) = (&pair[0], &pair[1]);
        let shared = lcp(prev, next);
        let share = if prev.is_empty() {
            0.0
        } else {
            100.0 * shared as f64 / prev.len() as f64
        };
        let l = layout(prev, &values[step]);
        let where_ = if shared == prev.len().min(next.len()) {
            "none (one is a prefix of the other)".to_string()
        } else {
            classify(shared, &l)
        };
        println!(
            "{:<6} {:>10} {:>10} {:>10} {:>7.1}%  {}",
            step + 1,
            prev.len(),
            next.len(),
            shared,
            share,
            where_
        );

        // SECONDARY, NOT THE CONSTRAINT. This is the JSON-byte common prefix, kept because it
        // is the cheapest way to see WHERE the body diverged. It is NOT the cache number: a server
        // renders the request as system, then tools, then messages, and caches THAT token prefix,
        // so this figure is pessimistic on purpose and the rendered checks below decide.
        let allowance = rebuilt_allowance(prev, &l);
        let floor = prev.len().saturating_sub(allowance);
        if shared < floor {
            violations.push(format!(
                "pair {}: JSON-byte prefix {shared} B is below the floor {floor} B \
                 (prev {} B - documented-rebuilt {allowance} B); first difference in {}",
                step + 1,
                prev.len(),
                where_
            ));
        }
    }

    // THE PINNED INVARIANT, in RENDERED order — the order a prefix cache actually keys on (#661
    // note 34528). Three facts, asserted separately so a failure names which one moved.
    //
    // These are TODAY'S measured behaviour, locked so a regression is caught. The TARGET is stated
    // beside each: system and tools byte-stable across a run unless the tool set genuinely changes,
    // and messages append-only except the documented relocated tail. Where today differs from that
    // target it is recorded here rather than fixed in this MR: this test measures the wire, it does
    // not change it.
    assert_eq!(
        system_changed, 0,
        "the SYSTEM text changed on {system_changed} of {total_pairs} consecutive pairs. The system \
         text is the FIRST thing a prefix cache keys on, so a change here loses the whole cache from \
         the first token of every turn. Target invariant: byte-stable across a run unless a \
         documented per-request part changed."
    );
    assert_eq!(
        tools_changed, 0,
        "the TOOL LIST changed on {tools_changed} of {total_pairs} consecutive pairs with no tool \
         set change in the script. The tool definitions are the second thing a prefix cache keys on, \
         so a change here loses the cache right after the system text. Target invariant: \
         byte-stable unless the loaded set genuinely changed."
    );
    // Messages: every request so far is a prefix of the next, EXCEPT that the live ask is removed
    // and re-pushed each turn (`reseat_live_ask` in `crates/jack-core/src/agent.rs`), so the final
    // message relocates rather than appending. One message may therefore differ; a second one
    // differing is not documented and would mean the transcript itself is being rewritten.
    for (step, (a, b)) in rendered_pairs.iter().enumerate() {
        let shared_msgs = a
            .messages
            .iter()
            .zip(b.messages.iter())
            .take_while(|(x, y)| x == y)
            .count();
        let floor = a.messages.len().saturating_sub(RELOCATED_TAIL);
        assert!(
            shared_msgs >= floor,
            "pair {}: only {shared_msgs} of the {} earlier messages survived unchanged, below the \
             floor {floor} (all but the last {RELOCATED_TAIL}, the relocated live ask). More than \
             the documented tail is being rewritten in place, which costs the cache every message \
             after it.",
            step + 1,
            a.messages.len()
        );
    }
    assert!(
        violations.is_empty(),
        "the JSON-byte prefix shrank below what the documented per-request rebuilds explain:\n  {}",
        violations.join("\n  ")
    );
}
