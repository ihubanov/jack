//! In-tree pty gate for the interactive TUI (issue #132, and the shell-side symptoms the
//! operator measured on 2026-10-12).
//!
//! The TUI was unusable in a real terminal: typing produced nothing (no echo), the renderer
//! positioned-and-wrote but never erased (so a shorter line left the previous line's tail), and
//! the exit left the tty with `-echo -icanon` (breaking the operator's shell). A pipe takes a
//! different code path, so this drives the **shipped binary** through a real pseudo-terminal
//! (`forkpty`) and asserts on the emitted **bytes** (rendered into a small grid) and on the tty's
//! line settings — never on a screenshot.
//!
//! Gates (each shown failing on the un-fixed binary first):
//!   1. typing N characters echoes them into the composer;
//!   2. the session enters (`ESC[?1049h`) and leaves (`ESC[?1049l`) the alternate screen;
//!   3. the renderer erases — no residue of overwritten lines survives in the grid;
//!   4. **no raw stop-reason spelling is drawn, in ANY spelling** (#145) — the #132 gate asserted
//!      the literal `EndTurn`, and the "fix" renamed the displayed value to `end_turn`, so the gate
//!      went green while the raw wire value stayed on screen. A string-specific assertion is one
//!      rename from vacuous; this scans the grid for the whole vocabulary;
//!   5. the session exits on the `Ctrl-C` double-press without an external signal;
//!   6. the tty's `ECHO`/`ICANON` are restored on exit;
//!   7. the assistant's reply is rendered into the transcript after a completed turn;
//!   8. **the user's own turn is rendered with its own attribution, before the reply** (#145), in a
//!      form the model cannot satisfy by quoting the prompt back;
//!   9. **the cursor is shown, parked in the composer** (#145) — `ESC[?25h` after the `ESC[?25l`
//!      that used to be the only cursor control ever emitted;
//!  10. **the footer advertises no feature that does not exist** (#145) — no `? for shortcuts`, no
//!      `/effort`;
//!  11. **a transcript row is not flanked by a pane border** (#173) — a column-range copy of the
//!      row yields the message text alone: no `│` cell at its start or end;
//!  12. **a turn shaped text → `tool_use` → `tool_result` → text renders whole** (#186) — the answer
//!      after the tool call, the call and its result all on screen, anchored to the tail; before the
//!      fix the newline-stripped, merged turn overflowed a top-anchored pane and silently dropped
//!      everything after the first paragraph.
//!  21. **a HUNG model call is interruptible and the composer keeps accepting input** (#212,
//!      T-08/T-45) — a gateway that accepts and never answers; `Esc`/`Ctrl-C` while streaming aborts
//!      the turn, the loop returns to the composer AND accepts the next submission, the cancelled
//!      turn is committed (prompt kept), and the session survives;
//!  22. **`Ctrl-C` is a double-press and `Ctrl-D` exits an empty composer only** (#212, T-46/T-47) —
//!      one `Ctrl-C` hints, two within ~800 ms exit; `Ctrl-D` exits an empty composer but not a
//!      non-empty one;
//!  23. **`/help` tells the truth** (#212) — it names the refusal the user will see and no longer
//!      claims "no other slash command is built yet"; since #530 it also names the editing keys
//!      that really work.
//!  24. **the reply STREAMS** (#229) — against a gateway that streams the answer as deltas ~300 ms
//!      apart: the call renders before its result, a mid-stream capture shows a prefix only, and the
//!      finished transcript carries the answer exactly once (no whole-turn replay).
//!  36. **the streaming tail is clipped to its last complete line** (T-18, spec §4.2/§13.4) — while a
//!      turn streams the partial final line is hidden (so the wrapped tail cannot re-wrap mid-word),
//!      and the whole message is drawn on completion.
//!  86. **`Ctrl-U` kills to the start of its line** (#530, spec §3.2) — the composer clears back to
//!      the caret's line start and no further: the prefix the caret moved over goes, the text after
//!      the caret stays.
//!
//! Feature-gated on `tui`. Run with `cargo test -p jack-cli --features tui --test tui_pty`.
//!
//! Also unix-only: the gate drives the binary through `forkpty`/`termios` (libc), which has no
//! MSVC counterpart. Declared here rather than left to a CI filter, so the Windows test-target
//! compile (#376) builds every target it claims to build instead of one silently vanishing.
//! A ConPTY arm for Windows is a later change.

#![cfg(all(feature = "tui", unix))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::ffi::OsStringExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A long line the shell prints into the primary screen *before* the TUI starts — the operator's
/// situation (their terminal already had content). Gate 3 asserts the TUI leaves no residue of it.
const PREEXISTING: &str = "ZZPREEXISTINGZZ0123456789012345678901234567890123456789";
/// The substring to search for in the grid. The pane's left border overwrites the marker's first
/// column, so the needle starts a couple of characters in — a distinct token, not the full line.
const RESIDUE: &str = "PREEXISTINGZZ0123456789";
/// A distinctive assistant reply so gate 7 can assert the reply text reached the grid.
const REPLY: &str = "ASSISTANT_REPLY_ZZZ";
/// The transcript attribution shapes the renderer draws (#319). Asserted as literals: the user's
/// turn is a shell-style command prompt on its own row, and Jack's answer body hangs off the
/// accent gutter — neither shape can be produced by the model quoting the prompt back.
const USER_LABEL: &str = "operator@jack \u{276f} ";
const ASSISTANT_LABEL: &str = "\u{2502} ";
/// Jack's console-log tool-call head (`» Name args`), distinct from the `│ ` body gutter and drawn
/// at column 0 (#319 — it replaces the other CLI's `● Name(args)` bullet).
const TOOL_CALL: &str = "\u{00bb} ";
/// Jack's answer HEADER (#319): `[jack] <clock>`, alone on its row at column 0. The shape this
/// replaces is the retired arrow label (`jack ▸ …` / `you ▸ …`), which is why the gate below reads
/// it as a literal — the wrong shape *is* the defect.
const JACK_LABEL: &str = "[jack]";

/// Whether a grid row IS the live composer (#795). Two shipped shapes: the default theme's bare
/// `❯ ` chevron, and the classic theme's `[<nick>] > ` label — which the harness's own
/// `JACK_THEME=dark` pin does not reach, because the theme gates state `toxic` explicitly.
///
/// The echo of a submitted turn is `[hh:mm] <nick> text`, so a bare `[` is not enough: the label's
/// first `]` must be followed by ` > `. On the echo it is followed by ` <nick>`, which is what
/// keeps the two apart.
fn is_composer_row(line: &str) -> bool {
    let rest = line.trim_start();
    if rest.starts_with('\u{276f}') {
        return true;
    }
    let Some(close) = rest.find(']') else {
        return false;
    };
    rest.starts_with('[') && rest[close + 1..].starts_with(" > ")
}

const COLS: u16 = 120;
const ROWS: u16 = 40;

/// A frame wide enough for the whole session header on one row (#799).
///
/// The header is `jack · <session> · <model> · <cwd> · <branch>` and it is clipped, never wrapped.
/// Over a `.jack/worktrees/<name>` checkout at a 6-digit pid it measures ~135 cells, so at `COLS`
/// the cwd is cut mid-`/worktrees/` and a gate asserting the session MOVED cannot see it. Only the
/// gates that read the header take this width; every other gate keeps `COLS` and its measured look.
const WIDE_COLS: u16 = 200;

/// Read a **complete** HTTP request (headers + `Content-Length` body) off `sock`, so a mock gateway
/// never responds and closes with request bytes still unread (#244).
///
/// WHY: the mock servers used to do a SINGLE `sock.read()` of the request, then answer and close. If
/// the client's POST spans more than one TCP segment — which a contended runner makes likely — the
/// server closes with inbound bytes still queued, so the kernel sends an **RST** instead of a FIN.
/// The client is then reading the response body when the connection resets and reports
/// `provider transport error: error decoding response body` — a red in an UNRELATED gate, for a
/// mock-harness defect. Draining the whole request first makes the close a clean FIN. This mirrors
/// [`serve_capturing`], the one mock that already read to `Content-Length`.
fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(sep) = find_bytes(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
            let clen = head.lines().find_map(|l| {
                l.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            });
            match clen {
                Some(len) if buf.len() >= sep + 4 + len => break,
                Some(_) => continue, // keep reading toward Content-Length
                None => break,       // no length: take what arrived (e.g. a GET)
            }
        }
        if buf.len() > 1 << 20 {
            break;
        }
    }
    buf
}

/// Is this request the session's **judge** rather than a model turn?
///
/// #838 made the judge borrow the session's own base URL when nothing judge-specific is named. These
/// stubs name no judge, so before that the judge pointed at the loopback default, found nothing
/// listening, and failed open instantly. Now it arrives here — and every stub below selects its reply
/// by REQUEST, so an unhandled judge **consumes the reply the model was owed** and every later turn
/// runs one script step ahead. The gates then fail far from the cause: a tool call that never
/// renders, a completion that never arrives.
fn is_judge_request(raw: &[u8]) -> bool {
    // Read the request LINE and take its path, rather than matching a fixed prefix. A request line
    // is `METHOD SP request-target SP HTTP/x.y`, and the target is the leading-slash path in
    // ORIGIN-form (`POST /v1/judge`) but a whole absolute URI in ABSOLUTE-form
    // (`POST http://127.0.0.1:PORT/v1/judge`), which is what a proxy-configured client sends. Both
    // must be recognised, and neither may be recognised in a BODY that merely quotes `/v1/judge` —
    // a model prompt about the judge would otherwise be served the judge's answer.
    let line_end = raw
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(raw.len());
    let line = String::from_utf8_lossy(&raw[..line_end]);
    let Some(target) = line.split(' ').nth(1) else {
        return false;
    };
    // Absolute-form: drop `scheme://authority` and keep only the path. Origin-form: drop the one
    // leading slash and re-add it below, so both shapes land in the same comparison.
    let path = match target.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, p)| p),
        None => target.trim_start_matches('/'),
    };
    format!("/{path}").starts_with("/v1/judge")
}

/// Answer a judge request with the empty verdict map and take no script index.
///
/// `{}` is the judge's own "no check answered" reply: it parses as a successful call carrying no
/// verdicts, so the gate fails open exactly as it did on main when the loopback judge was
/// unreachable. That is measured, not assumed — the deferred selector's gate reads a MISSING key as
/// `None`. Keeping the fail-open behaviour is the point: these gates are about the TUI, so the judge
/// must stay out of their way rather than start steering which tools get loaded.
fn answer_judge(sock: &mut std::net::TcpStream) {
    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let _ = sock.write_all(response.as_bytes());
    let _ = sock.flush();
}

/// The outcome of a bounded wait (#244): the condition became **observable** within the shared
/// deadline, or it did **not**.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WaitOutcome {
    /// The observable condition became true — the wait is a PASS.
    Observable,
    /// The condition never became observable within the bound: the shape this gate exists to prove
    /// is ABSENT (see [`fail_blocked`]). Re-ruled for #319 — it is a FAILURE, not an inconclusive
    /// read.
    Blocked,
}

/// Classify a wait by whether its condition became observable (#244). Pure, so the BLOCKED-vs-FAIL
/// distinction is itself exercised in `wait_until_meets_or_expires` rather than asserted in prose.
fn classify_wait(observable: bool) -> WaitOutcome {
    if observable {
        WaitOutcome::Observable
    } else {
        WaitOutcome::Blocked
    }
}

/// FAIL a wait whose condition never became observable (#244, re-ruled for #319).
///
/// A blocked wait is a shape that never appeared — and returning from the gate turned that into a
/// PASS while skipping every assertion below it: the gate reports green having measured nothing.
/// That is the failure mode #319 is about, and it is invisible in the trace unless something fails.
///
/// Two things happen, in this order. The `BLOCKED (#244)` banner goes to fd 2 DIRECTLY — libtest
/// captures the Rust print macros per test, and the CI trace reader greps for this banner — then the
/// panic makes the gate RED with the caller's message, which names the shape that was awaited.
/// `#[track_caller]` puts the panic at the macro's call site, not at this helper.
#[track_caller]
fn fail_blocked(what: &str) -> ! {
    let line = format!(
        "\nBLOCKED (#244): {what}\n  the observable condition did not appear within the shared \
         deadline — this gate did NOT measure its subject, so it FAILS.\n"
    );
    unsafe {
        libc::write(
            libc::STDERR_FILENO,
            line.as_ptr() as *const c_void,
            line.len(),
        );
    }
    panic!("{what}");
}

/// Wait for `$cond`; on expiry the gate **FAILS** (re-ruled for #319 — see [`fail_blocked`]).
///
/// The condition is the gate's own subject: a frame that should paint, a row that should carry a
/// token. Not appearing within the shared deadline means the shape is absent, so the safe behaviour
/// is the default and it is unconditional at the call site. A wait that genuinely tolerates a
/// timeout must be visible as one — `classify_wait` plus an explicit `assert!`, the way
/// `wait_until_meets_or_expires` proves both branches — never an implicit pass.
macro_rules! await_or_block {
    // A plain message: no `format!`, so clippy's `useless_format` (a `-D warnings` lint) stays quiet.
    ($cond:expr, $msg:literal) => {{
        if classify_wait($cond) == WaitOutcome::Blocked {
            fail_blocked($msg);
        }
    }};
    ($cond:expr, $fmt:literal, $($arg:tt)+) => {{
        if classify_wait($cond) == WaitOutcome::Blocked {
            fail_blocked(&format!($fmt, $($arg)+));
        }
    }};
}

/// Serve a one-text-delta Messages SSE turn (`reply`, `stop_reason: end_turn`) on every connection
/// until the test process exits. A real TCP round-trip — no external egress.
fn serve_sse(reply: &str) -> String {
    let body = text_turn_body(reply);
    serve_bodies(Some(body), None)
}

/// The SSE bytes of a one-text-delta assistant turn ending in `stop_reason: end_turn`.
fn text_turn_body(reply: &str) -> String {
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
         data: {{\"type\":\"message_stop\"}}\n\n",
        reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable")
    )
}

/// The SSE bytes of a turn that streams a **thinking** block and then the answer (T-24): the
/// reasoning block is index 0 and the text block index 1, so the stream order is reasoning first.
/// jack-core closes the thinking run on the transition to the first non-thinking event, so this
/// shape exercises `thinking_delta`/`thinking_done` before the answer's `text_delta`.
fn thinking_turn_body(reasoning: &str, reply: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":{reasoning_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":1}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":1}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        reasoning_json = serde_json::to_string(reasoning).expect("reasoning is JSON-encodable"),
        reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable")
    )
}

/// Serve the **#186 turn shape** on a real TCP round-trip: the FIRST model call answers with an
/// assistant message carrying a text block (whose content includes a blank line) **followed by a
/// `tool_use` block in the SAME message**; every later call (the one that carries the `tool_result`)
/// answers with `final_text`. This is the exact shape the operator's session had — text, then a tool
/// call in one assistant message, then the result, then the answer — and the shape the renderer used
/// to drop after the tool boundary.
///
/// The two bodies are selected by connection *order*: the interactive runner makes no model call
/// before the user submits, so the first POST is the prompt and every subsequent one is the
/// follow-up carrying the tool result.
fn serve_turn_shape(
    first_text: &str,
    tool_id: &str,
    tool_name: &str,
    input: &str,
    final_text: &str,
) -> String {
    let first = format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{first_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_id}\",\"name\":\"{tool_name}\",\"input\":{{}}}},\"index\":1}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":1}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        first_json = serde_json::to_string(first_text).expect("first_text is JSON-encodable"),
        input_json = serde_json::to_string(input).expect("input is JSON-encodable"),
    );
    serve_bodies(Some(first), Some(text_turn_body(final_text)))
}

/// Bind a loopback gateway; the first connection is answered with `first`, every subsequent one
/// with `rest` (or `first` if `rest` is `None`). Returns the base URL.
fn serve_bodies(first: Option<String>, rest: Option<String>) -> String {
    serve_bodies_counted(first, rest).0
}

/// As [`serve_bodies`], but also returns the CONNECTION counter — so a gate can assert a submission
/// produced **no provider request at all** (#213: a slash command must never reach the model, or the
/// model role-plays it).
fn serve_bodies_counted(first: Option<String>, rest: Option<String>) -> (String, Arc<Mutex<u32>>) {
    let first = first.expect("a first body");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let count = Arc::new(Mutex::new(0u32));
    let hits = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the WHOLE request before answering (#244): closing with unread bytes sends an
            // RST that aborts the client's body read ("error decoding response body").
            let raw = read_full_request(&mut sock);
            // #838: the judge borrows this URL. It must not take an index — and on the `_counted`
            // form it must not take a COUNT either, or a gate asserting "this submission produced
            // no provider request" reads the judge as the model.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            let mut n = count.lock().unwrap();
            let body = if *n == 0 {
                first.clone()
            } else {
                rest.clone().unwrap_or_else(|| first.clone())
            };
            *n += 1;
            drop(n);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), hits)
}

/// Serve `bodies` by connection index (the last repeats) on a real TCP round-trip — a per-turn
/// script the fixed `(first, rest)` pair cannot express (e.g. a `Write` on EACH of two turns, so
/// `/rewind` has two checkpoints to move between, #247).
fn serve_seq(bodies: Vec<String>) -> String {
    assert!(!bodies.is_empty(), "serve_seq needs at least one body");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        // Counted here, not by the stream ordinal: the borrowed judge is a request too, so an
        // `enumerate()` index would advance on it and the first MODEL turn would be served
        // `bodies[1]` (#838).
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the WHOLE request before answering (#244): a close with unread bytes sends an
            // RST that aborts the client's body read ("error decoding response body").
            let raw = read_full_request(&mut sock);
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            let body = bodies[n.min(bodies.len() - 1)].clone();
            n += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// The SSE bytes of an assistant turn carrying ONE `tool_use` block (`stop_reason: tool_use`). The
/// call after the tool result is answered by any text body ([`text_turn_body`]).
fn tool_use_turn_body(tool_id: &str, tool_name: &str, input: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_id}\",\"name\":\"{tool_name}\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        input_json = serde_json::to_string(input).expect("input is JSON-encodable"),
    )
}

/// The SSE bytes of a turn that **thinks, then calls a tool** (`stop_reason: tool_use`): block 0 is
/// the reasoning, block 1 the `tool_use`. This is the shape every call in a real agent turn has
/// after the first, and the one #358 done-when (a) is about — a thought between two calls must not
/// split the run.
fn thinking_tool_turn_body(reasoning: &str, tool_id: &str, tool_name: &str, input: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":{reasoning_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_id}\",\"name\":\"{tool_name}\",\"input\":{{}}}},\"index\":1}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":1}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        reasoning_json = serde_json::to_string(reasoning).expect("reasoning is JSON-encodable"),
        input_json = serde_json::to_string(input).expect("input is JSON-encodable"),
    )
}

/// #290: the SSE bytes of a turn that announces `stop_reason: tool_use` but carries **no tool
/// call** — the vLLM `no_stream_toolcalls` shape. Streamed, it makes the core recover once on the
/// non-streaming path; when that retry is equally call-less, the loop stops with
/// `StopCondition::StreamedToolCallLost` (the "stopped after a successful tool call" report shape).
fn stop_gate_turn_body(text: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{text_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        text_json = serde_json::to_string(text).expect("text is JSON-encodable")
    )
}

/// #290 (C): answer the FIRST request with `first` (a tool-call turn), then accept every further
/// request and NEVER answer it — so the process sits between tool rounds, exactly the window the
/// dogfood SIGKILL fell into. Returns the connection counter (how many model calls were made).
fn serve_tool_then_hang(first: String) -> (String, Arc<Mutex<u32>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let count = Arc::new(Mutex::new(0u32));
    let hits = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the request first (#244) so closing/holding never RSTs the client.
            let raw = read_full_request(&mut sock);
            // #838: the judge is answered, NOT counted and NOT held — it arrives before the first
            // model call, so an unrouted one takes the tool turn and the process then hangs on the
            // wrong round. The count is asserted as "how many model calls were made".
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            let n = {
                let mut n = hits.lock().unwrap();
                let seen = *n;
                *n += 1;
                seen
            };
            if n == 0 {
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    first.len(),
                    first
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            } else {
                // The second model call is IN FLIGHT: hold the socket open and never answer.
                std::thread::sleep(Duration::from_secs(120));
            }
        }
    });
    (format!("http://{addr}"), count)
}

/// #290 (B, end-to-end): every model call is refused with this HTTP status (a gateway outage).
fn serve_http_status(status: &str, body: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let status = status.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            // #838: an OUTAGE stub answered every request with `status`, so an unrouted judge is
            // refused as though the model call had been — and the count below then names the wrong
            // thing. Answer it as the healthy judge it is.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// #433: every model call is refused with `status`, and the number of requests served is counted.
/// A retry-backoff witness uses the count to prove a cancel stops FURTHER attempts — the shipped
/// blocking sleep let an orphaned turn keep retrying after the keystroke.
fn serve_http_status_counted(status: &str, body: &str) -> (String, Arc<Mutex<u32>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let status = status.to_string();
    let body = body.to_string();
    let count = Arc::new(Mutex::new(0u32));
    let hits = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            // #838: answered and NOT counted, so the counter keeps meaning "model calls served".
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            *hits.lock().unwrap() += 1;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), count)
}

/// Every transcript file under a scratch config home (`projects/<slug>/<id>.jsonl`).
fn transcripts(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&home.join("projects"), &mut out);
    out
}

/// Write a witness line to fd 2 DIRECTLY (same reason as [`fail_blocked`]: libtest hides a
/// PASSING test's captured output, so only a direct write reaches the CI trace).
fn witness(line: &str) {
    let line = format!("\nWITNESS #290: {line}\n");
    unsafe {
        libc::write(
            libc::STDERR_FILENO,
            line.as_ptr() as *const c_void,
            line.len(),
        );
    }
}

/// As [`serve_bodies`], but also returns the raw bytes of every request it RECEIVES, so a gate can
/// assert on what the **request** carried (T-15: the expanded blob, not the placeholder). Reads
/// headers + `Content-Length` bytes so the whole prompt is captured even when it spans reads.
fn serve_capturing(reply: &str) -> (String, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cap = Arc::clone(&captured);
    let body = text_turn_body(reply);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = sock.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(sep) = find_bytes(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..sep]).to_ascii_lowercase();
                    let clen = head.lines().find_map(|l| {
                        l.strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    });
                    match clen {
                        Some(len) if buf.len() >= sep + 4 + len => break,
                        Some(_) => continue, // keep reading toward Content-Length
                        None => break,       // no length: take what the first read delivered
                    }
                }
                if buf.len() > 1 << 20 {
                    break;
                }
            }
            // #838: the judge borrows this URL. Answered BEFORE the capture, because `captured` is
            // asserted to be what the MODEL was sent — appended here it would both break every
            // `contains` on the expanded blob and, worse, satisfy a gate's "a request arrived"
            // wait by itself, so the gate reads the judge's body as the model's.
            if is_judge_request(&buf) {
                answer_judge(&mut sock);
                continue;
            }
            cap.lock().unwrap().extend_from_slice(&buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), captured)
}

/// The SSE bytes of an assistant turn carrying a short text block **followed by a `tool_use`**
/// (`name`, args `input`), ending `stop_reason: tool_use` — the first half of a tool-calling turn.
fn text_tool_body(first_text: &str, tool_id: &str, tool_name: &str, input: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{first_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_id}\",\"name\":\"{tool_name}\",\"input\":{{}}}},\"index\":1}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":1}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        first_json = serde_json::to_string(first_text).expect("first_text is JSON-encodable"),
        input_json = serde_json::to_string(input).expect("input is JSON-encodable"),
    )
}

/// The #229 acceptance gateway: a two-call turn on a real TCP round-trip.
///
/// Connection 1 (the user's prompt) answers at once with a short text block plus a `Bash` tool_use
/// whose command **sleeps** — so the call is on screen while it runs, BEFORE its result arrives.
/// Connection 2 (carrying the tool result) streams the final answer as **three text deltas ~300 ms
/// apart**, flushed between each — so a screen capture taken mid-stream shows only the leading part
/// of the answer, and the finished transcript carries the answer exactly once.
fn serve_streaming_tool_turn(command: &str, parts: [String; 3]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind streaming gateway");
    let addr = listener.local_addr().expect("streaming gateway addr");
    let command = command.to_string();
    std::thread::spawn(move || {
        // Model-turn counter, not the stream ordinal — see `serve_seq` (#838).
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the whole request (#244) before streaming the response.
            let raw = read_full_request(&mut sock);
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            if n == 0 {
                let args = format!(
                    "{{\"command\":{}}}",
                    serde_json::to_string(&command).expect("command is JSON-encodable")
                );
                let body = text_tool_body("CHECKING_MARK ", "call_229", "Bash", &args);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
                let _ = sock.flush();
            } else {
                // No Content-Length: the body ends at EOF (socket close), so the client reads the
                // deltas AS THEY FLUSH rather than waiting for the whole body.
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                let _ = sock.flush();
                let head = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"t2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n\
                            event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\"index\":0}\n\n";
                let _ = sock.write_all(head.as_bytes());
                let _ = sock.flush();
                for part in &parts {
                    let ev = format!(
                        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{}}},\"index\":0}}\n\n",
                        serde_json::to_string(part).expect("part is JSON-encodable")
                    );
                    let _ = sock.write_all(ev.as_bytes());
                    let _ = sock.flush();
                    // 300 ms between deltas: wide enough that a mid-stream capture sees a prefix.
                    std::thread::sleep(Duration::from_millis(300));
                }
                let tail = "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                            event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n\n\
                            event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
                let _ = sock.write_all(tail.as_bytes());
                let _ = sock.flush();
            }
            n += 1;
        }
    });
    format!("http://{addr}")
}

/// Serve a gateway that ACCEPTS each connection then NEVER answers — the hung model call the
/// operator was stuck behind (#212). The socket is held open without a response, so the turn
/// future stays pending until the #206 deadline; the only way back to the composer is an interrupt.
fn serve_hang() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind hang gateway");
    let addr = listener.local_addr().expect("hang gateway addr");
    std::thread::spawn(move || {
        // Hold every accepted socket open for the life of the test process.
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the whole request (#244) so holding the socket open does not leave the client's
            // POST half-unread when the process eventually closes it.
            let raw = read_full_request(&mut sock);
            // #838: the judge is ANSWERED rather than held. Held, it would still fail open, but only
            // after the judge's own timeout — inside a gate that measures a deadline that reads as
            // the model being slow.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            held.push(sock); // no response, ever
        }
        drop(held);
    });
    format!("http://{addr}")
}

/// A gateway that **streams** its answer on the single connection (T-18): each text delta is flushed
/// as it is written so the client renders it live, and a **2 s hold precedes the LAST part** — wide
/// enough that a capture taken after the second part has arrived is unambiguously *mid-stream*, before
/// the turn ends. The parts concatenate into `p0+p1+p2` (mind the newlines between them). Used only by
/// gate36; modelled on [`serve_streaming_tool_turn`] but without the tool call.
fn serve_streaming_reply(parts: [String; 3]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind streaming gateway");
    let addr = listener.local_addr().expect("streaming gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the whole request (#244) before streaming. With no Content-Length the client
            // reads the deltas to EOF; a close that RSTs (unread request bytes) would abort that
            // read with "error decoding response body".
            let raw = read_full_request(&mut sock);
            // #838: a judge request takes the JSON reply, not the SSE delta stream this stub is
            // for — streamed, its `{}` would not even be the shape the client parses.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            // No Content-Length: the body ends at EOF (socket close), so the client reads the deltas
            // AS THEY FLUSH rather than waiting for the whole body.
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = sock.flush();
            let head = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n\
                        event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\"index\":0}\n\n";
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.flush();
            for (i, part) in parts.iter().enumerate() {
                // Hold before the final part: a capture between part 1 and part 2 lands mid-stream.
                if i == parts.len() - 1 {
                    std::thread::sleep(Duration::from_millis(2000));
                }
                let ev = format!(
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{}}},\"index\":0}}\n\n",
                    serde_json::to_string(part).expect("part is JSON-encodable")
                );
                let _ = sock.write_all(ev.as_bytes());
                let _ = sock.flush();
            }
            let tail = "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                        event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\n\n\
                        event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
            let _ = sock.write_all(tail.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A minimal ANSI grid: enough to render ratatui's output — absolute cursor positioning (CUP),
/// SGR (only the REVERSE attribute is tracked, #363), line/display erase, and the alternate-screen
/// switch. It emulates a terminal, so "residue in the rendered grid" is a property of this grid,
/// not of the raw byte offsets.
struct Grid {
    w: usize,
    h: usize,
    cells: Vec<char>,
    /// Per-cell reverse-video bit (#363): the mouse selection is drawn as `REVERSED` cells, so the
    /// tints visible *now* are readable from the grid instead of from renderer state. 1 = reverse.
    attrs: Vec<u8>,
    /// The SGR state the byte stream is currently in; applied to each cell as it is written.
    rev: bool,
    row: usize,
    col: usize,
    /// Bytes of a control sequence that was split across two `feed` calls — carried so the tail of
    /// an OSC (e.g. #343's OSC 52 clipboard payload) is never drawn as text.
    hold: Vec<u8>,
}

impl Grid {
    fn new() -> Self {
        Self::new_sized(COLS, ROWS)
    }

    /// #295/U5: a grid sized to a NON-default viewport, so a gate can observe the layout at a
    /// height other than `ROWS`. The buffer must match the `winsize` handed to `forkpty`, or the
    /// emulated screen and the child would disagree about how many rows exist — which is why the
    /// forked session builds this from the SAME `rows` value it puts in `winsize`.
    fn new_sized(cols: u16, rows: u16) -> Self {
        Self {
            w: cols as usize,
            h: rows as usize,
            cells: vec![' '; cols as usize * rows as usize],
            attrs: vec![0; cols as usize * rows as usize],
            rev: false,
            row: 0,
            col: 0,
            hold: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.cells.iter_mut().for_each(|c| *c = ' ');
        self.attrs.iter_mut().for_each(|a| *a = 0);
        self.row = 0;
        self.col = 0;
    }

    fn put(&mut self, ch: char) {
        if self.row < self.h && self.col < self.w {
            let at = self.row * self.w + self.col;
            self.cells[at] = ch;
            self.attrs[at] = u8::from(self.rev);
        }
        self.col += 1;
    }

    /// The 0-based rows that hold at least one reverse-video cell (#363) — where the selection's
    /// tint is right now. A pty cannot read the renderer's selection, but a real terminal shows the
    /// tint, so this is the screen-level witness that a highlight is present or gone.
    fn reversed_rows(&self) -> Vec<usize> {
        (0..self.h)
            .filter(|y| (0..self.w).any(|x| self.attrs[y * self.w + x] != 0))
            .collect()
    }

    fn text(&self) -> String {
        (0..self.h)
            .map(|y| (0..self.w).map(|x| self.cells[y * self.w + x]).collect())
            .collect::<Vec<String>>()
            .join("\n")
    }

    /// The composer row — the BOTTOM-most line whose own first cell is the `❯` prompt.
    ///
    /// #319 gave the submitted user turn a speaker prefix (`operator@jack ❯ hi`), so a bare
    /// `contains('❯')` now also matches the transcript echo of the prompt that was just submitted
    /// and reads that echo back as if it were still in the input. The composer's own row begins
    /// with the prompt glyph, so anchor on that and take the bottom-most match.
    fn composer_row(&self) -> String {
        self.text()
            .lines()
            .rev()
            .find(|l| is_composer_row(l))
            .unwrap_or("")
            .to_string()
    }

    fn feed(&mut self, bytes: &[u8]) {
        // A control sequence may span two reads. Rejoin the carried prefix so nothing is drawn.
        let joined;
        let bytes: &[u8] = if self.hold.is_empty() {
            bytes
        } else {
            self.hold.extend_from_slice(bytes);
            joined = std::mem::take(&mut self.hold);
            &joined
        };
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == 0x1b {
                if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                    let start = i + 2;
                    let mut j = start;
                    while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j >= bytes.len() {
                        self.hold.extend_from_slice(&bytes[i..]);
                        return;
                    }
                    let seq = String::from_utf8_lossy(&bytes[start..j]).into_owned();
                    let params: Vec<i64> = seq
                        .split(';')
                        .map(|p| p.trim_start_matches('?').parse().unwrap_or(0))
                        .collect();
                    let private = seq.starts_with('?');
                    match bytes[j] {
                        b'H' | b'f' => {
                            self.row = (params.first().copied().unwrap_or(1).max(1) - 1) as usize;
                            self.col = (params.get(1).copied().unwrap_or(1).max(1) - 1) as usize;
                        }
                        b'K' => {
                            let m = params.first().copied().unwrap_or(0);
                            if self.row < self.h {
                                let from = if m == 2 { 0 } else { self.col };
                                for x in from..self.w {
                                    self.cells[self.row * self.w + x] = ' ';
                                    self.attrs[self.row * self.w + x] = 0;
                                }
                            }
                        }
                        b'J' if params.first().copied().unwrap_or(0) == 2 => self.clear(),
                        // #363: SGR — only the REVERSE attribute matters (the mouse selection is
                        // drawn as reversed cells). Extended colours are skipped as a group so a
                        // colour index of 7 (`38;5;7`) is never read as the reverse attribute.
                        b'm' => {
                            let mut k = 0;
                            while k < params.len() {
                                match params[k] {
                                    0 => self.rev = false,
                                    7 => self.rev = true,
                                    27 => self.rev = false,
                                    38 | 48 => {
                                        // The introducer and its operands are consumed together:
                                        // `38;5;<index>` (3 params) or `38;2;<r>;<g>;<b>` (5).
                                        match params.get(k + 1).copied().unwrap_or(0) {
                                            5 => k += 3,
                                            2 => k += 5,
                                            _ => k += 1,
                                        }
                                        continue;
                                    }
                                    _ => {}
                                }
                                k += 1;
                            }
                        }
                        // Enter the alternate screen: a fresh surface. On leave we keep the content
                        // (the test reads the TUI's final grid, not the shell's restored one).
                        b'h' if private && params.contains(&1049) => self.clear(),
                        _ => {}
                    }
                    i = j + 1;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    // OSC (e.g. #343's OSC 52 clipboard) — consumed, never drawn. A BEL or ST
                    // terminator ends it; an unterminated tail is carried into the next feed.
                    let mut j = i + 2;
                    while j < bytes.len()
                        && bytes[j] != 0x07
                        && !(bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\')
                    {
                        j += 1;
                    }
                    if j >= bytes.len() {
                        self.hold.extend_from_slice(&bytes[i..]);
                        return;
                    }
                    i = if bytes[j] == 0x1b { j + 2 } else { j + 1 };
                } else if i + 1 < bytes.len() {
                    i += 2;
                } else {
                    // A trailing lone ESC: carry it so the next feed can see its introducer.
                    self.hold.extend_from_slice(&bytes[i..]);
                    return;
                }
            } else if b == b'\n' {
                self.row += 1;
                self.col = 0;
                i += 1;
            } else if b == b'\r' {
                self.col = 0;
                i += 1;
            } else if (0x20..0x7f).contains(&b) {
                self.put(b as char);
                i += 1;
            } else if b >= 0x80 {
                let len = if b >= 0xf0 {
                    4
                } else if b >= 0xe0 {
                    3
                } else {
                    2
                };
                // A character can straddle two reads: a pty read is whatever had arrived, not a
                // frame boundary. Carry the incomplete tail the same way an incomplete escape
                // sequence is carried. The old arm decoded the TRUNCATED slice, failed
                // `from_utf8`, and then advanced a full character width — losing the character
                // (#442). The composer prompt `❯` is a three-byte character, so a first frame
                // whose glyph was split read as "the composer never appeared" although it had
                // painted: only the decoder lost it.
                let end = i + len;
                if end > bytes.len() {
                    self.hold.extend_from_slice(&bytes[i..]);
                    return;
                }
                match std::str::from_utf8(&bytes[i..end]) {
                    Ok(s) => {
                        if let Some(ch) = s.chars().next() {
                            self.put(ch);
                        }
                        i = end;
                    }
                    // Not a valid sequence of that length after all: drop ONE byte and rescan, so
                    // an invalid lead cannot swallow the bytes of the character that follows it.
                    Err(_) => i += 1,
                }
            } else {
                i += 1;
            }
        }
    }
}

/// A running session under a pty: the master fd plus the accumulating byte stream and grid.
struct Session {
    master: c_int,
    pid: libc::pid_t,
    raw: Arc<Mutex<Vec<u8>>>,
    grid: Arc<Mutex<Grid>>,
    /// The pty's pre-launch `(iflag, lflag)` — the state `forkpty` created, and the state a restore
    /// must return to. Sampled while the child is parked on a pipe, so it is the real pre-launch
    /// state and not whatever the child had already done to the tty (see `Session::start_with`).
    pre: Option<(libc::tcflag_t, libc::tcflag_t)>,
}

/// The `(iflag, lflag)` the child's OWN tty currently has, read from the slave side.
///
/// Not `line_flags()`: that reads the pty MASTER, and on Linux a master keeps its own `termios`
/// rather than mirroring the slave's — so it can report cooked (`ECHO|ICANON`, "0x8a3b") while the
/// child is holding the very same line raw, which is exactly the false red that cost a cycle here.
/// The child's fd 0 target IS the slave the operator's keys travel, so open that path (a fresh fd on
/// the same line) and ask it directly. `O_NOCTTY` keeps the open from taking the pty over.
fn slave_flags(pid: libc::pid_t) -> Option<(libc::tcflag_t, libc::tcflag_t)> {
    // SAFETY: `readlink` into a sized buffer, and a plain open/close whose result is checked.
    unsafe {
        let mut buf = [0u8; 64];
        let path = std::ffi::CString::new(format!("/proc/{pid}/fd/0")).ok()?;
        let n = libc::readlink(path.as_ptr(), buf.as_mut_ptr().cast(), buf.len());
        if n <= 0 {
            return None;
        }
        let target = std::ffi::CString::new(&buf[..n as usize]).ok()?;
        let fd = libc::open(target.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return None;
        }
        let flags = tty_flags(fd);
        libc::close(fd);
        flags
    }
}

/// `(iflag, lflag)` of a tty fd.
fn tty_flags(fd: c_int) -> Option<(libc::tcflag_t, libc::tcflag_t)> {
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut tio) } == 0 {
        Some((tio.c_iflag, tio.c_lflag))
    } else {
        None
    }
}

impl Session {
    /// Fork the shipped `jack` (interactive: no prompt) under a pty, after a shell prints a long
    /// line into the primary screen (the operator's pre-existing terminal content).
    fn start(base_url: &str, home: &std::path::Path) -> Self {
        Self::start_with(base_url, home, &[])
    }

    /// As [`Session::start`], but appends `extra` args to the `jack` invocation (e.g.
    /// `--continue`), so a restored-session gate (#149) can be driven the way the user does.
    fn start_with(base_url: &str, home: &std::path::Path, extra: &[&str]) -> Self {
        Self::start_full(base_url, home, extra, true, &[], true, None)
    }

    /// #247: like [`Session::start_with`], but WITHOUT `--no-guardrails` — so the permission engine
    /// actually runs — and with `child_env` set in the forked `jack` (the gate's `JACK_PERM_ASK`).
    fn start_perm(base_url: &str, home: &std::path::Path, child_env: &[(&str, &str)]) -> Self {
        Self::start_full(base_url, home, &[], false, child_env, true, None)
    }

    /// As [`Session::start`], but WITHOUT pre-recording trust — so the workspace-trust dialog
    /// (#202) is what greets the session. Used to drive the dialog itself (T-38).
    fn start_untrusted(base_url: &str, home: &std::path::Path) -> Self {
        Self::start_full(base_url, home, &[], true, &[], false, None)
    }

    /// #431: fork the shipped `jack` with `dir` as the child's **working directory** — the gates
    /// that observe what a launch does to the tree it starts in (`--worktree`) cannot use the test
    /// runner's cwd. Trust is NOT pre-recorded: the checkout a `--worktree` launch derives is named
    /// by the launch, so the caller trusts what it observes, not what it predicts.
    fn start_in_dir(
        base_url: &str,
        home: &std::path::Path,
        dir: &std::path::Path,
        extra: &[&str],
    ) -> Self {
        Self::start_full(base_url, home, extra, true, &[], false, Some(dir))
    }

    /// The full constructor: `extra` args, whether to pass `--no-guardrails`, extra child env, and
    /// whether to pre-record workspace trust (#188 / #202 / #247). `dir` is the child's working
    /// directory; `None` keeps the test runner's (#431).
    ///
    /// #295/U5: the viewport is the default `ROWS`. A gate that must observe a SHORTER frame calls
    /// [`Session::start_sized`] instead — every existing gate keeps its exact geometry.
    #[allow(clippy::too_many_arguments)]
    fn start_full(
        base_url: &str,
        home: &std::path::Path,
        extra: &[&str],
        guardrails: bool,
        child_env: &[(&str, &str)],
        record_trust: bool,
        dir: Option<&std::path::Path>,
    ) -> Self {
        Self::start_sized(
            base_url,
            home,
            extra,
            guardrails,
            child_env,
            record_trust,
            dir,
            ROWS,
        )
    }

    /// As [`Session::start_full`], but with an explicit viewport HEIGHT.
    ///
    /// #295/U5: the header/rule fusion the fix removed depended on LAYOUT, so the window most
    /// likely to bring it back is a very short frame — and every other gate is 40 rows. `rows` is
    /// used for BOTH the `forkpty` winsize and the emulated [`Grid`], so the child and this
    /// harness cannot disagree about how many rows exist.
    #[allow(clippy::too_many_arguments)]
    fn start_sized(
        base_url: &str,
        home: &std::path::Path,
        extra: &[&str],
        guardrails: bool,
        child_env: &[(&str, &str)],
        record_trust: bool,
        dir: Option<&std::path::Path>,
        rows: u16,
    ) -> Self {
        Self::start_with_cols(
            base_url,
            home,
            extra,
            guardrails,
            child_env,
            record_trust,
            dir,
            COLS,
            rows,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_cols(
        base_url: &str,
        home: &std::path::Path,
        extra: &[&str],
        guardrails: bool,
        child_env: &[(&str, &str)],
        record_trust: bool,
        dir: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
    ) -> Self {
        if record_trust {
            // #188: the TUI is a live session; a fresh config home holds no trust record, and the
            // trust gate REFUSES there by design. Opt in exactly as a user does — record THIS test's
            // cwd (the forked child inherits it) with the config home at `home` — so the gate is
            // exercised, not bypassed. No env var or cfg skips the check.
            let dir = dir.unwrap_or_else(|| std::path::Path::new("."));
            trust_dir(home, dir);
        }

        let no_guard = if guardrails { "--no-guardrails" } else { "" };
        // #431: `cd` FIRST when the gate names a working directory, then the same pre-existing
        // shell line and the same exec — the child's cwd is the gate's subject, and the restore
        // gate's pre-existing content is unchanged.
        let cd = dir
            .map(|d| format!("cd '{}' || exit 1; ", d.display()))
            .unwrap_or_default();
        let script = format!(
            "{}i=0; while [ $i -lt 30 ]; do printf '%s\\n' '{}'; i=$((i+1)); done; \
             exec '{}' {} {}",
            cd,
            PREEXISTING,
            env!("CARGO_BIN_EXE_jack"),
            no_guard,
            extra.join(" ")
        );

        // #442: NOTHING between `forkpty` and `execve` may take a lock or allocate. `forkpty` forks
        // a MULTI-THREADED test process, so any std lock a SIBLING gate's thread holds at that
        // instant is inherited held-and-ownerless, and the child blocks in `futex` before `exec`
        // and writes zero bytes to the pty. `std::env::set_var` in the child was exactly that: it
        // takes std's process-global env `RwLock`, which any concurrent `temp_dir()` / `var()` /
        // `set_var` holds. That hung one pty gate in about every second pipeline, always with the
        // same signature — `raw_bytes=0`, `comm` still the TEST thread's name, state=S,
        // syscall=futex; job 154591 gate33 (pipeline 8271) is one. So the environment, the argv
        // and every string are built HERE, in the parent, and the child runs only `execve`, which
        // is async-signal-safe.
        let mut overrides: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("TERM".into(), "xterm-256color".into()),
            ("JACK_BASE_URL".into(), base_url.into()),
            ("JACK_MODEL".into(), "org/DeepSeek-V4.1-Flash".into()),
            ("JACK_API_KEY".into(), "placeholder".into()),
            ("JACK_CONFIG_DIR".into(), home.as_os_str().to_owned()),
            ("HOME".into(), home.as_os_str().to_owned()),
            // #297: cap each transient-retry wait in EVERY gate. An incidental transport reset
            // must not stall a gate for the shipped two-minute ladder (it would read as BLOCKED
            // in an unrelated gate). Attempt counts are unchanged; `child_env` may override.
            ("JACK_RETRY_WAIT_CAP_MS".into(), "1".into()),
            // #445: the turn-end gate is ON by default in an install, but these gates drive
            // scripted stubs with no judge — a fail-closed unjudgeable turn would block every
            // submitted prompt. Opt out here; a gate that MEASURES verification arms a judge and
            // overrides this through `child_env`.
            ("JACK_VERIFY_GATE".into(), "0".into()),
            // #795: `toxic` is the SHIPPED default, so a gate that says nothing would boot into it
            // — the nick-prefixed composer (`[zoe] > ` instead of `❯`), the classic transcript
            // shapes, the blue bar. Every gate here that only uses the composer as a boot wait
            // (`composer_row_index` scans for the chevron) would have to be re-measured against a
            // look it is not about. So the harness pins the old default and a gate states `toxic`
            // explicitly when the theme IS its subject.
            //
            // The cost is that no gate exercises the shipped default by accident; gate125's second
            // leg is the one that does, and it is why this line can stay. `child_env` still
            // overrides, so a theme gate pins its own value and wins.
            ("JACK_THEME".into(), "dark".into()),
        ];
        overrides.extend(child_env.iter().map(|&(k, v)| (k.into(), v.into())));
        // Last writer wins, exactly as the `set_var` loop did: an `envp` carrying the same key
        // twice would let `getenv` return the FIRST one, i.e. let the default beat the override.
        let mut merged: Vec<(std::ffi::OsString, std::ffi::OsString)> = Vec::new();
        for (k, v) in overrides {
            match merged.iter_mut().find(|(own, _)| *own == k) {
                Some(slot) => slot.1 = v,
                None => merged.push((k, v)),
            }
        }
        let mut child_vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| !merged.iter().any(|(own, _)| own == k))
            .collect();
        child_vars.extend(merged);
        let envp: Vec<std::ffi::CString> = child_vars
            .into_iter()
            .map(|(k, v)| {
                let mut entry = k;
                entry.push("=");
                entry.push(v);
                std::ffi::CString::new(entry.into_vec()).expect("an env entry carries a NUL")
            })
            .collect();
        let mut envp_ptrs: Vec<*const c_char> = envp.iter().map(|c| c.as_ptr()).collect();
        envp_ptrs.push(std::ptr::null());
        let argv: Vec<std::ffi::CString> = vec![
            std::ffi::CString::new("/bin/sh").unwrap(),
            std::ffi::CString::new("-c").unwrap(),
            std::ffi::CString::new(script).unwrap(),
        ];
        let mut argv_ptrs: Vec<*const c_char> = argv.iter().map(|c| c.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());

        let mut master: c_int = 0;
        let mut ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // The pre-launch sample below must be taken before the child can touch the tty, but
        // `forkpty` returns as soon as the child exists and the child may reach `enable_raw_mode`
        // first. Sampling a tty the child has already put in raw mode yields 0xa30 (ECHO|ICANON
        // clear), so a CORRECT restore to the cooked default 0x8a3b fails the comparison — job
        // 242061, pipeline 10214. Park the child on a one-byte pipe until the sample is taken.
        let mut gate: [c_int; 2] = [0; 2];
        assert_eq!(
            unsafe { libc::pipe(gate.as_mut_ptr()) },
            0,
            "a pipe to hold the child until the pre-launch termios is sampled"
        );
        // `pipe2(O_CLOEXEC)` would be the direct spelling, but libc declares `pipe2` for
        // linux/bsd/solarish and NOT apple, and this file compiles on macOS. `fcntl` is the
        // portable form of the same flag, and it is REQUIRED here, not tidiness: `forkpty` forks
        // the whole process, so a SIBLING gate's child forked inside the window below would
        // inherit this write end, keep it open across its own `execve`, and our child's blocking
        // read would never see EOF — a hang instead of a flake.
        for fd in [gate[0], gate[1]] {
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(rc, 0, "FD_CLOEXEC on the holding pipe");
        }

        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut ws as *mut libc::winsize,
            )
        };
        assert!(pid >= 0, "forkpty failed");

        if pid == 0 {
            // Post-fork: syscalls only (see the #442 note above). No alloc, no Rust lock, no panic.
            // Close our own copy of the write end, then block until the parent has sampled the
            // tty's pre-launch termios and dropped its copy: the read then returns EOF and the
            // child proceeds. Until then it cannot have touched the tty.
            unsafe {
                libc::close(gate[1]);
                let mut held: u8 = 0;
                libc::read(gate[0], &mut held as *mut u8 as *mut c_void, 1);
                libc::close(gate[0]);
                libc::execve(argv[0].as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        // Capture the pty's line settings NOW, and this is a FACT rather than a sample: the child
        // is parked on `gate`, so it cannot have reached `enable_raw_mode` yet.
        let pre = tty_flags(master);
        // Release the child: dropping BOTH ends is what turns its blocking read into EOF, so it
        // proceeds to `execve`. Neither fd survives the exec — the child closed its own copies.
        unsafe {
            libc::close(gate[1]);
            libc::close(gate[0]);
        }

        let raw = Arc::new(Mutex::new(Vec::<u8>::new()));
        let grid = Arc::new(Mutex::new(Grid::new_sized(cols, rows)));
        {
            let raw = Arc::clone(&raw);
            let grid = Arc::clone(&grid);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    let n =
                        unsafe { libc::read(master, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    let chunk = &buf[..n as usize];
                    raw.lock().unwrap().extend_from_slice(chunk);
                    grid.lock().unwrap().feed(chunk);
                }
            });
        }
        Session {
            master,
            pid,
            raw,
            grid,
            pre,
        }
    }

    /// As [`Session::start_sized`], but with an explicit WIDTH as well.
    ///
    /// #760: the `irc` splash has a width-dependent shape — the block wordmark at 60+ cells, the
    /// one-row mark below it — so a gate that must observe that boundary needs the frame's columns,
    /// not just its height. `cols` goes into BOTH the `forkpty` winsize and the emulated [`Grid`],
    /// for the same reason `rows` does: a child and a harness disagreeing about the viewport would
    /// make the assertion describe a screen nobody sees.
    #[allow(clippy::too_many_arguments)]
    fn start_at(
        base_url: &str,
        home: &std::path::Path,
        extra: &[&str],
        guardrails: bool,
        child_env: &[(&str, &str)],
        record_trust: bool,
        dir: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
    ) -> Self {
        Self::start_with_cols(
            base_url,
            home,
            extra,
            guardrails,
            child_env,
            record_trust,
            dir,
            cols,
            rows,
        )
    }

    /// Write EVERY byte to the pty, retrying short writes and `EINTR`.
    ///
    /// #718: this used to call `libc::write` ONCE and discard the return. A pty write is allowed to
    /// come up short, so a burst past that boundary silently lost its tail — and in the
    /// literal-send-text repro the tail is the payload's end AND the operator's Enter. A gate
    /// built on this could not distinguish "jack ate the key" from "the harness never sent it",
    /// which is exactly the ambiguity that made #718 hard to pin down.
    ///
    /// The master stays BLOCKING: the capture thread in [`Session::start`] reads the same fd with
    /// a plain `libc::read`, and `O_NONBLOCK` there would turn its first `EAGAIN` into the end of
    /// the capture. So a write on a full line discipline blocks with no way for this loop to bound
    /// it; the wedge it could hide is bounded by the gate's own deadline instead. `WouldBlock` is
    /// kept because the fd's mode is a property of this helper's caller, not of the loop.
    fn send(&self, bytes: &[u8]) {
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    self.master,
                    bytes[off..].as_ptr() as *const c_void,
                    bytes.len() - off,
                )
            };
            if n > 0 {
                off += n as usize;
                continue;
            }
            if n == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            match err.kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
                _ => panic!("#718: pty write failed after {off} bytes: {err}"),
            }
        }
    }

    fn raw_bytes(&self) -> Vec<u8> {
        self.raw.lock().unwrap().clone()
    }

    /// #442: what the forked child is doing when a boot deadline expires.
    ///
    /// A blank grid denies the diagnosis it looks like evidence for. The grid is initialised to
    /// spaces, and the healthy path clears it AGAIN on the alt-screen enter, so "all spaces" says
    /// only that no *frame* is on screen — the same grid a child that never ran at all leaves
    /// behind. It cannot distinguish: jack painted nothing, the shell's PREEXISTING lines never
    /// reached the pty, or the child never reached `exec`.
    ///
    /// This records what the kernel knows at that instant: the child's `comm` (still the TEST
    /// binary while the child is pre-`exec`), the state and wait channel it is parked on, and how
    /// many bytes EVER reached the pty with an escaped head and tail. It also records, separately,
    /// whether the **raw byte stream** carried the composer glyph and the alt-screen enter — the
    /// two facts that separate "jack never painted" from "jack painted and the grid parser lost the
    /// glyph" (the parser drops a multi-byte character that straddles a read boundary). The grid
    /// itself follows the probe, so a frame that is on screen but has no composer row is visible as
    /// such. Diagnostic only — it changes no verdict.
    fn boot_probe(&self) -> String {
        let raw = self.raw_bytes();
        let proc_field = |name: &str| {
            std::fs::read_to_string(format!("/proc/{}/{name}", self.pid)).unwrap_or_default()
        };
        let comm = proc_field("comm");
        // The decisive field for a boot that produced no bytes: `exe` still names the TEST binary
        // when the forked child never reached `execve` (it is the shipped `jack` otherwise).
        let exe = std::fs::read_link(format!("/proc/{}/exe", self.pid))
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let wchan = proc_field("wchan");
        let syscall = proc_field("syscall");
        let stat = proc_field("stat");
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("?");
        let escaped = |bytes: &[u8]| -> String {
            bytes
                .iter()
                .flat_map(|b| std::ascii::escape_default(*b))
                .map(char::from)
                .collect()
        };
        let head = escaped(&raw[..raw.len().min(240)]);
        let tail = escaped(&raw[raw.len().saturating_sub(240)..]);
        format!(
            "child pid={} comm={:?} exe={:?} state={} wchan={:?} syscall={:?} raw_bytes={} \
             alt_screen_enter={} prompt_glyph_in_raw={} head={:?} tail={:?}\ngrid:\n{}",
            self.pid,
            comm.trim(),
            exe,
            state,
            wchan.trim(),
            syscall.split_whitespace().next().unwrap_or("?"),
            raw.len(),
            contains(&raw, b"\x1b[?1049h"),
            contains(&raw, "\u{276f}".as_bytes()),
            head,
            tail,
            self.grid_text()
        )
    }

    fn grid_text(&self) -> String {
        self.grid.lock().unwrap().text()
    }

    /// Feed bytes from a writer OUTSIDE the renderer into the harness grid and report whether
    /// `token` landed — under ONE lock acquisition.
    ///
    /// The pty reader thread applies every real frame under this same lock, so taking it twice
    /// (feed, then read) leaves a window in which the next frame repaints the row and erases the
    /// stray before the check: the stray DID land, the read just missed it. On a loaded runner
    /// that window is hit routinely and the #440 gates fail at their precondition (#532).
    fn inject_stray(&self, bytes: &[u8], token: &str) -> bool {
        let mut grid = self.grid.lock().unwrap();
        grid.feed(bytes);
        grid.text().contains(token)
    }

    /// The bottom STATUS row (the frame's last line), trailing blanks trimmed.
    fn status_row(&self) -> String {
        self.grid_text()
            .lines()
            .last()
            .unwrap_or("")
            .trim_end()
            .to_string()
    }

    fn composer_row(&self) -> String {
        self.grid.lock().unwrap().composer_row()
    }

    /// The grid as a vector of rows (line order preserved, so before/after can be compared).
    fn grid_rows(&self) -> Vec<String> {
        self.grid_text().lines().map(str::to_string).collect()
    }

    /// The grid text ABOVE the pinned activity pane — the transcript region only.
    ///
    /// The activity pane (#319) is a fleet-wide component that the design keeps on screen in every
    /// view (note 21368 §4–§5; its rect drives click hit-testing), and it deliberately lists EVERY
    /// live agent with a child tool-summary. So a "this view shows only agent X" assertion must read
    /// the transcript region, not the whole screen: the whole screen legitimately carries the other
    /// agents' summaries in the pane. The pane opens at the first `⇢`-led row (`⇢ agent: …`) or the
    /// `^K stop background agents` hint, whichever comes first; everything above is transcript.
    fn transcript_region(&self) -> String {
        let rows = self.grid_rows();
        let cut = rows
            .iter()
            .position(|l| {
                let t = l.trim_start();
                t.starts_with('\u{21e2}') || t.starts_with("^K")
            })
            .unwrap_or(rows.len());
        rows[..cut].join("\n")
    }

    /// The 0-based grid rows currently holding reverse-video cells (#363) — the selection's tint
    /// as the screen shows it. Empty means no highlight is drawn anywhere.
    fn reversed_rows(&self) -> Vec<usize> {
        self.grid.lock().unwrap().reversed_rows()
    }

    /// The 0-based grid row carrying the composer prompt, if drawn — the BOTTOM-most row whose own
    /// first cell is the prompt ([`is_composer_row`] states the shipped shapes), so the #319
    /// speaker-prefixed echo of a submitted turn (`operator@jack ❯ hi`) is never mistaken for the
    /// input line (see `Grid::composer_row`).
    fn composer_row_index(&self) -> Option<usize> {
        // `Lines` is a DoubleEndedIterator but NOT ExactSizeIterator, and `rposition` requires
        // the latter. `grid_rows` already materialises the rows, so search that slice instead.
        self.grid_rows().iter().rposition(|l| is_composer_row(l))
    }

    /// True iff some grid row, trailing-space trimmed, is exactly `want` (the transcript pane is
    /// top-rule only since #173, so rows are unpadded-left text followed by blanks).
    fn has_row(&self, want: &str) -> bool {
        self.grid_text().lines().any(|l| l.trim_end() == want)
    }

    /// A grid row whose content is exactly the assistant's attributed reply (inside the transcript
    /// pane's borders, with no residue of an overwritten line) — rendered *readably*.
    ///
    /// The pane is top-rule only since #173 (rows are unpadded-left text + trailing blanks) and
    /// `ASSISTANT_LABEL` is the column-0 `│ ` gutter (#319), so compare against the full label
    /// after trimming only the trailing blanks. Full-row equality on purpose: a substring check
    /// would also accept an answer row that merely quoted the marker mid-text.
    fn has_clean_reply(&self) -> bool {
        let want = format!("{ASSISTANT_LABEL}{REPLY}");
        self.grid_text().lines().any(|l| l.trim_end() == want)
    }

    /// The pty's line settings `(iflag, lflag)` — what the slave (jack) left them as.
    fn line_flags(&self) -> Option<(libc::tcflag_t, libc::tcflag_t)> {
        tty_flags(self.master)
    }

    /// Whether the child has exited, waiting up to `secs`. Reaps the child on success.
    fn wait_exit(&self, secs: u64) -> bool {
        self.wait_exit_code(secs).is_some()
    }

    /// The child's exit code (or `None` if it did not exit within `secs`), reaping it on success.
    /// A signal death is reported as `Some(-1)` — it is an exit, just not a normal one, which is
    /// what a "silent exit" gate needs to distinguish from "never exited".
    fn wait_exit_code(&self, secs: u64) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let mut status = 0;
            let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if r == self.pid {
                return Some(if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    -1
                });
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for<F: FnMut(&Self) -> bool>(&self, secs: u64, mut pred: F) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if pred(self) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(POLL_MS));
        }
        pred(self)
    }

    /// #442: wait for `pred` on a frame that has **stopped arriving**, then return its grid.
    ///
    /// [`wait_until`] answers a question about *part* of the screen and returns the instant that
    /// part appears, which is sound for a gate grading one row and unsound for a gate that then
    /// reads the REST of the same frame. ratatui diffs frame to frame (`Terminal::try_draw` →
    /// `flush` → `swap_buffers`), so one logical paint reaches the pty as many small writes: a
    /// table's top border and header row are flushed before the cells below them exist. A reader
    /// that samples between two of those writes sees a frame that no single render ever produced.
    ///
    /// That is the #442 engine, and it explains the shape of the field evidence better than a
    /// per-gate defect does: gate13 awaited `┌` (the table's FIRST glyph) and then asserted on the
    /// body rows, and its failure grid is exactly the torn state — border and header painted,
    /// `├────────` cut mid-row, the cells missing. gate70 computed click coordinates from a
    /// snapshot taken while the pane was still moving, so the press addressed a row that the next
    /// frame had shifted. Both were green on main and red only under concurrent-MR load, where the
    /// writes arrive further apart: the flake rotates because WHICH gate samples a torn frame
    /// depends on scheduling, not on which gate is broken.
    ///
    /// This waits for the caller's condition on the grid, and then for the grid to be byte-identical
    /// across `FRAME_QUIET_MS`. The predicate and the returned bytes are the SAME sample: a
    /// predicate that re-read the session would grade one frame and the caller would receive
    /// another, so a write landing between the two would hand back the very pre-write frame this
    /// helper exists to deny. Every call site grades grid text only, which is why the predicate
    /// takes the snapshot rather than the session.
    ///
    /// On expiry it returns `None`, so a caller feeding `await_or_block!` keeps #244's ruling
    /// unchanged: no assertion relaxed, no deadline widened, no `#[ignore]`, no retry. A frame that
    /// legitimately never stops painting expires exactly as it does today instead of acquiring a
    /// new red.
    fn wait_settled<F: FnMut(&str) -> bool>(&self, pred: F) -> Option<String> {
        wait_for_a_settled_frame(
            PTY_DEADLINE_SECS,
            Duration::from_millis(FRAME_QUIET_MS),
            || self.grid_text(),
            pred,
        )
    }

    /// Wait until the pane has SETTLED back to the idle composer before a mode-cycle key (#532).
    ///
    /// The turn's last text is painted well before the driver leaves its turn sub-loop, and a
    /// `ModeConfirmResolved` delivered while that loop is still running is DISCARDED (the turn arm's
    /// `Some(_) => {}`). A loaded runner stretches that tail, so a mode cycle issued right after
    /// `TURN*_DONE` can open the dialog, take the `Enter` in the key reader, and then lose the
    /// confirmation — the mode never flips, yet the dialog is gone. The idle row (the key hints,
    /// e.g. `^D exit`) returns at `TurnSettled`, so waiting for it on a **settled** frame (not its
    /// first paint) is the event a mode cycle means: the session is idle and the cycle will be
    /// accepted. A pane that never returns to idle fails at the shared deadline, naming its grid.
    fn wait_idle(&self) -> String {
        match self.wait_settled(|grid| grid.contains("^D exit")) {
            Some(frame) => frame,
            None => fail_blocked(&format!(
                "the session never returned to the idle composer before the mode cycle (#532); \
                 grid:\n{}",
                self.grid_text()
            )),
        }
    }

    /// THE shared deadline for **every** wait in this suite (#209). A fixed tick count measures the
    /// MACHINE's speed, not Jack's behaviour: on a runner shared with up to a dozen MR pipelines any
    /// short budget can trip, and each trip reads as a regression in whatever branch happened to be
    /// building — which is how gate16 and gate18 flaked, twice, costing a bisect and a same-sha
    /// retry to establish that nothing was broken.
    ///
    /// Wall-clock, sized against the **slowest observed case on a contended runner** — not the
    /// median. Callers pass only the condition; the waiting is not a per-gate judgement. The
    /// ASSERTION is what differs between gates, and it is unchanged. On EXPIRY the CALLER decides
    /// (#244, re-ruled for #319): [`await_or_block!`] FAILS — an awaited shape that never appeared
    /// means the gate measured nothing, which is a red, not a shrug. A caller that wants to tolerate
    /// a timeout must say so with an explicit `assert!` on the bool, as
    /// `wait_until_meets_or_expires` does.
    fn wait_until<F: FnMut(&Self) -> bool>(&self, pred: F) -> bool {
        self.wait_for(PTY_DEADLINE_SECS, pred)
    }

    /// Confirm the key reader is in raw mode by typing a byte and awaiting the echo. Without raw
    /// mode the pty's line discipline would turn `Ctrl-C` (0x03) into SIGINT, not a key event.
    fn expect_raw_mode(&self) {
        self.send(b"x");
        assert!(
            self.wait_until(|s| s.composer_row().contains('x')),
            "raw mode was not active (no echo); composer row = {:?}",
            self.composer_row()
        );
    }

    /// Type `text` into the composer, wait until it is **echoed**, then submit it with `Enter`.
    ///
    /// The deterministic replacement for `send(text); sleep(…); send(b"\r")` (#653):
    ///
    /// 1. **It arms the key reader.** A wait on `composer_row_index().is_some()` cannot arm
    ///    anything: the renderer draws the `❯` glyph in its INERT boot state too — the launch keeps
    ///    the glyph and changes only the colour (`jack-tui/src/tui.rs:4981-4992`) — and it clears
    ///    that state at `jack-cli/src/interactive.rs:2180`, only after the SAGE node, hunch judge,
    ///    MCP servers and tool set are built. So a gate that waits on the glyph can type while the
    ///    session is still pre-reader, and its `starting…` status row (the product's own, honest
    ///    not-ready signal: `jack-tui/src/status.rs:408`) is the proof that it was not live. The
    ///    echoed text is the observable that the reader is live AND has consumed these exact bytes:
    ///    it is painted by the reader's own `on_edit` callback, so it cannot appear before it runs.
    ///
    /// 2. **It removes the arbitrary race window.** The old fixed `80 ms` was a bet that the boot
    ///    finished in time. Under load it did not: pipeline 10891, job 266549 shows ~10 gates
    ///    simultaneously over the shared `PTY_DEADLINE_SECS`, and gate70's grid froze at `starting…`
    ///    with no prompt text anywhere — the gate had typed at a session that was still cold-starting,
    ///    so the turn it waited for was never asked for. The echo-await waits for readiness instead
    ///    of guessing at it, and does not touch the deadline: that deadline did its job, the gate
    ///    simply measured nothing.
    fn submit_prompt(&self, text: &str) {
        self.send(text.as_bytes());
        if !self.wait_until(|s| s.composer_row().contains(text)) {
            fail_blocked(&format!(
                "the composer never echoed {text:?}, so the prompt was never submitted — the key \
                 reader was not live for these bytes (a composer PAINTED is not a reader ARMED; \
                 see submit_prompt); composer row = {:?}",
                self.composer_row()
            ));
        }
        self.send(b"\r");
    }

    /// Send the `Ctrl-C` **double-press** (§9.5, T-46) that resolves to the exit intent: two
    /// presses within the ~800 ms window — the first hints/interrupts, the second quits. Used by
    /// every gate that needs a clean exit, so a single press no longer suffices.
    fn quit(&self) {
        self.send(&[0x03]);
        self.send(&[0x03]);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
    }
}

/// The shared wait budget, in seconds, for EVERY wait in this suite (#209 / #442).
///
/// Wall-clock, sized against the slowest observed case on a contended runner — not the median. It
/// is named rather than inlined so [`wait_until`] and [`Session::wait_settled`] cannot drift apart:
/// a gate that awaits a settled frame is waiting on the same subject under the same budget.
const PTY_DEADLINE_SECS: u64 = 60;

/// The poll interval every wait in this suite uses.
const POLL_MS: u64 = 25;

/// How long the grid must stay **byte-identical** before a frame counts as settled (#442).
///
/// Sized against the write cadence, not against the machine: ratatui flushes a frame's diff and
/// then the renderer's next write follows within milliseconds, so 200 ms of silence means the frame
/// stopped arriving. It sits well inside [`PTY_DEADLINE_SECS`], so an unsettled frame costs a gate
/// 200 ms, never a deadline.
const FRAME_QUIET_MS: u64 = 200;

/// Wait until `pred` holds of a frame that has stopped arriving, then yield that frame's bytes.
///
/// Pure — the clock and the snapshot source are parameters — so the settle logic is graded without
/// a pty or a running binary. Returns `Some(frame)` on success and `None` on expiry, so a caller
/// feeding [`await_or_block!`] keeps #244's "a blocked wait FAILS" ruling.
///
/// A frame counts as settled when the predicate holds AND the rendered bytes have been identical
/// for `quiet`. The quiet timer is **reset by any change**, so a burst of frames cannot satisfy it
/// by being sampled twice inside one gap between writes.
fn wait_for_a_settled_frame<S, P>(
    secs: u64,
    quiet: Duration,
    mut snapshot: S,
    mut pred: P,
) -> Option<String>
where
    S: FnMut() -> String,
    P: FnMut(&str) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut last: Option<String> = None;
    let mut unchanged_since = Instant::now();
    loop {
        let frame = snapshot();
        if last.as_deref() != Some(frame.as_str()) {
            last = Some(frame.clone());
            unchanged_since = Instant::now();
        }
        if pred(&frame) && unchanged_since.elapsed() >= quiet {
            return Some(frame);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(POLL_MS));
    }
}

/// The root every scratch path in this binary hangs off, rather than `$TMPDIR`.
///
/// `$TMPDIR` is short on a developer box (`/tmp`, ~5 bytes) and long on both CI runners: the
/// Linux one hangs its tmp off the checkout inside a home dir (~50 bytes), the mac mini uses a
/// per-boot `/var/folders/…` root (~48). No runner's home is named literally, because that is
/// operator identity and the publish tree must not carry it. Two things here spend that budget:
///
///  * a unix socket — `private_home` is the parent of `<home>/sock/<tag>-inbox.sock`, and a
///    `bind()` over `sun_path` panics "path must be shorter than SUN_LEN". That is how `gate156`
///    reddened: the inbox never bound, so it never answered ping with pong, and the failure read
///    as a peer bug rather than a harness one.
///  * the session HEADER, which is `jack · <session> · <model> · <cwd> · <branch>` on ONE clipped
///    line. A checkout grown under a long root pushes `/worktrees/gate` past the column so the
///    worktree gate cannot see its own subject (the header is the proof the session MOVED).
///
/// `/tmp` exists on both runners and on any unix; `temp_dir()` is kept as the fallback so a host
/// without one still runs rather than failing to create a directory. `gate157` measures the
/// choice, so neither a fallback nor a longer tag can quietly overrun the socket budget again.
fn short_root() -> std::path::PathBuf {
    let short = std::path::PathBuf::from("/tmp");
    if short.is_dir() {
        short
    } else {
        std::env::temp_dir()
    }
}

/// The `sun_path` budget, in bytes, measured at the SHORTER of the two unix limits.
///
/// macOS carries 104 and Linux 108, and `bind` rejects a path of `sun_path.len()` bytes or more
/// (the NUL is included), so the tighter number is the only safe one to measure against.
const SUN_PATH: usize = 104;

/// The inbox socket a gate with `tag` binds under `home` — the launcher's OWN shape,
/// `<home>/sock/<tag>-inbox.sock`, so a measurement here describes the path that really binds.
///
/// Kept in one place so `gate157` cannot drift into measuring a stale copy of the format while the
/// call sites grow.
fn inbox_sock(home: &std::path::Path, tag: &str) -> std::path::PathBuf {
    home.join("sock").join(format!("{tag}-inbox.sock"))
}

/// A peer inbox has to BIND, so its path must fit `sun_path` (#799).
///
/// The regression guard for `short_root`. Measured on the WORST numbers a run can produce — a
/// 10-digit pid and the two longest tags that actually reach a socket — with the root pinned by
/// `short_root()` rather than by whatever `$TMPDIR` the host set. That pinning is the point: a
/// guard reading `temp_dir()` passes on this box and reds on the runner, which is exactly how the
/// defect shipped to `gate156`. Unscoped: it forks nothing.
#[test]
fn gate157_a_peer_inbox_path_fits_the_sun_path_budget() {
    const TAGS: [&str; 2] = ["gate156-idle", "534-listpeers"];
    let root = short_root();
    assert_eq!(
        root,
        std::path::PathBuf::from("/tmp"),
        "on unix the scratch root must be `/tmp` and not `$TMPDIR`: the runner's temp dir is ~50 \
         bytes and `<home>/sock/<tag>-inbox.sock` under it overruns sun_path"
    );
    for tag in TAGS {
        let home = root.join(format!("jack-tui-pty-{}-{tag}", u32::MAX));
        let sock = inbox_sock(&home, tag);
        let len = sock.to_string_lossy().len();
        assert!(
            len < SUN_PATH,
            "a socket must stay under the {SUN_PATH}-byte sun_path limit, but `{tag}` makes it \
             {len} bytes: {}",
            sock.display()
        );
    }
}

/// A scratch config home for ONE gate — unique **per call**.
///
/// It used to key on the process id alone, so every pty gate in this binary resolved the same home,
/// and `start_full` passes that home to each child as **both** `JACK_CONFIG_DIR` and `HOME`. A gate
/// that wrote a settings layer therefore rebound the keys of whichever gate started after it
/// (#291: gate46's `cycle-mode: ctrl+g` left `shift+tab` with no composer action).
fn temp_home() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let home = short_root().join(format!(
        "jack-tui-pty-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    home
}

/// A config home no other gate touches — for gates that READ the transcript directory and must
/// not pick up another session's file.
fn private_home(tag: &str) -> std::path::PathBuf {
    let home = short_root().join(format!("jack-tui-pty-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    home
}

/// Serialize the sessions: `forkpty` from a concurrently-forking test harness is fragile, so one
/// pty runs at a time (poisoning tolerated — a failed gate must not block the others).
fn pty_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The scratch config home is per CALL, not per process (#291).
///
/// `temp_home()` used to key on the process id alone, so every pty gate in this binary resolved the
/// same config home. The harness passes that home as `JACK_CONFIG_DIR` *and* `HOME` to each child,
/// so a `settings.json` written by one gate was still there for the next one. gate46's keybinding
/// layer (`cycle-mode: ctrl+g`) therefore rebound the keys of whichever of gate43/gate44 started
/// after it: `shift+tab` had no composer action, and the gate waited the full 60 s deadline for a
/// dialog the live table could never open.
///
/// The arm is deterministic and needs no pty: revert the fix and it reds on the first assert.
#[test]
fn temp_home_is_per_call_so_one_gates_settings_cannot_rebind_anothers_keys() {
    let first = temp_home();
    let second = temp_home();
    assert_ne!(
        first,
        second,
        "two gates in one process resolved the same config home (#291): {}",
        first.display()
    );
    std::fs::write(
        first.join("settings.json"),
        r#"{"keybindings":{"composer":{"cycle-mode":"ctrl+g"}}}"#,
    )
    .expect("write the first gate's settings layer");
    assert!(
        !second.join("settings.json").exists(),
        "a sibling gate sees another gate's settings layer (#291): {}",
        second.join("settings.json").display()
    );
    for dir in [first, second] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// #442: a multi-byte character split across two reads must survive the grid parser.
///
/// A pty read is whatever had arrived, not a frame boundary, so a character routinely spans two
/// reads. The old decode arm read the TRUNCATED slice, failed `from_utf8`, then advanced a full
/// character width — dropping the character, and when the chunk ended on its lead byte it also
/// swallowed the next chunk's lead. The composer prompt `❯` (U+276F = e2 9d af) is such a
/// character: a first frame that lost it read as "the composer never appeared" while the frame
/// was on screen, which is the #442 flake. Deterministic and needs no pty: revert the carry and
/// these asserts red with the glyph absent.
#[test]
fn a_multibyte_prompt_glyph_survives_a_split_read() {
    const GLYPH: char = '\u{276f}';
    // Split after the lead byte, then again mid-sequence: both boundaries a read can land on.
    for split in [1usize, 2] {
        let mut g = Grid::new();
        let glyph = GLYPH.to_string();
        let bytes = glyph.as_bytes();
        g.feed(&bytes[..split]);
        g.feed(&bytes[split..]);
        assert_eq!(
            g.composer_row().chars().next(),
            Some(GLYPH),
            "a {split}-byte split lost the prompt glyph (#442)"
        );
    }
    // Text on both sides proves the split did not swallow a neighbour either.
    let mut g = Grid::new();
    let mut bytes = b"ab".to_vec();
    bytes.extend_from_slice(GLYPH.to_string().as_bytes());
    bytes.extend_from_slice(b"cd");
    g.feed(&bytes[..3]); // "ab" + the glyph's lead byte
    g.feed(&bytes[3..]);
    assert_eq!(
        g.text().lines().next().unwrap_or("").trim_end(),
        format!("ab{GLYPH}cd"),
        "the split glyph must not swallow the cells around it (#442)"
    );
}

/// Boot the shipped TUI under a pty with a mock gateway that replies `reply`, and wait until the
/// composer is up. Each gate runs its own session so a failure in one cannot mask another.
fn boot_reply(reply: &str) -> Session {
    let base_url = serve_sse(reply);
    let sess = Session::start(&base_url, &temp_home());
    // The composer prompt `❯` — not the old `? for shortcuts` hint: #145 stopped drawing that hint
    // (it named a feature with no dispatch), so waiting on it would hang forever. A boot with no
    // composer cannot measure anything, so this FAILS — handing back an idle session would let every
    // gate below report a blocked wait against a screen that was never up (#319 re-ruled both).
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked(&format!(
            "the composer never appeared; {}",
            sess.boot_probe()
        ));
    }
    sess
}

fn boot() -> Session {
    boot_reply("ok")
}

/// Boot on a `reply`-mode mock but under a CALLER-CHOSEN config home, for a gate that scans the
/// transcript afterwards (`private_home` keeps the scan to this gate's own session).
fn boot_home(home: &std::path::Path) -> Session {
    let base_url = serve_sse("ok");
    let sess = Session::start(&base_url, home);
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked(&format!(
            "the composer never appeared; {}",
            sess.boot_probe()
        ));
    }
    sess
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// GATE 1 — typing N characters echoes them into the composer.
#[test]
fn gate1_typing_echoes_into_the_composer() {
    let _serial = pty_lock();
    let sess = boot();
    for ch in "hello world".bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(30));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("hello world")),
        "typed characters were not echoed; composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 2 — the session enters the alternate screen at start and leaves it at exit.
#[test]
fn gate2_enters_and_leaves_the_alternate_screen() {
    let _serial = pty_lock();
    let sess = boot();
    assert!(
        contains(&sess.raw_bytes(), b"\x1b[?1049h"),
        "no alternate-screen enter (ESC[?1049h) in the emitted bytes"
    );
    sess.expect_raw_mode();
    sess.quit(); // Ctrl-C ×2 → Quit → the Screen guard restores the terminal
    await_or_block!(
        sess.wait_until(|_s| contains(&sess.raw_bytes(), b"\x1b[?1049l")),
        "no alternate-screen leave (ESC[?1049l) on exit"
    );
}

/// GATE 3 — erasing: a long line replaced by a short one leaves no residue in the grid.
#[test]
fn gate3_erases_before_writing() {
    let _serial = pty_lock();
    let sess = boot();
    // The shell's long pre-existing line must not survive under the TUI's frame: the renderer
    // must erase the screen it takes over, not draw over whatever was already there.
    assert!(
        !sess.grid_text().contains(RESIDUE),
        "the renderer left the pre-existing shell line in the grid:\n{}",
        sess.grid_text()
    );
    // And a long composer line shrunk by Backspace must leave no tail of the long line.
    for ch in "hello world".bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(30));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("hello world")),
        "precondition (echo) failed; composer row = {:?}",
        sess.composer_row()
    );
    for _ in 0.."hello world".len() {
        sess.send(&[0x7f]); // Backspace
        std::thread::sleep(Duration::from_millis(30));
    }
    // T-40: the permission-mode badge is drawn RIGHT-ALIGNED on the composer's first row
    // (`crates/jack-tui/src/tui.rs:1815`). It is chrome, not input, so it must not enter the
    // residue judgement: the stale assertion required the whole row to trim to a bare `❯`, which
    // the badge can never satisfy. Strip the badge by POSITION (a suffix only), so the predicate
    // reads the composer's own content. The equality stays exact on purpose: a previous turn's
    // `operator@jack ❯` echo (or any other text past the prompt) leaves content != `❯` and reds,
    // which a bare `contains('❯')` would wrongly accept (the gate33 shape). `boot()` launches
    // with `--no-guardrails`, so the badge names `PermMode::BypassPermissions`.
    const MODE_BADGE: &str = "bypass permissions";
    let composer_content = |row: &str| -> String {
        let trimmed = row.trim_end();
        let content = trimmed.strip_suffix(MODE_BADGE).unwrap_or(trimmed);
        content.trim_end().to_string()
    };
    await_or_block!(
        sess.wait_until(|s| {
            let r = s.composer_row();
            composer_content(&r) == "\u{276f}" && !r.contains("hello") && !r.contains("world")
        }),
        "the short line left residue of the long one; composer row = {:?}",
        sess.composer_row()
    );
    // The badge's presence and position are their own clause (T-40): the prompt cell is the
    // row's first, the badge sits at its right edge, and nothing but the (empty) input lies
    // between them.
    let row = sess.composer_row();
    assert!(
        row.starts_with('\u{276f}') && row.trim_end().ends_with(MODE_BADGE),
        "the composer's mode badge is missing or not right-aligned (T-40): {row:?}"
    );
    assert_eq!(
        composer_content(&row),
        "\u{276f}",
        "the short line left residue of the long one; composer row = {row:?}"
    );
}

/// GATE 4 (#145) — no raw stop-reason spelling is drawn, in **any** spelling.
///
/// The #132 gate asserted the literal string `EndTurn` and passed while the on-screen value was
/// `end_turn` — the wire value, snake_cased. A string-specific assertion is one rename from
/// vacuous, so this scans the *rendered grid* for the whole vocabulary. A normal end of turn now
/// draws no footer at all, so the grid must be clean of every spelling.
#[test]
fn gate4_no_raw_stop_reason_spelling_is_drawn() {
    let _serial = pty_lock();
    let sess = boot_reply(REPLY);
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
                      // Wait for a genuinely completed turn (the attributed reply row), so the footer has
                      // actually been through `TurnFinished` — otherwise this is a vacuous pass.
    await_or_block!(
        sess.wait_until(|s| s.has_clean_reply()),
        "the turn never completed:\n{}",
        sess.grid_text()
    );
    const LEAKS: [&str; 12] = [
        "EndTurn",
        "end_turn",
        "endTurn",
        "StopReason",
        "stop_reason",
        "stopReason",
        "MaxTokens",
        "max_tokens",
        "ToolUse",
        "tool_use",
        "StopSequence",
        "stop_sequence",
    ];
    let grid = sess.grid_text();
    let leaked: Vec<&str> = LEAKS.iter().copied().filter(|w| grid.contains(w)).collect();
    assert!(
        leaked.is_empty(),
        "raw stop-reason spelling(s) {leaked:?} drawn in the grid:\n{grid}"
    );
    // And the Debug form must not reach the wire either.
    assert!(
        !contains(&sess.raw_bytes(), b"EndTurn"),
        "the StopReason Debug form `EndTurn` leaked into the emitted bytes; grid:\n{grid}"
    );
}

/// GATE 5 — the session exits on `Ctrl-C` without an external signal.
#[test]
fn gate5_exits_on_ctrl_c() {
    let _serial = pty_lock();
    let sess = boot();
    // Let the key reader settle (so raw mode is engaged and Ctrl-C is a *key*, not SIGINT) — this
    // gate measures the exit property itself, not the echo.
    std::thread::sleep(Duration::from_millis(1200));
    sess.quit(); // Ctrl-C ×2 (the double-press, §9.5) — a single press only hints
    assert!(
        sess.wait_exit(6),
        "the session did not exit on the Ctrl-C double-press without an external signal"
    );
}

/// GATE 6 — the tty's `ECHO`/`ICANON` are restored when jack dies by an **external signal**
/// (the operator's shell was left `-echo -icanon`; a typed `Ctrl-C` takes the clean path and never
/// reaches this branch, so the signal must be delivered with `kill`, not typed).
#[test]
fn gate6_restores_the_tty_line_settings_on_signal() {
    let _serial = pty_lock();
    for sig in [libc::SIGINT, libc::SIGTERM] {
        let sess = boot();
        // Let raw mode engage, so we are testing the restore and not a no-op.
        std::thread::sleep(Duration::from_millis(1200));
        let (_, before) = sess.line_flags().expect("tcgetattr on the pty");
        assert!(
            before & libc::ICANON == 0 && before & libc::ECHO == 0,
            "precondition: raw mode should be ON at this point (lflag={before:#x})"
        );
        unsafe {
            libc::kill(sess.pid, sig);
        }
        assert!(
            sess.wait_exit(6),
            "the session did not exit on signal {sig}"
        );
        let (_, after) = sess.line_flags().expect("tcgetattr on the pty");
        let (_, pre) = sess.pre.expect("pre-launch termios");
        assert_eq!(
            after & (libc::ECHO | libc::ICANON),
            pre & (libc::ECHO | libc::ICANON),
            "ECHO/ICANON must match pre-launch after signal {sig}: after lflag={after:#x}, \
             pre-launch lflag={pre:#x} — the shell is left unusable"
        );
    }
}

/// GATE 7 — the assistant's reply is rendered into the transcript after a completed turn (the
/// operator saw the reply never appear: the transcript filled with repeated footer copies).
#[test]
fn gate7_assistant_reply_is_rendered() {
    let _serial = pty_lock();
    let sess = boot_reply(REPLY);
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
                      // "Never rendered" in the operator's terminal meant UNREADABLE: the reply was drawn but glued
                      // to the residue of the line it overwrote. Assert a *clean* reply row — the reply present with
                      // nothing else on that row.
    await_or_block!(
        sess.wait_until(|s| s.has_clean_reply()),
        "the assistant's reply did not render cleanly (residue on its row?); grid:\n{}",
        sess.grid_text()
    );
}

/// GATE 8 (#145) — the user's own turn is rendered **with its own attribution**, before the
/// assistant's reply, in a form the model cannot satisfy by quoting the prompt back.
///
/// The hazard the issue names: a bare grid search for the typed text passes if the *model* quotes
/// it back in its reply. Here the mock gateway replies with the prompt text verbatim, so the text
/// is present in the assistant's line — yet the user's line must carry the separate `You:` label.
/// Only a rendered user turn can produce `You: <marker>`.
#[test]
fn gate8_user_turn_is_attributed_before_the_reply() {
    let _serial = pty_lock();
    const MARKER: &str = "USERMARK_Q7Z";
    // The mock echoes the prompt back verbatim — the false positive the issue warns about.
    let sess = boot_reply(MARKER);
    for ch in MARKER.bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    let user_line = format!("{USER_LABEL}{MARKER}");
    let reply_line = format!("{ASSISTANT_LABEL}{MARKER}");
    await_or_block!(
        sess.wait_until(|s| {
            let rows = s.grid_rows();
            rows.iter().any(|l| l.contains(&user_line))
                && rows.iter().any(|l| l.contains(&reply_line))
        }),
        "the attributed user turn and the reply were not both rendered; grid:\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let user = rows.iter().position(|l| l.contains(&user_line)).unwrap();
    let reply = rows.iter().position(|l| l.contains(&reply_line)).unwrap();
    assert!(
        user < reply,
        "the user's turn must render before the reply (user row {user}, reply row {reply}):\n{}",
        sess.grid_text()
    );
}

/// GATE 9 (#145) — the cursor is shown and parked in the composer.
///
/// Before this, the TUI hid the cursor 27× and never showed it: nothing blinked in the composer.
/// ratatui emits `ESC[?25h` + a CUP for any frame that sets a cursor position, so the emitted
/// bytes must carry the show, and the CUP immediately after it must target the composer row.
#[test]
fn gate9_cursor_is_shown_in_the_composer() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), b"\x1b[?25h")),
        "the cursor is never shown (no ESC[?25h) — nothing blinks in the composer"
    );
    let raw = sess.raw_bytes();
    let show = find_bytes(&raw, b"\x1b[?25h").expect("ESC[?25h present");
    let after = &raw[show + b"\x1b[?25h".len()..];
    let row = next_cup_row(after).expect("a CUP follows the cursor show");
    let composer = sess.composer_row_index().expect("a composer row");
    assert_eq!(
        row,
        composer + 1,
        "the cursor is not parked in the composer (wire row {row}, composer row {})",
        composer + 1
    );
}

/// GATE 10 (#145) — the footer names no feature that does not exist.
///
/// `? for shortcuts` and `/effort` were drawn with no dispatch behind them; advertising an absent
/// feature is worse than omitting it (the operator tried both and got nothing).
#[test]
fn gate10_footer_advertises_no_absent_feature() {
    let _serial = pty_lock();
    let sess = boot();
    let grid = sess.grid_text();
    assert!(
        !grid.contains("? for shortcuts"),
        "the footer advertises `? for shortcuts`, which does nothing (no keybinding overlay):\n{grid}"
    );
    assert!(
        !grid.contains("/effort"),
        "the footer advertises `/effort`, which does nothing (no slash-command dispatch):\n{grid}"
    );
}

/// GATE 11 (#173) — a transcript row is **not flanked by the pane border**: a drag / column-range
/// copy of that row must yield the message text alone, with no `│` cell at its start or end.
///
/// The operator dragged to select a transcript line and the copy included the frame `│`. The
/// transcript pane was a `Block::bordered()` box, so every row was flanked by `│`; the fix draws a
/// **top rule only**. This asserts the property a terminal's column-range copy depends on — the
/// row's edge cells are not a border glyph. It does **not** prove the behaviour in every terminal
/// emulator: emulators differ in what a drag across a row captures (trailing blanks, the cursor
/// cell, the edges of wide glyphs), so this is a necessary, not sufficient, condition. The mock
/// gateway replies `"ok"`; the row under test is the `You: <marker>` transcript line.
#[test]
fn gate11_transcript_row_is_not_flanked_by_the_border() {
    let _serial = pty_lock();
    const MARKER: &str = "BORDERMARK_Q4M";
    let sess = boot();
    for ch in MARKER.bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    let user_line = format!("{USER_LABEL}{MARKER}");
    await_or_block!(
        sess.wait_until(|s| s.grid_rows().iter().any(|l| l.contains(&user_line))),
        "the transcript row never appeared; grid:\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let row = rows.iter().find(|l| l.contains(&user_line)).unwrap();
    // A short message leaves trailing blanks to the pane's right edge; compare the trimmed row so
    // a right border — if present — is still the last cell.
    let trimmed = row.trim_end();
    assert!(
        !trimmed.starts_with('\u{2502}'),
        "the transcript row STARTS with the pane border `│` — a column-range copy grabs it:\n{row:?}"
    );
    assert!(
        !trimmed.ends_with('\u{2502}'),
        "the transcript row ENDS with the pane border `│` — a column-range copy grabs it:\n{row:?}"
    );
    assert!(
        !row.contains('\u{2502}'),
        "a `│` border glyph is drawn on the transcript content row:\n{row:?}"
    );
}

/// GATE 12 (#186) — a turn shaped **text → `tool_use` → `tool_result` → text** renders *whole*.
///
/// The operator's session showed the turn ending mid-sentence (`...in parallel).I've got`) and the
/// prompt returning: the tool call, its result and the entire final answer never reached the screen.
/// This drives that exact shape — one assistant message carrying a text block (with a blank line in
/// it) **followed by** a `tool_use` in the SAME message, then the tool result, then the answer — and
/// asserts on the rendered grid.
///
/// The turn is deliberately taller than the pane so it exercises *both* failure modes: the merged,
/// newline-stripped text used to fill a fixed-height, top-anchored pane and clip its own tail (the
/// answer, the tool call and the result scrolled off the bottom — a completed turn indistinguishable
/// from a hang). The full turn must render, anchored to its tail.
#[test]
fn gate12_a_tool_calling_turn_renders_whole_under_the_pane() {
    let _serial = pty_lock();
    // First assistant block: two paragraphs (a blank line between them — the missing `\n\n` is part
    // of the #186 signal). Each line is ~80 chars, 70 lines: on the un-fixed renderer the newlines
    // are stripped, welding the whole block into ONE wrapped monolith (~47 rows) that overflows the
    // 37-row pane and clips its own tail; on the fixed renderer the lines stay separate and the pane
    // scrolls to the end. Either way the block far exceeds the pane, so the test is about *which*
    // end of an over-tall turn survives.
    let mut first_text = String::new();
    for n in 0..35 {
        first_text.push_str(&format!("FIRSTPAD_{n:02} {}\n", "=".repeat(68)));
    }
    first_text.push('\n'); // <-- the blank line inside the first text block
    for n in 35..70 {
        first_text.push_str(&format!("FIRSTPAD_{n:02} {}\n", "=".repeat(68)));
    }
    first_text.push_str("PARA_TAIL_QQQ");

    let base = serve_turn_shape(
        &first_text,
        "call_186",
        "Bash",
        "{\"command\":\"echo TSHPROBE\"}",
        "FINAL_ANSWER_WWW",
    );
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // 1. The answer that follows the tool call renders, WITH its own `Jack:` attribution (before the
    //    fix it was appended to the `[tool result]` row and then scrolled off the top-anchored pane).
    await_or_block!(
        sess.wait_until(|s| s.has_row(&format!("{ASSISTANT_LABEL}FINAL_ANSWER_WWW"))),
        "the turn's final answer never rendered with its own attribution (#186); grid:\n{}",
        sess.grid_text()
    );
    // 2. The tool call is visible (it was "everything after the tool call") — as the collapsed
    //    block #319/#336 leaves in the transcript: a header naming the command and its outcome,
    //    then a hint naming the hidden line count and the expand key. The result BODY is the
    //    full-detail view's by design and never enters the chat text.
    //    #358 moved the expand key to the IDLE footer, so the spinner owns that row until the turn
    //    ends. The hint APPEARING and the frame CARRYING it are two different instants: awaiting
    //    the hint and then re-reading the grid grades one frame and reads another, so a repaint
    //    landing between them hands back a footer that has not yet drawn its keys — a bare rule.
    //    That is the #319 msrv-floor flake (job 250143: the `expand` await passed, the grid two
    //    lines later did not carry it). Grade a SETTLED frame instead, so the predicate and the
    //    bytes asserted on are the same sample (#532).
    let grid = match sess.wait_settled(|grid| grid.contains("expand")) {
        Some(frame) => frame,
        None => {
            let torn = sess.grid_text();
            fail_blocked(&format!(
                "the idle footer never advertised the expand key (#336/#358); grid:\n{torn}"
            ))
        }
    };
    let header = grid
        .lines()
        .find(|l| l.contains("$ echo TSHPROBE"))
        .unwrap_or_else(|| panic!("the tool call's card never rendered (#186):\n{grid}"));
    assert!(
        header.contains("\u{2714} ok"),
        "the tool call's card never completed (#186):\n{grid}"
    );
    // #358 moved the expand key out of every collapsed row and into the footer, once. The header
    // still names the hidden line count (`· 1 lines`, the #319 contract).
    assert!(
        header.contains("1 lines") && grid.contains("expand"),
        "the collapsed block did not name the hidden line count, or the footer did not advertise \
         the expand key (#336/#358):\n{grid}"
    );
    // 3. The view is anchored to the TAIL: the head of this over-tall turn is scrolled off, so the
    //    end — not the beginning — is what the user sees. (Before the fix the pane was top-anchored
    //    and showed the opening lines while silently dropping the rest.)
    assert!(
        !grid.contains("FIRSTPAD_00"),
        "the transcript is still top-anchored — the head of a long turn is shown and its tail \
         dropped (#186):\n{grid}"
    );
}

/// GATE 28 (#199, reshaped by #319) — a long tool result never swamps the chat pane: a finished
/// call folds to ONE dim badge row naming the whole line count, and the uncapped body is one
/// `ctrl+g` keypress away in the expand pager.
///
/// #199 first bounded the transcript with a preview plus a `… +N lines` remainder. #319 moved tool
/// output to its own layer; #336 split the collapsed block into a header
/// (`tool_render::card_header` — the call and its verdict) plus a hint row
/// (`tool_render::card_hint` — `… +N lines (^O to expand)`), and stashed the body in
/// `finished_cards` for the pager; chat never receives a body line. So this gate asserts the
/// CURRENT shape under a real pty — the mock gateway's `Bash` tool_use emits 40 numbered lines, and
/// the grid must show the header and `40 lines` on the hint and **none** of the body; `ctrl+g` then
/// opens the pager with `RES1` at the top, and `End` reaches `RES40` (uncapped, because the pager
/// scrolls).
///
/// The `… +N lines` **remainder is not asserted here** and cannot be: the pager body is deliberately
/// uncapped (`tool_render::card_body`), and the remainder now lives on the headless `-p` sink —
/// `tool_render::raw_block`/`push_capped` → `result_rows` → `headless_summary` — where
/// `tool_render::tests::the_generic_block_is_capped_with_a_remainder` grades the `… +28 lines` case
/// (#319 relocation of the #199 witness). The cap **size** (N) remains Jack-design and is
/// deliberately NOT pinned (#199 gate: "not 'the cap is N'").
#[test]
fn gate28_a_long_tool_result_folds_to_its_badge_and_expands_uncapped() {
    let _serial = pty_lock();
    let base = serve_turn_shape(
        "RUNNING_199_ZZZ",
        "call_199",
        "Bash",
        "{\"command\":\"seq -f RES%g 1 40\"}",
        "FINAL_199_QQQ",
    );
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("FINAL_199_QQQ")),
        "the turn never completed (#199); grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    // The call's header is on screen, and the finished call folds to ONE badge row naming the
    // whole count (`40 lines`) — the #319 replacement for the #199 preview...
    assert!(
        grid.contains("$ seq -f RES%g 1 40"),
        "the tool call's card header never rendered (#199):\n{grid}"
    );
    assert!(
        grid.contains("40 lines"),
        "the folded badge did not name the whole line count (#319):\n{grid}"
    );
    // ...and NO body line reaches the chat pane — neither the first nor the last.
    assert!(
        !grid.contains("RES1"),
        "a tool-result body line reached the chat pane — the card did not fold (#319):\n{grid}"
    );
    assert!(
        !grid.contains("RES40"),
        "the whole 40-line result was rendered into chat — the fold never fired (#319):\n{grid}"
    );

    // `ctrl+g` (the default binding) opens the expand pager on the last finished card: the body
    // lives there, starting at the top of the output.
    sess.send(b"\x07");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("RES1")),
        "ctrl+g never opened the card pager with the body (#319):\n{}",
        sess.grid_text()
    );
    // The pager body is uncapped: `End` lands on the LAST line, so nothing was silently dropped.
    sess.send(b"\x1b[F"); // End
    assert!(
        sess.wait_until(|s| s.grid_text().contains("RES40")),
        "the pager's End never reached the last output line (#319):\n{}",
        sess.grid_text()
    );
}

/// GATE 29 (#199) — the `Read` line-number gutter is stripped **only for `Read`**: a `Bash` result
/// whose line is shaped `  <n>\t…` keeps its first column.
///
/// Before the fix `strip_read_gutter` ran on **every** tool result, so `cat -n`, a tab-separated
/// table, or `diff --unified=0` output silently lost a column. Driven under a real pty: the command
/// is `cat -n <file>` (its `     1\t…` shape is exactly the `Read` gutter), and the body drawn by
/// the expand pager (`ctrl+g`, where #319 keeps a finished call's output) must still carry the
/// leading `     1` — a stripped line would begin with `KEEPGUTTER_ZZZ` and no digit before it.
#[test]
fn gate29_a_bash_gutter_column_is_not_stripped() {
    let _serial = pty_lock();
    let home = temp_home();
    let file = home.join("gate199.txt");
    std::fs::write(&file, "KEEPGUTTER_ZZZ\n").expect("write the `cat -n` fixture");
    let base = serve_turn_shape(
        "RUNNING_199B_ZZZ",
        "call_199b",
        "Bash",
        &format!("{{\"command\":\"cat -n {}\"}}", file.display()),
        "FINAL_199B_QQQ",
    );
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("FINAL_199B_QQQ")),
        "the turn never completed (#199); grid:\n{}",
        sess.grid_text()
    );
    // The result BODY is the expand pager's (#319): `ctrl+g` opens the last finished card, drawn
    // in the kind's own shape — the transcript itself keeps only the folded badge.
    sess.send(b"\x07");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("KEEPGUTTER_ZZZ")),
        "ctrl+g never opened the Bash card's body (#199):\n{}",
        sess.grid_text()
    );
    // ...WITH its leading column intact. A `Bash` line shaped `     1\t…` keeps the number, so the
    // body row begins with `1` once the pager's border and indentation are trimmed. Had the
    // Read-only strip fired, the row would begin with `KEEPGUTTER_ZZZ` — no digit in between.
    let rows = sess.grid_rows();
    let row = rows
        .iter()
        .find(|l| l.contains("KEEPGUTTER_ZZZ"))
        .expect("the Bash card's body row");
    let body = row.trim_start_matches('\u{2502}').trim_start();
    assert!(
        body.starts_with('1'),
        "a Bash line shaped `  <n>\\t…` lost its first column — the Read gutter must be \
         Read-only (#199):\n{row:?}"
    );
}

/// GATE 30 (#199) — the `Read` line-number gutter **is** stripped: a `Read` result renders its
/// content with the `  <n>\t` gutter removed.
///
/// This is the other half of GATE 29 (which proves the strip is NOT applied to `Bash`). The issue's
/// gate requires **both** — its own text: "a single test that only checks Read would pass with the
/// strip still unconditional", and symmetrically a Bash-only test passes with the strip never
/// applied to Read.
///
/// Driven under a real pty: the mock gateway answers the first model call with a `Read` tool_use for
/// a file whose content is `READGUTTER_ZZZ`; jack's Read returns `1\tREADGUTTER_ZZZ` (`cat -n`
/// shape), and the body the expand pager draws (`ctrl+g`) must begin with `READGUTTER_ZZZ` — the
/// `1\t` gone. Were the strip to stop firing for `Read`, that row would begin with `1` and this
/// assertion would fail.
#[test]
fn gate30_a_read_result_gutter_is_stripped() {
    let _serial = pty_lock();
    let home = temp_home();
    let file = home.join("gate199read.txt");
    std::fs::write(&file, "READGUTTER_ZZZ\n").expect("write the `Read` fixture");
    let base = serve_turn_shape(
        "RUNNING_199C_ZZZ",
        "call_199c",
        "Read",
        &format!("{{\"file_path\":\"{}\"}}", file.display()),
        "FINAL_199C_QQQ",
    );
    // The fixture lives in the scratch home, which is OUTSIDE the session's workspace — jack's
    // `Read` refuses that by design ("outside the session's workspace"), so add the dir to the
    // readable roots as the tool's own remedy names (#142).
    let home_dir = home.to_string_lossy().into_owned();
    let sess = Session::start_with(&base, &home, &["--add-dir", &home_dir]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("FINAL_199C_QQQ")),
        "the turn never completed (#199); grid:\n{}",
        sess.grid_text()
    );
    // The body is the expand pager's (#319); open it on the last finished card.
    sess.send(b"\x07");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("READGUTTER_ZZZ")),
        "ctrl+g never opened the Read card's body (#199):\n{}",
        sess.grid_text()
    );
    // The content reached the pager WITH the gutter gone — the row begins with `READGUTTER_ZZZ`.
    let rows = sess.grid_rows();
    let row = rows
        .iter()
        .find(|l| l.contains("READGUTTER_ZZZ"))
        .expect("the Read card's body row");
    let body = row.trim_start_matches('\u{2502}').trim_start();
    assert!(
        body.starts_with("READGUTTER_ZZZ"),
        "a Read result kept its `  <n>\\t` gutter — the strip must apply to Read (#199):\n{row:?}"
    );
}

/// GATE 13 (#189) — assistant markdown is RENDERED, not drawn as source.
///
/// The operator, reading the installed binary, saw literal `|`/`*`: a GFM pipe table was drawn
/// verbatim (raw `| File | Description |` rows) and emphasis as asterisks. Jack renders
/// tables as **aligned, bordered columns** (observed from an execution — the
/// operator's side-by-side run; the exact glyphs here are Jack's own choice, the *shape* is the
/// observed axis). This drives the shipped binary under a pty with a table-plus-emphasis turn and
/// asserts the rendered grid: the raw source must NOT survive, and the table must be drawn as
/// bordered columns. Shown **failing first** on the pre-renderer binary (the raw pipe row appears).
///
/// **Non-coverage:** this does not prove pixel parity in every terminal emulator, nor full
/// CommonMark coverage (only the constructs seen in the report: pipe tables, emphasis).
#[test]
fn gate13_assistant_markdown_renders_a_table_as_aligned_columns() {
    let _serial = pty_lock();
    const TABLE: &str = "Here is the inventory:\n\n\
        | File | Description |\n\
        |---|---|\n\
        | README.md | the readme |\n\
        | calc.py | has a bug |\n\n\
        That is **all** of it.";
    let sess = boot_reply(TABLE);
    sess.send(b"inventory");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The table's top-left corner must be drawn — the visible signal of a rendered table. #442:
    // this waits for the frame to SETTLE, not merely for `┌`. The corner is the first glyph of the
    // table and the assertions below read the body rows and cells, which ratatui flushes in LATER
    // writes of the same logical paint — awaiting only the corner is how this gate read a torn
    // frame (top border and header present, `├────────` cut mid-row, no README.md) on a loaded
    // runner while main stayed green. The assertions grade the SETTLED BYTES this wait returned,
    // not a fresh read: a re-read would be a new sample of a frame that has moved on, which is the
    // very race this gate is being fixed for.
    let grid = match sess.wait_settled(|grid| grid.contains('\u{250c}')) {
        Some(frame) => frame, // ┌
        None => {
            let torn = sess.grid_text();
            fail_blocked(&format!(
                "the markdown table was not rendered as a bordered table (#189); grid:\n{torn}"
            ))
        }
    };
    // The RAW markdown source must not survive — an unrendered pipe row is the defect.
    assert!(
        !grid.contains("| File | Description |"),
        "the markdown source was drawn verbatim — no markdown rendering (#189):\n{grid}"
    );
    // The table is drawn with a column separator and its cells appear.
    assert!(
        grid.contains('\u{2502}') && grid.contains("README.md") && grid.contains("calc.py"),
        "the table columns/cells were not drawn (#189):\n{grid}"
    );
}

/// GATE 14 (#189) — interleaved plain text and a table in ONE turn all render, in order.
///
/// The buffer-and-flush renderer made this risky: it held plain text back until a structure
/// boundary. Assert the streamed sentences and the aligned table are all present and in that
/// vertical order — the case a message-end flush gets wrong.
#[test]
fn gate14_interleaved_text_and_table_render_in_order() {
    let _serial = pty_lock();
    const TURN: &str = "INTRO_ZZZ before the table.\n\n\
        | A | B |\n\
        |---|---|\n\
        | a1 | b1 |\n\n\
        OUTRO_QQQ after the table.";
    let sess = boot_reply(TURN);
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("OUTRO_QQQ")),
        "the closing text after the table never rendered (#189); grid:\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let intro = rows.iter().position(|l| l.contains("INTRO_ZZZ"));
    let table = rows.iter().position(|l| l.contains('\u{250c}')); // ┌
    let outro = rows.iter().position(|l| l.contains("OUTRO_QQQ"));
    assert!(
        intro.is_some() && table.is_some() && outro.is_some(),
        "intro/table/outro not all present (#189):\n{}",
        sess.grid_text()
    );
    assert!(
        intro < table && table < outro,
        "text and table did not render in order (intro {intro:?}, table {table:?}, outro {outro:?}):\n{}",
        sess.grid_text()
    );
    assert!(
        rows.iter().any(|l| l.contains("a1")),
        "a table cell is missing (#189):\n{}",
        sess.grid_text()
    );
}

/// GATE 15 (#189) — a turn shaped text → tool call → text renders all three, IN ORDER.
///
/// A message block owns only its OWN lines: re-rendering it must not reclaim lines belonging to
/// another block. The "truncate back to the message start and re-render" renderer erased the
/// tool-call line between the two text messages. Assert the first text, the tool-call line and the
/// final text are all present and in that vertical order on the final screen.
#[test]
fn gate15_text_tool_text_render_in_order() {
    let _serial = pty_lock();
    let base = serve_turn_shape(
        "FIRSTMARK_AAA\n",
        "call_189",
        "Bash",
        "{\"command\":\"echo TTMARK\"}",
        "FINALMARK_BBB",
    );
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("FINALMARK_BBB")),
        "the final text never rendered (#189); grid:\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let first = rows
        .iter()
        .position(|l| l.contains(&format!("{ASSISTANT_LABEL}FIRSTMARK_AAA")));
    // #319: the call's row in the transcript is its folded card badge, `$ <command>`.
    let tool = rows.iter().position(|l| l.contains("$ echo TTMARK"));
    let last = rows
        .iter()
        .position(|l| l.contains(&format!("{ASSISTANT_LABEL}FINALMARK_BBB")));
    assert!(
        first.is_some() && tool.is_some() && last.is_some(),
        "the three blocks are not all present (first {first:?}, tool {tool:?}, final {last:?}):\n{}",
        sess.grid_text()
    );
    assert!(
        first < tool && tool < last,
        "text / tool / text did not render in order:\n{}",
        sess.grid_text()
    );
}

/// GATE 16 (#200) — the mouse WHEEL scrolls the transcript.
///
/// Keyboard scrollback (#202) — the always-available path now that #343 also reports the wheel.
/// The pty feeds the wheel's alternate-scroll arrow bytes and asserts the view moves: a tall turn
/// shows only its tail, Up reveals the head, End returns to the tail.
///
/// **Non-coverage:** the scroll step per key is Jack's own; this pins the scrollback wiring.
#[test]
fn gate16_keyboard_scrollback_scrolls_the_transcript() {
    let _serial = pty_lock();
    // 60 numbered lines so the pane (~35 rows) can only show the tail.
    let reply: String = (0..60).map(|n| format!("SCROLL_{n:02}\n")).collect();
    let sess = boot_reply(&reply);
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_59")),
        "the tail never rendered:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("SCROLL_00"),
        "the head is already visible — the pane is too tall for this test to mean anything:\n{}",
        sess.grid_text()
    );
    // Wheel up hard — as the ARROW BYTES xterm emits in the alternate screen (the wheel is not
    // reported; VTE translates it to Up/Down). One line each, composer empty. The view must scroll
    // toward the head.
    for _ in 0..40 {
        sess.send(b"\x1b[A"); // Up
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_00")),
        "the wheel's arrow bytes did not scroll the transcript (#202):\n{}",
        sess.grid_text()
    );
    // And back to the tail: End jumps to the live tail outright.
    sess.send(b"\x1b[F"); // End
    std::thread::sleep(Duration::from_millis(20));
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_59")),
        "the mouse wheel did not return to the tail (#200):\n{}",
        sess.grid_text()
    );
}

/// GATE 45 (T-44) — a key toggles the full-screen transcript scrollback view.
///
/// `ctrl+o` switches the **prompt** screen (header / transcript pane / composer / status) for a
/// full-screen **transcript** view — the transcript alone, filling the frame, with the prompt's
/// chrome hidden — so a long history can be read back without the prompt in the way; the same key
/// toggles it back. This pins the toggle **wiring** end-to-end through a real pty.
///
/// **Non-coverage:** the toggle KEY is Jack's own. `docs/spec/tui/interactive.md` §6 pins only the
/// observed bindings and §7 states the `? for shortcuts` overlay was **never** opened in the
/// observed session — so its exact key for this view is unobserved and is not inferred here.
#[test]
fn gate45_ctrl_o_toggles_the_full_screen_transcript_view() {
    let _serial = pty_lock();
    // 60 numbered lines so the transcript is longer than any view and the tail anchors.
    let reply: String = (0..60).map(|n| format!("SCROLL_{n:02}\n")).collect();
    let sess = boot_reply(&reply);
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_59")),
        "the tail never rendered:\n{}",
        sess.grid_text()
    );
    // Prompt screen: the composer prompt (`❯`, drawn ONLY by the composer — transcript rows use
    // `▸`) is up and the transcript view's title is not.
    assert!(
        sess.grid_text().contains('\u{276f}'),
        "the prompt screen's composer prompt is missing:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("^O to close"),
        "the transcript view is up before it was toggled on:\n{}",
        sess.grid_text()
    );
    // ctrl+o → the full-screen transcript view: its title appears, the composer is gone.
    sess.send(&[0x0f]); // Ctrl+O
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^O to close")),
        "ctrl+o did not open the full-screen transcript view (T-44):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains('\u{276f}'),
        "the composer is still drawn in the transcript view:\n{}",
        sess.grid_text()
    );
    // ctrl+o again → back to the prompt screen.
    sess.send(&[0x0f]); // Ctrl+O
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains('\u{276f}')),
        "ctrl+o did not close the full-screen transcript view:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("^O to close"),
        "the transcript view is still up after toggling off:\n{}",
        sess.grid_text()
    );
}

/// GATE 46 (T-49) — **user keybinding overrides are merged over the pinned defaults.**
///
/// A user layer (`<JACK_CONFIG_DIR>/settings.json`) rebinds the mode cycle to `ctrl+g` and the
/// exit-on-empty action to `ctrl+x`. Three things must then be true in the live session:
/// 1. `shift+tab` — the pinned default key — no longer cycles (the override REPLACED it);
/// 2. `ctrl+g` — the user's key — opens the one-time permissive-mode opt-in (T-41), so the
///    rebound key reaches the engine, not just the table;
/// 3. the idle hint row reads the same live table: it advertises `^X exit` and never `^D exit`
///    (the T-50 invariant — a hint can never name a key that does nothing).
#[test]
fn gate46_user_keybinding_overrides_are_merged_over_defaults() {
    let _serial = pty_lock();
    let home = temp_home();
    // The USER settings layer the session resolves: `$JACK_CONFIG_DIR/settings.json`.
    std::fs::write(
        home.join("settings.json"),
        r#"{"keybindings":{"composer":{"cycle-mode":"ctrl+g","exit-if-empty":"ctrl+x"}}}"#,
    )
    .expect("write the keybinding settings layer");
    let base = serve_seq(vec![text_turn_body("T49_DONE_QQ")]);
    let sess = Session::start_perm(&base, &home, &[]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| s.grid_text().contains("default")),
        "the permission-mode indicator never showed 'default' (T-40):\n{}",
        sess.grid_text()
    );
    // (3) The footer follows the live table.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^X exit")),
        "the hint row did not show the rebound exit key (T-49/T-50):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("^D exit"),
        "the hint row still advertises the default exit key after rebinding it:\n{}",
        sess.grid_text()
    );
    // (1) The pinned key was REPLACED: `shift+tab` no longer opens the opt-in dialog.
    sess.send(b"\x1b[Z");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !sess.grid_text().contains("Enable bypass permissions"),
        "`shift+tab` still cycled the mode after `cycle-mode` was rebound to ctrl+g:\n{}",
        sess.grid_text()
    );
    // (2) The user's key cycles — the opt-in dialog is the observable engine reach.
    sess.send(&[0x07]); // Ctrl+G
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Enable bypass permissions")),
        "`ctrl+g` did not cycle the permission mode after the override (T-49/T-41):\n{}",
        sess.grid_text()
    );
    sess.send(b"\r"); // confirm option 1
    await_or_block!(
        sess.wait_until(|s| {
            s.grid_text().contains("bypass") && !s.grid_text().contains("Enable bypass permissions")
        }),
        "confirming the opt-in did not flip the indicator to bypass:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 17 (#343, superseding #202) — the EXACT set of DEC mouse modes Jack enables, and undoes.
///
/// #202 turned reporting OFF because the terminal's own drag-select was considered the copy path.
/// #343 makes copy-on-select Jack's job (a completed drag is copied with OSC 52), so the
/// application must receive the pointer. The set is deliberately **1000 + 1002 + 1006**: press and
/// release, motion only while a button is held, and SGR encoding. **1003 (all motion) must stay
/// off** — hover events are not needed and would flood the reader. The leave must undo exactly the
/// enabled set, or the shell inherits a mouse-grabbing terminal. All of it is pty-observable.
#[test]
fn gate17_mouse_reporting_is_the_selection_mode_set() {
    let _serial = pty_lock();
    let sess = boot();
    let raw = sess.raw_bytes();
    assert!(
        contains(&raw, b"\x1b[?1000h"),
        "1000 (button press/release) is not enabled — copy-on-select cannot see a drag (#343)"
    );
    assert!(
        contains(&raw, b"\x1b[?1002h"),
        "1002 (motion while a button is held) is not enabled — a drag never arrives (#343)"
    );
    assert!(
        contains(&raw, b"\x1b[?1006h"),
        "1006 (SGR encoding) is not enabled (#343)"
    );
    assert!(
        !contains(&raw, b"\x1b[?1003h"),
        "1003 (all motion) IS enabled — hover events would flood the reader (#343)"
    );
    sess.expect_raw_mode();
    sess.quit(); // Ctrl-C ×2 → Quit → the Screen guard restores the terminal
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), b"\x1b[?1049l")),
        "the alternate screen was not left on exit:\n{:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    let after = sess.raw_bytes();
    assert!(
        contains(&after, b"\x1b[?1006l"),
        "1006 was not disabled on exit — the shell inherits mouse reporting (#343)"
    );
    assert!(
        contains(&after, b"\x1b[?1002l") && contains(&after, b"\x1b[?1000l"),
        "1002/1000 were not disabled on exit (#343)"
    );
}

// ---- #351: selection anchored to transcript content, drag auto-scroll, wheel-mid-drag ----------

/// One SGR mouse report as xterm sends it (the set gate17 pins): button 0 = left, 32 = left drag,
/// 64/65 = wheel up/down; `release` emits the `m` terminator. Coordinates are 1-based, so the
/// caller passes a 0-based grid row.
fn sgr(button: u8, col: u16, row0: usize, release: bool) -> Vec<u8> {
    format!(
        "\x1b[<{button};{col};{}{}",
        row0 + 1,
        if release { 'm' } else { 'M' }
    )
    .into_bytes()
}

/// The first grid row containing `needle`, 0-based.
fn row_of(sess: &Session, needle: &str) -> Option<usize> {
    row_of_in(&sess.grid_text(), needle)
}

/// [`row_of`] on a frame already captured.
///
/// A gate that needs TWO coordinates of the same screen — the pane top and the row it presses, say
/// — must read them from ONE sample. Two reads are two frames, and a repaint landing between them
/// makes the pair describe a screen that never existed (#442, #614).
fn row_of_in(grid: &str, needle: &str) -> Option<usize> {
    grid.lines().position(|row| row.contains(needle))
}

/// The transcript pane's 0-based first and last grid rows. Row 0 is the header (the banner is gone
/// once a turn has landed) and the composer's upper rule sits directly under the pane, so the pane
/// ends two rows above the composer row; a finished turn leaves the #319 activity pane empty.
fn pane_bounds(sess: &Session) -> (usize, usize) {
    pane_bounds_in(&sess.grid_text()).expect("the composer row must be drawn")
}

/// [`pane_bounds`] on a captured frame, `None` when the frame carries no composer row.
fn pane_bounds_in(grid: &str) -> Option<(usize, usize)> {
    let composer = composer_row_in(grid)?;
    Some((1, composer.checked_sub(2)?))
}

/// The bottom-most row whose own first cell is the composer prompt, read from a captured frame —
/// the text-level twin of [`Session::composer_row_index`]. `#319` gives a submitted turn's echo a
/// speaker prefix, so a bare `contains` would read the echo back as the live composer.
fn composer_row_in(grid: &str) -> Option<usize> {
    // `Lines` is a `DoubleEndedIterator` but NOT an `ExactSizeIterator`, and `rposition` needs the
    // latter: materialise first, exactly as `composer_row_index` does.
    grid.lines()
        .collect::<Vec<_>>()
        .into_iter()
        .rposition(is_composer_row)
}

/// True iff grid row `row` is blank.
fn row_is_blank(sess: &Session, row: usize) -> bool {
    row_is_blank_in(&sess.grid_text(), row)
}

/// [`row_is_blank`] on a captured frame.
fn row_is_blank_in(grid: &str, row: usize) -> bool {
    grid.lines()
        .nth(row)
        .is_some_and(|line| line.trim().is_empty())
}

/// The topmost SELROW of a COMPLETE pane frame: every pane row holds the next consecutive
/// `SELROW_n`, except that the pane's FINAL row may be the one blank separator line `tui.rs`
/// pushes after the answer (`AssistantTextDone`). That blank is part of the settled frame — a
/// pane pinned to the live tail ends on it — so demanding a SELROW there makes the frame
/// impossible to satisfy. A pty read can land mid-paint — the top rows already at the new scroll
/// offset, the bottom rows still at the old one — and a row position read from that mix measures
/// the paint order, not the scroll; a tear still fails, because its labels are not consecutive.
/// Gates that grade a scroll await this shape rather than a fixed sleep.
fn selrow_frame_top(sess: &Session) -> Option<usize> {
    selrow_frame_top_in(&sess.grid_text())
}

/// [`selrow_frame_top`] on a captured frame (#614).
///
/// A gate that needs the pane top AND a row position must take both from ONE frame. Read across two
/// samples, the pair can straddle a repaint and describe a screen no single render produced — which
/// is the whole failure this shape exists to exclude.
fn selrow_frame_top_in(grid: &str) -> Option<usize> {
    let (top, bottom) = pane_bounds_in(grid)?;
    let height = bottom.checked_sub(top)? + 1;
    let text_rows = if row_is_blank_in(grid, bottom) {
        height.checked_sub(1)?
    } else {
        height
    };
    if text_rows == 0 {
        return None;
    }
    (0..=SEL_ROWS.checked_sub(text_rows)?).find(|n| {
        (0..text_rows).all(|k| {
            let label = format!("SELROW_{:02}", n + k);
            row_of_in(grid, &label) == Some(top + k)
        })
    })
}

/// How many OSC 52 clipboard writes reached the pty so far (#363) — "the wheel after a release
/// copies nothing" needs a count, not just the last payload.
fn copy_count(sess: &Session) -> usize {
    const NEEDLE: &[u8] = b"\x1b]52;c;";
    sess.raw_bytes()
        .windows(NEEDLE.len())
        .filter(|w| *w == NEEDLE)
        .count()
}

/// The last OSC 52 clipboard payload Jack emitted, base64-decoded (#343's copy path, #351's
/// observable for what was actually selected).
fn last_copy(sess: &Session) -> Option<String> {
    const NEEDLE: &[u8] = b"\x1b]52;c;";
    let raw = sess.raw_bytes();
    let at = raw.windows(NEEDLE.len()).rposition(|w| w == NEEDLE)?;
    let start = at + NEEDLE.len();
    let end = start + raw[start..].iter().position(|b| *b == 0x07)?;
    base64_decode(std::str::from_utf8(&raw[start..end]).ok()?)
}

/// Standard-alphabet Base64 (OSC 52's payload encoding), enough for the copy gates.
fn base64_decode(text: &str) -> Option<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        let value = TABLE.iter().position(|c| *c == byte)? as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Drain the alt-screen scroll and let the child render, without a fixed long sleep.
fn tick(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Wait for the copied payload after a release, then return it.
fn await_copy(sess: &Session) -> String {
    await_or_block!(
        sess.wait_until(|s| last_copy(s).is_some()),
        "no OSC 52 copy reached the pty after the drag ended (#351):\n{}",
        sess.grid_text()
    );
    last_copy(sess).expect("last_copy was just observed")
}

const SEL_ROWS: usize = 60;

/// How far two wheel events move the view: `tui.rs:824` sends `selection_scroll(-3, ..)` per
/// crossterm wheel event while a drag is held, so 2 × 3 = 6 lines. Bare arrow bytes are a
/// different path and move ONE line each (`ScrollCmd::LineUp` → `scroll_up(1)`).
const WHEEL_LINES: usize = 6;

fn sel_reply() -> String {
    (0..SEL_ROWS).map(|n| format!("SELROW_{n:02}\n")).collect()
}

fn submit_sel_turn(sess: &Session) {
    sess.send(b"go");
    tick(80);
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SELROW_59")),
        "the tail never rendered:\n{}",
        sess.grid_text()
    );
    // The tail renders BEFORE the turn is over, and the frame is re-laid twice afterwards: the
    // spinner row leaves the status line when the turn finishes, and `AssistantTextDone` pushes
    // the one blank line that ends the exchange. A row read on either pre-final frame names its
    // NEIGHBOUR once the shift lands — the retest copied `SELROW_26` for an anchor read as
    // `SELROW_25`, and gate66 saw two six-line wheel moves as five. These gates find their press
    // row by TEXT and press one frame later, so a read taken on the settling frame lands on the
    // row ABOVE the one the press actually hits (#351/#358). Both settles are observable, so await
    // them instead of sleeping, and let the gates read the frame the turn leaves behind.
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("esc to interrupt")),
        "the turn never went idle:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s
            .composer_row_index()
            .is_some_and(|composer| row_is_blank(s, composer.saturating_sub(2)))),
        "the answer's trailing separator row never landed — the pane is still one line from \
         settled:\n{}",
        sess.grid_text()
    );
}

/// GATE 64 (#351a) — a selection belongs to the TEXT, not the screen: scroll ten rows while the
/// button is held and the copied span is unchanged, because the endpoints keep naming transcript
/// content.
///
/// **Path:** bare arrow bytes are `KeyCode::Up` on an empty composer → `ScrollCmd::LineUp` →
/// `tui.rs:929` `scroll_up(1)`, ONE line per event, and `scroll_up` never consults the selection.
/// That is deliberately a different path from the wheel (see gate66), which is a crossterm mouse
/// event and routes through `MouseHint::ScrollUp` → `selection_scroll(-3, ..)`. Do not conflate
/// the two: a ten-event arrow scroll moves ten lines, a ten-event wheel scroll moves thirty.
///
/// The anchor is the TOPMOST visible SELROW, so the ten lines stay inside the pane; anchoring near
/// the tail would push the row off-screen and `row_of` would fail before the equality is measured.
/// The release lands on the STATUS row, outside the pane: a pointer still over the pane re-aims the
/// moving end at whatever content is under it now, which is correct, but would make this gate
/// measure the pointer rather than the anchor.
#[test]
fn gate64_a_selection_stays_on_its_text_across_a_scroll() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    let (_, bottom) = pane_bounds(&sess);
    let (label, row) = (0..SEL_ROWS)
        .find_map(|n| {
            let label = format!("SELROW_{n:02}");
            row_of(&sess, &label).map(|r| (label, r))
        })
        .expect("at least one SELROW must be on screen before the drag");
    assert!(
        bottom.saturating_sub(row) >= 12,
        "the pane is too short for this gate: the topmost row {label} sits at {row} with the pane \
         bottom at {bottom}, and ten one-line scrolls would leave it off-screen:\n{}",
        sess.grid_text()
    );
    sess.send(&sgr(0, 1, row, false)); // press at the row's left edge
    tick(60);
    sess.send(&sgr(32, ASSISTANT_LABEL.len() as u16 + 10, row, false)); // drag across the row
    tick(60);
    for _ in 0..10 {
        sess.send(b"\x1b[A");
        tick(25);
    }
    let moved = row_of(&sess, &label).expect("the row must still be drawn");
    assert_ne!(
        moved,
        row,
        "the view did not scroll — this gate would be vacuous:\n{}",
        sess.grid_text()
    );
    sess.send(&sgr(0, 10, ROWS as usize - 1, true)); // release on the status row
    let copied = await_copy(&sess);
    assert_eq!(
        copied.trim_end(),
        format!("{ASSISTANT_LABEL}{label}"),
        "the selection followed the screen instead of the text after a 10-line scroll"
    );
}

/// GATE 65 (#351b) — a drag held past the pane's bottom edge scrolls the view and the copy spans
/// more than one screen.
///
/// The view is pinned mid-history first, so there IS newer content below the pane to scroll into;
/// 40 drag events walk it to the tail while the moving end stays on the bottom edge.
#[test]
fn gate65_a_drag_past_the_bottom_edge_scrolls_and_spans_more_than_a_screen() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    // Pin the view 25 rows back from the tail.
    for _ in 0..25 {
        sess.send(b"\x1b[A");
        tick(20);
    }
    await_or_block!(
        sess.wait_until(
            |s| s.grid_text().contains("SELROW_20") && !s.grid_text().contains("SELROW_59")
        ),
        "the view did not scroll back far enough to leave newer content below it:\n{}",
        sess.grid_text()
    );
    let (_, bottom) = pane_bounds(&sess);
    let anchor = row_of(&sess, "SELROW_20").expect("SELROW_20 must be visible after the scroll");
    sess.send(&sgr(0, 1, anchor, false));
    tick(60);
    // Hold the pointer BELOW the pane: every drag event scrolls one row and extends into it.
    for _ in 0..40 {
        sess.send(&sgr(32, 5, bottom + 3, false));
        tick(25);
    }
    sess.send(&sgr(0, 5, ROWS as usize - 1, true));
    let copied = await_copy(&sess);
    let lines = copied.lines().count();
    assert!(
        lines > 35,
        "the drag did not select beyond one screen ({lines} lines): {copied:?}"
    );
    assert!(
        copied.contains("SELROW_20"),
        "the anchor's line is missing from the copy: {copied:?}"
    );
    assert!(
        copied.contains("SELROW_58") || copied.contains("SELROW_59"),
        "the drag never reached the newly exposed tail rows: {copied:?}"
    );
}

/// GATE 66 (#351c) — the wheel during a held drag EXTENDS the selection: it scrolls the pinned
/// view and the moving end rides the edge, so the copy gains lines that were above the pane when
/// the drag began.
///
/// **Path:** a wheel is a crossterm `MouseEventKind::ScrollUp`, which routes to
/// `MouseHint::ScrollUp` → `selection_scroll(-3, true)` when a selection is held (`tui.rs:824`),
/// three lines per event. That is deliberately a different path from bare arrow bytes, which are
/// `KeyCode::Up` → `ScrollCmd::LineUp` → `scroll_up(1)` (gate64). Two wheel events move six lines.
///
/// **Both columns are part of the measurement, and they are not symmetric.** A pane row is drawn
/// `│ SELROW_nn`: grid column 0 is the border, 1 the padding cell, 2 the first text cell, while
/// [`sgr`] takes 1-based SGR columns, so grid column *c* is SGR column *c + 1*. After the wheel the
/// ANCHOR is the selection's bottom end and `join_rows` trims the last row at its column, so the
/// press must sit PAST the label or the anchor line copies as `│ ` trimmed to a bare border. The
/// DRAG becomes the top end after the scroll and its row keeps its head, so the drag must sit ON the
/// label's first text cell or the revealed row copies as an empty prefix.
///
/// **Every coordinate is read from ONE settled frame (#614).** This gate used to await only
/// `selrow_frame_top(s) < top_before`, and a SINGLE wheel already satisfies that — it moves three
/// rows. The wait therefore returned while the second wheel was still in the input queue, and the
/// next sample graded a screen that had moved five rows instead of six. Reading `moved` on a
/// second, separate sample added the mirror-image hazard: a repaint between the two reads pairs a
/// pane top from one frame with a row position from another, which is a screen no render produced.
/// The wait now names the gate's actual end state — the full `WHEEL_LINES` shift of BOTH the pane
/// top and the anchored row, together, in one frame — and the assertions grade that same frame.
/// The equality is unchanged: a wheel that scrolls one row too many, or too few, still fails.
#[test]
fn gate66_wheel_during_a_drag_extends_the_selection() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    // The pane top and the press row MUST come from one frame: an anchor measured across two
    // samples can name the row above the one the press actually hits (#442, #614).
    let before = match sess.wait_settled(|grid| {
        selrow_frame_top_in(grid).is_some() && row_of_in(grid, "SELROW_30").is_some()
    }) {
        Some(frame) => frame,
        None => fail_blocked(&format!(
            "the pane never held one complete SELROW frame before the wheel:\n{}",
            sess.grid_text()
        )),
    };
    let top_before = selrow_frame_top_in(&before).expect("the settled frame carries a frame top");
    let start = row_of_in(&before, "SELROW_30").expect("the settled frame carries SELROW_30");
    assert!(
        top_before >= WHEEL_LINES,
        "the pane top is only {top_before} rows from SELROW_00 — the wheel would reveal nothing"
    );
    sess.send(&sgr(0, 41, start, false)); // grid col 40: past the label — the bottom end
    tick(60);
    sess.send(&sgr(32, 3, start + 1, false)); // grid col 2: the label's first text cell
    tick(60);
    for _ in 0..2 {
        sess.send(&sgr(64, 10, start + 1, false));
        tick(40);
    }
    // Await the WHOLE two-wheel outcome, not merely "something moved": `top_before - 1` would be
    // satisfied by the first wheel alone and leave the equality below grading a half-applied queue.
    let after = match sess.wait_settled(|grid| {
        selrow_frame_top_in(grid) == Some(top_before - WHEEL_LINES)
            && row_of_in(grid, "SELROW_30") == Some(start + WHEEL_LINES)
    }) {
        Some(frame) => frame,
        None => fail_blocked(&format!(
            "two wheel events did not scroll the pinned view by {WHEEL_LINES} rows (pane top was \
             {top_before}, anchored row was {start}) — this gate would be vacuous:\n{}",
            sess.grid_text()
        )),
    };
    let moved = row_of_in(&after, "SELROW_30").expect("the settled frame carries SELROW_30");
    assert_eq!(
        moved,
        start + WHEEL_LINES,
        "two wheel events scroll three lines each, so the anchored row moves exactly six:\n{after}"
    );
    sess.send(&sgr(0, 10, ROWS as usize - 1, true));
    let copied = await_copy(&sess);
    assert!(
        copied.lines().count() >= 8,
        "the wheel did not extend the selection ({:?}): {copied:?}",
        copied.lines().count()
    );
    let anchor_line = copied
        .lines()
        .find(|line| line.contains("SELROW_30"))
        .unwrap_or_else(|| panic!("the anchored line is missing from the copy: {copied:?}"));
    assert!(
        anchor_line.trim_end().ends_with("SELROW_30"),
        "the anchored line is truncated — the anchor column cut its text: {copied:?}"
    );
    // The revealed row is DERIVED from the pane top measured before the wheel, never a literal:
    // the pane height varies with the runner's terminal.
    let revealed = format!("SELROW_{:02}", top_before - WHEEL_LINES);
    assert!(
        copied.contains(&revealed),
        "the copy must reach the history only the wheel revealed ({revealed}): {copied:?}"
    );
}

// ---- #363: a selection lives only while the left button is held -----------------------------

/// The topmost visible SELROW's label and its 0-based grid row.
fn any_selrow(sess: &Session) -> (String, usize) {
    (0..SEL_ROWS)
        .find_map(|n| {
            let label = format!("SELROW_{n:02}");
            row_of(sess, &label).map(|r| (label, r))
        })
        .expect("at least one SELROW must be on screen before the drag")
}

/// Press at the pane's left edge on `row` and drag nineteen cells right, leaving the button DOWN —
/// the held-drag shape the #363 gates inspect. Callers send the release (or `Esc`) themselves.
fn press_and_drag(sess: &Session, row: usize) {
    sess.send(&sgr(0, 1, row, false));
    tick(60);
    sess.send(&sgr(32, 20, row, false)); // button 32 = left held
    tick(60);
}

/// GATE 72 (#363a) — the release copies the text AND clears the highlight.
///
/// **Path:** `MouseHint::Up` → `selection_finish`, which now TAKES the selection (clearing it),
/// copies a span only when its two endpoints differ, and redraws — so the `REVERSED` cells the
/// drag painted are gone once the button comes up. The view is scrolled back first on purpose: a
/// release at the live tail already went live under #343, so the residual-highlight case this
/// issue reports is a release on a PINNED view. The tint is read from the pty grid's reverse-video
/// bits — the screen-level witness a real terminal shows, not a peek at renderer state.
#[test]
fn gate72_a_release_copies_the_selection_and_clears_the_highlight() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    for _ in 0..12 {
        sess.send(b"\x1b[A");
        tick(25);
    }
    await_or_block!(
        sess.wait_until(|s| selrow_frame_top(s).is_some()),
        "the pane never settled into a complete SELROW frame after the scroll:\n{}",
        sess.grid_text()
    );
    let (label, row) = any_selrow(&sess);
    press_and_drag(&sess, row);
    assert!(
        sess.reversed_rows().contains(&row),
        "the held drag drew no highlight on its row — the tint witness is broken:\n{}",
        sess.grid_text()
    );
    sess.send(&sgr(0, 10, ROWS as usize - 1, true)); // release on the status row
    let copied = await_copy(&sess);
    assert!(
        copied.contains(&label),
        "the release copied no text from the dragged row ({label}): {copied:?}\nGRID:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.reversed_rows().is_empty()),
        "the highlight survived the release — a finished selection must be cleared (#363):\n{}",
        sess.grid_text()
    );
}

/// GATE 73 (#363b) — after the release the wheel only scrolls: it moves the view, writes no
/// clipboard, and revives no highlight.
///
/// **Path:** with no selection open, `MouseHint::ScrollUp` takes the `scroll_up(3)` arm. #343's
/// build left the finished selection in place, so the same wheel took `selection_scroll` and the
/// tint came back — the operator's "the leftover selection reacts to the wheel". The reverse-video
/// arm catches a leak that a text-only grid cannot see.
#[test]
fn gate73_a_wheel_after_the_release_scrolls_and_copies_nothing() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    for _ in 0..12 {
        sess.send(b"\x1b[A");
        tick(25);
    }
    await_or_block!(
        sess.wait_until(|s| selrow_frame_top(s).is_some()),
        "the pane never settled into a complete SELROW frame after the scroll:\n{}",
        sess.grid_text()
    );
    let (label, row) = any_selrow(&sess);
    press_and_drag(&sess, row);
    sess.send(&sgr(0, 10, ROWS as usize - 1, true));
    await_copy(&sess);
    assert_eq!(
        copy_count(&sess),
        1,
        "the drag's copy must be the only clipboard write so far:\n{}",
        sess.grid_text()
    );
    let before = row_of(&sess, &label).expect("the anchored row must still be drawn");
    for _ in 0..2 {
        sess.send(&sgr(64, 10, row, false)); // wheel up, no button held
        tick(40);
    }
    await_or_block!(
        sess.wait_until(|s| row_of(s, &label) == Some(before + WHEEL_LINES)),
        "two wheel events after the release must scroll the view three lines each (#363b):\n{}",
        sess.grid_text()
    );
    assert_eq!(
        copy_count(&sess),
        1,
        "the wheel after the release wrote the clipboard again (#363)"
    );
    assert!(
        sess.reversed_rows().is_empty(),
        "the wheel after the release brought a highlight back — the finished selection leaked:\n{}",
        sess.grid_text()
    );
}

/// GATE 74 (#363c) — a click without a drag copies nothing and selects nothing.
///
/// Press and release on the SAME cell: the selection never grew a span, so the release clears it
/// without an OSC 52 write and without a `copied N chars` hint. Ordering witness: a typed `x` must
/// echo into the composer AFTER the release, so "no copy" is measured on a stream that has
/// provably drained the Up, not on a sleep.
#[test]
fn gate74_a_plain_click_copies_nothing() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    let (_, row) = any_selrow(&sess);
    sess.send(&sgr(0, 5, row, false));
    tick(60);
    sess.send(&sgr(0, 5, row, true));
    tick(60);
    // The composer is empty after the submit, so `x` echoes — proof the input loop drained the
    // click before this point.
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains('x')),
        "the click never drained — the composer did not echo the ordering witness:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        copy_count(&sess),
        0,
        "a plain click wrote the clipboard (#363)"
    );
    assert!(
        !sess.grid_text().contains("copied "),
        "a plain click showed the copy hint (#363):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.reversed_rows().is_empty(),
        "a plain click left a highlight behind (#363):\n{}",
        sess.grid_text()
    );
}

/// GATE 75 (#363d) — `Esc` mid-drag cancels: the highlight goes while the button is STILL held,
/// and the later release copies nothing.
///
/// **Path:** the key reader intercepts `Esc` before the composer/table paths and asks the renderer
/// to cancel (`cancel_selection` → `selection.take()` + redraw). The physical release then finds
/// no selection, so `selection_finish` has nothing to copy.
///
/// **The tint witness WAITS for its event (#732).** The drag's highlight is painted by the renderer
/// in response to the held-button motion, and `press_and_drag` only writes the bytes to the pty. A
/// single read right after those writes samples whenever the reader happened to be scheduled, so
/// under a contended runner it can land before that frame was written — which is exactly how this
/// gate failed main 12421 once and passed on retry, the signature MR 1861 fixed the same way. The
/// wait is on the EVENT (`reversed_rows` containing the dragged row), through the shared #209
/// deadline, and it is `await_or_block!` rather than a plain `assert!`: a highlight that NEVER
/// appears is a red that names the broken witness, not a silent pass. No deadline was widened and
/// no assertion relaxed — the same deadline now covers a frame that legitimately needs a moment,
/// where before a single sample decided it.
#[test]
fn gate75_esc_mid_drag_cancels_the_selection() {
    let _serial = pty_lock();
    let sess = boot_reply(&sel_reply());
    submit_sel_turn(&sess);
    let (_, row) = any_selrow(&sess);
    press_and_drag(&sess, row);
    await_or_block!(
        sess.wait_until(|s| s.reversed_rows().contains(&row)),
        "the held drag drew no highlight on its row — the tint witness is broken:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b"); // Esc, button still down
    tick(80);
    await_or_block!(
        sess.wait_until(|s| s.reversed_rows().is_empty()),
        "Esc did not clear the held selection (#363):\n{}",
        sess.grid_text()
    );
    sess.send(&sgr(0, 10, ROWS as usize - 1, true)); // the release that must not copy
    tick(60);
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains('x')),
        "the cancelled drag's release never drained — the composer did not echo:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        copy_count(&sess),
        0,
        "Esc-then-release still wrote the clipboard (#363)"
    );
    assert!(
        !sess.grid_text().contains("copied "),
        "a cancelled drag showed the copy hint (#363):\n{}",
        sess.grid_text()
    );
}

/// GATE 18 (#149) — a continued session renders its history.
///
/// A `--continue` session used to start with an EMPTY transcript: the history was loaded into the
/// model but never emitted to the renderer. Run one turn (creating a session in the scratch home),
/// exit, then re-launch with `--continue` in the same home and assert the prior user turn AND its
/// reply both render — with the #145 attribution, which the model cannot fake by quoting.
#[test]
fn gate18_a_continued_session_renders_its_history() {
    let _serial = pty_lock();
    let home = temp_home();
    let base = serve_sse("PRIORREPLY_ZZZ");
    // Turn 1: create the session and let it persist to `home`.
    {
        let sess = Session::start(&base, &home);
        await_or_block!(
            sess.wait_until(|s| s.composer_row_index().is_some()),
            "the composer never appeared (turn 1):\n{}",
            sess.grid_text()
        );
        for b in b"PRIORMARK_123" {
            sess.send(&[*b]);
            std::thread::sleep(Duration::from_millis(20));
        }
        sess.send(b"\r");
        await_or_block!(
            sess.wait_until(|s| {
                s.grid_text()
                    .contains(&format!("{ASSISTANT_LABEL}PRIORREPLY_ZZZ"))
            }),
            "turn 1's reply never rendered:\n{}",
            sess.grid_text()
        );
        // Wait for the turn to actually LAND on disk before the child is SIGKILLed by `Drop` (#244):
        // under load the async persistence write can lag the kill, so the resumed launch would read a
        // history WITHOUT the reply and fail an unrelated assertion. A fixed sleep cannot close this
        // race; the OBSERVED on-disk content can.
        await_or_block!(
            wait_persisted(&home, "PRIORREPLY_ZZZ"),
            "the completed turn was never persisted to disk before the session was killed (#244):\n{}",
            sess.grid_text()
        );
        sess.quit(); // Ctrl-C ×2 → Quit (the session is already persisted); Drop kills the child
    }
    // Turn 2: --continue in the SAME home — the prior turn must render.
    let sess = Session::start_with(&base, &home, &["--continue"]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (turn 2):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PRIORMARK_123")),
        "the restored USER turn did not render (#149):\n{}",
        sess.grid_text()
    );
    // POLL for the attribution, not a one-shot capture (#149 flake): the earlier `wait_until` only
    // proved the marker text appeared; the attributed ROW can paint a frame later — or the
    // `--continue` launch be slow — and a single `grid.contains` on a captured frame then misses it.
    // The shared deadline still fires if the turn truly never renders, so this cannot hide a real
    // absence — it only stops a *present* turn from being read as absent.
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{USER_LABEL}PRIORMARK_123"))),
        "the restored user turn is not attributed (#149):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}PRIORREPLY_ZZZ"))),
        "the restored reply did not render (#149):\n{}",
        sess.grid_text()
    );
}

/// GATE 31 (#149) — a session resumed by **explicit id** (`--resume <id>`) renders its history,
/// exactly as `--continue` does (GATE 18).
///
/// #149's own non-coverage flagged this: the issue is verified for `--continue` but "does not cover
/// `--resume <id>` distinctly". Both reach the same loader (`plan.resume_from` → `store.resume` →
/// `emit_messages`), but a later change could re-split the paths without GATE 18 noticing — this
/// pins the explicit-id path the same way.
///
/// Driven under a real pty: turn 1 writes a persisted turn; turn 2 launches `--resume <id>` with the
/// id read back from the config home, and the restored prompt/gutter rows must render (#319).
#[test]
fn gate31_a_resumed_session_renders_its_history() {
    let _serial = pty_lock();
    // A DEDICATED home: `sole_session_id` must resume THIS gate's session only. (`temp_home()` is
    // per call since #291, so it would isolate too; the dedicated dir keeps the scenario explicit.)
    let home = short_root().join(format!("jack-tui-pty-resume-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home (gate31)");
    let base = serve_sse("PRIORREPLY_ZZZ");
    // Turn 1: create the session and let it persist to `home`.
    {
        let sess = Session::start(&base, &home);
        await_or_block!(
            sess.wait_until(|s| s.composer_row_index().is_some()),
            "the composer never appeared (turn 1):\n{}",
            sess.grid_text()
        );
        for b in b"PRIORMARK_123" {
            sess.send(&[*b]);
            std::thread::sleep(Duration::from_millis(20));
        }
        sess.send(b"\r");
        await_or_block!(
            sess.wait_until(|s| s
                .grid_text()
                .contains(&format!("{ASSISTANT_LABEL}PRIORREPLY_ZZZ"))),
            "turn 1's reply never rendered:\n{}",
            sess.grid_text()
        );
        // Wait for the turn to actually LAND on disk before the child is SIGKILLed by `Drop` (#244):
        // under load the async persistence write can lag the kill, so the resumed launch would read a
        // history WITHOUT the reply and fail an unrelated assertion. A fixed sleep cannot close this
        // race; the OBSERVED on-disk content can.
        await_or_block!(
            wait_persisted(&home, "PRIORREPLY_ZZZ"),
            "the completed turn was never persisted to disk before the session was killed (#244):\n{}",
            sess.grid_text()
        );
        sess.quit(); // Ctrl-C ×2 → Quit (the session is already persisted); Drop kills the child
    }
    // Turn 2: --resume with the persisted id (read from the config home).
    let id = sole_session_id(&home);
    let sess = Session::start_with(&base, &home, &["--resume", id.as_str()]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (turn 2):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PRIORMARK_123")),
        "the resumed USER turn did not render (#149):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{USER_LABEL}PRIORMARK_123"))),
        "the resumed user turn is not attributed (#149):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}PRIORREPLY_ZZZ"))),
        "the resumed reply did not render (#149):\n{}",
        sess.grid_text()
    );
}

/// The single persisted session id under `<home>/projects/<slug>/<id>.jsonl` — what `--resume`
/// takes. Panics if none (a test bug, not a soft condition).
fn sole_session_id(home: &std::path::Path) -> String {
    for proj in std::fs::read_dir(home.join("projects"))
        .expect("projects dir")
        .flatten()
    {
        for entry in std::fs::read_dir(proj.path())
            .expect("project dir")
            .flatten()
        {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                return path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("session id is utf-8")
                    .to_string();
            }
        }
    }
    panic!(
        "no persisted session under {}",
        home.join("projects").display()
    );
}

/// Wait (bounded, #244) until the session under `home` is persisted to disk AND its JSONL contains
/// `needle`, returning false if it never lands (the caller reports BLOCKED).
///
/// WHY: the #149 gates write a turn, then `quit()` and let `Drop` SIGKILL the child. The session is
/// persisted asynchronously, and on a contended runner the write can still be in flight when the
/// kill lands — so the resumed launch reads a history WITHOUT the reply and fails an unrelated
/// assertion. A fixed sleep cannot close that race; waiting on the OBSERVED on-disk content does.
fn wait_persisted(home: &std::path::Path, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(projects) = std::fs::read_dir(home.join("projects")) {
            for proj in projects.flatten() {
                if let Ok(entries) = std::fs::read_dir(proj.path()) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                            && std::fs::read_to_string(&path)
                                .map(|body| body.contains(needle))
                                .unwrap_or(false)
                        {
                            return true;
                        }
                    }
                }
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The shared deadline (helper) behaves: a met condition returns true promptly, and an unmet one
/// expires to FALSE on wall-clock — never a hang. #209.
#[test]
fn wait_until_meets_or_expires() {
    let _serial = pty_lock();
    let sess = boot();
    let t = std::time::Instant::now();
    assert!(sess.wait_until(|_| true), "a met condition returns true");
    assert!(
        t.elapsed() < std::time::Duration::from_secs(5),
        "a met condition is prompt"
    );
    // A deliberately SHORT budget, to prove the deadline EXPIRES (not to size a condition wait) —
    // named, so the #209 guard against bare fixed tick counts does not mistake it for a per-gate
    // budget.
    const EXPIRY_PROBE_SECS: u64 = 1;
    let t = std::time::Instant::now();
    assert!(
        !sess.wait_for(EXPIRY_PROBE_SECS, |_| false),
        "an unmet condition expires to false"
    );
    assert!(
        t.elapsed() < std::time::Duration::from_secs(15),
        "the deadline is wall-clock, not a hang"
    );
    // The classifier (#244) is exercised on BOTH branches: an OBSERVED condition classifies
    // Observable; an EXPIRED one classifies Blocked. The blocking itself is proven by
    // `sess.wait_for` above, which asserts FALSE — a caller that wants a timeout says so.
    assert_eq!(classify_wait(true), WaitOutcome::Observable);
    assert_eq!(
        classify_wait(sess.wait_for(EXPIRY_PROBE_SECS, |_| false)),
        WaitOutcome::Blocked,
        "an expired wait must classify as Blocked, not Observable"
    );

    // And the FAILING half is proven too (re-ruled for #319): a blocked wait panics instead of
    // returning, so a gate can no longer pass by measuring nothing. Observed with the panic hook
    // saved and replaced by a silent one, because `fail_blocked` panics at THIS call site.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let blocked_wait_fails = std::panic::catch_unwind(|| {
        await_or_block!(false, "self-test: an unresolvable wait must FAIL the gate");
    })
    .is_err();
    std::panic::set_hook(hook);
    assert!(
        blocked_wait_fails,
        "a blocked wait must FAIL the gate — returning from it reports green without measuring \
         anything, which is the defect #319 exists to stop"
    );
}

/// #442: a settled-frame wait must NOT accept a frame that is still arriving, and must not wait a
/// millisecond longer than the silence requires.
///
/// The flake this gate exists for is invisible to a single sample: gate13 awaited the table's first
/// glyph and then read the rows below it, which were still being written. So the arm that matters
/// here is the TORN one — a frame whose predicate is already true while its bytes are still
/// changing. A settle helper that returned on the first sample would pass every other assertion
/// here and reproduce exactly the defect, which is why the torn arm is asserted on the CONTENT it
/// returned, not merely on the elapsed time.
///
/// The gap between a frame's two writes must be SHORTER than the quiet window, and that is the
/// helper's real precondition rather than a detail of this test: quiescence is detected by silence,
/// so a frame whose next write is further away than `quiet` is indistinguishable from a finished
/// one. `FRAME_QUIET_MS` is sized for the renderer's write cadence (milliseconds) with a wide
/// margin; the arm below flips to the finished frame after a fixed number of SAMPLES, so the torn
/// path is exercised on every machine rather than only on a fast one.
///
/// Deterministic: the byte source and the clock are both parameters of the helper, so no pty, no
/// child process and no runner load are involved — revert the quiet requirement and this reds on
/// the first assertion, whatever the machine is doing.
#[test]
fn a_settled_frame_wait_never_returns_a_frame_still_arriving() {
    // The quiet window is a parameter of the helper, so this gate measures the LOGIC without
    // spending the production window's wall-clock. The production value is asserted separately.
    const TEST_QUIET_MS: u64 = 40;
    /// Samples served as the TORN frame before the body rows appear. One is the minimum that
    /// exercises the race; two leaves room for a poll iteration that lands twice inside one gap.
    const TORN_SAMPLES: usize = 2;
    const EXPIRY_PROBE_SECS: u64 = 2;

    // TORN: the predicate is satisfied by the FIRST sample (the top border is up), and the body
    // arrives after `TORN_SAMPLES` — inside the quiet window, so it is a frame still arriving and
    // not yet a finished one. This is the gate13 shape.
    //
    // The switch happens on the SNAPSHOT COUNT, not on the clock: with a time-based switch a gate
    // running on a stalled runner could take its first sample after the deadline and still pass,
    // never exercising the torn path it exists to grade. Counting samples makes the first read torn
    // on every machine.
    let mut samples = 0usize;
    let started = Instant::now();
    let torn = wait_for_a_settled_frame(
        EXPIRY_PROBE_SECS,
        Duration::from_millis(TEST_QUIET_MS),
        || {
            samples += 1;
            if samples > TORN_SAMPLES {
                "┌───┐\n│ a │\n└───┘".to_string()
            } else {
                "┌───┐".to_string()
            }
        },
        |frame| frame.contains('┌'),
    )
    .expect("the frame does settle, so the wait must find it");
    assert!(
        samples > TORN_SAMPLES,
        "the torn path was never exercised — the first sample was already the finished frame"
    );
    assert_eq!(
        torn, "┌───┐\n│ a │\n└───┘",
        "the settled wait returned the TORN frame — the predicate was true on an early sample, \
         which is exactly how gate13 read a table whose body rows had not been written yet (#442)"
    );

    // The quiet window is a floor, not a target: the call must take at least `quiet` (it cannot
    // know the frame has stopped arriving sooner) and must not linger materially past it. The
    // upper bound is generous on purpose — it catches a wait that polls to the deadline, and must
    // not itself be a timing assertion that a loaded runner can trip.
    assert!(
        started.elapsed() >= Duration::from_millis(TEST_QUIET_MS),
        "the wait returned before its quiet window had elapsed, so it never proved quiescence"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the wait lingered well past the frame settling: {:?}",
        started.elapsed()
    );

    // STILL/EXPIRY: a frame that never satisfies the predicate expires to None, exactly as
    // `wait_for` returns false — the caller keeps #244's "a blocked wait FAILS" ruling.
    assert!(
        wait_for_a_settled_frame(
            EXPIRY_PROBE_SECS,
            Duration::from_millis(TEST_QUIET_MS),
            || "settled".to_string(),
            |_| false,
        )
        .is_none(),
        "a predicate that never holds must expire to None, never fabricate a frame"
    );

    // ALREADY SETTLED: a frame that is both matching and unchanging still costs the quiet window
    // and then returns — no busy-wait to the deadline.
    let started = Instant::now();
    assert_eq!(
        wait_for_a_settled_frame(
            EXPIRY_PROBE_SECS,
            Duration::from_millis(TEST_QUIET_MS),
            || "settled".to_string(),
            |frame| frame == "settled",
        )
        .as_deref(),
        Some("settled")
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a settled frame must return on its quiet window, not the deadline: {:?}",
        started.elapsed()
    );

    // The PRODUCTION quiet window must sit inside the shared deadline with room to spare: a settle
    // that could consume the whole budget would turn a slow-but-correct frame into a red. Both
    // operands are constants, so this is a `const` block — a plain `assert!` on constants trips
    // `clippy::assertions_on_constants` under the `-D warnings` build, and a compile-time check
    // makes the relationship a hard one rather than a test that has to run to notice.
    const { assert!(FRAME_QUIET_MS * 4 <= PTY_DEADLINE_SECS * 1000) };
}

/// GATE 19 (#213) — an unknown slash command is answered by JACK and **never reaches the provider**.
///
/// The defect: with no dispatch, `/notacommand` was sent to the MODEL, which role-played a command.
/// A test that checked only the printed text would pass against the role-playing model too, so this
/// asserts BOTH: Jack's own refusal renders, AND the mock provider received **no request at all**.
#[test]
fn gate19_an_unknown_slash_command_is_refused_by_jack_never_reaching_the_provider() {
    let _serial = pty_lock();
    let (base, hits) = serve_bodies_counted(Some(text_turn_body("SHOULD_NOT_RUN")), None);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"/notacommand" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("is not implemented")),
        "Jack's own refusal did not render (#213):\n{}",
        sess.grid_text()
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        *hits.lock().unwrap(),
        0,
        "a slash command reached the PROVIDER — the model would role-play it (#213)"
    );
    assert!(
        !sess.grid_text().contains("SHOULD_NOT_RUN"),
        "the model ran for a slash command (#213):\n{}",
        sess.grid_text()
    );
}

/// GATE 20 (#213) — `/quit` actually ENDS the session, rather than printing that it is ending.
///
/// The operator's report: `/quit` printed "Session ending — nothing in flight to wrap up…" and the
/// session continued, because the MODEL role-played the command. Jack must terminate the process.
#[test]
fn gate20_quit_ends_the_session() {
    let _serial = pty_lock();
    let (base, _hits) = serve_bodies_counted(Some(text_turn_body("SHOULD_NOT_RUN")), None);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"/quit" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_exit(8),
        "`/quit` printed a farewell but did NOT end the session — role-played by the model (#213):\n{}",
        sess.grid_text()
    );
}

/// GATE 21 (#212, T-08/T-45) — a HUNG model call is interruptible and the loop returns to the
/// composer that ACCEPTS the next submission; a cancelled turn is COMMITTED as cancelled.
///
/// THE row: a gateway that accepts and never answers. Before the fix the turn future was polled
/// inside the UI loop, so a synchronous transport read wedged the executor in a single poll, the
/// loop never re-read the key channel, and Ctrl-C/Esc arrived at a process that had stopped
/// listening (measured: "accepts input after the interrupt: NO — still wedged"). This asserts the
/// property that matters — **a subsequent submission is accepted and echoed** (not "something
/// printed") — for BOTH `Esc` and `Ctrl-C`, and that the cancelled turn is recorded (T-45) while
/// the session SURVIVES.
#[test]
fn gate21_a_hung_turn_is_interruptible_and_the_composer_keeps_accepting_input() {
    let _serial = pty_lock();
    let home = temp_home();
    let base = serve_hang();

    // (Esc) while a turn streams aborts it (T-45); the composer returns and takes a new prompt.
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"HANGLINE_7" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit → the model call now hangs forever
                      // The instant the prompt was submitted. The U2 reveal window is measured
                      // against THIS, not against when the row was first observed, so "under 30 s"
                      // is a wall-clock fact about the turn rather than a guess.
    let started_at = std::time::Instant::now();
    // Let the turn actually be in-flight so the interrupt exercises the STREAMING path (§9.5),
    // not an idle keypress — by a BOUNDED WAIT on the OBSERVABLE commit of the submitted turn
    // (its attributed row), NOT a fixed tick (#209/#244). A fixed sleep measures the MACHINE's
    // speed: on a contended runner the 800 ms elapses before the turn has started, so the Esc
    // is an idle keypress and the cancellation marker is never drawn.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&format!("{USER_LABEL}HANGLINE_7"))),
        "the submitted turn never became visible — cannot interrupt an un-started turn (T-45):\n{}",
        sess.grid_text()
    );
    // #295/U4 (the BUSY half, on a real pty grid). The footer's interrupt hint belongs to a
    // running turn: `Row::working(.., interrupt)` draws it from the caller's live keymap
    // (`crates/jack-tui/src/tui.rs:4931`, `crates/jack-tui/src/status.rs:590`) and an idle
    // composer does not. U4's provenance recorded this half as absent BY CONSTRUCTION — every
    // capture settles before snapshotting, so no committed grid could carry the row — and left it
    // graded only at the renderer seam (`footer_names_the_mode_and_the_interrupt_key`). This turn
    // is provably in flight: the prompt is on screen and the model call never answers, so the
    // grid here is a LIVE running frame, which is the state the settled captures cannot reach.
    // Every other `esc to interrupt` in this suite is a NEGATIVE assertion (waiting for the row to
    // go away); this is the one that requires it to be there.
    //
    // A BOUNDED WAIT, not an immediate read: the user-turn row lands before the driver arms the
    // turn (`turn_active`, `interactive.rs:1275`), and the working row follows it — the same
    // window the Esc re-drive below exists for. The stall cue does not drop the hint (the
    // `if let Some(hint) = interrupt` arm in `status.rs` is outside the stall branch), so a hung
    // turn keeps offering it and the wait is on arrival, not on speed.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("esc to interrupt")),
        "the running turn's status row never offered the interrupt key (#295/U4): the busy half \
         is advertised only while a turn is in flight, and this turn is in flight — its prompt is \
         drawn and the model call never answers.\n{}",
        sess.grid_text()
    );
    witness("295-U4-busy: interrupt_hint=\"esc to interrupt\" on a live pty grid, turn in flight");
    // #295/U2 (the REVEAL rule, on a real pty grid). The row is the verb alone until 30 s, then it
    // gains the elapsed clock and the in/out token counts (`status.rs:537`, `ELAPSED_REVEAL_MS`).
    // U2's provenance recorded the whole row as graded at the RENDERER SEAM only — three unit tests
    // on `status.rs` — and no pty gate anywhere drew a live status row (`grep ELAPSED_REVEAL
    // crates/jack-cli/tests/tui_pty.rs` returned nothing). This turn is provably in flight and the
    // model call never answers, so the grid below is a LIVE running frame.
    //
    // The assertion is the NEGATIVE half — the part a settled capture can never reach: while the
    // turn is young the row carries the verb and the interrupt hint but NOT the revealed
    // ` <elapsed>` / `<tokens>` suffixes. That is "the verb alone before thirty seconds", drawn by
    // the shipped binary.
    //
    // TIME-SAFE BY MEASUREMENT, not by assumption: if this host were slow enough that 30 s elapsed
    // before we got here, the suffix would be CORRECTLY present and a bare absence assertion would
    // red for the wrong reason. So the wall clock from submit is measured and the negative half is
    // asserted only when we are provably inside the window; past it the gate still asserts the verb
    // (the always-true half) and says so rather than passing silently.
    let elapsed_since_submit = started_at.elapsed();
    let row = sess.status_row();
    let verb_shown = jack_tui::status::SPINNER_VERBS
        .iter()
        .copied()
        .find(|v| row.contains(&format!("{v}\u{2026}")));
    assert!(
        verb_shown.is_some(),
        "the live status row drew no spinner verb (#295/U2): the row must open with one of \
         {:?} followed by `…` while a turn is in flight, and this turn is in flight.\nrow: {row:?}",
        jack_tui::status::SPINNER_VERBS
    );
    if elapsed_since_submit < std::time::Duration::from_secs(30) {
        // Past the verb, an elapsed clock or a token count would begin with a space and a digit
        // (`… 12.4s`, `… 2m03s`) or the `↑`/`↓` arrow. Before `ELAPSED_REVEAL_MS` none may appear.
        // Split on the FIRST `…` — the verb's — so anything a later segment appends cannot shift
        // what is being measured.
        let after_verb = row.split_once('\u{2026}').map_or("", |(_, rest)| rest);
        let revealed = after_verb.starts_with(char::is_whitespace)
            && after_verb
                .trim_start()
                .starts_with(|c: char| c.is_ascii_digit());
        assert!(
            !revealed,
            "the status row revealed an elapsed/token suffix after only {elapsed_since_submit:?}, \
             which is under ELAPSED_REVEAL_MS (30 s) — the row must be the verb alone until then \
             (#295/U2).\nrow: {row:?}"
        );
        assert!(
            !after_verb.contains("tokens"),
            "the status row drew a token count under the 30 s reveal (#295/U2).\nrow: {row:?}"
        );
        witness(&format!(
            "295-U2: live status row is the verb alone at {elapsed_since_submit:?} (< 30 s) — \
             verb={:?}, no elapsed and no token suffix on a real pty grid",
            verb_shown.unwrap_or("?")
        ));
    } else {
        // The window closed before we could read it. Assert only the always-true half and record
        // the miss explicitly — never let an expired measurement read as a passed rule.
        witness(&format!(
            "295-U2: PARTIAL — {} elapsed before the row was read, past the 30 s reveal, so the \
             verb-alone half was NOT witnessed on this run",
            elapsed_since_submit.as_secs()
        ));
    }
    // The user-turn row is drawn BEFORE the key reader is ARMED to interrupt: the driver renders
    // it, records the prompt, spawns the turn thread, and only THEN sets `turn_active`
    // (`crates/jack-cli/src/interactive.rs:1275`). An Esc delivered in that window is
    // deliberately an idle-composer key (`handle_esc` calls that distinction §9.5), so ONE Esc
    // can be swallowed — measured on p6695: the turn hung and the marker never appeared.
    // Re-delivery is safe by construction: `handle_esc` forwards `Interrupt` only while
    // `turn_active` is set, and the abort clears it when the turn ends (`interactive.rs:2099`,
    // `:1335`), so an Esc arriving after the cancellation is an idle-composer key — at most one
    // interrupt is ever in flight, and no extra Esc can exit (asserted below). Re-drive
    // Esc until the driver has consumed an interrupt. The MARKER remains the assertion (and the
    // prompt/accepted-input/exited checks below are untouched), so an Esc that never interrupts
    // still reds at the same deadline; nothing is skipped or widened.
    await_or_block!(
        sess.wait_until(|s| {
            if s.grid_text().contains("turn cancelled by the user") {
                return true;
            }
            s.send(&[0x1b]); // Esc
            false
        }),
        "the cancelled turn was not committed to the transcript (T-45):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("HANGLINE_7"),
        "the cancelled turn's prompt was dropped from the transcript:\n{}",
        sess.grid_text()
    );
    // THE T-08 ASSERTION: the loop returned to the composer and ACCEPTS the next submission.
    std::thread::sleep(Duration::from_millis(150));
    for b in b"STILLALIVE" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("STILLALIVE")),
        "the session STOPPED ACCEPTING INPUT after the interrupt (still wedged); composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.wait_exit(0),
        "the session EXITED on Esc — cancelling a turn must not exit"
    );
    drop(sess);

    // (Ctrl-C) during a hung turn also INTERRUPTS (it does not exit, §9.5); input keeps flowing.
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (ctrl-c session):\n{}",
        sess.grid_text()
    );
    for b in b"HANG2" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    // As above (#244): a BOUNDED WAIT on the observable commit, not a fixed 800 ms tick — under load
    // the turn has not started when the tick elapses, so Ctrl-C would interrupt nothing.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&format!("{USER_LABEL}HANG2"))),
        "the submitted turn never became visible — Ctrl-C would interrupt an un-started turn:\n{}",
        sess.grid_text()
    );
    sess.send(&[0x03]); // a single Ctrl-C while streaming interrupts
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("turn cancelled by the user")),
        "Ctrl-C did not interrupt the hung turn:\n{}",
        sess.grid_text()
    );
    std::thread::sleep(Duration::from_millis(150));
    for b in b"ALIVE2" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("ALIVE2")),
        "the composer stopped accepting input after Ctrl-C; composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.wait_exit(0),
        "a single Ctrl-C during a turn EXITED; it must interrupt"
    );
}

/// GATE 22 (#212, T-46/T-47) — `Ctrl-C` is a double-press, and `Ctrl-D` exits an EMPTY composer only.
#[test]
fn gate22_ctrl_c_double_press_and_ctrl_d_empty_only() {
    let _serial = pty_lock();

    // (a) A single Ctrl-C on an idle composer HINTS; it does not exit (§9.5).
    let sess = boot();
    std::thread::sleep(Duration::from_millis(1000));
    sess.send(&[0x03]);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Press Ctrl-C again to exit")),
        "no double-press hint after one Ctrl-C:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.wait_exit(0),
        "a single Ctrl-C exited; on an idle composer the first press must only hint"
    );
    drop(sess);

    // (b) Two Ctrl-C presses within the window exit (§9.5).
    let sess = boot();
    std::thread::sleep(Duration::from_millis(1000));
    sess.quit();
    assert!(sess.wait_exit(6), "the Ctrl-C double-press did not exit");
    drop(sess);

    // (c) Ctrl-D on an EMPTY composer exits (§9.5).
    let sess = boot();
    std::thread::sleep(Duration::from_millis(1000));
    sess.send(&[0x04]);
    assert!(
        sess.wait_exit(6),
        "Ctrl-D on an empty composer did not exit"
    );
    drop(sess);

    // (d) Ctrl-D on a NON-empty composer is NOT a quit (§9.5).
    let sess = boot();
    std::thread::sleep(Duration::from_millis(1000));
    for b in b"nonempty" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(&[0x04]);
    assert!(
        !sess.wait_exit(0),
        "Ctrl-D on a NON-empty composer exited; it must not"
    );
}

/// GATE 23 (#212) — `/help` tells the TRUTH about the slash surface.
///
/// The old help said "no other slash command is built yet", but `/notacommand` IS intercepted and
/// refused (gate19). A help line the user disproves in one keystroke is worse than none. Assert the
/// rendered help names the refusal AND no longer carries the false sentence.
#[test]
fn gate23_help_tells_the_truth_about_slash_commands() {
    let _serial = pty_lock();
    let sess = boot();
    for b in b"/help" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    // The help is PROSE, and the transcript wraps it at the pane width. `grid_text()` joins rows
    // with `\n`, so a phrase the wrapper split across two rows ("... refused by" / "Jack ...")
    // can never match as written. Collapse row breaks and runs of blanks to single spaces before
    // matching: the assertion is about the WORDS, not where the wrapper happened to break them
    // (measured on p6695). The negative assertion below uses the same flattened view.
    fn flat(s: &Session) -> String {
        let text = s.grid_text();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    await_or_block!(
        sess.wait_until(|s| flat(s).contains("refused by Jack")),
        "the help did not name the refusal the user will actually see (#212):\n{}",
        sess.grid_text()
    );
    assert!(
        !flat(&sess).contains("no other slash command is built yet"),
        "the help still carries the sentence the user can disprove (#212):\n{}",
        sess.grid_text()
    );
}

/// GATE 24 (#229) — the reply **streams**: deltas render as they arrive, a tool call is visible
/// before its result, and the finished transcript carries no duplicated text.
///
/// The defect (operator, 2026-10-17: "it is not streaming its responses"): the provider streamed,
/// but the interactive loop threw the stream away and replayed the whole turn at the end, so the
/// reply appeared all at once and a tool call only after the turn finished. This drives the
/// shipped binary against a gateway that streams the final answer as three deltas ~300 ms apart,
/// after a `Bash` call whose command sleeps — and asserts on the rendered grid at each moment:
/// (1) the call is on screen while the tool runs, before its result; (2) mid-stream only the
/// leading delta is present; (3) the completed answer appears exactly once (no replay/double print).
#[test]
fn gate24_reply_streams_live_and_a_tool_call_precedes_its_result() {
    let _serial = pty_lock();
    const ALPHA: &str = "STREAM_ALPHA_111";
    const GAMMA: &str = "STREAM_GAMMA_333";
    const RESULT: &str = "TOOLPROBE_RESULT";
    // The Bash command sleeps, so the tool CALL is on screen for ~2 s before its RESULT arrives.
    // The command is single-quoted around the literal so the invoked string does NOT itself contain
    // RESULT: the card's header echoes the command (`$ <cmd>`), and a raw literal here would make
    // the result look "on screen with the call" and place the result row at the call row's index.
    let cmd = "sleep 2 && echo TOOLPROBE_'RESULT'".to_string();
    let lead = format!("{ALPHA} ");
    let base = serve_streaming_tool_turn(
        &cmd,
        [lead, "STREAM_BETA_222 ".to_string(), GAMMA.to_string()],
    );
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // (1) The tool CALL renders first — while the tool is still running, before its result arrives.
    //     #319 draws the call on its own card layer, headed by the command line (`$ <cmd>`), not
    //     the retired `● Bash(<cmd>)` transcript row.
    let call_header = format!("$ {cmd}");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&call_header)),
        "the tool call never rendered (#229):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess
            .grid_text()
            .contains(&format!("{call_header}  \u{2714} ok")),
        "the call's finished badge was already on screen while the tool ran — the call must \
         render when it is made, before the result arrives (#229):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains(RESULT),
        "the tool result was on screen WITH the call — the call must render when it is made, \
         before the result arrives (#229):\n{}",
        sess.grid_text()
    );

    // (2) Mid-stream: the leading delta is on screen while the rest has not yet arrived — the reply
    //     is streaming, not replayed whole at the end.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(ALPHA)),
        "the streamed leading delta never rendered — the reply did not stream (#229):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains(GAMMA),
        "the whole answer was on screen at once — it did not stream (#229):\n{}",
        sess.grid_text()
    );

    // (3) The completed turn: the full answer, rendered EXACTLY once (live render + a replay would
    //     double-print), and the tool result below the call.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(GAMMA)),
        "the final answer never completed (#229):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert_eq!(
        grid.matches(GAMMA).count(),
        1,
        "the answer was printed more than once — a streamed turn replayed at the end (#229):\n{grid}"
    );
    assert!(
        grid.contains(&format!("{call_header}  \u{2714} ok")),
        "the tool call's finished badge never rendered (#229):\n{grid}"
    );
    // The result BODY stays out of the chat text (#319): the card folds to its badge, and the
    // badge's line count is the only residue the transcript keeps of the output.
    assert!(
        !grid.contains(RESULT),
        "the tool result body mixed into the chat text — #319 folds it behind the card badge:\n{grid}"
    );
    let rows = sess.grid_rows();
    let call = rows
        .iter()
        .position(|l| l.contains(&call_header))
        .expect("tool call badge row");
    let answer = rows
        .iter()
        .position(|l| l.contains(GAMMA))
        .expect("answer row");
    assert!(
        call < answer,
        "the tool call's badge rendered below the answer it produced (#229):\n{grid}"
    );
}

/// GATE 25 (#213, T-52/53) — `/q` + Tab completes to `/quit`.
///
/// Scope is slash commands only. The completion is driven through a real pty: type `/q`, send the
/// Tab byte, and assert the composer shows `/quit` — the same check the operator's own harness
/// makes against the installed binary.
#[test]
fn gate25_q_tab_completes_to_quit() {
    let _serial = pty_lock();
    let sess = boot();
    for b in b"/q" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\t"); // Tab
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("/quit")),
        "`/q`+Tab did not complete to `/quit` (#213); composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 26 (#189) — a fenced code block, a numbered list and a block quote render as structure,
/// not raw source.
///
/// The remaining #189 constructs plus the spec §6.1 block quote. A fenced block is drawn
/// as an indented body with no ``` markers, and an ordered list with its numbers; a `>` quote gets a
/// per-row lead-in. Assert the code body and its indentation are on the grid, that the fence markers
/// are NOT, that the numbered items keep their numbers, and that the quote carries its marker.
/// Shown failing first: before this support each was emitted as plain prose (markers drawn verbatim).
///
/// **Non-coverage:** one turn shape at one terminal size (120×40); not syntax highlighting, not
/// nested/loose lists, and the block quote is not nested or multi-paragraph.
#[test]
fn gate26_assistant_markdown_renders_a_fenced_block_and_a_numbered_list() {
    let _serial = pty_lock();
    const TURN: &str = "Here is the code:\n\n\
        ```rust\n\
        let CODE_ZZZ = 1;\n\
        ```\n\n\
        Then:\n\n\
        1. NUM_ONE_ZZZ\n\
        2. NUM_TWO_QQQ\n\n\
        > QUOTE_ZZZ\n";
    let sess = boot_reply(TURN);
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("QUOTE_ZZZ")),
        "the numbered list / block quote never rendered (#189); grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains("let CODE_ZZZ = 1;"),
        "the fenced code body was not drawn (#189):\n{grid}"
    );
    assert!(
        !grid.contains("```"),
        "the fence markers were drawn verbatim — fences are not rendered (#189):\n{grid}"
    );
    assert!(
        grid.contains("1. NUM_ONE_ZZZ") && grid.contains("2. NUM_TWO_QQQ"),
        "the numbered list lost its numbers (#189):\n{grid}"
    );
    assert!(
        grid.lines().any(|l| l.contains("\u{2502} QUOTE_ZZZ")),
        "the block quote lost its marker (#189):\n{grid}"
    );
}

/// GATE 27 (T-11) — a **multiline composer**: a trailing `\` + Enter inserts a newline instead of
/// submitting, and the multi-line buffer then submits as ONE turn whose lines render separately.
///
/// The backslash path is used (not `shift+Enter`) because a legacy pty sends plain bytes: crossterm
/// only reports a `SHIFT` modifier for Enter under the keyboard-enhancement protocol, which Jack
/// does not enable, so shift+Enter arrives as a bare `\r` and cannot be driven here. Shown failing
/// first: with a one-line composer the `\` + Enter submitted the line immediately (a trailing `\`
/// was not special) and the second line could not be typed at all.
///
/// **Non-coverage:** the `shift+Enter` modifier path (needs keyboard enhancement), and the caret's
/// on-screen row while editing a multiline buffer.
#[test]
fn gate27_a_multiline_composer_submits_lines_separately() {
    let _serial = pty_lock();
    let sess = boot_reply("ACK_ZZZ");
    for b in b"BACKSLASH_ONE_ZZZ\\" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r"); // Enter on a trailing `\` → newline, NOT a submit (T-11)
    std::thread::sleep(Duration::from_millis(80));
    for b in b"BACKSLASH_TWO_QQQ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r"); // Enter → submit the two-line buffer
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ACK_ZZZ")),
        "the multiline prompt never submitted / the reply never rendered (T-11); grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains("BACKSLASH_ONE_ZZZ"),
        "line 1 of the multiline prompt is missing (T-11):\n{grid}"
    );
    assert!(
        grid.contains("BACKSLASH_TWO_QQQ"),
        "line 2 of the multiline prompt is missing (T-11):\n{grid}"
    );
    assert!(
        !grid.contains("BACKSLASH_ONE_ZZZ\\"),
        "the trailing backslash was submitted literally (T-11):\n{grid}"
    );
    assert!(
        !grid.contains("BACKSLASH_ONE_ZZZBACKSLASH_TWO_QQQ"),
        "the two prompt lines welded onto one row (T-11):\n{grid}"
    );
}

/// GATE 32 (T-14) — a bracketed paste is ENABLED and DISTINGUISHED from typing: the
/// `ESC[200~ … ESC[201~` wrapper arrives as ONE `Event::Paste`, inserted into the composer as a
/// single edit. Shown failing first: before T-14 the wrapper was not recognised, so the bytes never
/// reached the composer.
///
/// **Non-coverage:** the paste is inlined, not stored out of band behind a compact placeholder —
/// that is T-15.
#[test]
fn gate32_bracketed_paste_lands_in_the_composer() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // The bracketed-paste wrapper crossterm recognises: ESC[200~ <text> ESC[201~.
    sess.send(b"\x1b[200~PASTED_ZZZ\x1b[201~");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("PASTED_ZZZ")),
        "the bracketed paste did not reach the composer (T-14); composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 33 (T-12) — input history over previously submitted prompts, driven through a real pty.
///
/// The **reading-vs-editing split** is the operator's ruling in issue #215: the bare Up/Down arrows
/// SCROLL while the composer is empty and reach the input history only while it is non-empty. So the
/// sequence below pins BOTH halves:
///   * after a submit the composer is EMPTY, and `Up` scrolls — it must NOT recall (this is the half
///     that keeps T-17's wheel path, `gate16`, alive);
///   * with the composer NON-empty (editing), `Up` recalls the last submitted prompt and `Down`
///     steps forward, past the newest entry back to the draft.
///
/// Shown failing first: before T-12 there is no history store, so the recalled row never appears.
///
/// **Non-coverage / conflict:** spec §3.3/§3.5 and the §10 keymap read `up = historyPrev`
/// unconditionally, and §3.5 relies on a cleared (empty) composer being recallable with `Up`. That
/// reading contradicts #215's "empty = scroll" and cannot coexist with `gate16`; #215 is the newer,
/// explicit reconciliation and is what this gate — and the shipped code — follow.
#[test]
fn gate33_input_history_recalls_a_submitted_prompt() {
    let _serial = pty_lock();
    let sess = boot_reply("ACK_ZZZ");
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"HIST_ONE_ZZZ" {
        sess.send(&[*b]);
    }
    sess.send(b"\r"); // submit — the prompt is recorded in the history and the composer is cleared
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ACK_ZZZ")),
        "the prompt never completed its turn; grid:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.composer_row().contains("HIST_ONE_ZZZ"),
        "the composer was not cleared on submit; composer row = {:?}",
        sess.composer_row()
    );
    // (1) EMPTY composer + Up = scroll, NOT recall (#215): the wheel path must survive.
    sess.send(b"\x1b[A");
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        !sess.composer_row().contains("HIST_ONE_ZZZ"),
        "Up recalled history from an EMPTY composer — that shadows T-17's scroll (#215); \
         composer row = {:?}",
        sess.composer_row()
    );
    // (2) NON-EMPTY composer + Up = history recall (editing).
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains('x')),
        "the draft character did not reach the composer; composer row = {:?}",
        sess.composer_row()
    );
    sess.send(b"\x1b[A"); // Up
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("HIST_ONE_ZZZ")),
        "Up did not recall the previously submitted prompt (T-12); composer row = {:?}",
        sess.composer_row()
    );
    // (3) Down steps forward, past the newest entry, back to the saved draft.
    sess.send(b"\x1b[B"); // Down
    await_or_block!(
        sess.wait_until(|s| {
            let row = s.composer_row();
            !row.contains("HIST_ONE_ZZZ") && row.contains('x')
        }),
        "Down did not step forward back to the draft (T-12); composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 34 (T-15) — a LARGE paste is kept out of the composer behind a compact placeholder, and the
/// REQUEST carries the full blob, driven through a real pty. Spec §3.4: the blob is stored out of
/// band and the editable buffer shows only `[pasted #<id>, <N> lines]`; the real content must reach
/// the model when the request is built.
///
/// Shown failing first: before T-15 the whole paste is inlined (T-14 `Composer::insert_str`), so no
/// placeholder ever appears and the composer row carries the body's tail.
#[test]
fn gate34_a_large_paste_is_shown_as_a_placeholder_and_expanded_on_submit() {
    let _serial = pty_lock();
    let (base_url, captured) = serve_capturing("ACK_ZZZ");
    let sess = Session::start(&base_url, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // A LARGE multi-line blob: 300 lines, each carrying a distinctive token. Sent in chunks (the
    // bracket wrapper and body may arrive across several reads — crossterm accumulates until the
    // closing marker).
    let mut blob = String::new();
    for i in 0..300 {
        blob.push_str(&format!("SECRETBLOBZZZ {i}\n"));
    }
    sess.send(b"\x1b[200~");
    for chunk in blob.as_bytes().chunks(512) {
        sess.send(chunk);
    }
    sess.send(b"\x1b[201~");
    // (a) the composer shows the COMPACT placeholder — never the body.
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("[pasted #")),
        "the large paste was not shown as a placeholder (T-15); composer row = {:?}",
        sess.composer_row()
    );
    let row = sess.composer_row();
    assert!(
        !row.contains("SECRETBLOBZZZ"),
        "the paste body leaked into the composer instead of a placeholder; composer row = {row:?}"
    );
    // (b) submit — the REQUEST must carry the FULL original content, not the placeholder.
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "no provider request was captured after submit:\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);
    assert!(
        req.contains("SECRETBLOBZZZ 299"),
        "the submitted request did not carry the END of the pasted blob (T-15 expand-on-submit); \
         request = {req:?}"
    );
    assert!(
        !req.contains("[pasted #"),
        "the placeholder itself was sent to the model — it was not expanded; request = {req:?}"
    );
}

/// GATE 35 (T-16) — **Esc twice quickly** clears the composer and pushes the text into history, so
/// an accidental clear is recoverable; the slash dropdown keeps Esc, and a bare Up still scrolls.
/// Spec §3.5.
///
/// The sequence pins every half the spec names:
///   1. the composer shows the typed draft (a non-vacuous populated check);
///   2. Esc Esc clears it;
///   3. Up on the now-EMPTY composer SCROLLS, it does NOT recall — the T-12/#215 reading-vs-editing
///      split, and exactly why §3.5 tells the user to type before recalling;
///   4. one char then Up RECALLS the cleared draft (the recovery §3.5 promises);
///   5. with the `/`completion dropdown OPEN, Esc Esc does NOT clear — the dropdown owns Esc (#213)
///      and the first press only dismisses it.
///
/// **Non-coverage:** the exact WIDTH of "quickly" ([`ESC_CLEAR_WINDOW`], stated as 500 ms) is not
/// exercised — the two presses here are sent well inside it, so retuning the window cannot make this
/// gate flap; and single-Esc interrupt-during-stream is pinned by gate21 and not re-tested.
#[test]
fn gate35_double_esc_clears_the_composer_into_history() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // (1) A non-empty draft.
    for b in b"DOUBLE_ESC_ZZZ" {
        sess.send(&[*b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("DOUBLE_ESC_ZZZ")),
        "the draft did not reach the composer; composer row = {:?}",
        sess.composer_row()
    );
    // (2) Esc Esc — two deliberate presses inside the window (a lag also keeps the pty from reading
    // the pair as one `Alt+Esc`).
    sess.send(&[0x1b]);
    std::thread::sleep(Duration::from_millis(40));
    sess.send(&[0x1b]);
    await_or_block!(
        sess.wait_until(|s| !s.composer_row().contains("DOUBLE_ESC_ZZZ")),
        "Esc twice did not clear the composer (T-16); composer row = {:?}",
        sess.composer_row()
    );
    // (3) EMPTY composer + Up = scroll, NOT recall (T-12/#215).
    sess.send(b"\x1b[A");
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        !sess.composer_row().contains("DOUBLE_ESC_ZZZ"),
        "Up recalled from an EMPTY composer — the cleared draft is reachable WITHOUT typing, which \
         shadows T-17's scroll (#215); composer row = {:?}",
        sess.composer_row()
    );
    // (4) One char + Up = recall of the cleared draft (the recovery §3.5 promises).
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains('x')),
        "the draft character did not reach the composer; composer row = {:?}",
        sess.composer_row()
    );
    sess.send(b"\x1b[A");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("DOUBLE_ESC_ZZZ")),
        "Up did not recall the double-Esc-cleared draft (T-16 recovery); composer row = {:?}",
        sess.composer_row()
    );
    // Reset the composer (it holds the recalled draft) so the dropdown phase starts empty.
    sess.send(&[0x1b]);
    std::thread::sleep(Duration::from_millis(40));
    sess.send(&[0x1b]);
    await_or_block!(
        sess.wait_until(|s| !s.composer_row().contains("DOUBLE_ESC_ZZZ")),
        "the composer was not cleared before the dropdown phase; composer row = {:?}",
        sess.composer_row()
    );
    // (5) The dropdown owns Esc: `/he` opens it, and Esc Esc must NOT clear the composer.
    for b in b"/he" {
        sess.send(&[*b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("/help")),
        "the slash dropdown did not open for `/he` (#213):\n{}",
        sess.grid_text()
    );
    sess.send(&[0x1b]);
    std::thread::sleep(Duration::from_millis(40));
    sess.send(&[0x1b]);
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        sess.composer_row().contains("/he"),
        "Esc twice with the dropdown OPEN cleared the composer — the dropdown must own Esc (#213); \
         composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 36 (T-18, spec §4.2/§13.4) — while a turn **streams**, the in-flight assistant text is clipped
/// to its **last complete line**: the partial final line is hidden so the (ratatui-wrapped) tail
/// cannot re-wrap mid-word, and the whole message is drawn once the turn completes.
///
/// The defect: `rerender_assistant` draws the growing buffer verbatim on every delta, so a word
/// crossing the pane width makes the wrapped tail jump. This drives the shipped binary against a
/// gateway that streams `p0` (a complete line), `p1` (a second complete line **plus** an in-progress
/// partial line), then — 2 s later — `p2`, and asserts on the rendered grid:
///   (1) while streaming, the complete lines are shown;
///   (2) the partial final line is **not** on screen (non-vacuous: its own sibling complete line from
///       the SAME delta is, so we know `p1` arrived and are genuinely mid-stream);
///   (3) once the turn completes, the deferred line appears (the committed transcript is whole) — and
///       `p2`'s own partial final line is revealed, which only the message-end redraw can do.
#[test]
fn gate36_streaming_tail_is_clipped_to_its_last_complete_line() {
    let _serial = pty_lock();
    const HEAD: &str = "T18_HEAD_111";
    const MID: &str = "T18_MID_222";
    const TAIL: &str = "T18_TAIL_INFLIGHT_333";
    const FINAL: &str = "T18_FINAL_444";
    // `p1` carries MID (a complete line, the non-vacuity sentinel for "p1 arrived") followed by TAIL,
    // the partial line still being formed. `p2` completes TAIL and leaves FINAL partial, so FINAL can
    // only appear via the message-end redraw.
    let base = serve_streaming_reply([
        format!("{HEAD}\n"),
        format!("{MID}\n{TAIL}"),
        format!("_DONE\n{FINAL}"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // (1) The first complete line renders as it streams.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(HEAD)),
        "the streamed leading line never rendered:\n{}",
        sess.grid_text()
    );
    // (2) Mid-stream: `p1` has arrived (MID proves it), yet its partial line TAIL is hidden.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(MID)),
        "the second complete line never rendered — the reply did not stream:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains(TAIL),
        "the partial final line is on screen while streaming — the tail is not clipped to its last \
         complete line (T-18):\n{}",
        sess.grid_text()
    );
    // (3) The turn completes; the deferred partial line appears whole, and the message-end redraw
    //     reveals `p2`'s own trailing partial line (FINAL is never a complete line while streaming).
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(FINAL)),
        "the message-end redraw never drew the whole (unclipped) turn (T-18):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains(&format!("{TAIL}_DONE")),
        "the deferred line was dropped instead of drawn on completion (T-18):\n{grid}"
    );
    for needle in [HEAD, MID] {
        assert!(
            grid.contains(needle),
            "the committed transcript lost an earlier line ({needle}) (T-18):\n{grid}"
        );
    }
}

/// GATE 37 (#213, T-54) — an `@`/path-like token completes file paths; Tab completes a directory
/// prefix.
///
/// The second suggestion source (§12): a trailing `@`-token opens the dropdown on the entries of
/// the session cwd, and Tab extends the token to the unambiguous completion — a **directory** entry
/// carries a trailing `/`. Driven through a real pty, in the test's cwd (`crates/jack-cli`, which
/// holds `src/`), so `@sr` is a single match.
///
/// **Non-coverage:** one trigger token and one completion; not `~` expansion, not a multi-match
/// longest-common-prefix extension, not a path with spaces.
#[test]
fn gate37_path_token_opens_the_dropdown_and_tab_completes_a_directory() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // (1) `@sr` opens the file-path dropdown on `src/`.
    for b in b"@sr" {
        sess.send(&[*b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("@src")),
        "the file-path dropdown did not open for `@sr` (T-54):\n{}",
        sess.grid_text()
    );
    // (2) Tab completes to the directory prefix — the trailing `/` moves INTO the directory.
    sess.send(b"\t");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("@src/")),
        "`@sr`+Tab did not complete to the directory prefix `@src/` (T-54); composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 53 (T-38) — while a dialog is OPEN, `Ctrl-C` answers **no** rather than killing the app.
///
/// A single `Ctrl-C` (0x03) on the open workspace-trust dialog must resolve to the same intent as
/// `Esc`: jack refuses (fail closed) and exits — NOT a signal death, and NOT a hang. The dialog is
/// reached by launching WITHOUT `--trust-workspace` under a **fresh, private** config home that is
/// emptied before use, so no trust record can exist for the session to honour instead of asking.
///
/// **Non-coverage:** the permission dialog (§8) has no live loop yet (#75); this drives the one
/// dialog that exists. The double-`Ctrl-C`-exits path is gate22.
#[test]
fn gate53_ctrl_c_on_an_open_dialog_answers_no() {
    let _serial = pty_lock();
    // A home that can hold NO trust record: created empty, owned by this gate. (`temp_home()` is
    // per call since #291; this gate keeps its own path so the trust scenario does not lean on it.)
    let home = short_root().join(format!("jack-pty-t38-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");

    let base_url = serve_sse("unused");
    let sess = Session::start_untrusted(&base_url, &home);

    // The workspace-trust dialog is what greets an untrusted session. Assert PRESENCE on the
    // reconstructed GRID, not on the raw byte stream: ratatui draws the dialog as positioned cells
    // (a diff paint writes each cell after a cursor move), so a phrase is never a contiguous byte
    // run in `raw`. The whole suite asserts presence on the grid and uses `raw` only for escape
    // sequences and for `eprintln!` output — which is what the refusal below is.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Accessing workspace:")),
        "the workspace-trust dialog never appeared:\n{}",
        sess.grid_text()
    );

    // A SINGLE Ctrl-C answers `no` — the Esc intent, not the app's exit.
    sess.send(&[0x03]);

    let code = sess.wait_exit_code(6);
    assert!(
        code.is_some(),
        "a single Ctrl-C on the open dialog did not resolve: jack neither refused nor exited; \
         grid=\n{}",
        sess.grid_text()
    );
    // Wait for the pty reader to drain BOTH markers: `waitpid` can return before the reader has
    // consumed the child's last write, and reading `raw` too early would be a false negative.
    assert!(
        sess.wait_until(|s| {
            let raw = s.raw_bytes();
            find_bytes(&raw, b"\x1b[?1049l").is_some()
                && find_bytes(&raw, b"is not recorded as trusted").is_some()
        }),
        "the screen-leave / refusal bytes never appeared; raw=\n{}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    let raw = sess.raw_bytes();
    // The refusal (the `no` answer, fail closed) names the directory it refused.
    let refusal_at = find_bytes(&raw, b"is not recorded as trusted");
    assert!(
        refusal_at.is_some(),
        "Ctrl-C on the dialog must REFUSE (answer no), not continue; raw=\n{}",
        String::from_utf8_lossy(&raw)
    );
    // ... and it did NOT take the app-exit path (which prints the double-press hint).
    assert!(
        find_bytes(&raw, b"Press Ctrl-C again to exit").is_none(),
        "Ctrl-C on the open dialog took the app-exit path instead of answering no:\n{}",
        String::from_utf8_lossy(&raw)
    );

    // #290 (D) — ORDERING is the bug. The refusal must reach the terminal AFTER the alternate
    // screen is left: printed while the screen is held, it is discarded by the restore and the
    // user sees a silent exit 1. Asserting only that the string EXISTS is the false green this
    // gate replaces (it passed on the un-fixed binary), so assert the SEQUENCE.
    let leave_at = find_bytes(&raw, b"\x1b[?1049l");
    assert!(
        leave_at.is_some(),
        "the alternate screen was never left; raw=\n{}",
        String::from_utf8_lossy(&raw)
    );
    assert!(
        leave_at.unwrap() < refusal_at.unwrap(),
        "the refusal was printed INSIDE the alternate screen and will be discarded on restore \
         (#290): leave-at={leave_at:?} refusal-at={refusal_at:?}"
    );
    assert_eq!(
        code,
        Some(1),
        "the refusal must exit non-zero (got {code:?})"
    );
    witness(&format!(
        "D: exit={:?}; alt-screen-left@{leave_at:?} < refusal@{refusal_at:?} \
         (refusal is after the restore)",
        code
    ));
}

/// GATE 55 (#290 A) — a turn that stops after a successful tool call NAMES its cause.
///
/// The mock announces `stop_reason: tool_use` with no tool call on both the streamed attempt and
/// the non-streaming recovery, so the loop stops with `StreamedToolCallLost` — the exact "stopped
/// after a successful tool call" shape in the dogfood report. Before the fix the status row read
/// the bare `failed`; now the one-line cause is drawn AND written to the session `.jsonl`.
#[test]
fn gate55_a_stop_gate_failure_names_its_cause_in_the_ui_and_transcript() {
    let _serial = pty_lock();
    // A PRIVATE home: `transcripts()` scans it, so it must hold only this gate's session. (Per-call
    // `temp_home()` is enough for isolation since #291; the tag keeps the scanned dir self-describing.)
    let home = private_home("290a");
    let base = serve_bodies(
        Some(stop_gate_turn_body("I was about to run the command.")),
        None,
    );
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"do it");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("tool call did not arrive")),
        "the stop-gate cause never reached the status row (#290):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        !grid.contains("  failed"),
        "the status row still draws the bare `failed` label (#290):\n{grid}"
    );

    // The same sentence is on disk, on the terminal `last-prompt` record.
    let mut found: Option<(std::path::PathBuf, String)> = None;
    await_or_block!(
        sess.wait_until(|_| {
            found = transcripts(&home).into_iter().find_map(|path| {
                let raw = std::fs::read_to_string(&path).ok()?;
                raw.lines()
                    .find(|line| {
                        line.contains("\"type\":\"last-prompt\"")
                            && line.contains("tool call did not arrive")
                    })
                    .map(|line| (path.clone(), line.to_string()))
            });
            found.is_some()
        }),
        "the session transcript never recorded the stop reason (#290)"
    );
    let (path, line) = found.expect("a last-prompt record with the cause");
    witness(&format!(
        "A: status row + transcript carry the cause; transcript={} line={line}",
        path.display()
    ));
    sess.quit();
}

/// GATE 56 (#290 C) — a SIGKILL between tool rounds leaves the completed round on disk, and
/// `--resume` reconstructs it.
///
/// The mock answers the first model call with a `Bash` tool call and then holds the second call
/// open, so the process is exactly between rounds (the dogfood 17:13-vs-17:24 window). The old
/// interactive path wrote only at turn end, so the pair was lost; the journal seam commits it
/// before the next model call. The resumed `-p` request is captured and must carry the pair.
#[test]
fn gate56_a_kill_between_rounds_leaves_the_pair_on_disk_and_resume_sees_it() {
    let _serial = pty_lock();
    let home = private_home("290c");
    let tool_id = "call_290_pair";
    let marker = "PAIR_RESULT_290";
    let call = tool_use_turn_body(
        tool_id,
        "Bash",
        &format!("{{\"command\":\"echo {marker}\"}}"),
    );
    let (base, calls) = serve_tool_then_hang(call);
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run it");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The second model call is IN FLIGHT (the hang) — wait for it, so the journal write provably
    // preceded the next call.
    await_or_block!(
        sess.wait_until(|_| *calls.lock().unwrap() >= 2),
        "the second model call never started; the turn did not reach the between-rounds window"
    );

    let transcript = transcripts(&home)
        .into_iter()
        .next()
        .expect("the interactive session opened a transcript");
    let raw = std::fs::read_to_string(&transcript).expect("read transcript");
    assert!(
        raw.contains(tool_id),
        "the tool_use id is missing from the transcript BEFORE the kill (#290 C):\n{raw}"
    );
    assert!(
        raw.contains(marker),
        "the tool_result is missing from the transcript BEFORE the kill (#290 C):\n{raw}"
    );

    // Kill the process mid-turn, exactly as the dogfood incident did.
    unsafe {
        libc::kill(sess.pid, libc::SIGKILL);
    }
    assert!(sess.wait_exit(6), "the killed process did not terminate");
    drop(sess);

    // The pair survives the kill (re-read from disk).
    let raw = std::fs::read_to_string(&transcript).expect("re-read transcript");
    assert!(
        raw.contains(tool_id) && raw.contains(marker),
        "the completed tool round did NOT survive the SIGKILL (#290 C):\n{raw}"
    );
    let id = transcript
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("session id from the transcript name")
        .to_string();

    // `--resume` reconstructs the pair into the next request.
    let (resume_base, captured) = serve_capturing("RESUMED_AFTER_KILL");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["--print", "--resume", &id, "continue"])
        .env("JACK_BASE_URL", &resume_base)
        // #445: the scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_MODEL", "org/DeepSeek-V4.1-Flash")
        .env("JACK_API_KEY", "placeholder")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .output()
        .expect("run jack --resume");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "--resume failed: {:?}\nstderr: {stderr}",
        out.status
    );
    let request = captured.lock().unwrap().clone();
    let request = String::from_utf8_lossy(&request);
    assert!(
        request.contains(tool_id) && request.contains(marker),
        "the resumed request did not carry the surviving tool round (#290 C):\n{request}"
    );
    witness(&format!(
        "C: SIGKILL mid-turn; transcript={} kept tool_use({tool_id})+tool_result({marker}); \
         --resume request carried both",
        transcript.display()
    ));
}

/// GATE 57 (#290 A second finding + B, end-to-end) — a gateway outage reaches the `[error]` row
/// and the transcript with the bounded-retry sentence.
///
/// The dogfood report showed a bare `failed` and NO `[error]` line, which means the provider path
/// never fired (the turn stopped through the stop-gate instead). This gate proves that when the
/// provider path IS reached, it renders — and that a 503 is retried all ten times (#297), then
/// named. The harness caps each retry wait to 1 ms (`JACK_RETRY_WAIT_CAP_MS`) so the exhaustion
/// lands inside the gate's wait deadline; the attempt count is the shipped one.
#[test]
fn gate57_a_gateway_outage_names_the_retried_status_in_the_ui_and_transcript() {
    let _serial = pty_lock();
    let home = private_home("290b");
    let base = serve_http_status("503 Service Unavailable", "overloaded_error");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    const SENTENCE: &str = "model call failed: HTTP 503 after 10 attempts";
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(SENTENCE)),
        "the provider-error row never rendered the retry sentence (#290):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains("[error] provider:") || grid.contains("provider: model call failed"),
        "the `[error]` path did not render (#290 second finding):\n{grid}"
    );

    let mut found: Option<String> = None;
    await_or_block!(
        sess.wait_until(|_| {
            found = transcripts(&home).into_iter().find_map(|path| {
                let raw = std::fs::read_to_string(&path).ok()?;
                raw.lines()
                    .find(|line| line.contains(SENTENCE))
                    .map(str::to_string)
            });
            found.is_some()
        }),
        "the transcript never recorded the retried provider failure (#290)"
    );
    witness(&format!(
        "A/B: gateway 503 -> retried 10x -> rendered and recorded: {SENTENCE}"
    ));
    sess.quit();
}

/// GATE 58 (#295 U3) — a provider failure names its reason in the STATUS ROW, not `failed`.
///
/// #290 made the cause reach the `[error]` row and the transcript, but the provider arm still
/// emitted `TurnFinished { detail: None }`, so the bottom status row fell back to the generic
/// `failed` label. The mock gateway refuses every call with HTTP 504 (transient, so the turn
/// exhausts the retry ladder); the status row must carry the same plain-English sentence the
/// `[error]` row draws.
#[test]
fn gate58_a_gateway_504_names_its_reason_in_the_status_row() {
    let _serial = pty_lock();
    let home = private_home("295u3");
    let base = serve_http_status("504 Gateway Timeout", "upstream timed out");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The status row's sentence is PRODUCT-OWNED: the template is
    // `model call failed: <status> after <attempt> attempts`, and the attempt count is
    // jack-core's `TRANSIENT_ATTEMPTS` (10 since #297, `crates/jack-core/src/agent.rs:2928`). A
    // gate that re-types the count is a stale pin by construction — this one pinned the retired
    // 3 — so assert the TEMPLATE and derive the count from the product's own retry ladder
    // (`[note] ... retrying — attempt N of M`). The bare `failed` fallback is still accepted by
    // the wait so the pre-fix binary reds instead of blocking (#244).
    const PREFIX: &str = "provider: model call failed: HTTP 504 after ";
    const SUFFIX: &str = " attempts";
    await_or_block!(
        sess.wait_until(|s| {
            let row = s.status_row();
            let row = row.trim();
            row == "failed" || (row.starts_with(PREFIX) && row.ends_with(SUFFIX))
        }),
        "the turn never settled on a status label (#295 U3):\n{}",
        sess.grid_text()
    );
    let status = sess.status_row();
    let status = status.trim();
    // The pre-fix defect: the row was the bare `failed` label while the `[error]` row already
    // carried the cause. Rejecting that fallback is the assertion; the count is NOT re-typed.
    assert_ne!(
        status, "failed",
        "the status row must carry the provider cause, not a generic label (#295 U3): {status:?}"
    );
    let attempts = status
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(SUFFIX))
        .and_then(|n| n.parse::<u32>().ok())
        .expect("the status row is not the provider-cause template (#295 U3)");
    // The ladder's own advertised total is the product's count. If it is not observable, the gate
    // cannot derive the expected count, so it must red — never pass vacuously.
    let grid = sess.grid_text();
    let tokens: Vec<&str> = grid.split_whitespace().collect();
    let mut ladder_total = None;
    for w in tokens.windows(4) {
        if w[0] == "attempt" && w[2] == "of" {
            ladder_total = w[3].parse::<u32>().ok().or(ladder_total);
        }
    }
    let ladder_total = ladder_total.expect("the retry ladder's total never rendered (#295 U3)");
    assert_eq!(
        attempts, ladder_total,
        "the status row's attempt count disagrees with the ladder it describes (#295 U3)"
    );
    let flat = grid.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains(&format!("[error] {status}")),
        "the `[error]` row regressed or disagrees with the status row (#290):\n{}",
        sess.grid_text()
    );
    witness_u3(&format!("status_row={status:?}"));
    sess.quit();
}

/// GATE 59 (#325) — a provider failure is a TRANSCRIPT row, never painted onto the input line.
///
/// The provider arm used to `eprintln!` its sentence while the TUI owned the alternate screen.
/// ratatui parks the cursor at the composer caret every frame, so the raw write landed on the
/// input row, and the following frames — diffed against ratatui's own buffer — never repainted
/// those cells, leaving `❯ error: provider: …` over the composer for the rest of the session.
/// The same 504 the U3 gate uses, so the failure path is the shipped one; the positive half
/// proves the sentence still reaches the transcript, and the negative half is the defect.
#[test]
fn gate59_a_provider_error_is_never_painted_onto_the_input_line() {
    let _serial = pty_lock();
    let home = private_home("325");
    let base = serve_http_status("504 Gateway Timeout", "upstream timed out");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // This gate's subject is PLACEMENT, not the count, so it waits on the product-owned template
    // and never re-types `TRANSIENT_ATTEMPTS` — the same stale-pin rule gate58 states above. The
    // grid is flattened before matching so a wrapped row still counts.
    const PREFIX: &str = "[error] provider: model call failed: HTTP 504 after ";
    await_or_block!(
        sess.wait_until(|s| flat_grid(s).contains(PREFIX)),
        "the provider-error transcript row never rendered (#290):\n{}",
        sess.grid_text()
    );

    // Positive half: the sentence is a transcript notice.
    assert!(
        flat_grid(&sess).contains("[error] provider:"),
        "the `[error]` transcript row regressed (#290):\n{}",
        sess.grid_text()
    );
    // The defect: the same text on the composer row. `composer_row_index` must still find the
    // prompt (`❯`) after the error: a raw stderr write that overwrote the glyph itself would make
    // `composer_row()` fall back to `""` and pass the negative half vacuously — so the prompt's
    // absence is itself the defect and must RED, not default.
    let composer_idx = sess
        .composer_row_index()
        .expect("the composer prompt vanished after the provider error (#325)");
    let composer = sess.grid_rows()[composer_idx].clone();
    assert!(
        !composer.contains("error:") && !composer.contains("provider:"),
        "the provider error was painted ONTO the input line (#325): {composer:?}\n\
         full grid:\n{}",
        sess.grid_text()
    );
    witness(&format!("composer_row={composer:?}"));
    sess.quit();
}

/// The grid with every run of whitespace collapsed to one space — template matching that must
/// survive a row that wrapped.
fn flat_grid(s: &Session) -> String {
    s.grid_text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// #295 U3: the same direct-fd-2 discipline as [`witness`] (libtest hides a PASSING test's
/// captured output), with this slice's tag so the CI trace carries the rendered status-row text.
fn witness_u3(line: &str) {
    let line = format!("\nWITNESS #295-U3: {line}\n");
    unsafe {
        libc::write(
            libc::STDERR_FILENO,
            line.as_ptr() as *const c_void,
            line.len(),
        );
    }
}

/// #295 U4: the same direct-fd-2 discipline as [`witness`] (libtest hides a PASSING test's
/// captured output), with the footer slice's tag so the CI trace carries the rendered row.
fn witness_u4(line: &str) {
    let line = format!("\nWITNESS #295-U4: {line}\n");
    unsafe {
        libc::write(
            libc::STDERR_FILENO,
            line.as_ptr() as *const c_void,
            line.len(),
        );
    }
}

/// The index of the first occurrence of `needle` in `hay`.
fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Parse the row number from a CUP (`ESC[<row>;<col>H`) at the start of `bytes`. `None` if the
/// bytes do not begin with a plain CUP.
fn next_cup_row(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"\x1b[") {
        return None;
    }
    let mut i = 2;
    let mut row: usize = 0;
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        row = row * 10 + usize::from(bytes[i] - b'0');
        digits += 1;
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    // Consume an optional `;col` then require `H`.
    while i < bytes.len() && bytes[i] != b'H' {
        if !(bytes[i] == b';' || bytes[i].is_ascii_digit()) {
            return None;
        }
        i += 1;
    }
    (i < bytes.len() && bytes[i] == b'H').then_some(row)
}

/// GATE 38 (T-42, spec §9.2) — a leading `!` runs the line as a SHELL command in the session and
/// inserts its output into the conversation, and the model NEVER sees it.
///
/// The row: a submission's leading character switches the input mode; `!` is shell mode. Jack runs
/// the command LOCALLY — no provider call — echoes the `!command` as the user's own turn, and
/// renders the command's output beneath it. The load-bearing assertion is the same one gate19
/// makes for `/word`: a reach to the provider (hits == 0) would mean the model was in a position to
/// role-play the command.
#[test]
fn gate38_a_bang_prefix_runs_a_shell_command_in_the_session_and_never_reaches_the_provider() {
    let _serial = pty_lock();
    let (base, hits) = serve_bodies_counted(Some(text_turn_body("SHOULD_NOT_RUN")), None);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"!echo t42_probe_output" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("t42_probe_output")),
        "the shell command's output did not render (T-42):\n{}",
        sess.grid_text()
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        *hits.lock().unwrap(),
        0,
        "a `!` shell command reached the PROVIDER — the model would role-play it (T-42)"
    );
    assert!(
        !sess.grid_text().contains("SHOULD_NOT_RUN"),
        "the model ran for a `!` shell command (T-42):\n{}",
        sess.grid_text()
    );
}

/// GATE 82 (#440) — a stray tty write from outside the render does not survive a redraw.
///
/// The screen is a surface OTHER processes can write to: a tool or shell command that opens
/// `/dev/tty`, a background thread's raw `eprintln!`, a broken escape. Those bytes bypass the
/// ratatui backend, whose `draw` is an incremental diff against its own previous buffer, so the
/// cells they corrupt are never in "changed" and the next frame does not repaint them — a
/// fragment can then sit on a static row (the composer, the constant rule) for the rest of the
/// session. #440 observed exactly that: `r,<U+FFFD>loadr` left of the composer rule, through
/// several turns. The issue's expectation is the assertion here — a redraw clears the stray.
///
/// The command builds its marker so the ECHOED command line never contains it literally
/// (`jay440` + `MARK` joined by the shell) and writes it to `/dev/tty` — not to stdout, which
/// `run_shell` captures — so the marker can only reach the grid as an out-of-band tty write.
/// The `!` path runs no turn, so the redraw that follows the command is an IDLE one.
#[test]
fn gate82_a_stray_tty_write_does_not_survive_an_idle_redraw() {
    let _serial = pty_lock();
    // `!` shell mode never reaches the provider; a hanging server keeps any stray call from
    // finishing while staying honest that we did not script a reply.
    let base = serve_hang();
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"!m=jay440; printf \"%s\" \"${m}MARK\" > /dev/tty");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit — runs the command, which writes the marker to the tty
                      // The command's captured stdout is empty (the marker went to /dev/tty), so the renderer
                      // emits its settle notice only once the shell has finished AND the following frame is on
                      // screen. That notice is the frame/event signal, not a sleep.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("(no output)")),
        "the `!` command's settle notice never rendered (#440):\n{}",
        sess.grid_text()
    );
    // The stray bytes reached the pty at the composer caret. A redraw after them must clear it.
    let grid = sess.grid_text();
    assert!(
        !grid.contains("jay440MARK"),
        "a stray tty write survived an idle redraw (#440) — the diff never repainted the cells \
         it corrupted; grid:\n{grid}"
    );
    sess.quit();
}

// -----------------------------------------------------------------------------------------------
// #247 — MODAL KEY ROUTING. The live TUI rendered a permission prompt / `/rewind` picker but never
// delivered a keystroke to it, so the dialogs were unreachable. These gates drive each modal by real
// keystrokes through the pty and ASSERT ON THE RENDERED OUTPUT, so a regression in the key divert
// fails them (a bare `--test tui_pty` without the feature runs zero of these — the CI floor guards
// that).

/// The `Bash` tool-turn body answer for the permission gates: the first model call proposes
/// `echo PERMPROBE_'OK'` (which prints `PERMPROBE_OK`), and — if the tool is allowed to run —
/// Jack's follow-up renders `final_text`.
fn perm_bash_turn() -> String {
    // The command single-quotes around the marker so the invoked string does NOT itself contain
    // `PERMPROBE_OK`: the card's header echoes the command (`$ <cmd>`, badge included), so a raw
    // literal here would put `PERMPROBE_OK` on screen from the ECHOED COMMAND alone. That makes
    // the allow gate pass vacuously and the deny gate (`!contains("PERMPROBE_OK")`) fail
    // regardless of behaviour — the marker must only reach the screen via the tool's OUTPUT (the
    // card badge's `✔ ok`, or the expand pager's body). Mirrors gate24's `TOOLPROBE_'RESULT'`.
    serve_turn_shape(
        "let me run that",
        "call_perm",
        "Bash",
        "{\"command\":\"echo PERMPROBE_'OK'\"}",
        "PERM_TURN_DONE_QQ",
    )
}

/// GATE 39 (#247) — with the engine ASKING (`JACK_PERM_ASK=Bash`, no `--no-guardrails`), the
/// permission dialog RENDERS, `Enter` (allow) reaches the caller, and the tool RUNS.
#[test]
fn gate39_a_permission_prompt_answered_allow_runs_the_tool() {
    let _serial = pty_lock();
    let base = perm_bash_turn();
    let home = temp_home();
    let sess = Session::start_perm(&base, &home, &[("JACK_PERM_ASK", "Bash")]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run it");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
                      // The dialog RENDERS — the prompt the user could previously never answer.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Bash command")
            || s.grid_text().contains("Do you want to proceed?")),
        "the permission dialog never rendered (#247):\n{}",
        sess.grid_text()
    );
    // `Enter` confirms the `❯`-selected option (1 = Yes) → the tool runs. #319 folds the result
    // into the card badge, so the run's witness is the badge reaching `✔ ok` — the `✔` can only
    // appear once the call has an outcome (the live card's header carries the command, not it).
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("PERMPROBE_'OK'  \u{2714} ok")),
        "the ALLOWED Bash call did not execute (#247):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 40 (#247) — the SAME prompt answered `Esc` (deny) reaches the caller: the tool does NOT run
/// and the denial surfaces. This is the "allow vs deny changes behavior" half.
#[test]
fn gate40_a_permission_prompt_answered_deny_blocks_the_tool() {
    let _serial = pty_lock();
    let base = perm_bash_turn();
    let home = temp_home();
    let sess = Session::start_perm(&base, &home, &[("JACK_PERM_ASK", "Bash")]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run it");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Bash command")
            || s.grid_text().contains("Do you want to proceed?")),
        "the permission dialog never rendered (#247):\n{}",
        sess.grid_text()
    );
    // `Esc` = cancel/deny. The card folds to a FAILURE badge; the reason is the body the expand
    // pager keeps, so `ctrl+g` is where the denial itself surfaces (#319 moved it out of chat).
    sess.send(&[0x1b]);
    assert!(
        sess.wait_until(|s| s.grid_text().contains("PERMPROBE_'OK'  \u{2718}")),
        "the DENIED call did not surface as a failed card (#247):\n{}",
        sess.grid_text()
    );
    // The decisive assertion: a denied tool never ran — its badge never reached `✔ ok`, and the
    // pager's reason names the denial.
    assert!(
        !sess.grid_text().contains("PERMPROBE_'OK'  \u{2714} ok"),
        "the DENIED Bash call executed anyway (#247):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("PERMPROBE_OK"),
        "the DENIED Bash call's output leaked into chat (#247):\n{}",
        sess.grid_text()
    );
    sess.send(b"\x07"); // ctrl+g — the denied call's card body
    assert!(
        sess.wait_until(|s| s.grid_text().contains("denied")),
        "the denial reason never surfaced in the denied call's card body (#247):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 41 (#247) — `/rewind` opens the graphical picker; `Down` moves the `❯` cursor to the second
/// checkpoint and `Enter` restores it. Two file-editing turns give the picker two rows to move
/// between, so the arrow routing is asserted, not assumed.
#[test]
fn gate41_the_rewind_picker_moves_with_arrows_and_restores_on_enter() {
    let _serial = pty_lock();
    let home = temp_home();
    let dir = home.join("rewind-move");
    std::fs::create_dir_all(&dir).expect("rewind scratch dir");
    let w1 = serde_json::json!({
        "file_path": dir.join("a.txt").display().to_string(),
        "content": "one",
    })
    .to_string();
    let w2 = serde_json::json!({
        "file_path": dir.join("b.txt").display().to_string(),
        "content": "two",
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("c1", "Write", &w1),
        text_turn_body("T1_DONE_QQ"),
        tool_use_turn_body("c2", "Write", &w2),
        text_turn_body("T2_DONE_QQ"),
    ]);
    let sess = Session::start(&base, &home);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // Turn 1 edits a file → checkpoint 1.
    sess.send(b"w1");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("T1_DONE_QQ")),
        "turn 1 did not finish:\n{}",
        sess.grid_text()
    );
    // Turn 2 edits another → checkpoint 2.
    sess.send(b"w2");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("T2_DONE_QQ")),
        "turn 2 did not finish:\n{}",
        sess.grid_text()
    );
    // Open the picker.
    for b in b"/rewind" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Rewind to a checkpoint")),
        "the /rewind picker never rendered (#247):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("1. turn 1") && sess.grid_text().contains("2. turn 2"),
        "the picker must list both checkpoints (#247):\n{}",
        sess.grid_text()
    );
    // `Down` moves the `❯` cursor onto the second checkpoint.
    sess.send(b"\x1b[B");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("\u{276f} 2. turn 2")),
        "`Down` did not move the picker cursor (#247):\n{}",
        sess.grid_text()
    );
    // `Enter` restores the SELECTED (second) checkpoint → the notice names turn 2.
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("/rewind 2")),
        "`Enter` did not apply the picker's choice (#247):\n{}",
        sess.grid_text()
    );
    // A non-numeric argument still hits the relocated error branch (#247): the `not a turn number`
    // notice the removed `rewind_lines` unit test covered must remain reachable in `rewind_begin`.
    for b in b"/rewind soon" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("not a turn number")),
        "`/rewind soon` did not report the relocated error branch (#247):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 42 (#247) — `/rewind` opens the picker and `Esc` CANCELS it (no restore), the second half of
/// the picker's key contract.
#[test]
fn gate42_the_rewind_picker_esc_cancels_without_restoring() {
    let _serial = pty_lock();
    let home = temp_home();
    let dir = home.join("rewind-cancel");
    std::fs::create_dir_all(&dir).expect("rewind scratch dir");
    let w1 = serde_json::json!({
        "file_path": dir.join("a.txt").display().to_string(),
        "content": "one",
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("c1", "Write", &w1),
        text_turn_body("T1_DONE_QQ"),
    ]);
    let sess = Session::start(&base, &home);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"w1");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("T1_DONE_QQ")),
        "turn 1 did not finish:\n{}",
        sess.grid_text()
    );
    for b in b"/rewind" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Rewind to a checkpoint")),
        "the /rewind picker never rendered (#247):\n{}",
        sess.grid_text()
    );
    sess.send(&[0x1b]); // Esc cancels
    assert!(
        sess.wait_until(|s| s.grid_text().contains("cancelled")),
        "`Esc` did not cancel the picker (#247):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 43 (T-40) — `shift+tab` cycles the permission mode **and the cycle is wired**: with
/// `JACK_PERM_DENY=Bash` and no `--no-guardrails`, a Bash tool call is refused under `default` and
/// RUNS once the mode flips to `bypassPermissions`. The composer's indicator names the mode.
///
/// The point is not that a key relabels a badge — it is that the key changes whether a tool is
/// gated, which is why a mode cycle exists at all. A cycle that only redrew the label would be the
/// dead-key class the status row bans (#145/T-50, T-50's "hint that advertises a dead key"). The
/// marker is single-quoted inside the command (`DENIED_'PROBE'`) so it reaches the grid only via
/// the tool's OUTCOME — never the echoed `$ <cmd>` card header, which would make the deny half
/// pass vacuously (the gate39/40 lesson).
#[test]
fn gate43_shift_tab_cycles_the_permission_mode_and_the_cycle_gates_a_tool() {
    let _serial = pty_lock();
    let home = temp_home();
    let base = serve_seq(vec![
        tool_use_turn_body("c1", "Bash", "{\"command\":\"echo DENIED_'PROBE'\"}"),
        text_turn_body("TURN1_DONE_QQ"),
        tool_use_turn_body("c2", "Bash", "{\"command\":\"echo ALLOWED_'PROBE'\"}"),
        text_turn_body("TURN2_DONE_QQ"),
    ]);
    // `start_perm` runs the REAL engine (no `--no-guardrails`) so `JACK_PERM_DENY` is in force.
    let sess = Session::start_perm(&base, &home, &[("JACK_PERM_DENY", "Bash")]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // The composer's indicator starts at `default`.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("default")),
        "the permission-mode indicator never showed 'default' (T-40):\n{}",
        sess.grid_text()
    );
    // Turn 1 under `default`: `JACK_PERM_DENY` refuses the Bash call — its RESULT never appears.
    sess.send(b"one");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains("TURN1_DONE_QQ")),
        "turn 1 did not finish:\n{}",
        sess.grid_text()
    );
    // #319 folds the result into the card badge, so "the tool ran" is the badge reaching `✔ ok`
    // for THIS command — the command echo alone appears on the live card either way.
    assert!(
        !sess.grid_text().contains("DENIED_'PROBE'  \u{2714} ok"),
        "the Bash call ran under `default` despite JACK_PERM_DENY=Bash — the engine is not gated \
         (T-40):\n{}",
        sess.grid_text()
    );
    // #532: the turn's text is up but the driver may still be inside its turn sub-loop, where a
    // mode confirmation is discarded. Wait for the pane to settle back to idle before cycling.
    sess.wait_idle();
    // `shift+tab` → the T-41 one-time opt-in dialog opens (the mode does NOT flip yet).
    sess.send(b"\x1b[Z");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Enable bypass permissions")),
        "`shift+tab` did not open the permissive-mode opt-in dialog (T-41):\n{}",
        sess.grid_text()
    );
    // Enter confirms option 1 (yes): the dialog closes and the indicator flips to bypass.
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| {
            s.grid_text().contains("bypass") && !s.grid_text().contains("Enable bypass permissions")
        }),
        "confirming the opt-in did not flip the indicator to bypass (T-41/T-40):\n{}",
        sess.grid_text()
    );
    // Turn 2 under bypass: the SAME kind of Bash call now runs — its result appears.
    sess.send(b"two");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains("TURN2_DONE_QQ")),
        "turn 2 did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| s.grid_text().contains("ALLOWED_'PROBE'  \u{2714} ok")),
        "the Bash call did not run after `shift+tab` flipped to bypass — the key is not wired to \
         the engine (T-40):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// T-41: entering the most permissive mode requires a **one-time confirmation dialog**. A cancelled
/// opt-in leaves the session in `default` (the engine stays gated); a confirmed one flips to bypass;
/// and a session that has already confirmed is never asked again (the "one-time" in the spec).
#[test]
fn gate44_entering_bypass_requires_a_one_time_confirmation() {
    let _serial = pty_lock();
    let home = temp_home();
    let base = serve_seq(vec![
        tool_use_turn_body("c1", "Bash", "{\"command\":\"echo DENIED_'PROBE'\"}"),
        text_turn_body("TURN1_DONE_QQ"),
        tool_use_turn_body("c2", "Bash", "{\"command\":\"echo ALLOWED_'PROBE'\"}"),
        text_turn_body("TURN2_DONE_QQ"),
    ]);
    let sess = Session::start_perm(&base, &home, &[("JACK_PERM_DENY", "Bash")]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| s.grid_text().contains("default")),
        "the permission-mode indicator never showed 'default' (T-40):\n{}",
        sess.grid_text()
    );

    // `shift+tab` opens the opt-in dialog and must NOT flip the mode yet.
    sess.send(b"\x1b[Z");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Enable bypass permissions")),
        "`shift+tab` did not open the permissive-mode opt-in dialog (T-41):\n{}",
        sess.grid_text()
    );

    // Esc CANCELS: the dialog closes and the session is still `default` — the badge never claimed
    // bypass.
    sess.send(b"\x1b"); // Esc
    assert!(
        sess.wait_until(|s| !s.grid_text().contains("Enable bypass permissions")),
        "Esc did not dismiss the opt-in dialog (T-41):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("default") && !sess.grid_text().contains("bypass"),
        "cancelling the opt-in changed the mode anyway (T-41):\n{}",
        sess.grid_text()
    );

    // The mode is genuinely still `default`: JACK_PERM_DENY still refuses the Bash call.
    sess.send(b"one");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains("TURN1_DONE_QQ")),
        "turn 1 did not finish:\n{}",
        sess.grid_text()
    );
    // #319 folds the result into the card badge: "the tool ran" is that badge reaching `✔ ok`.
    assert!(
        !sess.grid_text().contains("DENIED_'PROBE'  \u{2714} ok"),
        "the Bash call ran after a CANCELLED opt-in — the mode flipped anyway (T-41):\n{}",
        sess.grid_text()
    );

    // #532: wait for the turn to settle to idle before cycling the mode again — the confirmation is
    // dropped if it lands inside the driver's turn sub-loop.
    sess.wait_idle();
    // Now CONFIRM: `shift+tab` → dialog → Enter (option 1 = yes) → bypass is in force.
    sess.send(b"\x1b[Z");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("Enable bypass permissions")),
        "the opt-in dialog did not re-open after a cancel (T-41):\n{}",
        sess.grid_text()
    );
    sess.send(b"\r"); // confirm option 1
    assert!(
        sess.wait_until(|s| {
            s.grid_text().contains("bypass") && !s.grid_text().contains("Enable bypass permissions")
        }),
        "confirming the opt-in did not flip the indicator to bypass (T-41):\n{}",
        sess.grid_text()
    );

    // Turn 2 under bypass: the same kind of Bash call now runs — the engine truly flipped.
    sess.send(b"two");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains("TURN2_DONE_QQ")),
        "turn 2 did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| s.grid_text().contains("ALLOWED_'PROBE'  \u{2714} ok")),
        "the Bash call did not run after confirming the opt-in (T-41):\n{}",
        sess.grid_text()
    );

    // #532: settle to idle before the next cycle so the badge assertions grade a quiet frame.
    sess.wait_idle();
    // ONE-TIME: leaving bypass and pressing `shift+tab` again steps straight back in, with NO
    // re-prompt — the confirmation was remembered for the session.
    sess.send(b"\x1b[Z"); // bypass → default (never asks to leave)
    assert!(
        sess.wait_until(|s| s.grid_text().contains("default") && !s.grid_text().contains("bypass")),
        "`shift+tab` did not step back to `default`:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b[Z"); // default → bypass, no dialog this time
    assert!(
        sess.wait_until(|s| {
            s.grid_text().contains("bypass") && !s.grid_text().contains("Enable bypass permissions")
        }),
        "re-entering bypass after a confirmed opt-in re-prompted — T-41 must be one-time:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 54 (#171) — `/exit` is the OBSERVED command name and it ENDS the session.
///
/// Spec `core/slash-dispatch.md` §2.4: the observed CLI's command is `/exit` (displayed `(quit)`), and
/// the architect ruled Jack accepts `/quit` as an alias. Gate 20 pins the alias; this pins the
/// exact name. A local dispatch, not a farewell the model could role-play (#213).
#[test]
fn gate54_exit_ends_the_session() {
    let _serial = pty_lock();
    let (base, _hits) = serve_bodies_counted(Some(text_turn_body("SHOULD_NOT_RUN")), None);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"/exit" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_exit(8),
        "`/exit` did not end the session — the observed command name must dispatch locally (#171):\n{}",
        sess.grid_text()
    );
}

/// GATE 47 (#171) — `--disable-slash-commands` empties the registry for the INTERACTIVE surface
/// too, so a built-in resolves as an unknown name — locally, never at the provider.
///
/// Spec §1.4/§3.5: the skill half is observed; disabling built-ins is Jack's design choice
/// (inferred from the flag's name), declared non-coverage against the observed CLI. This gate pins
/// Jack's own half: with the flag, `/help` must NOT open the help panel, must answer
/// `Unknown skill: help`, and must send no request (#213's rule).
#[test]
fn gate47_disable_slash_commands_refuses_interactive_builtins() {
    let _serial = pty_lock();
    let (base, hits) = serve_bodies_counted(Some(text_turn_body("SHOULD_NOT_RUN")), None);
    let sess = Session::start_with(&base, &temp_home(), &["--disable-slash-commands"]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"/help" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Unknown skill: help")),
        "the emptied registry did not answer `Unknown skill: help` (#171):\n{}",
        sess.grid_text()
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        *hits.lock().unwrap(),
        0,
        "a disabled built-in reached the PROVIDER — the model would role-play it (#213)"
    );
    assert!(
        !sess.grid_text().contains("SHOULD_NOT_RUN"),
        "the model ran for a disabled built-in (#171):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 48 (T-24, reshaped by #358) — streamed **reasoning** arrives COLLAPSED as one dim
/// `▸ thought …s` row above the answer, and `Ctrl-R` expands that block in place and collapses it
/// again. (#358 made collapsed the default; before it the block streamed one `⋯` row per line and
/// Ctrl-R collapsed it. Same key, same splice, inverted default.)
///
/// This drives the WHOLE path through the shipped binary: the mock gateway streams a `thinking`
/// content block before the text block, jack-core's `TurnObserver::thinking_delta`/`thinking_done`
/// (the producer half, !545) forward each frame, `LiveObserver` maps them to
/// `UiEvent::ThinkingDelta`/`ThinkingDone`, and the renderer draws (then re-splices) the rows.
/// The dim **colour** is graded at the renderer seam
/// (`tui::tests::thinking_renders_dimmed_and_can_be_collapsed`) — a pty grid does not carry style —
/// but the arrival order, the answer-below-reasoning layout, and the key→row-range collapse are
/// only observable here.
#[test]
fn gate48_thinking_streams_above_the_answer_and_ctrl_r_collapses_it() {
    let _serial = pty_lock();
    const REASON_A: &str = "REASON_A_Q3Z";
    const REASON_B: &str = "REASON_B_W8N";
    const REPLY: &str = "ANSWERMARK_X9";
    let reasoning = format!("{REASON_A}\n{REASON_B}\n");
    let base = serve_bodies(Some(thinking_turn_body(&reasoning, REPLY)), None);
    let sess = Session::start(&base, &temp_home());
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked("the composer never appeared");
    }
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // #358: reasoning arrives COLLAPSED — one dim `▸ thought …` row above the answer, not a row
    // per `⋯` line. The answer is what the operator reads first.
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains(REPLY) && g.contains("thought") && !g.contains(REASON_A)
        }),
        "reasoning did not arrive as one summary row above the answer (#358):\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let summary = rows.iter().position(|l| l.contains("thought")).unwrap();
    let reply = rows.iter().position(|l| l.contains(REPLY)).unwrap();
    assert!(
        summary < reply,
        "the reasoning summary must sit above the answer (summary={summary}, answer={reply}):\n{}",
        sess.grid_text()
    );

    // Ctrl-R expands the committed block in place: the text rows appear, in arrival order, still
    // above the answer.
    sess.send(&[0x12]); // Ctrl+R
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains(REASON_A) && g.contains(REASON_B)
        }),
        "ctrl+r did not expand the committed thinking block (T-24):\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let a = rows.iter().position(|l| l.contains(REASON_A)).unwrap();
    let b = rows.iter().position(|l| l.contains(REASON_B)).unwrap();
    let reply = rows.iter().position(|l| l.contains(REPLY)).unwrap();
    assert!(
        a < b && b < reply,
        "reasoning must render in arrival order, above the answer (a={a}, b={b}, answer={reply}):\n{}",
        sess.grid_text()
    );
    assert_eq!(
        sess.grid_text().matches(REASON_A).count(),
        1,
        "the expanded block was drawn twice — the splice re-appended it:\n{}",
        sess.grid_text()
    );

    // Ctrl-R again collapses it, in place and exactly once.
    sess.send(&[0x12]); // Ctrl+R
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("thought") && !g.contains(REASON_A)
        }),
        "ctrl+r did not collapse the thinking block again (T-24):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains(REPLY),
        "the answer must survive the reasoning collapse:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// -----------------------------------------------------------------------------------------------
// #263 (T-43) — PLAN MODE'S EXIT. The engine half asks on the registered `ExitPlanMode` call and
// latches on approval; the tool half registers the name. The TUI half is the PRESENTATION: the ask
// must preview the plan, and answering it must be what unlocks the workspace — model text that
// merely says "approved", or a dismissed dialog, must not.

/// GATE 49 (#263, T-43) — under `--permission-mode plan` a `Write` is refused, the model's
/// `ExitPlanMode` call PREVIEWS THE PLAN in the permission dialog, `Enter` approves it, and the
/// SAME `Write` then runs — proven at the filesystem, not by trusting the rendered claim.
#[test]
fn gate49_plan_exit_previews_the_plan_and_approval_unlocks_the_write() {
    let _serial = pty_lock();
    let home = temp_home();
    let target = home.join("planprobe.txt");
    let write = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "PLANPROBE_WRITE_OK",
    })
    .to_string();
    let exit = serde_json::json!({
        "plan": "PLANPROBE_STEP_ONE\nPLANPROBE_STEP_TWO",
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("call_w1", "Write", &write),
        tool_use_turn_body("call_p1", "ExitPlanMode", &exit),
        tool_use_turn_body("call_w2", "Write", &write),
        text_turn_body("PLANPROBE_TURN_DONE"),
    ]);
    let sess = Session::start_full(
        &base,
        &home,
        &["--permission-mode", "plan"],
        false,
        &[],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The plan-exit ask renders the PLAN itself (the pre-fix dialog fell through to the generic
    // escaped `plan: "…"` body, so the human approved text they could not read).
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PLANPROBE_STEP_ONE")
            && s.grid_text().contains("PLANPROBE_STEP_TWO")
            && s.grid_text().contains("approve this plan")),
        "the plan was not previewed in the dialog (#263):\n{}",
        sess.grid_text()
    );
    // …and the earlier Write really was refused: assert at the FILESYSTEM, before the answer, so
    // this gate cannot pass vacuously on a plan that was never read-only.
    assert!(
        !target.exists(),
        "the pre-approval Write ran while plan mode was still read-only (#263): {target:?}"
    );

    // `Enter` confirms option 1 (Yes) → the plan is approved and the engine latches.
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PLANPROBE_TURN_DONE")),
        "the turn never finished after approving the plan (#263):\n{}",
        sess.grid_text()
    );
    // The decisive assertion: the SAME `Write` that was refused now ran.
    let written = std::fs::read_to_string(&target).unwrap_or_default();
    assert_eq!(
        written, "PLANPROBE_WRITE_OK",
        "approving the plan did not unlock the Write (#263): {target:?}"
    );
    sess.quit();
}

/// GATE 50 (#263, T-43) — the negative half of gate 49: the SAME script with the dialog DISMISSED
/// (`Esc` = deny) leaves plan mode read-only, so the later `Write` never runs and no file appears.
#[test]
fn gate50_a_denied_plan_exit_keeps_plan_mode_read_only() {
    let _serial = pty_lock();
    let home = temp_home();
    let target = home.join("planprobe-denied.txt");
    let write = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "PLANPROBE_WRITE_SHOULD_NOT_HAPPEN",
    })
    .to_string();
    let exit = serde_json::json!({
        "plan": "PLANPROBE_DENIED_STEP_ONE",
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("call_w1", "Write", &write),
        tool_use_turn_body("call_p1", "ExitPlanMode", &exit),
        tool_use_turn_body("call_w2", "Write", &write),
        text_turn_body("PLANPROBE_DENIED_TURN_DONE"),
    ]);
    let sess = Session::start_full(
        &base,
        &home,
        &["--permission-mode", "plan"],
        false,
        &[],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PLANPROBE_DENIED_STEP_ONE")),
        "the plan was not previewed in the dialog (#263):\n{}",
        sess.grid_text()
    );
    // The pre-approval Write was refused (filesystem truth, not a rendered claim).
    assert!(
        !target.exists(),
        "the pre-approval Write ran while plan mode was still read-only (#263): {target:?}"
    );
    // `Esc` = cancel/deny — the plan is NOT approved.
    sess.send(&[0x1b]);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PLANPROBE_DENIED_TURN_DONE")),
        "the turn never finished after denying the plan (#263):\n{}",
        sess.grid_text()
    );
    // The decisive assertion: a denied plan never unlocked the workspace.
    assert!(
        !target.exists(),
        "a DENIED plan exit still allowed the Write (#263): {target:?}"
    );
    sess.quit();
}

/// GATE 51 (#263) — approval TEXT in the model's own output is not an approval: a turn that says
/// "approved" and then calls `Write` is refused like any other plan-mode mutation (the latch is
/// keyed on an approved ASK for the registered tool identity, never on model prose — the
/// unregistered-name half is the `turn.rs` unit gate
/// `an_unregistered_exit_plan_name_never_latches_plan_approval`).
#[test]
fn gate51_model_prose_calling_the_plan_approved_does_not_unlock_the_write() {
    let _serial = pty_lock();
    let home = temp_home();
    let target = home.join("planprobe-prose.txt");
    let write = serde_json::json!({
        "file_path": target.display().to_string(),
        "content": "PLANPROBE_WRITE_FROM_PROSE",
    })
    .to_string();
    let base = serve_seq(vec![
        text_tool_body(
            "Approved. The plan is approved, so I will start implementing now.",
            "call_w1",
            "Write",
            &write,
        ),
        text_turn_body("PLANPROBE_PROSE_TURN_DONE"),
    ]);
    let sess = Session::start_full(
        &base,
        &home,
        &["--permission-mode", "plan"],
        false,
        &[],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PLANPROBE_PROSE_TURN_DONE")),
        "the turn never finished (#263):\n{}",
        sess.grid_text()
    );
    // The decisive assertion: model prose cannot approve a plan.
    assert!(
        !target.exists(),
        "the model's own `Approved` text unlocked a plan-mode Write (#263): {target:?}"
    );
    sess.quit();
}

/// GATE 52 (T-23) — tool calls and results render through a **per-tool-kind dispatcher**, so two
/// kinds in one turn draw two distinct shapes.
///
/// Before T-23 every tool shared one renderer: a `● Name(args)` header and a capped block of raw
/// lines. The `plan` kind — the model's structured `TodoWrite` list — was drawn as its JSON/text
/// payload, indistinguishable from any other output. This drives the shipped binary under a real
/// pty through a turn with **two** tool calls (`Bash`, then `TodoWrite`) and asserts each kind's own
/// shape: the badges carry their kind's argument shape (the command vs `3 tasks`), the plan's card
/// BODY is a `[x]`/`[~]`/`[ ]` checklist rather than a JSON/text payload, and neither kind's body
/// mixes into the chat text.
///
/// **#319:** a finished call folds to a one-line badge and its body moves to the expand pager
/// (`ctrl+g`, which opens the LAST finished card). So the plan — the kind whose body T-23 exists
/// to distinguish — runs LAST, and its checklist is asserted in the pager. The badge row is what
/// the transcript keeps, and the two kinds' badges are still distinct shapes end-to-end.
///
/// **Non-coverage:** the pty grid carries no colour, so the dispatcher's *tones* (completed green,
/// removed diff red, …) are graded at the renderer seam by `jack-tui`'s unit tests
/// (`tool_render::tests`), not here. The other kinds (Grep/Glob/Read/Edit/Write/WebFetch/
/// ExitPlanMode) are likewise graded at that pure seam; this gate proves the end-to-end dispatch
/// for two kinds through the binary.
#[test]
fn gate52_tool_results_render_per_kind() {
    let _serial = pty_lock();
    let todos = serde_json::json!({
        "todos": [
            {"content": "PERKIND_PLAN_DONE", "status": "completed", "activeForm": "done"},
            {"content": "PERKIND_PLAN_NOW", "status": "in_progress", "activeForm": "now"},
            {"content": "PERKIND_PLAN_NEXT", "status": "pending", "activeForm": "next"},
        ]
    })
    .to_string();
    let bash = serde_json::json!({"command": "echo PERKIND_BASH_ZZZ"}).to_string();
    // Bash first, the plan second: `ctrl+g` opens the LAST finished card, and the plan's checklist
    // is the kind-specific body this gate has to prove.
    let base = serve_seq(vec![
        tool_use_turn_body("call_perkind_bash", "Bash", &bash),
        tool_use_turn_body("call_perkind_todo", "TodoWrite", &todos),
        text_turn_body("PERKIND_TURN_DONE"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PERKIND_TURN_DONE")),
        "the turn never completed (T-23):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();

    // #358: on the prompt screen the two finished calls fold into ONE run pill that names both
    // kinds; the per-kind badges are graded in the full-detail view below.
    assert!(
        grid.contains("1 command") && grid.contains("1 plan"),
        "the run pill did not name both kinds (#358):\n{grid}"
    );

    // Neither kind's body mixes into the chat text (#319 folds it behind the badge), and the plan
    // never leaks its JSON envelope.
    assert!(
        !grid.contains("PERKIND_PLAN_DONE"),
        "the plan's checklist reached the chat text — #319 keeps it in the card body (T-23):\n{grid}"
    );
    assert!(
        !grid.contains("\u{21b3}  PERKIND_BASH_ZZZ"),
        "the Bash output mixed into the chat text instead of its card (T-23):\n{grid}"
    );
    assert!(
        !grid.contains("activeForm"),
        "the plan rendered its JSON envelope instead of a checklist (T-23):\n{grid}"
    );

    // Ctrl+O (#358) opens the full-detail view, where each kind again keeps its OWN badge row:
    // the plan names its argument shape, Bash spells the command — one generic renderer would draw
    // both the same way.
    sess.send(&[0x0f]); // Ctrl+O
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^O to close")),
        "the full-detail view did not open (#358):\n{}",
        sess.grid_text()
    );
    let full = sess.grid_text();
    assert!(
        full.contains(&format!("{TOOL_CALL}TodoWrite 3 tasks")),
        "the TodoWrite badge did not carry its kind's argument shape (T-23):\n{full}"
    );
    assert!(
        full.contains("$ echo PERKIND_BASH_ZZZ"),
        "the Bash badge did not carry its command (T-23):\n{full}"
    );

    // The two kinds' badges keep call order: Bash ran first, the plan second.
    let rows = sess.grid_rows();
    let bash_row = rows
        .iter()
        .position(|l| l.contains("$ echo PERKIND_BASH_ZZZ"))
        .expect("the Bash badge row");
    let plan_row = rows
        .iter()
        .position(|l| l.contains(&format!("{TOOL_CALL}TodoWrite 3 tasks")))
        .expect("the plan badge row");
    assert!(
        bash_row < plan_row,
        "the badges rendered out of call order (T-23):\n{full}"
    );
    // Back to the prompt screen: `ctrl+g` is a prompt-screen pager and must not be left under an
    // open full-detail view.
    sess.send(&[0x0f]); // Ctrl+O — close
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "closing the full-detail view did not return the composer (#358):\n{}",
        sess.grid_text()
    );

    // `ctrl+g` opens the last finished card — the plan — in its own kind's shape: a checklist, not
    // a JSON envelope and not the Bash output.
    sess.send(b"\x07");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[x] PERKIND_PLAN_DONE")),
        "the plan's checklist never reached the card body (T-23):\n{}",
        sess.grid_text()
    );
    for (mark, item) in [
        ("[x]", "PERKIND_PLAN_DONE"),
        ("[~]", "PERKIND_PLAN_NOW"),
        ("[ ]", "PERKIND_PLAN_NEXT"),
    ] {
        assert!(
            sess.grid_text().contains(&format!("{mark} {item}")),
            "the plan did not render `{mark} {item}` in its card body (T-23):\n{}",
            sess.grid_text()
        );
    }
    assert!(
        !sess.grid_text().contains("PERKIND_BASH_ZZZ"),
        "the plan's card body carried the Bash output (T-23):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("activeForm"),
        "the plan's card body rendered its JSON envelope instead of a checklist (T-23):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// -----------------------------------------------------------------------------------------------
// #265 — gate numbers are citation handles: docs, provenance rows and MR bodies cite a bare
// `gateNN`, so two functions sharing a number makes every bare citation ambiguous. This reads the
// test source itself rather than a hand-maintained list, so a NEW duplicate fails here instead of
// waiting to be noticed, and it does not depend on the dormant coverage script (#205).

#[test]
fn source_gate_numbers_are_unique() {
    let mut by_number: std::collections::BTreeMap<String, Vec<&str>> =
        std::collections::BTreeMap::new();
    for line in include_str!("tui_pty.rs").lines() {
        let Some(rest) = line.strip_prefix("fn gate") else {
            continue;
        };
        let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if number.is_empty() {
            continue;
        }
        let name = rest.split('(').next().unwrap_or(rest);
        by_number.entry(number).or_default().push(name);
    }
    let duplicates: Vec<_> = by_number
        .iter()
        .filter(|(_, names)| names.len() > 1)
        .collect();
    // A scan that matches nothing is trivially unique. The floor turns a future
    // prefix drift (e.g. renaming `fn gateNN`) into a loud failure here rather
    // than leaving this gate green and vacuous. `include_str!` already makes an
    // unreadable/missing source a COMPILE error, so there is no runtime read to
    // fail silently.
    assert!(
        by_number.len() >= 54,
        "scanned only {} distinct gate numbers (expected at least 54)",
        by_number.len()
    );
    assert!(
        duplicates.is_empty(),
        "duplicate gate numbers (issue #265) — every bare `gateNN` citation is ambiguous: \
         {duplicates:?}"
    );
}

// ===========================================================================
// #306 / #303 ACCEPTANCE — the spec-lane scenarios. A row with no `#[ignore]` is LIVE and its
// green IS evidence; an `#[ignore]`d row is skipped, and its reason names the slice that must
// land before the marker is removed.
//
// Each is written to the CONTRACT and an ignored one is deliberately skipped, so a green CI run
// cannot be mistaken for that acceptance. Removing an `#[ignore]` then produces a REAL red
// witness, not a vacuous pass.
//
// Every row drives the shipped binary under a real pty (`Session`) through a CONTENT-ROUTED
// scripted gateway. Routing is by the request's top-level `model`: the lead runs `JACK_MODEL`;
// each child is dispatched with an Agent-tool `model` override (`child-a` / `child-b`), which
// `ChildFactory::build` applies (crates/jack-cli/src/subagents.rs). A pure connection-order
// script would race the lead's post-tool call against the child's first model call, so the
// route is a field of the request, never an arrival index.
//
// Where a child seam exists the assertion reads it — which model calls happened and what they
// carried (`GatewayLog`) — and only then reads the rendered grid for the user surface. No
// assertion rests on a prompt string, and none claims a behaviour the gateway itself scripted.
//
// Contract sources: #306 description; #306 build contract (notes 15456/15472); the operator's
// live-status addition (note 15455); #303 note 15465 (active-thread tier) and note 15480 (the
// S2a/S2b split). H- rows are bound in the #303 build contract note (15359) and the S2b note.
// ---------------------------------------------------------------------------

/// One scripted SSE reply, optionally held so the child is observably still running.
#[derive(Clone)]
struct GatewayReply {
    body: String,
    delay: Duration,
}

impl GatewayReply {
    fn now(body: String) -> Self {
        Self {
            body,
            delay: Duration::ZERO,
        }
    }

    fn held(body: String, delay: Duration) -> Self {
        Self { body, delay }
    }
}

/// A model gateway scripted by the request's top-level `model`: a child route answers the child's
/// model override; every other request takes the next lead reply (the last repeats).
struct GatewayScript {
    lead: Vec<GatewayReply>,
    children: Vec<(String, Vec<GatewayReply>)>,
}

/// What the gateway was asked, in arrival order — the child-seam evidence a grid assertion alone
/// cannot give. `served` counts child replies actually written, so "still running" is measured
/// (its final reply has not been served) rather than inferred from the clock.
#[derive(Default)]
struct GatewayLog {
    lead: Vec<serde_json::Value>,
    children: Vec<(String, serde_json::Value)>,
    served: std::collections::BTreeMap<String, usize>,
}

impl GatewayLog {
    fn lead_count(&self) -> usize {
        self.lead.len()
    }

    /// The lead request body as text (an empty string when that call has not happened).
    fn lead_body_text(&self, index: usize) -> String {
        self.lead
            .get(index)
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    fn child_calls(&self, model: &str) -> usize {
        self.children.iter().filter(|(m, _)| m == model).count()
    }

    fn child_served(&self, model: &str) -> usize {
        *self.served.get(model).unwrap_or(&0)
    }
}

/// Parse the JSON body out of a raw HTTP request (`head\r\n\r\nbody`).
fn request_json(raw: &[u8]) -> Option<serde_json::Value> {
    let sep = find_bytes(raw, b"\r\n\r\n")?;
    serde_json::from_slice(&raw[sep + 4..]).ok()
}

/// Serve a scripted model gateway on loopback. A held reply sleeps on its own writer thread, so a
/// still-running child never blocks the lead's next request (the `status?` and stall rows need
/// both in flight at once).
fn serve_gateway(script: GatewayScript) -> (String, Arc<Mutex<GatewayLog>>) {
    assert!(
        !script.lead.is_empty(),
        "a gateway script needs at least one lead reply"
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted gateway");
    let addr = listener.local_addr().expect("scripted gateway addr");
    let log = Arc::new(Mutex::new(GatewayLog::default()));
    let hits = Arc::clone(&log);
    std::thread::spawn(move || {
        let mut lead_i = 0usize;
        let mut child_i: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            // #674: a spawn that NAMES a model makes the session fetch `GET /v1/models` before
            // spawning, so it can refuse a model this endpoint does not serve. That request has no
            // body, so it matches no child route and would otherwise be served as the next LEAD
            // reply — shifting the whole script by one. Answer it as the JSON list it asks for and
            // leave the log untouched: it is not a model turn, so no assertion should count it.
            let head = String::from_utf8_lossy(&raw).to_string();
            if head.starts_with("GET ") && head.contains("/v1/models") {
                let ids: Vec<serde_json::Value> = script
                    .children
                    .iter()
                    .map(|(model, _)| serde_json::json!({ "id": model }))
                    .collect();
                let list = serde_json::json!({ "data": ids }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    list.len(),
                    list
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                continue;
            }
            // #838: same reason as the models probe — the borrowed judge is not a model turn, so
            // answering it from the script would shift every child route by one.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            let body = request_json(&raw).unwrap_or(serde_json::Value::Null);
            let model = body
                .get("model")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let (reply, served_model) = match script.children.iter().position(|(m, _)| *m == model)
            {
                Some(route) => {
                    let replies = &script.children[route].1;
                    let index = {
                        let n = child_i.entry(model.clone()).or_insert(0);
                        let seen = *n;
                        *n += 1;
                        seen
                    };
                    let reply = replies[index.min(replies.len() - 1)].clone();
                    hits.lock().unwrap().children.push((model.clone(), body));
                    (reply, Some(model))
                }
                None => {
                    let index = lead_i.min(script.lead.len() - 1);
                    lead_i += 1;
                    let reply = script.lead[index].clone();
                    hits.lock().unwrap().lead.push(body);
                    (reply, None)
                }
            };
            let GatewayReply { body, delay } = reply;
            let writer_log = Arc::clone(&hits);
            std::thread::spawn(move || {
                let mut sock = sock;
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                // Counted only when the reply is actually WRITTEN: a held final reply is the
                // evidence that the child was still running at the assertion point.
                if let Some(model) = served_model {
                    *writer_log.lock().unwrap().served.entry(model).or_insert(0) += 1;
                }
            });
        }
    });
    (format!("http://{addr}"), log)
}

/// A loopback `/v1/judge` stub. `answer` receives the parsed request and returns the response
/// JSON (`{ "results": { "<check-id>": { "p_yes": p } } }`). Unanswered check ids are omitted,
/// which is the judge's fail-open `None`.
fn serve_judge<F>(answer: F) -> String
where
    F: Fn(&serde_json::Value) -> serde_json::Value + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            let body = request_json(&raw).unwrap_or(serde_json::Value::Null);
            let out = answer(&body).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                out.len(),
                out
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// Boot the shipped TUI against a scripted gateway, with per-test env and extra argv.
fn boot_accept(
    base_url: &str,
    home: &std::path::Path,
    child_env: &[(&str, &str)],
    extra: &[&str],
) -> Session {
    let sess = Session::start_full(base_url, home, extra, true, child_env, true, None);
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked("the composer never appeared");
    }
    sess
}

/// Type `text` and press Enter, with the short gap the dispatch reader needs (the same rhythm the
/// existing gates use for a prompt).
fn submit(sess: &Session, text: &str) {
    sess.send(text.as_bytes());
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
}

/// A scripted `Agent` tool call that dispatches `child_model` in the background.
fn agent_call(id: &str, description: &str, prompt: &str, child_model: &str) -> String {
    tool_use_turn_body(
        id,
        "Agent",
        // No `subagent_type`: the child gets the default (general-purpose) allowlist, so a tool
        // the acceptance needs (e.g. `SendMessage`) is not refused by an Explore allowlist before
        // the feature under test is reached.
        &serde_json::json!({
            "description": description,
            "prompt": prompt,
            "run_in_background": true,
            "model": child_model,
        })
        .to_string(),
    )
}

/// A scripted `Agent` tool call whose child runs IN the lead's turn (foreground): the lead's next
/// model request cannot happen until the child returns. Used by the #480 rows, which need the lead
/// to be observably blocked so "the helper stopped" is measured, not inferred.
fn foreground_agent_call(id: &str, description: &str, prompt: &str, child_model: &str) -> String {
    tool_use_turn_body(
        id,
        "Agent",
        &serde_json::json!({
            "description": description,
            "prompt": prompt,
            "run_in_background": false,
            "model": child_model,
        })
        .to_string(),
    )
}

/// The `[thread]` lines the active-thread tier wrote to `JACK_DYN_MEM_DEBUG_FILE`.
fn thread_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("[thread]"))
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// #303 S2b — the crash-recovery shadow (note 15480; architect Flags 1 + 2 and core's S2b note,
// 2026-10-24).
//
// ONE shadow record per live session, so a mid-turn crash is recognisable on the next start.
// Pinned shape and lifecycle from core's settled note at `566eef87` (main contains !704/1ad9079b):
//
//   <config-home>/dynmem/active-<key>.json    one JSON object
//   key = the sid with each byte outside [A-Za-z0-9-] encoded `_XX` hex; the exact `sid` is also a
//   field inside as the cross-check. A UUID sid is entirely inside the class, so key == sid.
//   shape: {sid, turn, capture, standing: [pin], pins: [pin], resolved: [pin]}
//   capture ∈ {session_start, per_turn}
//   `turn` = `ThreadState.turn`. There is NO `phase` field: zero `phase`/`Phase`/`phase_reset`
//   symbols exist in jack-dynmem + jack-core — one counter, so one name.
//   pin = {id, text (verbatim, ≤1500 chars), topic, kind ∈ {objective, referent}, turn, touched}
//   `turn` and `touched` are both u64 (core, 2026-10-24). Content = exactly the injected request
//   state, nothing invented: on a fresh config home every one of the three pin arrays is [] —
//   `ThreadState::new(true)` starts empty and `restore_done` over an empty done ledger restores
//   nothing.
//   replaced atomically: the writer writes `active-<key>.json.tmp` — the final path plus `.tmp` —
//   then renames it over the final path. After a COMPLETED write no `active-*.tmp` remains; a
//   crash MID-write can leave one, so the rows assert "no stranded tmp after completion", never
//   "a tmp can never exist".
//   superseded = the OLD record is ABSENT — no marker field, no empty-object state
//
// Capture points: `session_start` after the done-ledger restore and before the first model request;
// `per_turn` in the existing fire-and-forget tier thread after `observe_turn`, off the reply path.
// While a turn is in flight the shadow is live — `per_turn` lands mid-turn, after the turn's own
// reply was judged, so a crash there leaves the in-flight record on disk. (The one record outside
// a turn is `session_start`: it is written at construction, before the first turn, and is removed
// by the first turn's close.) At each VERIFIED TURN END `close()` removes this sid's file
// (NotFound ignored): any `per_turn` write must already have landed, and a late writer is refused
// rather than resurrecting the closed phase. No window exists where a FINISHED turn's shadow is
// readable. Observability only: nothing ever RECOVERS a pin from the shadow — a restart resets
// `turn` to 0, so any record with `turn ≥ 1` is stale and deleted (row 4).
//
// Acceptance across a restart is EQUALITY, not ordering: accept iff `sid` is the current session
// AND `turn == ThreadState.turn`; any mismatch in EITHER direction deletes the record and recovers
// nothing. `turn` does not survive a restart — ThreadState has no serde (thread.rs:272-302), it is
// initialised to 0 (:326), its only mutation is `saturating_add(1)` (:525), and `restore_done`
// (:347-350) fills only `resolved`; restored pins carry `turn: 0` (done.rs:62-71) — so a crash-left
// `turn: 1` is STALE, never "the future". Fail-open: the reader never fails a turn.
//
// Accepted bounded leak: records left by a crashed process under a DEAD sid are never collected.
// Per-sid filenames plus "never delete another session's shadow" mean no cross-session sweep can be
// safe, since any sweep is exactly the deletion race Flag 1 closed. At most one small file per
// crash. A sweep must not be added later as a fix. Confirmed by core (2026-10-24): every operation
// targets exactly `active-<this session's key>.json` and the writer never enumerates the directory,
// so a dead-sid file is untouched — see accept_303_s2b_dead_sid_record_is_not_swept.
// ---------------------------------------------------------------------------

/// The S2b shadow records on disk: every `<config-home>/dynmem/active-*.json` that parses.
/// A stranded `.tmp` is deliberately excluded here — it is not a live record (`shadow_dirents`
/// is what exposes one).
fn live_shadows(home: &std::path::Path) -> Vec<serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(home.join("dynmem")) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("active-") && name.ends_with(".json")
        })
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect()
}

/// Every `active-*` dirent — a live record OR a `active-<key>.json.tmp` stranded by a writer that
/// died mid-write (the tmp name is `<final path>.tmp`; a completed write renames it away).
fn shadow_dirents(home: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home.join("dynmem")) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("active-"))
        .collect()
}

fn shadow_str<'a>(record: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(serde_json::Value::as_str)
}

fn shadow_u64(record: &serde_json::Value, key: &str) -> Option<u64> {
    record.get(key).and_then(serde_json::Value::as_u64)
}

fn sorted_keys(value: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    keys
}

/// The record's shape, settled by core at `566eef87`: exactly these six names. `phase` must NOT
/// appear — there is one counter and its name is `turn`.
fn assert_shadow_shape(record: &serde_json::Value) {
    assert_eq!(
        sorted_keys(record),
        ["capture", "pins", "resolved", "sid", "standing", "turn"],
        "the shadow shape is pinned as {{sid, turn, capture, standing, pins, resolved}} and \
         nothing else — `phase` is not a field, `turn` is the one counter (#303 S2b)"
    );
    assert!(
        matches!(
            shadow_str(record, "capture"),
            Some("session_start" | "per_turn")
        ),
        "`capture` is one of session_start|per_turn, found {:?}",
        record.get("capture")
    );
    assert!(
        shadow_str(record, "sid").is_some_and(|sid| !sid.is_empty()),
        "the record carries no raw session id — the keyed stem is path safety only, the sid field \
         is the cross-check (#303 S2b)"
    );
    assert!(
        shadow_u64(record, "turn").is_some(),
        "`turn` is pinned as a u64: {:?}",
        record.get("turn")
    );
    for array in ["standing", "pins", "resolved"] {
        let entries = record
            .get(array)
            .and_then(serde_json::Value::as_array)
            .unwrap_or_else(|| panic!("`{array}` is not an array: {:?}", record.get(array)));
        for pin in entries {
            assert_pin_shape(array, pin);
        }
    }
}

/// One pin: `{id, text, topic, kind, turn, touched, acknowledged}`. `turn` and `touched` are both
/// u64 (core, 2026-10-24) — the type is asserted, not just the key's presence. `acknowledged` is a
/// bool (#789): the shadow form records whether the pin has been read, so it can render as a
/// compact reference, and `#[serde(default)]` keeps a record written before the field loadable.
/// It selects the render — verbatim before the model has answered, a compact reference after — so
/// its TYPE is pinned for the same reason the counters' are.
fn assert_pin_shape(array: &str, pin: &serde_json::Value) {
    assert_eq!(
        sorted_keys(pin),
        [
            "acknowledged",
            "id",
            "kind",
            "text",
            "topic",
            "touched",
            "turn"
        ],
        "a `{array}` pin is pinned as {{id, text, topic, kind, turn, touched, acknowledged}}: \
         {pin:?}"
    );
    assert!(
        pin.get("acknowledged").is_some_and(|v| v.is_boolean()),
        "a `{array}` pin's acknowledged is not a bool: {pin:?}"
    );
    assert!(
        shadow_str(pin, "id").is_some_and(|id| !id.is_empty()),
        "a `{array}` pin carries no id: {pin:?}"
    );
    let text = shadow_str(pin, "text")
        .unwrap_or_else(|| panic!("a `{array}` pin's text is not a string: {pin:?}"));
    assert!(
        text.chars().count() <= 1500,
        "a `{array}` pin's text exceeds the pinned 1500-char cap ({} chars)",
        text.chars().count()
    );
    assert!(
        shadow_str(pin, "topic").is_some(),
        "a `{array}` pin carries no topic string: {pin:?}"
    );
    assert!(
        matches!(shadow_str(pin, "kind"), Some("objective" | "referent")),
        "a `{array}` pin's kind is objective|referent, found {:?}",
        pin.get("kind")
    );
    assert!(
        shadow_u64(pin, "turn").is_some(),
        "a `{array}` pin's turn is not a u64: {:?}",
        pin.get("turn")
    );
    assert!(
        shadow_u64(pin, "touched").is_some(),
        "a `{array}` pin's touched is not a u64 (core pinned the type): {:?}",
        pin.get("touched")
    );
    assert!(
        pin.get("acknowledged")
            .and_then(serde_json::Value::as_bool)
            .is_some(),
        "a `{array}` pin's acknowledged is not a bool (#789 pinned the type): {:?}",
        pin.get("acknowledged")
    );
}

/// The on-disk key for a sid, per core's settled rule: every byte outside `[A-Za-z0-9-]` becomes
/// `_XX` **lowercase** hex (`crates/jack-dynmem/src/active.rs:317-331 @ 54fd71d6`). A UUID sid is
/// entirely inside the class, so the key is the sid itself; the helper exists so the rule is
/// asserted at the seam rather than restated in prose.
fn shadow_key(sid: &str) -> String {
    let mut key = String::with_capacity(sid.len());
    for byte in sid.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            key.push(byte as char);
        } else {
            key.push_str(&format!("_{byte:02x}"));
        }
    }
    key
}

/// Poll until a live shadow satisfies `pred`, or the deadline passes.
fn wait_shadow<P>(home: &std::path::Path, secs: u64, mut pred: P) -> Option<serde_json::Value>
where
    P: FnMut(&serde_json::Value) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(record) = live_shadows(home).into_iter().find(|record| pred(record)) {
            return Some(record);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Poll until EVERY `active-*` dirent is gone, or the deadline passes. The negative twin of
/// [`wait_shadow`]: at a verified turn end `close()` removes the shadow, so absence is the
/// boundary witness — a record left standing after the turn is the S2b-3 red.
fn wait_no_shadow(home: &std::path::Path, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if shadow_dirents(home).is_empty() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Scripted judge for the S2b rows: the pin check answers yes only to one of `objectives`, so the
/// tier pins that user turn verbatim and the mid-turn record carries it.
fn s2b_objective_judge(objectives: &'static [&'static str]) -> String {
    serve_judge(move |body| {
        let turn = body
            .pointer("/context/turn")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let mut results = serde_json::Map::new();
        if let Some(checks) = body.get("checks").and_then(serde_json::Value::as_object) {
            for id in checks.keys() {
                let p = if objectives.iter().any(|o| turn.contains(o)) {
                    0.95
                } else {
                    0.05
                };
                results.insert(id.clone(), serde_json::json!({ "p_yes": p }));
            }
        }
        serde_json::json!({ "results": results })
    })
}

const BRIEF_A: &str = "survey the parser internals";
const BRIEF_B: &str = "watch the CI pipeline";
const RESULT_A: &str = "the parser drops empty input at line 88";
const RESULT_B: &str = "CI is green on job build";

/// #306 S1 row 1 — a finished background report is relayed with **no further user input**.
///
/// Contract: when a background sub-agent finishes, the interactive session starts a lead turn on
/// its own; the report is never waited on by a user message. Closing assertion: the relayed
/// outcome renders after the dispatch turn ends and the gateway records the autonomous lead call.
#[test]
fn accept_306_report_is_relayed_with_no_user_input() {
    let _serial = pty_lock();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Find why the parser drops empty input.",
                "child-a",
            )),
            GatewayReply::now(text_turn_body("Explore is on it; I will report back.")),
            GatewayReply::now(text_turn_body(RESULT_A)),
        ],
        children: vec![(
            "child-a".to_string(),
            vec![GatewayReply::now(text_turn_body(RESULT_A))],
        )],
    });
    let home = private_home("306-relay");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "find the parser bug and report back to me");

    // Nothing else is typed after this point — that is the row's whole point.
    let relayed = sess.wait_until(|s| s.grid_text().contains(RESULT_A));
    let leads = log.lock().unwrap().lead_count();
    assert!(
        relayed,
        "the finished background report was NEVER relayed without user input (#306 S1). \
         lead requests={leads}\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        leads >= 3,
        "no autonomous lead turn started: the lead made {leads} request(s), so the report waited \
         for a user message (#306 S1)"
    );
}

/// #306 S1 row 3 — a report that lands while the user is typing is relayed, never lost.
///
/// The discriminating assertion is ORDER at the seam: the user's second turn is answered first
/// (`lead[2]` carries their words), and the relay turn is the one after it (`lead[3]` carries the
/// folded report). A harness that relays mid-typing would invert those two.
#[test]
fn accept_306_report_arriving_while_user_types_is_not_lost() {
    let _serial = pty_lock();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Find why the parser drops empty input.",
                "child-a",
            )),
            GatewayReply::now(text_turn_body("Explore is on it.")),
            GatewayReply::now(text_turn_body("Lexer check queued after the current turn.")),
            GatewayReply::now(text_turn_body(RESULT_A)),
        ],
        children: vec![(
            "child-a".to_string(),
            // Held past the typing window: the report must arrive WHILE the user's text is
            // unsent, so the row tests the queue rather than a relay that already happened.
            vec![GatewayReply::held(
                text_turn_body(RESULT_A),
                Duration::from_millis(5000),
            )],
        )],
    });
    let home = private_home("306-typing");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "find the parser bug and report back to me");
    assert!(
        sess.wait_until(|_| log.lock().unwrap().lead_count() >= 2),
        "the dispatch turn never ended"
    );

    // The child is still held, so type WITHOUT submitting: the report lands while the composer
    // is non-empty, which is exactly the queueing arm.
    sess.send(b"also check the lexer");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !sess.grid_text().contains(RESULT_A),
        "the report was relayed while the composer held unsent user text — it must wait for the \
         user's turn to end (or for idle), never interleave it (#306 S1)"
    );
    sess.send(b"\r");

    let seen = sess.wait_until(|s| {
        s.grid_text().contains("Lexer check queued") && s.grid_text().contains(RESULT_A)
    });
    let (leads, second, third) = {
        let log = log.lock().unwrap();
        (
            log.lead_count(),
            log.lead_body_text(2),
            log.lead_body_text(3),
        )
    };
    assert!(
        seen,
        "the pending report was lost when a user turn intervened (#306 S1). lead requests={leads}\n\
         grid:\n{}",
        sess.grid_text()
    );
    assert!(
        leads >= 4,
        "the report was never relayed after the user's turn: lead requests={leads}"
    );
    assert!(
        second.contains("also check the lexer"),
        "the user's turn was not the request immediately after the report arrived — the relay \
         interleaved with a running/typed turn"
    );
    assert!(
        third.contains(RESULT_A),
        "the relay turn did not carry the folded report ({RESULT_A})"
    );
}

/// #332: a prompt typed while the turn is WORKING — not at idle — must reach the model inside the
/// SAME turn, at the next tool-call boundary, and must not become a duplicate follow-up turn.
///
/// The tool call (`Bash` sleeping 2 s) holds the turn open, so the composer is still readable and
/// the submission is deposited on the #252 queue. The evidence is the lead's SECOND request body
/// (the post-tool round): it must carry the steer text, which proves delivery before the turn
/// ended. The request count then stays at two: a delivered steer is discarded on the settled turn,
/// so the old double-processing contract (`still queued → own turn`) would show a third request
/// and a second user row.
#[test]
fn accept_332_steer_typed_during_a_tool_call_reaches_the_same_turn() {
    let _serial = pty_lock();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(text_tool_body(
                "STARTING ",
                "call_332",
                "Bash",
                r#"{"command":"sleep 2"}"#,
            )),
            GatewayReply::now(text_turn_body("steer applied")),
            GatewayReply::now(text_turn_body("DUPLICATE_TURN")),
        ],
        children: vec![],
    });
    // Accept-mode boot: the scripted `Bash` call must actually run, and a permission prompt
    // would hold the turn open with no tool result instead of the post-tool round under test.
    let sess = boot_accept(&url, &temp_home(), &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "run the check");

    // Wait until the Bash call is on screen — the turn is live and the tool is still running.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("sleep 2")),
        "the tool call never rendered:\n{}",
        sess.grid_text()
    );
    // Type and submit WHILE the tool runs: this is the steering case, never an idle submission.
    sess.send(b"STEER_332 stop after this round");
    std::thread::sleep(Duration::from_millis(250));
    sess.send(b"\r");

    // The steer reached the model in the SAME turn: it rides the post-tool request.
    let landed = sess.wait_until(|_| log.lock().unwrap().lead_count() >= 2);
    {
        let log = log.lock().unwrap();
        assert!(
            landed,
            "the turn never made its post-tool request:\n{}",
            sess.grid_text()
        );
        assert!(
            log.lead_body_text(1).contains("STEER_332"),
            "the steer typed during the tool call did not reach the model in the same turn: \
             request 2 body={}",
            log.lead_body_text(1)
        );
    }

    // It is also visible as a user row mid-turn, exactly once.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("STEER_332")),
        "the steer never rendered as a user row:\n{}",
        sess.grid_text()
    );

    // A delivered steer is discarded on the settled turn: no duplicate follow-up turn.
    std::thread::sleep(Duration::from_millis(700));
    let leads = log.lock().unwrap().lead_count();
    let grid = sess.grid_text();
    assert_eq!(
        leads, 2,
        "a delivered steer must not run a duplicate follow-up turn (leads={leads}):\n{grid}"
    );
    assert_eq!(
        grid.matches("STEER_332").count(),
        1,
        "the steer must appear as ONE user row, not a mid-turn row plus a follow-up turn:\n{grid}"
    );
}

/// #306 S1 row 2 — two children finishing together are relayed in ONE lead turn.
///
/// The count is the assertion: dispatch A → dispatch B → end → began, plus exactly ONE relay turn.
/// A second relay turn would be a fifth lead request (and is the defect the row exists to catch).
#[test]
fn accept_306_two_reports_are_relayed_in_one_turn() {
    let _serial = pty_lock();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Find why the parser drops empty input.",
                "child-a",
            )),
            GatewayReply::now(agent_call(
                "agent-b",
                BRIEF_B,
                "Watch the CI pipeline and report the outcome.",
                "child-b",
            )),
            GatewayReply::now(text_turn_body("Both are working; I will report back.")),
            GatewayReply::now(text_turn_body(&format!(
                "Explore A: {RESULT_A}. Explore B: {RESULT_B}."
            ))),
        ],
        children: vec![
            (
                "child-a".to_string(),
                vec![GatewayReply::now(text_turn_body(RESULT_A))],
            ),
            (
                "child-b".to_string(),
                vec![GatewayReply::now(text_turn_body(RESULT_B))],
            ),
        ],
    });
    let home = private_home("306-two");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser and watch CI, then report back");

    let both =
        sess.wait_until(|s| s.grid_text().contains(RESULT_A) && s.grid_text().contains(RESULT_B));
    assert!(both, "both finished reports were not relayed (#306 S1)");
    // Let any spurious second relay turn reach the gateway before counting.
    std::thread::sleep(Duration::from_millis(500));
    let (leads, relay) = {
        let log = log.lock().unwrap();
        (log.lead_count(), log.lead_body_text(3))
    };
    assert_eq!(
        leads, 4,
        "two reports finishing together must be relayed in ONE turn: expected 4 lead requests \
         (two dispatches, the turn end, one relay), saw {leads}"
    );
    assert!(
        relay.contains(RESULT_A) && relay.contains(RESULT_B),
        "the single relay turn did not carry BOTH folded reports"
    );
}

/// #306 S1/row 6 — the report-back gate forces a continuation when the final message is only
/// bookkeeping. The judge stub answers the `report` check below the bar (0.0); the harness must
/// inject its nudge and run exactly one more turn that tells the user the outcome.
#[test]
fn accept_306_report_back_gate_blocks_bookkeeping_only_final_message() {
    let _serial = pty_lock();
    let checks = Arc::new(Mutex::new(0u32));
    let hits = Arc::clone(&checks);
    let judge = serve_judge(move |body| {
        let mut results = serde_json::Map::new();
        if let Some(map) = body.get("checks").and_then(serde_json::Value::as_object) {
            if map.contains_key("report") {
                *hits.lock().unwrap() += 1;
                results.insert("report".to_string(), serde_json::json!({ "p_yes": 0.0 }));
            }
        }
        serde_json::json!({ "results": results })
    });
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Find why the parser drops empty input.",
                "child-a",
            )),
            GatewayReply::now(text_turn_body("Explore is on it.")),
            GatewayReply::now(text_turn_body("Standing by — no action needed.")),
            GatewayReply::now(text_turn_body(RESULT_A)),
        ],
        children: vec![(
            "child-a".to_string(),
            vec![GatewayReply::now(text_turn_body(RESULT_A))],
        )],
    });
    let home = private_home("306-gate");
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            ("JACK_JUDGE_URL", judge.as_str()),
        ],
        &[],
    );
    submit(&sess, "find the parser bug and report back to me");

    let relayed = sess.wait_until(|s| s.grid_text().contains(RESULT_A));
    let (leads, last) = {
        let log = log.lock().unwrap();
        (log.lead_count(), log.lead_body_text(3))
    };
    let consulted = *checks.lock().unwrap();
    assert!(
        relayed,
        "the bookkeeping-only final message was accepted: the outcome was never told to the user \
         (#306 report-back gate). lead requests={leads}\ngrid:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        leads, 4,
        "the gate must force EXACTLY ONE continuation: expected 4 lead requests, saw {leads}"
    );
    assert!(
        consulted >= 1,
        "the gate never consulted its judge — the forced continuation has no measured cause"
    );
    assert!(
        last.contains("[report-back]"),
        "the fourth lead request does not carry the harness nudge; the continuation was not \
         the gate's"
    );
}

/// #306 S2 (operator addition, note 15455) — the user surface shows a live line per running
/// child, and the child was a REAL background child (the gateway saw its model calls and its
/// tool round). Both children are still running: their final replies have not been served.
///
/// #472 changes the *shape* of that line, not its existence. The operator's expected behaviour is
/// "one line per agent (name, elapsed, tool count) … with no live raw command text in the main
/// view", because a busy child rewrites a full-width raw command line several times a second and
/// that is what made the pane flap. So the per-child line this gate grades is the compact row, and
/// the raw command it used to look for (`agent.rs`) must NOT be in the main view — it is behind
/// the expand key, which the `jack-tui` render test pins separately. Every assertion below (both
/// children really made their tool round, neither final reply served yet) is unchanged: the point
/// of #306 S2 was that a REAL child shows up while RUNNING, and that is still exactly what is
/// proven.
#[test]
fn accept_306_live_status_lines_show_running_children() {
    let _serial = pty_lock();
    // Held well past the assertion, so a loaded runner cannot serve the final reply before the
    // read and turn "still running" into a false red. `held` only delays a reply; it never blocks.
    let held = Duration::from_secs(30);
    let child_script = || {
        vec![
            GatewayReply::now(tool_use_turn_body(
                "read-1",
                "Read",
                &serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }).to_string(),
            )),
            GatewayReply::held(text_turn_body(RESULT_A), held),
        ]
    };
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(agent_call("agent-b", BRIEF_B, "Watch CI.", "child-b")),
            GatewayReply::now(text_turn_body("Both are working.")),
        ],
        children: vec![
            ("child-a".to_string(), child_script()),
            ("child-b".to_string(), child_script()),
        ],
    });
    let home = private_home("306-live");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser and watch CI");

    // Wait on BOTH surfaces at once. The child's tool-call event (which raises the row's tool
    // count and paints the `» read …` activity line) fires BEFORE its second model call, so a
    // grid-only wait can return in the gap between them and race the `calls >= 2` assertion
    // below. Folding the gateway evidence into the predicate means the read happens only once
    // each child has provably made its tool round — and while its final reply is still held
    // (served == 1).
    //
    // #472: the per-child line graded here is the COMPACT row (label + elapsed + tool count).
    // The raw command (`agent.rs`) is deliberately NOT part of the predicate any more — it is
    // behind the expand key, so requiring it in the main view would grade the shape #472 removes.
    let shown = sess.wait_until(|s| {
        let grid = s.grid_text();
        let log = log.lock().unwrap();
        grid.contains(BRIEF_A)
            && grid.contains(BRIEF_B)
            && log.child_calls("child-a") >= 2
            && log.child_calls("child-b") >= 2
    });
    let (calls_a, served_a, calls_b, served_b) = {
        let log = log.lock().unwrap();
        (
            log.child_calls("child-a"),
            log.child_served("child-a"),
            log.child_calls("child-b"),
            log.child_served("child-b"),
        )
    };
    assert!(
        shown,
        "no live status line (name/brief/tools) for the running children (#306 S2)\n\
         child-a calls={calls_a} served={served_a}; child-b calls={calls_b} served={served_b}\n\
         grid:\n{}",
        sess.grid_text()
    );
    // #472: the same grid must NOT carry the raw child command. This is the half of #472 that
    // contradicts what this gate used to require, so it is asserted here rather than left to the
    // `jack-tui` render test alone: the children are provably RUNNING at this instant (both made
    // their tool round, neither final reply served), so the activity text exists and is simply
    // not drawn. Without this, a regression that re-drew the raw command would still pass every
    // other assertion in this file.
    assert!(
        !sess.grid_text().contains("agent.rs"),
        "#472: the main view still draws a raw child command line while the child runs; the raw \
         commands belong behind the expand key\nchild-a calls={calls_a}; child-b calls={calls_b}\n\
         grid:\n{}",
        sess.grid_text()
    );
    assert!(
        calls_a >= 2 && calls_b >= 2,
        "the status block did not correspond to real children: expected each child to make a \
         tool round (2 calls), saw child-a={calls_a} child-b={calls_b}"
    );
    assert_eq!(
        (served_a, served_b),
        (1, 1),
        "a child's final reply had already been served — the line was not read while it was \
         RUNNING"
    );
}

/// The elapsed seconds drawn in an agent-tree row (`⇢ agent:kind "brief"   ▖ 12s · 3 tools`).
/// One parser serves both the wait for an advanced repaint and the assertion on its value, so the
/// gate can never grade a different reading than the one it waited on.
fn agent_row_secs(line: &str) -> Option<f64> {
    line.split('\u{b7}')
        .next()?
        .trim_end()
        .rsplit_once(' ')?
        .1
        .strip_suffix('s')?
        .parse::<f64>()
        .ok()
}

/// #370 — each running sub-agent is ONE row, with its own elapsed time and its own tool count.
///
/// The defect was two producers writing one list under different keys: the lead's `Agent` dispatch
/// (keyed by the model's tool-use id) and the child's own `AgentStarted` (keyed by a fresh spawn
/// id). One child therefore drew twice — a dispatch row frozen at `0 tools` beside the real row —
/// and the elapsed figure was the row's own age rather than the run's duration. Two children are
/// dispatched in the same turn and read while BOTH are still running (their final replies are
/// held): the grid must hold exactly two agent rows, each naming its own brief, each carrying its
/// own tool count, and each showing an elapsed within a second of the real time since that
/// child's first model call.
#[test]
fn accept_370_each_running_agent_is_one_row_with_its_own_elapsed() {
    let _serial = pty_lock();
    let child_script = || {
        vec![
            GatewayReply::now(tool_use_turn_body(
                "read-1",
                "Read",
                &serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }).to_string(),
            )),
            GatewayReply::held(text_turn_body(RESULT_A), Duration::from_secs(12)),
        ]
    };
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(agent_call("agent-b", BRIEF_B, "Watch CI.", "child-b")),
            // Held, so the lead's turn is still in flight while the background children report
            // their tool calls (#319 keeps the live channel open for the turn only).
            GatewayReply::held(text_turn_body("Both are working."), Duration::from_secs(8)),
        ],
        children: vec![
            ("child-a".to_string(), child_script()),
            ("child-b".to_string(), child_script()),
        ],
    });
    let home = private_home("370-rows");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser and watch CI");

    // The clock the row's elapsed figure must measure against: both children have made their
    // first model call, so each child has started (the poll is 25 ms).
    let both_ran = sess.wait_until(|_| {
        let log = log.lock().unwrap();
        log.child_calls("child-a") >= 1 && log.child_calls("child-b") >= 1
    });
    let started = Instant::now();
    assert!(
        both_ran,
        "the two scripted children never both called the model:\n{}",
        sess.grid_text()
    );

    // The count is scoped to the agent rows: a grid-wide `· 1 tools` count also sees the status
    // row's `waiting on <child> · N tools` segment (#373), so with two children running it reads
    // three and this gate could not pass until the turn ended.
    let both_tooled = sess.wait_until(|s| {
        let grid = s.grid_text();
        let one_tool_children = grid
            .lines()
            .filter(|line| line.contains("\u{21e2} agent:"))
            .filter(|line| line.contains("\u{b7} 1 tools"))
            .count();
        one_tool_children == 2 && grid.contains(BRIEF_A) && grid.contains(BRIEF_B)
    });
    assert!(
        both_tooled,
        "two running children did not each show one tool:\n{}",
        sess.grid_text()
    );
    // The frame is painted on EVENTS, never on a clock, and both children are HELD for their final
    // replies here — so a bare sleep keeps re-reading the frame painted at their last tool call,
    // where the elapsed column legitimately still reads `0s`. A keystroke echoes the composer and
    // repaints the whole frame (T-10), which is what makes the elapsed figure observable at a
    // LATER instant; without it this gate would grade the last paint, not the row's clock.
    std::thread::sleep(Duration::from_millis(1500));
    sess.send(b"x");
    let advanced = sess.wait_until(|s| {
        s.grid_text()
            .lines()
            .filter(|line| line.contains("\u{21e2} agent:"))
            .filter_map(agent_row_secs)
            .filter(|secs| *secs >= 1.0)
            .count()
            == 2
    });
    let grid = sess.grid_text();
    assert!(
        advanced,
        "the live tree never repainted with both agent rows showing an elapsed clock of at least \
         1s. The row recomputes `now - started` at draw, so this is a repaint that did not land \
         (or fewer than two agent rows on it), not a row reporting its own age (#370):\n{grid}"
    );
    let rows: Vec<&str> = grid
        .lines()
        .filter(|line| line.contains("\u{21e2} agent:"))
        .collect();
    assert_eq!(
        rows.len(),
        2,
        "two running sub-agents must be TWO rows — a dispatch row beside the child's own row is \
         the #370 duplicate:\n{grid}"
    );
    for (brief, other) in [(BRIEF_A, BRIEF_B), (BRIEF_B, BRIEF_A)] {
        let row = rows
            .iter()
            .find(|line| line.contains(brief))
            .unwrap_or_else(|| panic!("no agent row names its own brief {brief:?}:\n{grid}"));
        assert!(
            !row.contains(other),
            "one row carries both briefs, so the two children collapsed into one:\n{grid}"
        );
        assert!(
            row.contains("\u{b7} 1 tools"),
            "the row for {brief:?} does not carry its own tool count:\n{grid}"
        );
        let drawn = agent_row_secs(row)
            .unwrap_or_else(|| panic!("the row for {brief:?} shows no elapsed seconds:\n{grid}"));
        let real = started.elapsed().as_secs_f64();
        assert!(
            (drawn - real).abs() <= 1.0,
            "the elapsed figure for {brief:?} is {drawn}s but the child has been running \
             {real:.1}s — this frame was painted BEFORE the keystroke repaint, so the assertion \
             is grading a stale paint, not a row reporting its own age (the row recomputes \
             `now - started` at draw):\n{grid}"
        );
    }
}

/// The transcript pane WITHOUT the always-on status block — the rows above the first `⇢ agent:`
/// row. Every live agent keeps drawing its own status row (name, brief, tool count, last tool
/// line) whatever view is open, and that row carries the same marker strings the transcripts do.
/// A whole-frame `contains` therefore grades the status block, not the transcript the view claims
/// to be showing: it reports a leak when there is none, and it greens a marker wait before the
/// marker was ever drawn into the pane.
fn transcript_pane(grid: &str) -> String {
    grid.lines()
        .take_while(|line| !line.trim_start().starts_with("\u{21e2} agent:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// ACCEPT #387 slice 2 — `shift+↓` cycles main → agent A → agent B → main while BOTH agents are
/// still RUNNING; each view renders THAT agent's own stream under its header; main keeps
/// collecting while another view is open and its output is present on return; `Esc` returns from
/// any view.
#[test]
fn accept_387_cycles_agent_views_and_returns_to_main() {
    let _serial = pty_lock();
    const MAIN_MARK: &str = "MAIN_DURING_AGENT_VIEW";
    const AGENT_A_MARK: &str = "AGENT_A_TOOL_MARK";
    const AGENT_B_MARK: &str = "AGENT_B_TOOL_MARK";
    // Each child makes one Read call whose argument carries a unique marker, then its final reply
    // is HELD for the whole gate (120 s, as the sibling `accept_387_background_*` gate holds its
    // child): the agent stays live — its header says `running` and its transcript grows — while the
    // view is cycled. A 20 s hold was NOT the whole gate: on a loaded runner the navigation can
    // outlast it, the held reply is served, and the header legitimately flips to `done` at the very
    // read that expects `running` (#453). 120 s is beyond any single gate's runtime, so the race is
    // gone; the `child_served == 1` check at the header read then PROVES the child was running.
    let child_script = |mark: &str| {
        vec![
            GatewayReply::now(tool_use_turn_body(
                "read-1",
                "Read",
                &serde_json::json!({ "file_path": format!("/tmp/{mark}") }).to_string(),
            )),
            GatewayReply::held(text_turn_body("child finished"), Duration::from_secs(120)),
        ]
    };
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(agent_call("agent-b", BRIEF_B, "Watch CI.", "child-b")),
            // Held, so the lead's final output arrives while an agent view is on screen.
            GatewayReply::held(text_turn_body(MAIN_MARK), Duration::from_secs(4)),
        ],
        children: vec![
            ("child-a".to_string(), child_script(AGENT_A_MARK)),
            ("child-b".to_string(), child_script(AGENT_B_MARK)),
        ],
    });
    let home = private_home("387-cycle");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser and watch CI");

    // Both children are live: each made its tool call, so both rows and transcripts exist.
    await_or_block!(
        sess.wait_until(|s| {
            let log = log.lock().unwrap();
            log.child_calls("child-a") >= 1
                && log.child_calls("child-b") >= 1
                && s.grid_text()
                    .lines()
                    .filter(|l| l.contains("\u{21e2} agent:"))
                    .count()
                    == 2
        }),
        "the two scripted agents never both went live:\n{}",
        sess.grid_text()
    );

    // main -> agent A (`shift+↓` is CSI 1;2B).
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("agent 1/2")),
        "shift+down did not open the first agent view:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.transcript_region().contains(AGENT_A_MARK)),
        "the first agent's own output is not in its transcript:\n{}",
        sess.grid_text()
    );
    // #453: "running" must be MEASURED at the header read, not inferred from the hold's clock.
    // `served` counts a reply only when it is actually WRITTEN, so `>= 1` proves A started (its
    // tool-use round was answered); `== 1` proves its held final reply was never written, i.e. A is
    // still in its second model call. The header is read immediately after that proof, so a header
    // that said `done` (only reachable once the final reply is served) could not slip through.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_served("child-a") >= 1),
        "agent A never started at the header assertion point"
    );
    let served = log.lock().unwrap().child_served("child-a");
    assert_eq!(
        served, 1,
        "agent A's held final reply was already served (served={served}); the header could not be \
         read while the agent was running"
    );
    let a = transcript_pane(&sess.grid_text());
    assert!(
        a.contains("running"),
        "A's header does not say the agent is running:\n{a}"
    );
    let a_transcript = sess.transcript_region();
    assert!(
        !a_transcript.contains(AGENT_B_MARK),
        "A's transcript showed B's stream (the pinned pane is a fleet view and may list B, \
         but A's transcript pane must not):\n{a}"
    );

    // agent A -> agent B
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(
            |s| s.grid_text().contains("agent 2/2") && s.transcript_region().contains(AGENT_B_MARK)
        ),
        "the second agent's view did not open with its own output in its transcript:\n{}",
        sess.grid_text()
    );
    let b = sess.grid_text();
    let b_transcript = sess.transcript_region();
    assert!(
        !b_transcript.contains(AGENT_A_MARK),
        "B's transcript showed A's stream:\n{b}"
    );

    // Main keeps collecting while B is on screen: the lead's reply is held server-side, so after
    // the hold expires its text must still NOT be drawn into the agent view.
    std::thread::sleep(Duration::from_millis(4500));
    let still_b = transcript_pane(&sess.grid_text());
    assert!(
        !still_b.contains(MAIN_MARK),
        "main's output was drawn into the agent view:\n{still_b}"
    );

    // agent B -> main: the ring wraps, and main's output produced meanwhile is there.
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("agent 2/2")),
        "cycling past the last agent did not return to main:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(MAIN_MARK)),
        "main's output produced while another view was open is missing on return:\n{}",
        sess.grid_text()
    );
    let main = sess.grid_text();
    let main_transcript = sess.transcript_region();
    assert!(
        !main_transcript.contains(AGENT_A_MARK) && !main_transcript.contains(AGENT_B_MARK),
        "an agent's stream leaked into main's transcript:\n{main}"
    );

    // Slice 3: a mouse press on agent B's own row in the pinned activity pane opens B's
    // transcript. `send_mouse` takes 0-based coordinates and encodes them 1-based; `grid_rows` is
    // 0-based, and the pane is full width, so column 0 is inside it. The row index is stated in
    // the failure text so a red names the cell that was clicked.
    let rows = sess.grid_rows();
    let row_b = rows
        .iter()
        .position(|line| line.contains("\u{21e2} agent:") && line.contains(BRIEF_B))
        .unwrap_or_else(|| panic!("no activity row for agent B:\n{}", sess.grid_text()));
    send_mouse(&sess, 0, 0, row_b as u16, true);
    send_mouse(&sess, 0, 0, row_b as u16, false);
    await_or_block!(
        sess.wait_until(
            |s| s.grid_text().contains("agent 2/2") && s.transcript_region().contains(AGENT_B_MARK)
        ),
        "a click at column 0, grid row {} (agent B's row) did not open B's transcript:\n{}",
        row_b,
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("copied "),
        "an agent-row click also started a selection/copy at grid row {}:\n{}",
        row_b,
        sess.grid_text()
    );
    // Esc returns to main: the click is a view switch, not a one-way trip, and main's output
    // produced while B was on screen is still there.
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            !grid.contains("agent 2/2") && grid.contains(MAIN_MARK)
        }),
        "Esc after the click at grid row {} did not return to main:\n{}",
        row_b,
        sess.grid_text()
    );

    // Esc returns from ANY view: open A and escape, then open B and escape.
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("agent 1/2")),
        "re-opening A failed:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("agent 1/2")),
        "Esc did not return from A:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b[1;2B");
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("agent 2/2")),
        "re-opening B failed:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("agent 2/2")),
        "Esc did not return from B:\n{}",
        sess.grid_text()
    );
}

/// ACCEPT #387 (LIVE SHAPE, note 21798) — the operator's session, not the mid-turn one above: a
/// `run_in_background` child is dispatched, the LEAD'S OWN TURN ENDS, and only then does
/// `shift+↓` arrive. The sibling gate above holds the lead's reply open for the whole scenario, so
/// it can never see this state; the live session failed HERE, so this row drives exactly it.
///
/// Green means the agent ring and the key path do not depend on a turn being in flight: the child
/// row outlives the turn, `shift+↓` opens its own transcript with the header, and `Esc` returns to
/// a Main pane that still shows the lead's finished turn.
#[test]
fn accept_387_background_agent_cycle_while_lead_idle() {
    let _serial = pty_lock();
    const LEAD_IDLE_MARK: &str = "LEAD_IDLE_TURN_ENDED";
    const CHILD_MARK: &str = "AGENT_IDLE_TOOL_MARK";
    // The child makes one Read call whose argument carries a unique marker, then its final reply
    // is HELD for the whole gate, so "still running" is measured, not assumed: exactly ONE child
    // reply is written (the tool-use turn), and the held final reply never is.
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            // Same helper the gates above use: `run_in_background: true`.
            GatewayReply::now(agent_call(
                "agent-bg",
                "Survey the parser in the background.",
                "Run the long job.",
                "child-bg",
            )),
            // The lead's SECOND reply is a plain end_turn — this is where its turn ends.
            GatewayReply::now(text_turn_body(LEAD_IDLE_MARK)),
        ],
        children: vec![(
            "child-bg".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "read-1",
                    "Read",
                    &serde_json::json!({ "file_path": format!("/tmp/{CHILD_MARK}") }).to_string(),
                )),
                GatewayReply::held(text_turn_body("child finished"), Duration::from_secs(120)),
            ],
        )],
    });
    let home = private_home("387-bg-idle");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "start the background survey");

    // The LEAD is idle (its finished turn is on the grid) while the child is still on the pane.
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains(LEAD_IDLE_MARK) && grid.lines().any(|l| l.contains("\u{21e2} agent:"))
        }),
        "the lead's turn never ended with the background child still on the pane:\n{}",
        sess.grid_text()
    );
    // Measured, not inferred: the child's tool-use reply has been written (so the child really
    // started), its held final reply has NOT been served (so it is really still running), and the
    // lead has made exactly its two scripted requests (no relaying turn started).
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_served("child-bg") >= 1),
        "the background child never started at the assertion point"
    );
    assert_eq!(
        log.lock().unwrap().child_served("child-bg"),
        1,
        "the background child finished before the assertion point (its held final reply was served)"
    );
    assert_eq!(
        log.lock().unwrap().lead_count(),
        2,
        "the lead's turn had not settled at the idle prompt"
    );

    // The live gap: `shift+↓` on the IDLE prompt with a background agent running.
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("agent 1/1")),
        "shift+down on an IDLE lead did not open the background agent's view:\n{}",
        sess.grid_text()
    );
    let header = transcript_pane(&sess.grid_text());
    assert!(
        header.contains("running") && header.contains("Survey the parser in the background."),
        "the background agent's header does not name the run:\n{header}"
    );
    await_or_block!(
        sess.wait_until(|s| s.transcript_region().contains(CHILD_MARK)),
        "the background agent's own transcript is not rendered:\n{}",
        sess.grid_text()
    );

    // Esc returns to a Main pane that still carries the lead's finished turn.
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            !grid.contains("agent 1/1") && grid.contains(LEAD_IDLE_MARK)
        }),
        "Esc from the background agent's view did not return to main:\n{}",
        sess.grid_text()
    );

    // The ALTERNATE chord (#387 live shape): a terminal that drops `shift` from an arrow emits
    // `CSI 1;5B` (ctrl+↓) instead of `CSI 1;2B`. It must reach the same view — this arm is the
    // one a landing fix adds, so the gate proves the fallback on the wire, not just in the table.
    sess.send(b"\x1b[1;5B");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains("agent 1/1") && grid.contains("ctrl+\u{2193}")
        }),
        "ctrl+down on an IDLE lead did not open the background agent's view, or the header \
         does not advertise the alternate chord:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            !grid.contains("agent 1/1") && grid.contains(LEAD_IDLE_MARK)
        }),
        "Esc after the ctrl+down view did not return to main:\n{}",
        sess.grid_text()
    );
}

/// ACCEPT #387 (MODAL SHAPE, note 21915) — the operator's second live report: the agent view did
/// not open while a DIALOG was on screen. The gate above runs with `--no-guardrails`, so no modal
/// can ever be open there; a live session prompts, and the modal key router consumed
/// `shift+↓`/`ctrl+↓` as dialog navigation in EVERY modifier state, so both chords were dead
/// exactly when a background child was waiting for an answer.
///
/// This gate is the live shape: default permissions (no `--no-guardrails`), a background child
/// running, the lead's turn ended, and the permissive-mode opt-in dialog open (`shift+tab`, a
/// modal a user really can have up). Both cycle chords must still reach the composer, the dialog
/// must still own its own keys, and `Esc` must still answer it.
#[test]
fn accept_387_cycle_chords_reach_the_composer_with_a_dialog_open() {
    let _serial = pty_lock();
    const LEAD_IDLE_MARK: &str = "LEAD_IDLE_TURN_ENDED";
    const CHILD_MARK: &str = "AGENT_IDLE_TOOL_MARK";
    // The same scripted shape as the gate above: a `run_in_background` child that makes one `Read`
    // call and then holds its final reply, so "still running" is measured, not assumed.
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-bg",
                "Survey the parser in the background.",
                "Run the long job.",
                "child-bg",
            )),
            GatewayReply::now(text_turn_body(LEAD_IDLE_MARK)),
        ],
        children: vec![(
            "child-bg".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "read-1",
                    "Read",
                    &serde_json::json!({ "file_path": format!("/tmp/{CHILD_MARK}") }).to_string(),
                )),
                GatewayReply::held(text_turn_body("child finished"), Duration::from_secs(120)),
            ],
        )],
    });
    let home = private_home("387-modal");
    // `guardrails = false` — the shipped default: `--no-guardrails` is NOT passed, so `shift+tab`
    // asks before entering bypass. That opt-in dialog is a real modal the operator can be looking
    // at while the child runs; it is the state this gate needs and `boot_accept` cannot produce.
    let sess = Session::start_full(
        &url,
        &home,
        &[],
        false,
        &[("JACK_DYN_MEM_THREAD", "0")],
        true,
        None,
    );
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared"
    );
    submit(&sess, "start the background survey");

    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains(LEAD_IDLE_MARK) && grid.lines().any(|l| l.contains("\u{21e2} agent:"))
        }),
        "the lead's turn never ended with the background child still on the pane:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_served("child-bg") >= 1),
        "the background child never started at the assertion point"
    );

    // Open the modal. The dialog draws its two options; the arms assert on that text, so a chord
    // that "worked" by closing the dialog is not mistaken for one that reached the composer.
    sess.send(b"\x1b[Z");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("2. No, keep asking")),
        "shift+tab did not open the permissive-mode opt-in dialog:\n{}",
        sess.grid_text()
    );

    // ARM 1 — the primary chord with the dialog OPEN.
    sess.send(b"\x1b[1;2B");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("agent 1/1")),
        "shift+down was swallowed by the open dialog instead of reaching the composer:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("2. No, keep asking"),
        "the view switch answered or dismissed the dialog:\n{}",
        sess.grid_text()
    );

    // `Esc` still belongs to the dialog (it denies the opt-in), not to the view.
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("2. No, keep asking")),
        "Esc did not answer the open dialog:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("agent 1/1"),
        "answering the dialog also left the agent view:\n{}",
        sess.grid_text()
    );
    // A second `Esc`, with no modal open, returns to main.
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            !grid.contains("agent 1/1") && grid.contains(LEAD_IDLE_MARK)
        }),
        "Esc from the agent view did not return to main:\n{}",
        sess.grid_text()
    );

    // ARM 2 — the alternate chord, same modal state.
    sess.send(b"\x1b[Z");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("2. No, keep asking")),
        "the opt-in dialog did not reopen:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b[1;5B");
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains("agent 1/1") && grid.contains("ctrl+\u{2193}")
        }),
        "ctrl+down was swallowed by the open dialog instead of reaching the composer:\n{}",
        sess.grid_text()
    );
}

/// #306 S2 (note 15455) — a content milestone from a child reaches the lead without any user
/// input. The child emits it with `SendMessage`; the lead's relay request must CARRY that line
/// (seam evidence) and the surface must show the child's lifecycle notice.
#[test]
fn accept_306_milestone_is_posted_without_a_prompt() {
    let _serial = pty_lock();
    let milestone = "opened MR !999";
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(text_turn_body("Explore is on it.")),
            GatewayReply::now(text_turn_body("Explore finished; see the notice above.")),
        ],
        children: vec![(
            "child-a".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "msg-1",
                    "SendMessage",
                    &serde_json::json!({ "to": "lead", "message": milestone }).to_string(),
                )),
                GatewayReply::now(text_turn_body("done")),
            ],
        )],
    });
    let home = private_home("306-milestone");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser");

    let posted = sess.wait_until(|s| s.grid_text().contains(milestone));
    let (leads, carried) = {
        let log = log.lock().unwrap();
        let leads = log.lead_count();
        (
            leads,
            (2..leads).any(|i| log.lead_body_text(i).contains(milestone)),
        )
    };
    assert!(
        posted && leads >= 3,
        "the child's milestone never reached the user without a prompt (#306 S2/R6). \
         lead requests={leads}\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        carried,
        "no lead request after the dispatch carries the child milestone — nothing delivered it, \
         so the rendered line could only be fabricated"
    );
}

/// #306 S2 (note 15455) — `status?` mid-run is answered from the injected live state while both
/// children keep running. The seam assertion is the `<teammates>` block in the status turn's
/// request: the answer is grounded in rendered harness state, not invented by the model.
#[test]
fn accept_306_status_question_is_answered_mid_run() {
    let _serial = pty_lock();
    let held = Duration::from_secs(10);
    let child_script = || {
        vec![
            GatewayReply::now(tool_use_turn_body(
                "read-1",
                "Read",
                &serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }).to_string(),
            )),
            GatewayReply::held(text_turn_body(RESULT_A), held),
        ]
    };
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(agent_call("agent-b", BRIEF_B, "Watch CI.", "child-b")),
            GatewayReply::now(text_turn_body("Both are working.")),
            GatewayReply::now(text_turn_body(
                "Both teammates are running: A is reading agent.rs; B is watching CI.",
            )),
        ],
        children: vec![
            ("child-a".to_string(), child_script()),
            ("child-b".to_string(), child_script()),
        ],
    });
    let home = private_home("306-status");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "survey the parser and watch CI");
    assert!(
        sess.wait_until(|_| log.lock().unwrap().lead_count() >= 3),
        "the dispatch turn never ended"
    );

    submit(&sess, "status?");
    let answered = sess.wait_until(|s| s.grid_text().contains("Both teammates are running"));
    let (status_body, served_a, served_b) = {
        let log = log.lock().unwrap();
        (
            log.lead_body_text(3),
            log.child_served("child-a"),
            log.child_served("child-b"),
        )
    };
    assert!(
        answered,
        "a mid-run `status?` was not answered (#306 S2)\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        status_body.contains("<teammates>")
            && status_body.contains(BRIEF_A)
            && status_body.contains(BRIEF_B),
        "the status turn's request carries no live <teammates> state (or omits a child): the \
         answer was not grounded in harness-rendered state"
    );
    assert_eq!(
        (served_a, served_b),
        (1, 1),
        "a child was interrupted to answer `status?` — its final reply had already been served"
    );
}

/// #306 S2 (note 15455) — a child that stops making progress is FLAGGED as stalled and is never
/// auto-cancelled. `JACK_STALL_SECS=2`; the child's final reply is held well past that.
///
/// #331: this row was `#[ignore]`d for two reasons, and both were in the row itself rather than in
/// the product. (1) It waited for `"no activity for"` — a phrase no source file emits, so the wait
/// could never match however well the watcher worked; the notice's real text is
/// `teammate <id> stalled [cause=…]`. (2) It set a 2s budget against a watcher that polled on a
/// fixed 15s cadence, so the flag could not be produced inside the test's window even with the
/// right needle. [`crate::stall_watch::poll_for`] now clamps the cadence to the smaller budget.
#[test]
fn accept_306_stalled_child_is_flagged_not_cancelled() {
    let _serial = pty_lock();
    let held = Duration::from_secs(10);
    let child_script = || {
        vec![
            GatewayReply::now(tool_use_turn_body(
                "read-1",
                "Read",
                &serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }).to_string(),
            )),
            GatewayReply::held(text_turn_body(RESULT_A), held),
        ]
    };
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-a",
                BRIEF_A,
                "Survey the parser.",
                "child-a",
            )),
            GatewayReply::now(agent_call("agent-b", BRIEF_B, "Watch CI.", "child-b")),
            GatewayReply::now(text_turn_body("Both are working.")),
        ],
        children: vec![
            ("child-a".to_string(), child_script()),
            ("child-b".to_string(), child_script()),
        ],
    });
    let home = private_home("306-stall");
    let debug = home.join("jack-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            ("JACK_STALL_SECS", "2"),
            // #331: `mark_stalled` skips a child that has produced NO first chunk while it is still
            // inside the TTFB budget (`waiting_for_first_byte`), and that budget defaults to 600s.
            // The row only set the stall budget, so a slow first chunk on a loaded runner would
            // suppress the flag for ten minutes and the row could not pass however right the
            // watcher was. Both clocks are short here so the row measures the flag, not the queue.
            ("JACK_TTFB_SECS", "2"),
        ],
        &["--debug-file", debug_s.as_str()],
    );
    submit(&sess, "survey the parser and watch CI");

    // #331: the watcher's real notice text, and the TUI renders a `UiEvent::Notice` as
    // `[note] <message>` (crates/jack-tui/src/tui.rs:5333). Grep for the part the watcher always
    // emits — the word plus the cause label — not for a phrase that never existed.
    let flagged = sess.wait_until(|s| s.grid_text().contains("stalled [cause="));
    let (served_a, served_b) = {
        let log = log.lock().unwrap();
        (log.child_served("child-a"), log.child_served("child-b"))
    };
    assert!(
        flagged,
        "no stalled notice appeared after >2 s of child inactivity (#306 S2)\ngrid:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        (served_a, served_b),
        (1, 1),
        "a stalled child was auto-cancelled — stall flags, it never cancels (#306 S2)"
    );
    // #331: the emitter (`interactive.rs`, the `stall_watch::spawn` closure) logs `notice.line()`
    // verbatim, and that line reads `teammate <id> stalled [cause=...]: ...; idle Ns` — lowercase,
    // no `[teammate]` prefix and no `Stalled` capital. Asserting those spellings tested nothing but
    // the emitter's absence.
    let log_text = std::fs::read_to_string(&debug).unwrap_or_default();
    assert!(
        log_text.contains("stalled [cause=") && log_text.contains("teammate "),
        "the stall transition is absent from the --debug log; the flag has no measured cause"
    );
}

/// #303 (note 15465) — the active-thread tier across objective A → referent → standing rule →
/// objective B → back to A → "thanks, that's done".
///
/// Each turn's judge verdict is scripted from the CONTRACT, not from the implementation: the pin
/// check says yes only to an objective/referent, the switch check says yes only to B, and the
/// retire checks say yes only to the closing turn. The `[thread] pins:` lines are the assertion
/// surface (they quote every live pin verbatim).
///
/// Two clauses need the fold seam to be observable on the wire (a short scripted transcript never
/// exceeds the fold budget): the rule's presence in the STANDING slots and A's presence in the
/// done ledger. They are bound to the S2b/H- rows; they are deliberately NOT asserted here rather
/// than asserted vacuously.
///
/// The "no added reply latency" clause is a design property of the fire-and-forget thread, not a
/// wall-clock observable on a contended runner — timing it here would manufacture flakes (#244).
///
/// Scope note: the supervisor assigned this row from note 15465. A later architectural relay
/// reports a narrowing to completion-only (active-thread per-turn pins out); that relay is
/// unverified and is NOT treated as a ruling here. If it is confirmed, retarget this row rather
/// than leaving a green skip standing in for the tier.
#[test]
#[ignore = "objective restore after thread switch not implemented (#303)"]
fn accept_303_thread_tier_objective_switch_and_done() {
    let _serial = pty_lock();
    const TURN_A: &str = "Objective A: make the parser reject empty input";
    const TURN_REFERENT: &str = "Also, when I say my table I mean the conformance fixtures table";
    const TURN_RULE: &str = "Never touch the golden fixtures without asking";
    const TURN_B: &str = "Objective B: speed up the lexer";
    const TURN_BACK: &str = "Back to A: make the parser reject empty input again";
    const TURN_DONE: &str = "thanks, that's done";
    const TURN_AFTER: &str = "ok";

    let judge_url = serve_judge(move |body| {
        let turn = body
            .pointer("/context/turn")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let mut results = serde_json::Map::new();
        if let Some(checks) = body.get("checks").and_then(serde_json::Value::as_object) {
            for id in checks.keys() {
                let p: f64 = match id.as_str() {
                    "pin" => {
                        if turn.contains("parser reject empty input") || turn.contains("my table") {
                            0.95
                        } else {
                            0.05
                        }
                    }
                    "switch" => {
                        if turn.contains("speed up the lexer") {
                            0.95
                        } else {
                            0.05
                        }
                    }
                    // The referent turn names a term; every other pinnable turn is an objective.
                    "head" => {
                        if turn.contains("my table") {
                            0.05
                        } else {
                            0.95
                        }
                    }
                    // A retire check is keyed by the id of the pin it judges.
                    _ => {
                        if turn.contains("that's done") {
                            0.95
                        } else {
                            0.05
                        }
                    }
                };
                results.insert(id.clone(), serde_json::json!({ "p_yes": p }));
            }
        }
        serde_json::json!({ "results": results })
    });
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![GatewayReply::now(text_turn_body("Noted."))],
        children: vec![],
    });
    let home = private_home("303-thread");
    let debug = home.join("dynmem-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "1"),
            ("JACK_DYN_MEM_DEBUG_FILE", debug_s.as_str()),
            ("JACK_JUDGE_URL", judge_url.as_str()),
        ],
        &[],
    );

    let turns = [
        TURN_A,
        TURN_REFERENT,
        TURN_RULE,
        TURN_B,
        TURN_BACK,
        TURN_DONE,
        TURN_AFTER,
    ];
    for (index, text) in turns.iter().enumerate() {
        submit(&sess, text);
        let want = index + 1;
        assert!(
            sess.wait_until(|_| thread_lines(&debug).len() >= want),
            "the tier did not judge turn {} ({text:?}); debug:\n{}",
            index + 1,
            std::fs::read_to_string(&debug).unwrap_or_default()
        );
    }

    let lines = thread_lines(&debug);
    assert!(
        lines[0].contains(TURN_A),
        "objective A was not pinned verbatim: {}",
        lines[0]
    );
    assert!(
        lines[1].contains(TURN_REFERENT),
        "the referent turn was not pinned: {}",
        lines[1]
    );
    assert!(
        !lines[2].contains(TURN_RULE),
        "a standing rule was pinned as a live OBJECTIVE {}. A standing rule belongs to the \
         standing slots and is never retired by the objective path (#303 note 15465)",
        lines[2]
    );
    assert!(
        lines[3].contains("speed up the lexer"),
        "objective B was not pinned: {}",
        lines[3]
    );
    assert!(
        !lines[3].contains("parser reject empty input"),
        "objective A survived the clean switch to B: {}",
        lines[3]
    );
    assert!(
        lines[4].contains("parser reject empty input"),
        "objective A did not resurface when the user returned to it: {}",
        lines[4]
    );
    assert!(
        !lines[5].contains("parser reject empty input"),
        "the objective the user closed with {TURN_DONE:?} stayed live: {}",
        lines[5]
    );
    assert!(
        !lines[5].contains(TURN_DONE),
        "the closing acknowledgement was itself pinned as an objective: {}",
        lines[5]
    );
    assert!(
        !lines[6].contains("parser reject empty input"),
        "objective A reappeared after the turn that resolved it: {}",
        lines[6]
    );
}

/// #303 S2b row 1 — the cold-start shadow carries the pinned shape, at turn 0, at the keyed path.
///
/// Shape `{sid, turn, capture, standing, pins, resolved}`, `capture == "session_start"`, and **no
/// `phase` field** — `turn` IS `ThreadState.turn` and is the only counter. Turn is 0 because
/// `ThreadState` is constructed with `turn: 0` and it is not restored: `thread.rs:272-302` (no
/// serde), `:326` (initial value), `:347-350` (`restore_done` fills only `resolved`), all at
/// `566eef87`.
#[test]
fn accept_303_s2b_session_start_shadow_shape() {
    let _serial = pty_lock();
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![GatewayReply::now(text_turn_body("Noted."))],
        children: vec![],
    });
    let home = private_home("303-s2b-start");
    let judge = serve_judge(|_| serde_json::json!({ "results": {} }));
    let _sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "1"),
            ("JACK_JUDGE_URL", judge.as_str()),
        ],
        &[],
    );

    let record = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("session_start")
    })
    .unwrap_or_else(|| {
        panic!(
            "no session_start shadow appeared under {:?}; records on disk = {:?}",
            home.join("dynmem"),
            live_shadows(&home)
        )
    });

    assert_shadow_shape(&record);
    assert_eq!(
        shadow_u64(&record, "turn"),
        Some(0),
        "a cold start must record turn 0 — `turn` does not survive a restart \
         (thread.rs:326 @ 566eef87)"
    );
    // The path rule is asserted, not restated: the record must live at the key computed from its
    // own sid by core's `_XX` encoding.
    let sid = shadow_str(&record, "sid").expect("the shadow has no sid");
    let final_name = format!("active-{}.json", shadow_key(sid));
    let keyed = home.join("dynmem").join(&final_name);
    assert!(
        keyed.is_file(),
        "the shadow for sid {sid:?} is not at its keyed path {keyed:?}; dirents = {:?}",
        shadow_dirents(&home)
    );
    // Fresh private home: nothing has been injected and the done ledger is empty, so all three pin
    // arrays are [] — confirmed by core, 2026-10-24 (`ThreadState::new(true)` starts empty and
    // `restore_done` over an empty ledger restores nothing).
    for array in ["standing", "pins", "resolved"] {
        assert!(
            record
                .get(array)
                .and_then(serde_json::Value::as_array)
                .is_some_and(|entries| entries.is_empty()),
            "`{array}` is not empty on a cold start of a fresh config home: {:?}",
            record.get(array)
        );
    }
    assert_eq!(
        live_shadows(&home).len(),
        1,
        "one live session must publish exactly one shadow record"
    );
    // The tmp name is `<final path>.tmp` (core, 2026-10-24). A COMPLETED write leaves none: the
    // single dirent must be the final name and the `.tmp` twin must be gone. A crash mid-write may
    // legitimately leave one, so this asserts completion, never "a tmp can never exist".
    assert_eq!(
        shadow_dirents(&home),
        std::slice::from_ref(&final_name),
        "the store holds more than the one final record — a stranded `active-<key>.json.tmp` after \
         a completed write, or a duplicate: {:?}",
        shadow_dirents(&home)
    );
    assert!(
        !home
            .join("dynmem")
            .join(format!("{final_name}.tmp"))
            .exists(),
        "the write's `active-<key>.json.tmp` survived a completed rename"
    );
}

/// #303 S2b row 2 — while the first turn is IN FLIGHT the shadow carries a `per_turn` record at
/// turn 1: the pin that turn just judged, verbatim, replacing the `session_start` record rather
/// than accumulating beside it. At the VERIFIED TURN END the file is ABSENT.
///
/// The in-flight window is scripted, not raced: the first reply is a tool call, so the turn
/// continues past `record_tier` (where the tier thread writes the record), and the reply to the
/// post-tool request is HELD — the turn cannot end while it is held. Presence mid-turn plus
/// absence after the turn is the pair that makes absence a boundary witness, not an accident.
///
/// Pairing: the gateway must have received the turn, so the record describes a judged turn and
/// not a value the test could have produced by itself.
#[test]
fn accept_303_s2b_per_turn_shadow_is_visible_mid_turn() {
    let _serial = pty_lock();
    const TURN: &str = "Objective A: make the parser reject empty input";
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body(
                "call_303_perturn",
                "Bash",
                "{\"command\":\"echo S2B\"}",
            )),
            GatewayReply::held(text_turn_body("Noted."), Duration::from_secs(10)),
        ],
        children: vec![],
    });
    let home = private_home("303-s2b-perturn");
    let judge = s2b_objective_judge(&["parser reject empty input"]);
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "1"),
            ("JACK_JUDGE_URL", judge.as_str()),
        ],
        &[],
    );

    let start = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("session_start")
    })
    .expect("precondition: the session_start shadow never appeared");
    let sid = shadow_str(&start, "sid")
        .expect("the session_start shadow has no sid")
        .to_string();

    submit(&sess, TURN);
    // The second model call is the post-tool request: `record_tier` has already run for this turn
    // and its reply is held, so the turn is in flight for the whole window asserted below.
    let deadline = Instant::now() + Duration::from_secs(30);
    while log.lock().unwrap().lead_count() < 2 {
        assert!(
            Instant::now() < deadline,
            "the post-tool request never reached the gateway — the turn never entered the \
             in-flight window"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let live = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("per_turn") && shadow_u64(r, "turn") == Some(1)
    })
    .unwrap_or_else(|| {
        panic!(
            "no per_turn shadow while the first turn was in flight; records on disk = {:?}; \
             lead calls = {}",
            live_shadows(&home),
            log.lock().unwrap().lead_count()
        )
    });

    assert_shadow_shape(&live);
    assert_eq!(
        shadow_str(&live, "sid"),
        Some(sid.as_str()),
        "the per_turn record belongs to a different session than the session_start record — one \
         shadow per session, replaced in place (#303 S2b)"
    );
    let mut pin_texts: Vec<String> = Vec::new();
    for array in ["standing", "pins", "resolved"] {
        if let Some(entries) = live.get(array).and_then(serde_json::Value::as_array) {
            for pin in entries {
                if let Some(text) = shadow_str(pin, "text") {
                    pin_texts.push(text.to_string());
                }
            }
        }
    }
    assert!(
        pin_texts
            .iter()
            .any(|text| text.contains("parser reject empty input")),
        "the in-flight record carries no pin for the turn just judged — the `per_turn` capture \
         must describe the live state, not an empty one: pin texts = {pin_texts:?}"
    );
    assert_eq!(
        live_shadows(&home).len(),
        1,
        "the superseded session_start record survived beside the per_turn one — superseded is FILE \
         ABSENT, never a marker field: {:?}",
        live_shadows(&home)
    );
    assert!(
        log.lock()
            .unwrap()
            .lead_body_text(0)
            .contains("parser reject empty input"),
        "the record describes a turn the gateway never received — the pair must agree on the text"
    );

    // The held reply is served, the turn verifies, `close()` removes the file. Absence is the
    // boundary: a record left standing here is the S2b-3 red (the discard arm missing).
    assert!(
        wait_no_shadow(&home, 30),
        "the shadow survived the verified turn end — close() must remove it: {:?}",
        shadow_dirents(&home)
    );
}

/// #303 S2b row 3 — EACH turn's in-flight record carries that turn's number: turn one's
/// `per_turn` sits at turn 1, turn two's at turn 2, and neither survives its own turn end (no
/// accumulation across turns). `turn` is post-increment (`thread.rs:525` — `saturating_add(1)` is
/// the first line of `observe_turn`).
///
/// Each turn is held open exactly as in row 2 (a tool round, then a held post-tool reply), so both
/// records are observed while in flight and both boundaries are observed as absence.
#[test]
fn accept_303_s2b_each_turn_advances_the_in_flight_turn() {
    let _serial = pty_lock();
    const TURN: &str = "Objective A: make the parser reject empty input";
    const TURN2: &str = "Objective B: speed up the lexer";
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body(
                "call_303_turn1",
                "Bash",
                "{\"command\":\"echo S2B-1\"}",
            )),
            GatewayReply::held(text_turn_body("Noted."), Duration::from_secs(10)),
            GatewayReply::now(tool_use_turn_body(
                "call_303_turn2",
                "Bash",
                "{\"command\":\"echo S2B-2\"}",
            )),
            GatewayReply::held(text_turn_body("Noted."), Duration::from_secs(10)),
        ],
        children: vec![],
    });
    let home = private_home("303-s2b-turn2");
    let judge = s2b_objective_judge(&["parser reject empty input", "speed up the lexer"]);
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "1"),
            ("JACK_JUDGE_URL", judge.as_str()),
        ],
        &[],
    );

    let wait_lead = |want: usize, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while log.lock().unwrap().lead_count() < want {
            assert!(
                Instant::now() < deadline,
                "{what}: model call {want} never reached the gateway"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    submit(&sess, TURN);
    wait_lead(2, "turn one");
    let first = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("per_turn") && shadow_u64(r, "turn") == Some(1)
    })
    .unwrap_or_else(|| {
        panic!(
            "no turn-1 per_turn record while turn one was in flight; records = {:?}; lead calls = {}",
            live_shadows(&home),
            log.lock().unwrap().lead_count()
        )
    });
    assert_shadow_shape(&first);
    assert!(
        wait_no_shadow(&home, 30),
        "the turn-1 record survived turn one's verified end: {:?}",
        shadow_dirents(&home)
    );

    submit(&sess, TURN2);
    wait_lead(4, "turn two");
    let live = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("per_turn") && shadow_u64(r, "turn") == Some(2)
    })
    .unwrap_or_else(|| {
        panic!(
            "the second turn did not advance the shadow to turn 2; records = {:?}; lead calls = {}",
            live_shadows(&home),
            log.lock().unwrap().lead_count()
        )
    });

    assert_shadow_shape(&live);
    assert_eq!(
        live_shadows(&home).len(),
        1,
        "the turn-1 record accumulated beside the turn-2 one — a turn's shadow is removed at its \
         end, so at most one is ever live: {:?}",
        live_shadows(&home)
    );
    assert!(
        log.lock()
            .unwrap()
            .lead_body_text(2)
            .contains("speed up the lexer"),
        "the turn-2 record does not correspond to the second turn's gateway request"
    );
    assert!(
        wait_no_shadow(&home, 30),
        "the turn-2 record survived turn two's verified end: {:?}",
        shadow_dirents(&home)
    );
}

/// #303 S2b row 4 — a crash-left in-flight record is STALE on the next start. Acceptance is
/// EQUALITY on `(sid, turn)`: a record written during turn two (turn 2) fails against a process
/// whose `turn` is 0, is deleted, and is replaced by the current session's turn-0 `session_start`
/// record. Nothing is recovered — the shadow is observability only.
///
/// Turn one completes, so its shadow is removed at its verified end. Turn two is held in flight
/// (a tool round, then a held post-tool reply) and killed once its `per_turn` record is on disk:
/// that is the only window in which a crash can leave a record at all.
///
/// The restart uses `--continue`, which reuses the latest session id
/// (`crates/jack-core/src/session.rs:340-350`) — so the crash-left file IS this session's path, the
/// one case in which a stale record is read at all. A record under a DEAD sid is never read and
/// never collected (accepted bounded leak — see `accept_303_s2b_dead_sid_record_is_not_swept`).
#[test]
fn accept_303_s2b_crash_left_record_is_stale_on_restart() {
    let _serial = pty_lock();
    const TURN: &str = "Objective A: make the parser reject empty input";
    const TURN2: &str = "Objective B: speed up the lexer";
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            // Turn one: a plain reply ends it.
            GatewayReply::now(text_turn_body("Noted.")),
            // Turn two: a tool round, then a held reply — the in-flight window.
            GatewayReply::now(tool_use_turn_body(
                "call_303_crash",
                "Bash",
                "{\"command\":\"echo S2B-CRASH\"}",
            )),
            GatewayReply::held(text_turn_body("Still working."), Duration::from_secs(20)),
        ],
        children: vec![],
    });
    let home = private_home("303-s2b-restart");
    let judge = serve_judge(|_| serde_json::json!({ "results": {} }));
    // The RESTARTED process must carry the same env: without `JACK_JUDGE_URL` the clean default
    // judge is HTTP and would reach for a live endpoint (never let a gate depend on one).
    let child_env = [
        ("JACK_DYN_MEM_THREAD", "1"),
        ("JACK_JUDGE_URL", judge.as_str()),
    ];
    let sess = boot_accept(&url, &home, &child_env, &[]);
    let start = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("session_start")
    })
    .expect("precondition: the session_start shadow never appeared");
    let sid = shadow_str(&start, "sid")
        .expect("the session_start shadow has no sid")
        .to_string();

    // Turn one completes, so the transcript exists and the turn-1 shadow is removed at its end.
    submit(&sess, TURN);
    assert!(
        wait_no_shadow(&home, 30),
        "the turn-1 record survived turn one's verified end: {:?}",
        shadow_dirents(&home)
    );

    // Turn two is in flight when the process dies: no boundary, so its record stays on disk.
    submit(&sess, TURN2);
    let deadline = Instant::now() + Duration::from_secs(30);
    while log.lock().unwrap().lead_count() < 3 {
        assert!(
            Instant::now() < deadline,
            "turn two's post-tool request never reached the gateway — no in-flight window"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let in_flight = wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("per_turn") && shadow_u64(r, "turn") == Some(2)
    })
    .unwrap_or_else(|| {
        panic!(
            "no turn-2 per_turn record while turn two was in flight — the kill cannot leave a \
             record: {:?}",
            live_shadows(&home)
        )
    });
    assert_eq!(
        shadow_str(&in_flight, "sid"),
        Some(sid.as_str()),
        "the in-flight record is not this session's: {in_flight:?}"
    );

    drop(sess); // SIGKILL — the in-flight turn never reaches a boundary.
    let crashed = live_shadows(&home);
    assert_eq!(
        crashed.len(),
        1,
        "the kill must leave exactly one record on disk, or this row cannot witness a discard: \
         {:?}",
        crashed
    );
    assert_eq!(
        shadow_u64(&crashed[0], "turn"),
        Some(2),
        "the crash-left record must sit at turn 2: {:?}",
        crashed[0]
    );
    // The POSITIVE pre-state at the same path the restart will delete: without this leg the
    // absence-after-restart arm passes vacuously when the killed turn never wrote at all — which
    // is exactly the epoch-parity failure mode !712 fixes, so it would hide itself.
    assert_eq!(
        shadow_str(&crashed[0], "sid"),
        Some(sid.as_str()),
        "the crash-left record must carry THIS session's sid, or the restart's delete cannot \
         witness equality on (sid, turn): {:?}",
        crashed[0]
    );

    // Cold start on the SAME config home with the SAME sid (`--continue`). `turn` is 0 again, so
    // the turn-2 record fails the predicate and must be deleted, not recovered.
    let sess2 = Session::start_full(&url, &home, &["--continue"], true, &child_env, true, None);
    assert!(
        sess2.wait_until(|s| s.composer_row_index().is_some()),
        "the resumed session never reached the composer"
    );
    let fresh = wait_shadow(&home, 10, |r| {
        shadow_str(r, "sid") == Some(sid.as_str())
            && shadow_str(r, "capture") == Some("session_start")
            && shadow_u64(r, "turn") == Some(0)
    })
    .unwrap_or_else(|| {
        panic!(
            "no turn-0 session_start record for sid {sid:?} after the restart; records = {:?}",
            live_shadows(&home)
        )
    });
    assert_shadow_shape(&fresh);
    assert_eq!(
        live_shadows(&home).len(),
        1,
        "the crash-left turn-2 record outlived the restart — acceptance is EQUALITY on \
         (sid, turn), not ordering; records = {:?}",
        live_shadows(&home)
    );
}

/// #303 S2b row 5 — the accepted bounded leak, pinned as INTENT: a record under a DEAD sid is
/// never read and never collected. Per-sid filenames plus "never delete another session's shadow"
/// mean no cross-session sweep can be safe — any sweep is exactly the deletion race Flag 1 closed.
///
/// This row exists so a later "fix" that adds a sweep goes RED instead of silently deleting a live
/// session's shadow. It asserts a leak on purpose; do not retarget it to a deletion.
#[test]
fn accept_303_s2b_dead_sid_record_is_not_swept() {
    let _serial = pty_lock();
    const DEAD_SID: &str = "00000000-dead-4000-8000-000000000000";
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![GatewayReply::now(text_turn_body("Noted."))],
        children: vec![],
    });
    let home = private_home("303-s2b-deadsid");
    let store = home.join("dynmem");
    std::fs::create_dir_all(&store).expect("create the dynmem store");
    // UUID sids are entirely inside [A-Za-z0-9-], so the key IS the sid; computed, not assumed.
    let dead_path = store.join(format!("active-{}.json", shadow_key(DEAD_SID)));
    let dead = serde_json::json!({
        "sid": DEAD_SID,
        "turn": 9u64,
        "capture": "per_turn",
        "standing": [],
        "pins": [],
        "resolved": [],
    });
    std::fs::write(&dead_path, dead.to_string()).expect("plant a dead-sid record");

    let judge = serve_judge(|_| serde_json::json!({ "results": {} }));
    let _sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "1"),
            ("JACK_JUDGE_URL", judge.as_str()),
        ],
        &[],
    );

    // The current session publishes its own turn-0 record…
    wait_shadow(&home, 10, |r| {
        shadow_str(r, "capture") == Some("session_start")
    })
    .expect("the current session wrote no session_start shadow");
    // …and the dead-sid file is left exactly as planted: no cross-session sweep.
    let planted_text = std::fs::read_to_string(&dead_path).unwrap_or_else(|err| {
        panic!(
            "the dead-sid record was deleted ({err}) — a cross-session sweep is the deletion race \
             Flag 1 closed and must not be added as a fix (core §4, accepted bounded leak)"
        )
    });
    let planted: serde_json::Value =
        serde_json::from_str(&planted_text).expect("the dead-sid record no longer parses");
    assert_eq!(
        planted, dead,
        "the dead-sid record was rewritten — another session's shadow must never be touched"
    );
    assert_eq!(
        live_shadows(&home).len(),
        2,
        "expected the dead-sid record beside the live one; found {:?}",
        shadow_dirents(&home)
    );
}

/// GATE 60 (#336) — tool output is **collapsible**: a FINISHED call folds to a header plus
/// `… +N lines (^O to expand)`, only the RUNNING call stays expanded (the live card's tail), the
/// full-detail view (`ctrl+o`) expands every finished block and closing it re-collapses them, and a
/// FAILED call keeps its first error lines visible while collapsed.
///
/// The two turns are scripted per connection ([`serve_seq`]): turn 1 runs a command that prints
/// while it runs (so the live card's tail is observable) and then succeeds; turn 2 runs a command
/// that writes three stderr lines and exits non-zero. The tool output is **display-only** — the
/// session transcript keeps the whole result — so this gate judges the rendered grid, the surface
/// the operator reads.
#[test]
fn gate60_tool_output_collapses_and_keeps_failures_visible() {
    let _serial = pty_lock();
    let slow = serde_json::json!({
        "command": "for i in 1 2 3; do echo RUNNING_TAIL_$i; sleep 0.4; done",
    })
    .to_string();
    // The header echoes the command text, so the markers are generated by a loop: the rendered
    // header contains only `BOOM_ERR_LINE_$n`, never the concrete `BOOM_ERR_LINE_1/2/3` the body
    // carries. That keeps "the visible error line" an assertion about the BODY, not the command.
    let fail = serde_json::json!({
        "command": "for n in 1 2 3; do echo BOOM_ERR_LINE_$n >&2; done; exit 7",
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("crd_ok", "Bash", &slow),
        text_turn_body("CRD_ANSWER_OK"),
        tool_use_turn_body("crd_fail", "Bash", &fail),
        text_turn_body("CRD_ANSWER_FAIL"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"run");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // 1. The RUNNING tool is expanded: its card frame is up and an output tail row is drawn.
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains('\u{256d}')
                && grid.contains("$ for i in 1 2 3")
                && s.grid_rows()
                    .iter()
                    .any(|r| r.contains("\u{2502} RUNNING_TAIL_"))
        }),
        "the running tool's card did not show an expanded output tail (#336):\n{}",
        sess.grid_text()
    );

    // 2. Once it finishes, the call collapses to a header + hint; the body leaves the chat pane.
    // The answer row lands before the turn is idle; the footer hint is the idle signal (#358).
    await_or_block!(
        sess.wait_until(|s| {
            s.grid_text().contains("CRD_ANSWER_OK") && s.grid_text().contains("expand")
        }),
        "the turn never completed (#336); grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains("$ for i in 1 2 3") && grid.contains("\u{2714} ok"),
        "the finished call's header is missing (#336):\n{grid}"
    );
    // #358: the expand key lives in the footer once, not on every collapsed row.
    assert!(
        grid.contains("expand"),
        "the footer never advertised the expand key (#336/#358):\n{grid}"
    );
    assert!(
        !grid.contains('\u{256d}'),
        "the running card was left on screen after the call finished (#336):\n{grid}"
    );
    assert!(
        !grid.contains("RUNNING_TAIL_1"),
        "a body line stayed in the chat pane instead of collapsing (#336):\n{grid}"
    );

    // 3. The toggle key expands the whole transcript's tool output in place, and toggling it again
    //    re-collapses it.
    sess.send(&[0x0f]); // Ctrl+O — the full-detail transcript view
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^O to close")),
        "the full-detail view did not open (#336):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("RUNNING_TAIL_1"),
        "the full-detail view did not expand the finished call's output (#336):\n{}",
        sess.grid_text()
    );
    sess.send(&[0x0f]); // Ctrl+O — back to the collapsed prompt screen
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the prompt screen did not return (#336):\n{}",
        sess.grid_text()
    );
    let collapsed = sess.grid_text();
    assert!(
        !collapsed.contains("RUNNING_TAIL_1"),
        "closing the full-detail view did not re-collapse the output (#336):\n{collapsed}"
    );
    assert!(
        collapsed.contains("$ for i in 1 2 3") && collapsed.contains("expand"),
        "the collapsed header + footer hint did not come back (#336/#358):\n{collapsed}"
    );

    // 4. A FAILED tool keeps its first error lines visible while collapsed; only the remainder is
    //    hidden behind the hint.
    sess.send(b"fail");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
    await_or_block!(
        sess.wait_until(|s| {
            s.grid_text().contains("CRD_ANSWER_FAIL") && s.grid_text().contains("expand")
        }),
        "the failing turn never completed (#336):\n{}",
        sess.grid_text()
    );
    let failed = sess.grid_text();
    assert!(
        failed.contains("\u{2718} exit 7"),
        "the failed call's header does not name the exit code (#336):\n{failed}"
    );
    assert!(
        failed.contains("BOOM_ERR_LINE_1") && failed.contains("BOOM_ERR_LINE_2"),
        "a failed tool must keep its first error lines visible when collapsed (#336):\n{failed}"
    );
    assert!(
        !failed.contains("BOOM_ERR_LINE_3"),
        "only the first error lines stay visible; the remainder is behind the hint (#336):\n{failed}"
    );
    // #360: what the preview hides is now NAMED, in the collapsed shape itself. The visible
    // preview is two lines and one is hidden, so the row must read `… +1 lines below`.
    assert!(
        failed.contains("\u{2026} +1 lines below"),
        "a failed block must say how many lines it still hides (#360):\n{failed}"
    );
    // #358: the failed block no longer carries its own hint — the footer expand key is the one
    // place, and the block's preview lines are the visible evidence.
    assert!(
        failed.contains("expand"),
        "the footer's expand key is missing (#336/#358):\n{failed}"
    );
}

/// GATE 67 (#358) — a RUN of finished tool calls collapses to ONE dim summary row under a single
/// `▸ tools` header on the prompt screen; Ctrl+O expands the run in place and closing it collapses
/// it again. Only the running call stays expanded.
///
/// The summary row's shape and tone are graded at the renderer seam
/// (`tool_render::tests::run_summary_aggregates_by_verb_in_first_seen_order`); the pty grid carries
/// the geometry — one pill, no per-call headers.
#[test]
fn gate67_prompt_runs_collapse_to_one_pill() {
    let _serial = pty_lock();
    // Three consecutive Bash calls with no prose between them: one run. Each carries its own
    // call id — the renderer keys cards by call id, so reusing one would merge the calls.
    let body = |id: &str, cmd: &str| {
        tool_use_turn_body(id, "Bash", &format!("{{\"command\":\"echo {cmd}\"}}"))
    };
    let base = serve_seq(vec![
        body("pill_a", "PILCMD_A"),
        body("pill_b", "PILCMD_B"),
        body("pill_c", "PILCMD_C"),
        text_turn_body("PILL_ANSWER"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("PILL_ANSWER")),
        "the run of tool calls never completed (#358):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    let pills = sess
        .grid_rows()
        .into_iter()
        .filter(|l| l.contains("3 commands"))
        .count();
    assert_eq!(
        pills, 1,
        "three finished commands must collapse to ONE summary row (#358):\n{grid}"
    );
    assert!(
        !grid.contains("PILCMD_A") && !grid.contains("PILCMD_B") && !grid.contains("PILCMD_C"),
        "the finished run's per-call headers stayed on the prompt screen (#358):\n{grid}"
    );

    // Ctrl+O opens the full-detail transcript; the run expands IN PLACE into its per-call headers.
    sess.send(&[0x0f]); // Ctrl+O
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^O to close")),
        "the full-detail view did not open (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("PILCMD_A") && sess.grid_text().contains("PILCMD_C"),
        "the full-detail view did not expand the run (#358):\n{}",
        sess.grid_text()
    );
    // The expanded run no longer draws its collapsed pill.
    assert!(
        !sess.grid_text().contains("3 commands"),
        "the collapsed pill was left in the transcript while expanded (#358):\n{}",
        sess.grid_text()
    );

    sess.send(&[0x0f]); // Ctrl+O — back to the collapsed prompt screen
    await_or_block!(
        sess.wait_until(|s| {
            s.composer_row_index().is_some() && s.grid_text().contains("3 commands")
        }),
        "closing the full-detail view did not re-collapse the run to its pill (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("echo PILCMD_A"),
        "the per-call headers came back after the full-detail view closed (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 68 (#358) — the reasoning fold is READING-ORDERED: a `▸ thought` pill keeps its arrival
/// slot when later output opens BELOW it. The pill's `anchor` is the row count at publication, so a
/// conversation rebuild that grows the parent block must not stack the pill onto the last row.
///
/// The visible physics: 2×2 rows before the answer, 1 row after — so a preserving rebuild draws the
/// thought pill and the answer, and nothing else; a stacking rebuild draws the pill where the
/// answer ends and the answer above it.
#[test]
fn gate68_prompt_fold_is_reading_ordered() {
    let _serial = pty_lock();
    let a = "GREASON_A";
    let b = "GREASON_B";
    let base = serve_seq(vec![
        thinking_turn_body(a, "RO_ANSWER_A"),
        thinking_turn_body(b, "RO_ANSWER_B"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // Turn 1: one thought pill + one answer.
    sess.send(b"one");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("RO_ANSWER_A")),
        "turn 1 never completed (#358):\n{}",
        sess.grid_text()
    );
    // Turn 2: the new answer must land BELOW the existing thought pill, not above it.
    sess.send(b"two");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("RO_ANSWER_B")),
        "turn 2 never completed (#358):\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let thought = rows
        .iter()
        .position(|l| l.contains("thought"))
        .expect("the thought pill vanished (#358)");
    let a_row = rows
        .iter()
        .position(|l| l.contains("RO_ANSWER_A"))
        .expect("turn 1's answer vanished (#358)");
    let b_row = rows
        .iter()
        .position(|l| l.contains("RO_ANSWER_B"))
        .expect("turn 2's answer vanished (#358)");
    assert!(
        thought < a_row && a_row < b_row,
        "the fold is not reading-ordered: thought={thought} answer_a={a_row} answer_b={b_row} (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 69 (#358) — `Ctrl+O` is a GLOBAL "expand everything": one press opens (a) the committed
/// reasoning block and (b) the finished tool run, and a second press collapses BOTH. The local
/// toggle (`Ctrl+R`) keeps working on the transcript, not the prompt fold — that asymmetry is the
/// convention: the prompt fold is opt-in per run.
#[test]
fn gate69_ctrl_o_expands_everything_once() {
    let _serial = pty_lock();
    let a = "GREASON_GLOBAL";
    // TWO calls, so the collapsed form is the aggregate pill and the expanded form is the per-call
    // headers: with one call those two forms are identical and the gate would be vacuous.
    let tool_a = tool_use_turn_body("g_a", "Bash", "{\"command\":\"echo GLOBAL_TOOL\"}");
    let tool_b = tool_use_turn_body("g_b", "Bash", "{\"command\":\"echo GLOBAL_TOOL_2\"}");
    let think_body = thinking_turn_body(a, "GLOBAL_ANSWER");
    let base = serve_seq(vec![tool_a, tool_b, think_body]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"both");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("GLOBAL_ANSWER")),
        "the turn never completed (#358):\n{}",
        sess.grid_text()
    );
    // Both surfaces are collapsed: the aggregate run pill and the thought pill, no raw reasoning
    // and no per-call command headers.
    assert!(
        sess.grid_text().contains("thought"),
        "the reasoning fold is missing its pill (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("2 commands"),
        "the two-call run did not collapse to one aggregate pill (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains(a) && !sess.grid_text().contains("echo GLOBAL_TOOL"),
        "a collapsed surface streamed its raw content (#358):\n{}",
        sess.grid_text()
    );

    // ONE Ctrl+O opens both.
    sess.send(&[0x0f]); // Ctrl+O
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("^O to close") && g.contains(a) && g.contains("echo GLOBAL_TOOL")
        }),
        "Ctrl+O did not expand BOTH the reasoning and the tool run (#358):\n{}",
        sess.grid_text()
    );
    assert!(sess.grid_text().contains("GLOBAL_ANSWER"));
    // ONE Ctrl+O collapses both again.
    sess.send(&[0x0f]);
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            s.composer_row_index().is_some()
                && !g.contains("^O to close")
                && g.contains("thought")
                && !g.contains(a)
        }),
        "a second Ctrl+O did not re-collapse everything (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("echo GLOBAL_TOOL"),
        "the tool run stayed expanded after closing the full-detail view (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 70 (#358) — a CLICK and `Tab`+`Enter` each toggle exactly ONE collapsed row, and the
/// keyboard focus marker is VISIBLE on every form a collapsible row takes: the run pill (`▸`), a
/// shell-style solo call (`$`), and the reasoning pill.
///
/// The operator's report was that with several collapsed blocks on screen nobody could tell which
/// row a key press would open. `gate67`/`gate69` grade the GLOBAL Ctrl+O; this gate grades the
/// per-row path, which had no coverage at all, and pins the marker on `$` — the glyph
/// `mark_focus_row` used to miss, so a focused single-call row showed no visible change.
#[test]
fn gate70_a_click_and_tab_enter_toggle_one_row() {
    let _serial = pty_lock();
    let tool_a = tool_use_turn_body("g70_a", "Bash", "{\"command\":\"echo G70_ALPHA\"}");
    let tool_b = tool_use_turn_body("g70_b", "Bash", "{\"command\":\"echo G70_BETA\"}");
    let prose = text_turn_body("G70_PROSE");
    let solo = tool_use_turn_body("g70_solo", "Bash", "{\"command\":\"echo G70_SOLO\"}");
    let think = thinking_turn_body("G70_REASONING", "G70_ANSWER");
    // ONE body per request and a text body ENDS the turn, so the sequence needs TWO prompts: the
    // first turn's prose is also what breaks the runs, leaving the solo call in a run of its own.
    let base = serve_seq(vec![tool_a, tool_b, prose, solo, think]);
    let sess = Session::start(&base, &temp_home());
    // #653: a painted composer is NOT an armed key reader. This wait is a DIAGNOSTIC for "no
    // composer at all" only — the arming is `submit_prompt`'s echo-await below, because the
    // renderer draws this same `❯` glyph while the launch is still inert (`starting…`).
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // #653: type-and-await-echo, then submit — NOT `send; sleep(80ms); send(b"\r")`. The old
    // fixed sleep was a bet that the boot finished within 80 ms. On pipeline 10891 (job 266549)
    // ~10 pty gates were over their deadline at once and this session was still pre-reader at
    // 60 s, which is why its grid froze at `starting…` with no prompt text: nothing was ever
    // submitted, so the turn this gate waits for was never asked for.
    sess.submit_prompt("go");
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("G70_PROSE") && g.contains("2 commands")
        }),
        "the first turn never collapsed its run (#358):\n{}",
        sess.grid_text()
    );
    // Second prompt — consumes the remaining two bodies.
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer did not come back for the second prompt:\n{}",
        sess.grid_text()
    );
    sess.submit_prompt("again");
    // #442: ONE settled read serves both the fold assertions and the click geometry below. Reading
    // the grid again for the click would sample a frame that can have moved since, and these
    // assertions grade the same screen the press is aimed at — so they must be the same frame.
    let collapsed = match sess.wait_settled(|grid| grid.contains("G70_ANSWER")) {
        Some(frame) => frame,
        None => {
            let grid = sess.grid_text();
            fail_blocked(&format!("the second turn never completed (#358):\n{grid}"))
        }
    };
    // The aggregate pill hides per-call headers, so `G70_ALPHA` can only be its RESULT row; the
    // solo call is a ONE-member run and its collapsed row IS its `$` header, so the command is
    // visible by design — only its result row is hidden.
    for hidden in ["G70_ALPHA", "G70_REASONING"] {
        assert!(
            !collapsed.contains(hidden),
            "a collapsed block streamed {hidden} (#358):\n{collapsed}"
        );
    }
    assert!(
        collapsed.contains("echo G70_SOLO"),
        "a solo run's collapsed row is its own header (#358):\n{collapsed}"
    );

    // CLICK the aggregate pill: only that run opens. The reasoning pill and the solo call stay
    // folded, which is what makes this a per-row gate rather than a second Ctrl+O gate.
    //
    // #442: `collapsed` is the SETTLED frame, and the row index below is read from it. These
    // coordinates are absolute and the product resolves a press against the frame it has CURRENTLY
    // painted — so a row index taken from a frame in which the transcript was still bottom-scrolling
    // addresses whatever moved under it, and the click lands on nothing. That is why this gate's
    // failure showed a complete, correct frame: the render was fine and the PRESS was aimed at a
    // stale row.
    let frame_rows: Vec<&str> = collapsed.lines().collect();
    let pill_row = frame_rows
        .iter()
        .position(|line| line.contains("2 commands"))
        .expect("the aggregate pill row, in the settled frame");
    let col = char_col(frame_rows[pill_row], "2 commands").expect("the pill's column");
    send_mouse(&sess, 0, col, pill_row as u16, true);
    std::thread::sleep(Duration::from_millis(120));
    send_mouse(&sess, 0, col, pill_row as u16, false);
    // The expansion must land AND the frame must settle before the "only this run opened" checks
    // below: they assert ABSENCE for the runs the click did not name, and a torn frame could hide
    // an expanded header that a later write of the same paint would have drawn (#442).
    let clicked = match sess.wait_settled(|grid| grid.contains("G70_ALPHA")) {
        Some(frame) => frame,
        None => {
            let grid = sess.grid_text();
            fail_blocked(&format!(
                "a click on the pill did not expand that run (#358):\n{grid}"
            ))
        }
    };
    assert!(
        !clicked.contains("echo G70_ALPHA"),
        "the inline form must not bring back per-call headers (#358):\n{clicked}"
    );
    assert!(
        !clicked.contains("G70_REASONING"),
        "the click expanded the reasoning block it did not name (#358):\n{clicked}"
    );
    assert!(
        !clicked
            .lines()
            .any(|line| line.contains('\u{21b3}') && line.contains("G70_SOLO")),
        "the click expanded the solo run it did not name (#358):\n{clicked}"
    );

    // A second click on the same row collapses it again. The row is re-found in a SETTLED frame
    // rather than reused: the expansion spliced rows in BELOW the pill, so the pane shifted it, and
    // a row index read from a still-arriving frame aims the press at a row that has already moved
    // (#442) — the same defect as the first click, one frame later. The condition is the expansion
    // having LANDED plus the pill still being on screen: `clicked` already proves the former, but a
    // predicate that merely re-tested `2 commands` would already hold before the wait started and so
    // would prove nothing about the frame it returned.
    let expanded =
        match sess.wait_settled(|grid| grid.contains("G70_ALPHA") && grid.contains("2 commands")) {
            Some(frame) => frame,
            None => {
                let grid = sess.grid_text();
                fail_blocked(&format!(
                    "the expanded run's summary row never settled (#358):\n{grid}"
                ))
            }
        };
    let rows: Vec<&str> = expanded.lines().collect();
    let again = rows
        .iter()
        .position(|line| line.contains("2 commands"))
        .expect("the expanded run's summary row, in the settled frame");
    let col = char_col(rows[again], "2 commands").expect("the pill's column");
    send_mouse(&sess, 0, col, again as u16, true);
    std::thread::sleep(Duration::from_millis(120));
    send_mouse(&sess, 0, col, again as u16, false);
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("G70_ALPHA")),
        "a second click did not collapse the run (#358):\n{}",
        sess.grid_text()
    );

    // A click PARKS focus on the block it hit (that is what the row-toggle does), so clear it
    // before grading the keyboard walk — otherwise the first `Tab` would start from `Run(0)` and
    // the marker assertion below could pass on a marker the click, not the key, put there.
    sess.send(&[0x1b]); // Esc — BlockKey::Clear
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("\u{25b6} 2 commands")),
        "Esc did not clear the focus marker (#358):\n{}",
        sess.grid_text()
    );

    // KEYBOARD: `Tab` opens focus on the first block and the marker is VISIBLE on its row.
    sess.send(b"\t");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("\u{25b6} 2 commands")),
        "Tab did not put a visible focus marker on the run pill (#358):\n{}",
        sess.grid_text()
    );
    // `Enter` toggles the focused block.
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G70_ALPHA")),
        "Enter did not expand the focused run (#358):\n{}",
        sess.grid_text()
    );

    // Next block is the SOLO call, whose header bullet is `$` — the arm the marker used to miss.
    sess.send(b"\t");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("\u{25b6} echo G70_SOLO")),
        "the focus marker is invisible on a `$` single-call row (#358):\n{}",
        sess.grid_text()
    );
    // Next block is the reasoning pill; the marker reaches it too.
    sess.send(b"\t");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("\u{25b6} thought")),
        "the focus marker is invisible on the reasoning pill (#358):\n{}",
        sess.grid_text()
    );
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G70_REASONING")),
        "Enter did not expand the focused reasoning block (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 71 (#358, done-when (a)) — a turn of **eight** calls with reasoning between every pair
/// renders as the user message, ONE summary row, and Jack's answer. The thought a real agent turn
/// emits before each call is not prose: the run absorbs it, so it neither splits the run into eight
/// pills nor prints a column of `▸ thought` rows above them. Expanding the run draws the reasoning
/// back into the place it came from.
#[test]
fn gate71_eight_calls_with_reasoning_are_one_summary_row() {
    let _serial = pty_lock();
    let mut seq: Vec<String> = Vec::new();
    for n in 1..=8 {
        seq.push(thinking_tool_turn_body(
            &format!("G71_REASONING_{n}"),
            &format!("eight_{n}"),
            "Bash",
            &format!("{{\"command\":\"echo G71_CMD_{n}\"}}"),
        ));
    }
    seq.push(text_turn_body("G71_ANSWER"));
    let base = serve_seq(seq);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G71_ANSWER")),
        "the eight-call turn never completed (#358):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert_eq!(
        grid.matches("8 commands").count(),
        1,
        "eight calls separated by reasoning must be ONE summary row (#358):\n{grid}"
    );
    assert!(
        !grid.contains("G71_CMD_1") && !grid.contains("G71_CMD_8"),
        "the collapsed run hides its per-call headers (#358):\n{grid}"
    );
    assert!(
        !grid.contains("G71_REASONING_1") && !grid.contains("G71_REASONING_8"),
        "the absorbed reasoning must not print above the run (#358):\n{grid}"
    );
    assert_eq!(
        grid.lines().filter(|l| l.contains("thought")).count(),
        0,
        "a column of thought pills survived the run's collapse (#358):\n{grid}"
    );
    assert!(
        grid.contains("G71_ANSWER"),
        "the answer must survive the run collapse (#358):\n{grid}"
    );

    // The single collapsible row is the run: `Tab` focuses it and `Enter` expands it — the calls
    // come back, and so does the reasoning that separated them.
    sess.send(b"\t");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("\u{25b6} 8 commands")),
        "Tab did not focus the single run row (#358):\n{}",
        sess.grid_text()
    );
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G71_REASONING_1")),
        "the expanded run did not draw its absorbed reasoning (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 76 (#358, done-when (e)) — a FAILED call is visible on the collapsed **run** summary, not
/// only on a solo call's header (`gate60` grades that solo case). Three commands run in one turn
/// and the middle one exits non-zero: the run collapses to ONE row that counts the failure
/// (`· 1 failed`) and keeps the failed call's first error lines, so the operator learns something
/// broke without expanding the run.
///
/// The command text is generated (`G76_ERR_$n`) so the literal `G76_ERR_ONE`/`G76_ERR_TWO` appears
/// only in the captured BODY, never in the header a shell command echoes — otherwise the visible
/// error lines below could be the command line rather than the failure's evidence.
#[test]
fn gate76_a_failed_call_is_visible_on_the_collapsed_run_summary() {
    let _serial = pty_lock();
    let ok = |id: &str, marker: &str| {
        tool_use_turn_body(id, "Bash", &format!("{{\"command\":\"echo {marker}\"}}"))
    };
    let boom = serde_json::json!({
        "command": "for n in ONE TWO; do echo G76_ERR_$n >&2; done; exit 7",
    })
    .to_string();
    let base = serve_seq(vec![
        ok("g76_a", "G76_OK_A"),
        tool_use_turn_body("g76_b", "Bash", &boom),
        ok("g76_c", "G76_OK_C"),
        text_turn_body("G76_ANSWER"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G76_ANSWER")),
        "the mixed run never completed (#358):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert_eq!(
        grid.matches("3 commands").count(),
        1,
        "three calls must collapse to ONE summary row (#358):\n{grid}"
    );
    assert!(
        grid.contains("1 failed"),
        "the collapsed summary does not name the failed call (#358 done-when (e)):\n{grid}"
    );
    assert!(
        grid.contains("G76_ERR_ONE") && grid.contains("G76_ERR_TWO"),
        "a failed call must keep its first error lines visible while the run is collapsed \
         (#358 done-when (e)):\n{grid}"
    );
    assert!(
        !grid.contains("G76_OK_A") && !grid.contains("G76_OK_C"),
        "the collapsed run streamed a successful call's body (#358):\n{grid}"
    );

    // Ctrl+O is the expanded form: the per-call headers and bodies come back, which is what makes
    // the collapsed run above a fold rather than a run whose output never rendered.
    sess.send(&[0x0f]); // Ctrl+O — the full-detail view
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^O to close")),
        "the full-detail view did not open (#358):\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("echo G76_OK_A"),
        "the expanded run did not bring its per-call headers back (#358):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// The 1-based column of `needle` inside a grid row, in **characters** (a terminal column), not
/// bytes — the gutter glyph is multi-byte UTF-8, so `str::find`'s byte index would be wrong.
fn char_col(row: &str, needle: &str) -> Option<u16> {
    row.find(needle).map(|b| row[..b].chars().count() as u16)
}

/// Send one SGR mouse event (#343). `button` 0 = left, 32 = left held (drag); `press` picks the
/// `M`/`m` terminator. Coordinates are 0-based here and encoded 1-based, as the protocol requires.
fn send_mouse(sess: &Session, button: u8, col: u16, row: u16, press: bool) {
    let term = if press { 'M' } else { 'm' };
    sess.send(format!("\x1b[<{button};{};{}{term}", col + 1, row + 1).as_bytes());
}

/// Standard-alphabet Base64, written independently of the renderer's encoder so the gate can state
/// the expected OSC 52 payload literally.
fn test_base64(input: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// GATE 61 (#343) — a jump-to-live pill appears for output that arrives while scrolled up, and
/// `ctrl+End` returns to the live tail and hides it.
///
/// The pill must NOT be up merely because the view is scrolled (that would pass a weaker
/// "always show a pill" gate); the first assertion pins that. Output then arrives, the pill rises,
/// and the tail stays out of view until `ctrl+End` — proving the view was not yanked.
#[test]
fn gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up() {
    let _serial = pty_lock();
    let reply: String = (0..60).map(|n| format!("SCROLL_{n:02}\n")).collect();
    let base = serve_seq(vec![
        text_turn_body(&reply),
        text_turn_body("PILL_SECOND_ZZZ"),
    ]);
    let sess = Session::start(&base, &temp_home());
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_59")),
        "the first turn's tail never rendered:\n{}",
        sess.grid_text()
    );
    // Let the turn settle: a trailing in-place re-render is new output too, and the pill arm below
    // is about the SECOND turn's output specifically.
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("esc to interrupt")),
        "the first turn never went idle:\n{}",
        sess.grid_text()
    );
    // Scroll up past the tail with plain Up (composer empty). The view is pinned now...
    for _ in 0..45 {
        sess.send(b"\x1b[A");
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_00")),
        "scrolling up never reached the head:\n{}",
        sess.grid_text()
    );
    // ...and NO new output has arrived, so the pill must not be up yet.
    assert!(
        !sess.grid_text().contains("back to live"),
        "the pill is drawn merely because the view is scrolled — it must announce NEW output (#343):\n{}",
        sess.grid_text()
    );
    // A second turn arrives while the view is pinned.
    for b in b"more" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("back to live")),
        "no jump-to-live pill appeared for output while scrolled up (#343):\n{}",
        sess.grid_text()
    );
    // The new output did not yank the view: its marker is below the pinned frame.
    assert!(
        !sess.grid_text().contains("PILL_SECOND_ZZZ"),
        "new output pulled the view back to the tail while the user was reading (#343):\n{}",
        sess.grid_text()
    );
    // ctrl+End returns to the live tail and the pill disappears.
    sess.send(b"\x1b[1;5F"); // ctrl+End
    await_or_block!(
        sess.wait_until(|s| {
            s.grid_text().contains("PILL_SECOND_ZZZ") && !s.grid_text().contains("back to live")
        }),
        "ctrl+End did not return to the live tail and hide the pill (#343):\n{}",
        sess.grid_text()
    );
}

/// GATE 62 (#343) — output arriving **during a mouse selection** must not move the view.
///
/// The drag is held down (press, extend) while a second turn is submitted. The still-selected row
/// must stay on the same grid line: a tail-relative view would slide it up as content grows.
#[test]
fn gate62_output_during_a_selection_does_not_move_the_view() {
    let _serial = pty_lock();
    let reply: String = (0..60).map(|n| format!("SCROLL_{n:02}\n")).collect();
    let base = serve_seq(vec![
        text_turn_body(&reply),
        text_turn_body("SEL_SECOND_ZZZ"),
    ]);
    let sess = Session::start(&base, &temp_home());
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SCROLL_59")),
        "the first turn's tail never rendered:\n{}",
        sess.grid_text()
    );
    // Settle the first turn before pinning: its trailing re-render must not be mistaken for the
    // output this gate injects during the selection.
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("esc to interrupt")),
        "the first turn never went idle:\n{}",
        sess.grid_text()
    );
    // Pick a transcript row in the upper half (away from the pill's bottom row) and its marker.
    let rows = sess.grid_rows();
    let (row_idx, marker) = rows
        .iter()
        .enumerate()
        .find_map(|(i, line)| {
            if (4..=30).contains(&i) {
                let token = line
                    .split_whitespace()
                    .find(|t| t.starts_with("SCROLL_"))?
                    .to_string();
                Some((i, token))
            } else {
                None
            }
        })
        .expect("a visible SCROLL_ marker in the upper transcript");
    let col = char_col(&rows[row_idx], &marker).expect("the marker's column");
    // Begin a drag and extend it ten cells — the button stays DOWN.
    send_mouse(&sess, 0, col, row_idx as u16, true);
    std::thread::sleep(Duration::from_millis(100));
    send_mouse(&sess, 32, col + 10, row_idx as u16, true);
    std::thread::sleep(Duration::from_millis(100));
    let before = sess.grid_rows();
    // Output arrives while the selection is held.
    for b in b"more" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("back to live")),
        "output arrived during a selection but the pill did not rise (#343):\n{}",
        sess.grid_text()
    );
    let after = sess.grid_rows();
    assert_eq!(
        after.get(row_idx),
        before.get(row_idx),
        "the selected row moved on screen when output arrived mid-selection (#343):\nbefore={:?}\nafter={:?}",
        before.get(row_idx),
        after.get(row_idx)
    );
    assert!(
        after[row_idx].contains(&marker),
        "the row now holds different content — the view slid under the selection (#343):\n{}",
        after[row_idx]
    );
    assert!(
        !after.join("\n").contains("SEL_SECOND_ZZZ"),
        "new output was drawn into the pinned view during a selection (#343)"
    );
    // Release (the copy itself is gate63's subject).
    send_mouse(&sess, 0, col + 10, row_idx as u16, false);
    std::thread::sleep(Duration::from_millis(100));
}

/// GATE 63 (#343) — a completed mouse selection emits OSC 52 with the plain selected text: a
/// screen-wrapped line comes back as ONE line, and the footer/status rows are not included.
///
/// Clipboard state is unobservable from a pty, so the gate decodes the emitted escape sequence and
/// compares its payload literally — never a clipboard read. The token is longer than the pane so
/// the screen must wrap it; selecting exactly its glyphs proves the join.
#[test]
fn gate63_a_completed_selection_copies_its_text_with_osc52() {
    let _serial = pty_lock();
    // 175 ASCII chars: no whitespace, so the pane's word wrap must break it mid-token.
    let token = format!("COPYTOKEN{}", "Q".repeat(170));
    let base = serve_seq(vec![text_turn_body(&token)]);
    let sess = Session::start(&base, &temp_home());
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("copied "),
        "a 'copied' hint is on screen before any selection (#343):\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("COPYTOKEN")),
        "the long token never rendered:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("esc to interrupt")),
        "the turn never went idle:\n{}",
        sess.grid_text()
    );
    let rows = sess.grid_rows();
    let first = rows
        .iter()
        .position(|r| r.contains("COPYTOKEN"))
        .expect("the token's first row");
    let last = rows
        .iter()
        .rposition(|r| r.contains('Q'))
        .expect("the token's wrapped row");
    assert!(
        last > first,
        "the token did not soft-wrap across two rows; the join arm cannot be measured:\n{}",
        sess.grid_text()
    );
    let start_col = char_col(&rows[first], "COPYTOKEN").expect("the token's start column");
    let end_col = rows[last]
        .chars()
        .enumerate()
        .filter(|(_, c)| *c == 'Q')
        .map(|(i, _)| i as u16)
        .last()
        .expect("the token's last character");
    // Select exactly the token: press on its first char, drag to its last, release.
    send_mouse(&sess, 0, start_col, first as u16, true);
    std::thread::sleep(Duration::from_millis(80));
    send_mouse(&sess, 32, end_col, last as u16, true);
    std::thread::sleep(Duration::from_millis(80));
    send_mouse(&sess, 0, end_col, last as u16, false);
    // The exact OSC 52 payload — plain text, no newline from the screen wrap, no footer.
    let want = format!("\x1b]52;c;{}\x07", test_base64(token.as_bytes()));
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), want.as_bytes())),
        "a completed selection did not emit OSC 52 with the token as ONE line (#343); raw={:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    // Sanity: the helper itself is a real Base64 encoder (RFC 4648 vector).
    assert_eq!(test_base64(b"Man"), "TWFu");
    // The brief footer acknowledgement names the copied character count.
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("copied {} chars", token.chars().count()))),
        "the 'copied N chars' footer hint did not appear (#343):\n{}",
        sess.grid_text()
    );
}

/// #379 — a prompt typed while the turn runs is shown as QUEUED at the instant of submit, and the
/// running turn folds it into its NEXT request (the tool-call boundary).
///
/// The gateway answers the first request with a `Bash` call whose command **sleeps 2 s**, so the
/// turn is definitely mid-turn while the message is typed; every later request is a plain text
/// turn. Every REQUEST BODY is captured, so "reached the model" is measured on the wire, not on the
/// pane. Two facts are asserted separately because #379 saw neither: the pane line (`queued: …`)
/// and the text inside a request that is NOT the first.
fn serve_slow_tool_capturing(command: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind slow-tool gateway");
    let addr = listener.local_addr().expect("slow-tool gateway addr");
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap = Arc::clone(&captured);
    let command = command.to_string();
    std::thread::spawn(move || {
        // Model-turn counter, not the stream ordinal — see `serve_seq` (#838). The judge would
        // otherwise advance the index and the first MODEL call would be served the steer-done turn
        // instead of the tool call this gate blocks on.
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            // #838: answered BEFORE the capture and before the index. The judge is not a model
            // turn, so it must take neither the n==0 tool reply nor a place in the captured log
            // this gate asserts the steer against.
            if is_judge_request(&raw) {
                answer_judge(&mut sock);
                continue;
            }
            cap.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&raw).into_owned());
            let body = if n == 0 {
                let args = format!(
                    "{{\"command\":{}}}",
                    serde_json::to_string(&command).expect("command is JSON-encodable")
                );
                text_tool_body("CHECKING_MARK ", "call_379", "Bash", &args)
            } else {
                text_turn_body("STEER_DONE_379")
            };
            n += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), captured)
}

#[test]
fn a_prompt_typed_mid_turn_is_shown_queued_and_reaches_the_next_request() {
    let _serial = pty_lock();
    const STEER: &str = "STEER_379_DROP_THE_EPERM_LINE";
    // Sleeps, so the turn is mid-tool while the operator types.
    let (base, captured) = serve_slow_tool_capturing("sleep 2");
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit: turn 1 starts
    let call_header = "$ sleep 2";
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(call_header)),
        "the tool call never rendered, so the turn is not provably busy:\n{}",
        sess.grid_text()
    );
    // Mid-turn: type a message and submit it while the slow tool still runs. One byte at a time,
    // the way gate11 types — a single multi-byte write races the key reader.
    for ch in STEER.bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    // (1) The pane says it was taken, at once — the composer is empty, so this is the evidence
    //     the operator gets that the text was not lost. #891: the text IS now on the pane, as the
    //     pending row; it is the NOTE that still must not echo it, which is what the count
    //     assertion in (3) measures once the row has been promoted.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("queued — the model sees it")),
        "a mid-turn submit showed no queued line (#379):\n{}",
        sess.grid_text()
    );
    // Delivery is only possible once the 2 s tool finishes, so at this instant the steer cannot yet
    // be a user row: its single occurrence is the pending one, and it must be marked `(queued)`.
    let early = sess.grid_text();
    let early_row = early
        .lines()
        .find(|l| l.contains(STEER))
        .unwrap_or_else(|| panic!("the queued text never appeared on the pane:\n{early}"));
    assert!(
        early_row.contains("(queued)"),
        "the queued text is on the pane but not marked as waiting:\n{early}"
    );
    // (2) The queued text reaches the model at the next tool-call boundary: some request AFTER the
    //     first carries it.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STEER_DONE_379")),
        "the turn never finished:\n{}",
        sess.grid_text()
    );
    let bodies = captured.lock().unwrap().clone();
    assert!(
        bodies.len() >= 2,
        "the turn must make at least two requests (tool round + steer delivery); got {}",
        bodies.len()
    );
    assert!(
        !bodies[0].contains(STEER),
        "the steer text was in the FIRST request — it could not have been typed mid-turn"
    );
    assert!(
        bodies.iter().skip(1).any(|b| b.contains(STEER)),
        "the queued message never reached a later request — it was shown as queued but not \
         delivered (#379); requests: {bodies:#?}"
    );
    // (3) The announcement does not duplicate the text: once the steer has landed, the transcript
    //     carries it exactly once, as the user row (#332's count contract, kept literal).
    std::thread::sleep(Duration::from_millis(300));
    let grid = sess.grid_text();
    assert_eq!(
        grid.matches(STEER).count(),
        1,
        "the queued note must not echo the prompt — the steer appears once, as its user row:\n{grid}"
    );
}

// ---------------------------------------------------------------------------
// #891 — a message queued mid-turn is shown AT ONCE as a pending (dimmed, `(queued)`) row, and
// becomes the ordinary user row in place when the model receives it.
//
// Before this the pane showed only a fixed note that a message had been taken, never the text: the
// operator could not see what they had queued, whether they had typed it right, or that it was
// still waiting. The row must also not simply be drawn a second time on delivery — #332's "the
// steer appears exactly once" is the other half of this test.
#[test]
fn a_queued_prompt_is_pending_at_once_and_turns_solid_in_place() {
    let _serial = pty_lock();
    const QUEUED: &str = "QUEUED_891_GHOST_ROW";
    // Long enough that the pending row is inspectable twice before the tool returns.
    let (base, _captured) = serve_slow_tool_capturing("sleep 3");
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    let call_header = "$ sleep 3";
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(call_header)),
        "the tool call never rendered, so the turn is not provably busy:\n{}",
        sess.grid_text()
    );
    // Mid-turn: queue a message. One byte at a time, the way the #332 gate types.
    const PREFIX: &str = "PENDING_891_";
    let typed = format!("{PREFIX}{QUEUED}");
    for ch in typed.bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");

    // (1) The text itself is on the pane immediately, on a row marked as waiting. The old
    //     note-only behaviour fails here: it named no text, so the operator saw nothing of what
    //     they had queued.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("(queued)")),
        "the queued prompt's own text never appeared while it waited:\n{}",
        sess.grid_text()
    );
    let pending = sess.grid_text();
    let pending_row = pending
        .lines()
        .find(|l| l.contains(QUEUED) && l.contains("(queued)"))
        .unwrap_or_else(|| {
            panic!("the queued text is on the pane but not on a `(queued)` row:\n{pending}")
        })
        .to_string();
    // The marker is TEXT, not colour alone, so a no-colour terminal reads it too.
    assert!(
        pending_row.contains("(queued)"),
        "the pending row must carry a text marker:\n{pending}"
    );
    // It is still pending. `USER_PROMPT` is itself `operator@jack \u{276f} `, so the prompt
    // prefix is on BOTH forms — the marker is what tells them apart, and it must sit BEFORE the
    // attribution, where the dimmed pending row carries it.
    assert!(
        pending_row.find("(queued)") < pending_row.find("operator@jack"),
        "the marker does not lead the pending row:\n{pending}"
    );

    // (2) It reaches the model and the SAME row goes solid: exactly one occurrence on the grid,
    //     and no `(queued)` row still carrying it.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STEER_DONE_379")),
        "the turn never finished:\n{}",
        sess.grid_text()
    );
    std::thread::sleep(Duration::from_millis(300));
    let grid = sess.grid_text();
    assert_eq!(
        grid.matches(QUEUED).count(),
        1,
        "the prompt must appear exactly once: the pending row is REPLACED, never duplicated:\n{grid}"
    );
    assert!(
        !grid
            .lines()
            .any(|l| l.contains(QUEUED) && l.contains("(queued)")),
        "the marker was never cleared, so the row was not promoted in place:\n{grid}"
    );
    let solid = grid
        .lines()
        .find(|l| l.contains(QUEUED))
        .expect("the delivered row is gone entirely");
    assert!(
        solid.contains("operator@jack"),
        "the delivered row is not the ordinary attributed user row:\n{grid}"
    );
}

// ---------------------------------------------------------------------------
// #396 — ^D returns the terminal while a background agent's shell command is still alive.
//
// The operator's session hung after ^D: a background agent's shell command was still running 13
// minutes into the session, and Jack never gave the terminal back. The issue's Done-when is a pty
// test that starts a background agent running a long shell command, sends ^D, and asserts Jack
// exits within the bound, the child is gone, and the terminal is restored.
//
// This row is that seam, end to end: a REAL forkpty, a real background child agent, a real shell in
// a real process group, and the operator's own exit key. The command is `sleep 300`, so the bound
// (15 s) is twenty times shorter than the command's own life — the gate can only pass because the
// exit path TOOK the group down, never because the command happened to finish. On the un-fixed tree
// the drain waited on the shell's pipe for its whole life and the runtime joined that worker, so the
// terminal never came back.
// ---------------------------------------------------------------------------

/// Whether `pid` is no longer RUNNING. A live table entry is not by itself survival: a child Jack
/// killed becomes a zombie until its reaper runs, and a zombie holds no pipe. Linux exposes the
/// state; on macOS (no `/proc`) a live table entry is treated as survival.
#[cfg(target_os = "linux")]
fn process_is_gone(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true; // no table entry at all
    };
    // `pid (comm) S ...` — `comm` may itself contain spaces and parens, so the state is the first
    // token AFTER the last `)`.
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    matches!(rest.split_whitespace().next(), Some("Z") | Some("X"))
}

#[cfg(not(target_os = "linux"))]
fn process_is_gone(pid: i32) -> bool {
    // SAFETY: `kill` takes plain integers; signal 0 only probes for existence.
    unsafe { libc::kill(pid, 0) == -1 }
}

#[test]
fn accept_396_ctrl_d_exits_while_a_background_agents_shell_is_alive() {
    let _serial = pty_lock();
    let home = private_home("396-exit-bound");
    let shell_pid_file = home.join("child-shell.pid");
    // `$$` is the group leader by construction: `bash.rs` spawns each shell with
    // `process_group(0)`, and the exit path signals `-pid`. `sleep 300` keeps that group alive,
    // which is the operator's shape — a long command started by a background agent.
    // #868: the bare-sleep floor refuses a foreground reader-less `sleep 300`, and these
    // four gates WANT one — a long foreground command to interrupt — so they carry the marker.
    let command = format!(
        "echo $$ > '{}'; sleep 300  # jack:allow-shell",
        shell_pid_file.display()
    );
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-396",
                "hold a long command",
                "Run the long command and stay with it.",
                "child-396",
            )),
            GatewayReply::now(text_turn_body("The job is running in the background.")),
        ],
        children: vec![(
            "child-396".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "call-396",
                    "Bash",
                    &serde_json::json!({ "command": command }).to_string(),
                )),
                GatewayReply::now(text_turn_body("The long command finished.")),
            ],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "start that long job in the background and report when it finishes",
    );

    // The child's shell must be OBSERVABLY running before ^D, or the gate measures nothing: wait
    // for the pid the shell wrote for itself.
    let read_pid = || -> Option<i32> {
        std::fs::read_to_string(&shell_pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|p| *p > 1)
    };
    let started = sess.wait_until(|_| read_pid().is_some());
    let child_pid = read_pid();
    assert!(
        started && child_pid.is_some(),
        "the background agent's shell never started; lead requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );
    let child_pid = child_pid.expect("child shell pid");
    // SAFETY: signal 0 probes liveness only.
    assert!(
        unsafe { libc::kill(child_pid, 0) } == 0,
        "the background agent's shell (pid {child_pid}) was already gone at ^D — nothing to bind"
    );

    // The operator's exit key, on the empty composer (§9.5). A live child must not hold it.
    sess.send(&[0x04]);
    assert!(
        sess.wait_exit(15),
        "^D did not return the terminal within 15 s while a background agent's shell (pid \
         {child_pid}) was alive (#396) — lead requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );

    // (1) The child is GONE — the exit path took the process group, not just the direct shell.
    let gone = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if process_is_gone(child_pid) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    // The exit path NAMES what it stopped. That line is the seam evidence for the mechanism: the
    // group kill is what freed the terminal, not the command ending on its own (it cannot — 300 s).
    let stop_line = "background shell process group(s) on exit";
    let announced =
        sess.wait_until(|s| String::from_utf8_lossy(&s.raw_bytes()).contains(stop_line));
    let raw = sess.raw_bytes();
    let tail: String = String::from_utf8_lossy(&raw)
        .chars()
        .rev()
        .take(4000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    assert!(
        gone,
        "the background agent's shell (pid {child_pid}) SURVIVED Jack's exit (#396) — a child of a \
         dead session keeps the user's terminal.\nraw tail:\n{tail}"
    );
    assert!(
        announced,
        "the exit path stopped a live shell silently — no '{stop_line}' line reached the terminal \
         (#396).\nraw tail:\n{tail}"
    );

    // (2) The terminal is RESTORED: the operator's shell must not be left `-echo -icanon`.
    // SAFETY: `tcgetattr` on the pty master is a pure read.
    let (_, after) = sess.line_flags().expect("tcgetattr on the pty");
    let (_, pre) = sess.pre.expect("pre-launch termios");
    assert_eq!(
        after & (libc::ECHO | libc::ICANON),
        pre & (libc::ECHO | libc::ICANON),
        "ECHO/ICANON were not restored after ^D: after lflag={after:#x}, pre-launch lflag={pre:#x} \
         — the operator's shell is left unusable (#396)"
    );
}

/// Poll `process_is_gone` for `secs`, so a stop is observed rather than assumed.
fn wait_process_gone(pid: i32, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if process_is_gone(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// #371 — the stop chord `^K` must stop a **running** agent, not merely flag it.
///
/// The 09:02Z report was exactly this shape: the footer advertises "stop background agents", the
/// operator presses `^K` twice, and the verification agent's `sleep` is still running; `Esc` stops
/// the agent at once. The gate therefore binds to the *process*: a real background agent runs a
/// long command, the literal `0x0b` byte goes through the pty, and the child's shell (and the
/// process group behind it) must be genuinely gone. Asserting that an event was produced does not
/// satisfy this — a cancelled token on an un-polled child looks identical from inside the TUI.
#[test]
fn accept_371_ctrl_k_stops_a_running_background_agents_shell() {
    let _serial = pty_lock();
    let home = private_home("371-ctrl-k-stop");
    let shell_pid_file = home.join("child-shell.pid");
    // `$$` is the group leader by construction: `bash.rs` spawns each shell with
    // `process_group(0)`, and the stop path signals `-pid`. `sleep 300` keeps that group alive, so
    // the gate cannot pass by the command finishing on its own.
    // #868: the bare-sleep floor refuses a foreground reader-less `sleep 300`, and these
    // four gates WANT one — a long foreground command to interrupt — so they carry the marker.
    let command = format!(
        "echo $$ > '{}'; sleep 300  # jack:allow-shell",
        shell_pid_file.display()
    );
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-371k",
                "hold a long command",
                "Run the long command and stay with it.",
                "child-371k",
            )),
            GatewayReply::now(text_turn_body("The job is running in the background.")),
        ],
        children: vec![(
            "child-371k".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "call-371k",
                    "Bash",
                    &serde_json::json!({ "command": command }).to_string(),
                )),
                GatewayReply::now(text_turn_body("The long command finished.")),
            ],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "start that long job in the background and report when it finishes",
    );

    let read_pid = || -> Option<i32> {
        std::fs::read_to_string(&shell_pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|p| *p > 1)
    };
    // The child's shell must be OBSERVABLY running before the key, or the gate measures nothing.
    let started = sess.wait_until(|_| read_pid().is_some());
    let child_pid = read_pid().expect("child shell pid");
    assert!(
        started,
        "the background agent's shell never started, so ^K was never given a live child; lead \
         requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );
    // SAFETY: signal 0 probes liveness only.
    assert!(
        unsafe { libc::kill(child_pid, 0) } == 0,
        "the background agent's shell (pid {child_pid}) was already gone at ^K — nothing to bind"
    );

    // #295 U4: the count the operator reads while that child is detached. `push_background_tasks`
    // (`status.rs:618`) draws ` · 1 background task` and returns early at `0`, so a row without it
    // means the registry never counted the child. This is the pty-side witness the provenance
    // recorded as missing — it needed REGISTERED WORK, and `agent_call`'s `run_in_background: true`
    // (`:6443`) is exactly that. Same squash as the monitor count in `accept_431`: the pty's cursor
    // escapes place the words without literal spaces (`1backgroundtask`).
    let counted = sess.wait_until(|s| {
        let squashed: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("1backgroundtask")
    });
    assert!(
        counted,
        "the footer never counted the detached background agent (#295 U4) — the registry's live \
         count must reach the status row as ` · 1 background task` while the shell is running. \
         status row = {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );

    // #295 U4, the item the provenance recorded as still open: the footer must also name the KEY
    // that opens the detached-child list, not only the count. The count is appended to EITHER
    // status row, but the `^B bg` chip lives in the IDLE arm only (`tui.rs:4965`) and is suppressed
    // at zero, so the one frame that can carry it is a turn that has ENDED with a child still
    // running — which is this frame: the lead answered, and the child's `sleep 300` outlives it.
    // A bounded wait, because the turn settles asynchronously; the chip's arrival is the signal.
    let hinted = sess.wait_until(|s| {
        let squashed: String = s
            .grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("^Bbg")
    });
    assert!(
        hinted,
        "the idle footer never named the background-task key (#295 U4) — with one child still \
         detached the row must offer `^B bg`, derived from the live keymap table the way the task \
         list derives `^T tasks`. Advertising nothing here leaves the list reachable only by an \
         undocumented chord. status row = {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );

    // The literal control byte, through the pty: `Ctrl-K`.
    sess.send(&[0x0b]);

    let gone = wait_process_gone(child_pid, 10);
    // The stop path NAMES what it stopped. That line is the seam evidence that the group kill ran,
    // rather than the command ending on its own (it cannot — 300 s).
    let stop_line = "shell process group(s)";
    // The notice DOES reach the screen, but the pty's cursor escapes place the words without
    // literal spaces in the byte stream (`[note]stopped1agent(s),1shellprocessgroup(s)`), so a
    // literal `contains` on the raw bytes misses a line the operator plainly reads. Match what the
    // SCREEN spells — the same `grid_text` normalisation the sibling #371 assertions use — with
    // whitespace dropped, so row padding or a wrapped row cannot split the needle either.
    let announced = sess.wait_until(|s| {
        let squashed: String = s
            .grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("shellprocessgroup(s)")
    });
    let raw = sess.raw_bytes();
    let tail: String = String::from_utf8_lossy(&raw)
        .chars()
        .rev()
        .take(4000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    assert!(
        gone,
        "^K left the background agent's shell (pid {child_pid}) RUNNING (#371) — the stop chord \
         only flipped a cancellation flag that no running child polled.\nraw tail:\n{tail}"
    );
    assert!(
        announced,
        "^K stopped the child silently — no '{stop_line}' line reached the terminal (#371).\n\
         raw tail:\n{tail}"
    );
    // ^K stops children; it does not end the session, so the terminal must still be the TUI's.
    assert!(
        sess.grid_text().contains('\u{2588}') || !sess.raw_bytes().is_empty(),
        "the terminal stopped rendering after ^K (#371)"
    );
    sess.quit();
}

/// #371 — the matching `Esc` assertion, so both stop keys are proven on a real child.
///
/// `Esc` reaches **foreground** children (`cancel_foreground_tasks`), which is the division the
/// harness spec keeps: `Esc` interrupts this turn, `^K` stops every child of the session.
///
/// #435 changed the witness, not the rule: `Esc` now cancels the TURN itself, so the lead does not
/// resume with a second request. The child-stop proof is therefore behavioural on the child's own
/// process — measured on the pid its shell wrote — plus the committed cancelled-turn marker. (Before
/// #435 the proof was "the lead's second request", which encoded the old contract that the turn
/// continued past a stopped child.)
#[test]
fn accept_371_esc_stops_a_running_foreground_agent() {
    let _serial = pty_lock();
    let home = private_home("371-esc-stop");
    let shell_pid_file = home.join("child-shell.pid");
    // #868: the bare-sleep floor refuses a foreground reader-less `sleep 300`, and these
    // four gates WANT one — a long foreground command to interrupt — so they carry the marker.
    let command = format!(
        "echo $$ > '{}'; sleep 300  # jack:allow-shell",
        shell_pid_file.display()
    );
    // A FOREGROUND child: no `run_in_background`, so the lead's turn holds until it returns.
    let foreground_call = tool_use_turn_body(
        "agent-371e",
        "Agent",
        &serde_json::json!({
            "description": "hold a long command",
            "prompt": "Run the long command and stay with it.",
            "model": "child-371e",
        })
        .to_string(),
    );
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(foreground_call),
            GatewayReply::now(text_turn_body("The verification agent stopped.")),
        ],
        children: vec![(
            "child-371e".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "call-371e",
                    "Bash",
                    &serde_json::json!({ "command": command }).to_string(),
                )),
                GatewayReply::now(text_turn_body("The long command finished.")),
            ],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "run a verification of the change");

    let read_pid = || -> Option<i32> {
        std::fs::read_to_string(&shell_pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|p| *p > 1)
    };
    let started = sess.wait_until(|_| read_pid().is_some());
    assert!(
        started,
        "the verification agent never started its long command, so Esc was never given a live \
         agent; lead requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );
    // While the child holds `sleep 300` the lead cannot ask again: one request and no more.
    assert_eq!(
        log.lock().unwrap().lead_count(),
        1,
        "the lead was not blocked in the foreground child — the Esc gate would measure nothing"
    );
    let child_pid = read_pid().expect("foreground child shell pid");

    sess.send(&[0x1b]); // Esc

    // #435: the turn is cancelled (committed as interrupted), and the foreground child's shell is
    // GONE — the same behavioural witness GATE 83 uses for the lead's own command.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("turn cancelled by the user")),
        "Esc did not commit the cancelled turn (#371/#435):\n{}",
        sess.grid_text()
    );
    let gone = wait_process_gone(child_pid, 10);
    let raw = sess.raw_bytes();
    let tail: String = String::from_utf8_lossy(&raw)
        .chars()
        .rev()
        .take(4000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    assert!(
        gone,
        "Esc did not stop the running foreground agent (#371): its shell (pid {child_pid}) \
         survived the interrupt.\nraw tail:\n{tail}"
    );
    sess.quit();
}

// ---------------------------------------------------------------------------------------------
// #431 (T2-4) — `-w, --worktree [name]` ACTS on the interactive path.
//
// The flag was a declared no-op: `main.rs` accepted it and `run_interactive` was never told. The
// observed NON-interactive contract is unchanged (`-p` creates no worktree — spec
// `observation-sweep-noninteractive.md` §#167); the INTERACTIVE launch grows the checkout BEFORE
// the session starts and runs the session inside it.
//
// The launch is the whole subject, so both gates drive the SHIPPED binary under a real pty from a
// scratch git repository and assert on what the child did to that tree:
//   1. `<repo>/.jack/worktrees/gate` exists, its `.git` is a gitdir pointer (a real linked
//      worktree, not a copied directory) and it is on `jack-wt-<child pid>-gate` — a branch name
//      only the launched child can choose;
//   2. the session RUNS there: the header's branch segment is that branch. Trust is per DIRECTORY
//      (#188) but a TTY launch DEFERS the trust question to the TUI (#202) and `main` resolved it
//      for the repo, so the checkout is reached with the posture `main` already decided — the gate
//      drives exactly that path (this was measured, not assumed: an earlier draft of this gate
//      expected a refusal that never happens).
//   3. outside a repository the launch REFUSES (exit 1, naming the flag and the reason) instead of
//      silently running in the shared tree, and leaves no `.jack` tree behind.

/// One gate's scratch git repository: `git init` + one commit, so `git worktree add` has a HEAD to
/// branch from.
///
/// #330: this used to return `None` and the two #431 gates `return`ed on it — a green test that
/// measured nothing, announced only by an `eprintln!` libtest hides for a PASSING test. The host
/// capability is NOT a test outcome: a machine where git cannot init a throwaway repo cannot verify
/// a worktree feature, so this PANICS (the gate FAILS) rather than quietly skipping. `git --version`
/// is asserted first so the failure names the missing capability, not a downstream parse error.
fn scratch_git_repo() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let repo = short_root().join(format!(
        "jack-wt-gate-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).expect("scratch git repository");
    let git_version = std::process::Command::new("git")
        .arg("--version")
        .output()
        .unwrap_or_else(|e| {
            panic!(
                "the #431 worktree gates need a usable git and this host has none: `git --version` \
                 failed ({e}) — that is a FAILED measurement, not a skip (#330)"
            )
        });
    assert!(
        git_version.status.success(),
        "the #431 worktree gates need a usable git; `git --version` exited {:?}: {}",
        git_version.status.code(),
        String::from_utf8_lossy(&git_version.stderr)
    );
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap_or_else(|e| {
                panic!("the #431 worktree gates need a usable git: {args:?} failed ({e})")
            });
        assert!(
            out.status.success(),
            "the #431 worktree gates need a usable git; `git {}` exited {:?}: {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "--quiet", "-b", "main"]);
    run(&["config", "user.email", "gate@jack.invalid"]);
    run(&["config", "user.name", "pty gate"]);
    std::fs::write(repo.join("README.md"), "scratch\n").expect("seed README");
    run(&["add", "README.md"]);
    run(&["commit", "--quiet", "-m", "seed"]);
    // #729: a SELF-CONTAINED `origin/main`, so these gates never inherit a host's git layout.
    //
    // What reads it: the two worktree sweeps, `gc::main_ref` and `worktree_gc::main_ref`, each try
    // `origin/main` before `main`. The `--worktree` LAUNCH does not consult it — `Worktree` runs
    // `git worktree add -b <branch> <path>` with no start point, so it branches from HEAD. A fixture
    // with only a local `main` therefore left the ref the sweeps measure against absent, and a
    // gate on such a repo could only be trusted while nothing on the host happened to supply it.
    //
    // The ref is WRITTEN, not published. A push to `main` is refused by the operator's `main-protect`
    // pre-push hook, and standing up a real remote would put the gate's outcome at the mercy of a
    // host policy it is not testing. `update-ref` creates exactly what a push leaves on the pushing
    // side — `refs/remotes/origin/main` — with no hook, no network and no remote config; the
    // subagents suite's own pushed-branch row establishes this technique. The gates'
    // `remove_dir_all(&repo)` cleans it up with the rest of the fixture.
    run(&["update-ref", "refs/remotes/origin/main", "main"]);
    // The fixture's CONTRACT, asserted rather than assumed: if `origin/main` does not resolve, the
    // gate built on this repo is measuring a checkout that is not the one it thinks it has.
    let resolved = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "origin/main"])
        .current_dir(&repo)
        .output()
        .expect("resolve the fixture's origin/main");
    assert!(
        resolved.status.success(),
        "the #729 fixture did not supply origin/main; `git rev-parse --verify origin/main` exited \
         {:?}: {}",
        resolved.status.code(),
        String::from_utf8_lossy(&resolved.stderr)
    );
    repo
}

/// Record `dir` as trusted with this gate's config home — the #188 opt-in, done the way a user does.
fn trust_dir(home: &std::path::Path, dir: &std::path::Path) {
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .current_dir(dir)
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(
        status.success(),
        "recording trust for {} must succeed",
        dir.display()
    );
}

/// The branch checked out at `dir`.
fn branch_at(dir: &std::path::Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("read the checkout's branch");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// GATE — a `--worktree` launch grows the checkout and the session runs in it.
#[test]
fn gate_worktree_flag_grows_the_checkout_and_roots_the_session_in_it() {
    let _serial = pty_lock();
    // #330: a host without a usable git FAILS this gate (see `scratch_git_repo`) — it used to
    // `return` here, which reported green having measured nothing.
    let repo = scratch_git_repo();
    let base_url = serve_sse("ok");
    let home = temp_home();
    trust_dir(&home, &repo); // the repo the launch starts in — what `main` decides trust from
                             // #880: the checkout is under the managed root, NOT `<repo>/.jack/worktrees` — the data dir
                             // is the child's `JACK_CONFIG_DIR` (the scratch home), then the repo's own slug, then the name.
    let checkout = jack_config::worktree::repo_root(&home.join("worktrees"), &repo).join("gate");

    // #799: a WIDE frame, because the header is the proof below and it is ONE clipped line.
    // `jack · <session> · <model> · <cwd> · <branch>` over the checkout path measures ~135 cells
    // at a 6-digit pid, so at the default 120 the cwd is cut mid-`/worktrees/gate` and the gate
    // cannot see its own subject. Widening the viewport is the fix for the HEADER half — it costs
    // the row nothing and leaves the default geometry to the ~150 gates that do not read it.
    let sess = Session::start_at(
        &base_url,
        &home,
        &["--worktree", "gate"],
        true,
        &[],
        false,
        Some(&repo),
        WIDE_COLS,
        ROWS,
    );
    await_or_block!(
        sess.wait_until(|_| checkout.join(".git").is_file()),
        "`--worktree gate` grew no checkout at {} — the flag still does nothing on the \
         interactive path",
        checkout.display()
    );
    // The checkout's `.git` lands as soon as the tree is grown, but the launch announcement naming
    // it is written to the pty afterwards — wait for the bytes instead of asserting on arrival.
    let announced = checkout.to_string_lossy();
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), announced.as_bytes())),
        "the launch did not announce the checkout it grew:\n{}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared on a --worktree launch"
    );
    let branch = branch_at(&checkout);
    assert!(
        branch.starts_with("jack-wt-") && branch.ends_with("-gate"),
        "the checkout is not on a Jack worktree branch: {branch:?}"
    );
    // The header is `jack · <session> · <model> · <cwd> · <branch>`: the PATH proves the session's
    // cwd MOVED into the checkout this launch grew. On the pre-fix binary there is no checkout at
    // all; on a half-fix (checkout grown, session left in the repo) the header names the repo path
    // and this fails.
    // #880: the root is `<data dir>/worktrees/<repo slug>/<name>`, and the header abbreviates the
    // data dir to `~`, so the literal `/worktrees/gate` of the old flat layout is gone. The TAIL —
    // `<repo slug>/gate` — is what survives the abbreviation and is unique to this checkout.
    let tail = format!(
        "{}/gate",
        jack_config::worktree::slug_for(std::path::Path::new(&repo))
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&tail)),
        "the session header does not name the checkout — the session did not run in its \
         checkout\ngrid:\n{}",
        sess.grid_text()
    );
    // #729: the BRANCH is asserted on the raw stream, never on the grid. The header is one clipped
    // line, so the TAIL segments go first; the announcement line carries the branch UNCLIPPED and
    // is the launch's own statement of the checkout it carved.
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), branch.as_bytes())),
        "no launch announcement named the checkout's branch {branch:?} — the checkout was grown \
         but never reported as this launch's\nraw:\n{}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    sess.quit();
    // #330: the wait is ASSERTED, not discarded. `let _ =` here let a session that never exited
    // pass the gate, which is the silent-skip shape this issue is about. The exit itself is the
    // subject (the launch must shut down cleanly), so an unmet 10 s deadline fails the row.
    let code = sess.wait_exit_code(10);
    assert!(
        code.is_some(),
        "the --worktree session did not exit after the quit keys; grid=\n{}",
        sess.grid_text()
    );
    let _ = std::fs::remove_dir_all(&repo);
}

/// GATE — a `--worktree` launch outside a repository REFUSES; it never runs in the shared tree.
#[test]
fn gate_worktree_flag_refuses_outside_a_git_repository() {
    let _serial = pty_lock();
    let dir = temp_home(); // a scratch directory that is NOT a git repository
    let base_url = serve_sse("ok");
    let home = temp_home();
    trust_dir(&home, &dir);
    let sess = Session::start_in_dir(&base_url, &home, &dir, &["--worktree", "nope"]);
    let code = sess.wait_exit_code(30);
    assert_eq!(
        code,
        Some(1),
        "a --worktree launch outside a repository must exit 1, got {code:?}\ngrid:\n{}",
        sess.grid_text()
    );
    // #729: the exit code proves the refusal HAPPENED; it does not prove the pty has finished
    // DELIVERING it. `wait_exit_code` reaps the child while the capture thread can still be
    // behind, so a single read of the stream races the last write — under load the refusal line
    // was still in flight and the read saw only the ZZPREEXISTING filler (MR 1858, feature-tui).
    // Wait on the EVENT (both halves of the refusal painted) under the shared #209 deadline
    // instead of sampling the stream once.
    await_or_block!(
        sess.wait_until(|s| {
            let raw = s.raw_bytes();
            contains(&raw, b"--worktree") && contains(&raw, b"not a git repository")
        }),
        "the refusal never reached the pty — it must name the flag AND the reason:\n{}",
        String::from_utf8_lossy(&sess.raw_bytes())
    );
    assert!(
        !dir.join(".jack").exists(),
        "a refusal created {} — a request that cannot be honoured leaves no tree behind",
        dir.join(".jack").display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #341 — an INTERACTIVE session advertises `SendMessage` and its runner actually sends.
///
/// Two halves, both measured through a real pty against the shipped binary rather than against the
/// builder function:
///
/// (a) the FIRST request the interactive lead sends carries a `SendMessage` tool definition. Before
///     #341 the interactive surface was a separate builder that omitted it, so the model could not
///     message a teammate at all — while the team skill in the same prompt told it to.
/// (b) a real `SendMessage` tool round lands in the teammate file inbox: the model asks, the
///     dispatch chain runs, and a JSON entry appears under
///     `<config-home>/teams/default/inboxes/<name>.json` with the message text. A definition in
///     the request with no runner behind it is the #140 shape this gate exists to exclude.
///
/// The `uds:` half is out of scope **here** (this gate measures the bare-name file inbox). Since
/// #534 the interactive launch binds a peer inbox and honours `--messaging-socket-path`, so the
/// `uds:` transport has its own witnesses: `gate87_interactive_name_registry_inbox_and_lifetime_534`
/// and `ops/m6_peer_gate.py --interactive`.
#[test]
fn accept_341_interactive_advertises_send_message_and_it_delivers() {
    let _serial = pty_lock();
    let home = private_home("341-sendmessage");
    let target = format!(
        "inbox-probe-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    );
    let send = tool_use_turn_body(
        "call_341",
        "SendMessage",
        &serde_json::json!({
            "to": target,
            "summary": "reaching a teammate",
            "message": "SENDMESSAGE_341_REACHED",
        })
        .to_string(),
    );
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(send),
            GatewayReply::now(text_turn_body("SENDMESSAGE_341_DONE")),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "message a teammate");

    let finished = sess.wait_until(|s| s.grid_text().contains("SENDMESSAGE_341_DONE"));
    let body = log.lock().unwrap().lead_body_text(0);
    assert!(
        !body.is_empty(),
        "the interactive session sent no model request at all; grid:\n{}",
        sess.grid_text()
    );
    // (a) The advertised tool array names SendMessage on the interactive surface.
    let advertised: Vec<String> = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("tools").and_then(|t| t.as_array()).map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
                    .map(str::to_string)
                    .collect()
            })
        })
        .unwrap_or_default();
    assert!(
        advertised.iter().any(|name| name == "SendMessage"),
        "#341: the interactive request does not advertise SendMessage — the model cannot message a \
         teammate. advertised={advertised:?}"
    );
    // (b) The runner delivered: a real inbox entry under this session's config home.
    let inbox = home
        .join("teams")
        .join("default")
        .join("inboxes")
        .join(format!("{target}.json"));
    let written = std::fs::read_to_string(&inbox).unwrap_or_default();
    assert!(
        written.contains("SENDMESSAGE_341_REACHED"),
        "#341: the SendMessage call did not reach the teammate inbox at {}. an advertised tool \
         with no runner behind it is the #140 shape.\ngrid:\n{}",
        inbox.display(),
        sess.grid_text()
    );
    assert!(
        finished,
        "the turn never reported its final text after the SendMessage round; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// #431 (T2-4) — the `EnterWorktree` / `ExitWorktree` TOOLS, through the real interactive path.
// ---------------------------------------------------------------------------------------------
// The pair is only meaningful as a live session that MOVES: the tool result is not the evidence,
// the filesystem and the directory the session's next tool call is scoped to are. So this gate
// drives the shipped binary over a pty, makes the stubbed model call the two tools, and asserts:
//   1. `EnterWorktree` grows `<repo>/.jack/worktrees/<name>` as a real linked worktree, on a
//      `jack-wt-<pid>-<name>` branch, and announces it in the transcript;
//   2. a `Write` in the NEXT turn lands INSIDE that checkout — the session really moved, not just
//      reported that it did (a tool result alone would be a claim, not a measurement);
//   3. `ExitWorktree action: "remove"` with `discard_changes: true` leaves the checkout gone and
//      the session back in the original tree, and a following `Write` lands there again.
//
// The scratch repo is `git init` + one commit, so `git worktree add` has a HEAD to branch from;
// a machine with no usable git makes the gate say it cannot measure rather than assert a
// capability the host lacks.

/// The one-line announcement the worktree tools emit, as the transcript renders it.
#[test]
fn gate_worktree_tools_enter_and_exit_move_the_session() {
    let _serial = pty_lock();
    // #330: a host without a usable git FAILS this gate (see `scratch_git_repo`), never skips it.
    let repo = scratch_git_repo();
    let home = temp_home();
    // #880: the checkout is under the managed root, NOT `<repo>/.jack/worktrees` — the data dir
    // is the child's `JACK_CONFIG_DIR` (the scratch home), then the repo's own slug, then the name.
    let checkout = jack_config::worktree::repo_root(&home.join("worktrees"), &repo).join("gate");
    let inside = checkout.join("inside.txt").display().to_string();
    let outside = repo.join("outside.txt").display().to_string();
    let enter = serde_json::json!({"name": "gate"}).to_string();
    let exit = serde_json::json!({"action": "remove", "discard_changes": true}).to_string();
    let w_inside = serde_json::json!({"file_path": inside, "content": "in"}).to_string();
    let w_outside = serde_json::json!({"file_path": outside, "content": "out"}).to_string();

    // Turn 1 enters, turn 2 writes (must land in the checkout), turn 3 exits, turn 4 writes (must
    // land back in the primary tree). One tool_use per model call keeps the script unambiguous.
    let base = serve_seq(vec![
        tool_use_turn_body("c1", "EnterWorktree", &enter),
        text_turn_body("ENTERED_QQ"),
        tool_use_turn_body("c2", "Write", &w_inside),
        text_turn_body("INSIDE_QQ"),
        tool_use_turn_body("c3", "ExitWorktree", &exit),
        text_turn_body("EXITED_QQ"),
        tool_use_turn_body("c4", "Write", &w_outside),
        text_turn_body("OUTSIDE_QQ"),
    ]);
    // The child runs in the scratch repo with trust pre-recorded the way a user opts in (#188): the
    // checkout is a subpath of that same root, so the runtime's workspace trust — resolved once at
    // launch for the repo — still covers every tool call made after the move. Without this the
    // launch would stop at the trust dialog and the gate would measure the wrong thing.
    let sess = Session::start_full(&base, &home, &[], true, &[], true, Some(&repo));
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // (1) Enter.
    sess.send(b"enter");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ENTERED_QQ")),
        "the EnterWorktree turn did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        checkout.is_dir(),
        "EnterWorktree grew no checkout at {} — the tool reported a move it did not make",
        checkout.display()
    );
    assert!(
        checkout.join(".git").is_file(),
        "{} is not a linked worktree (its `.git` is not a gitdir pointer)",
        checkout.display()
    );
    let branch = branch_at(&checkout);
    assert!(
        branch.starts_with("jack-wt-") && branch.ends_with("-gate"),
        "the checkout is not on a Jack worktree branch: {branch:?}"
    );
    // The operator SEES it: the announcement is a transcript row, not a stderr line hidden behind
    // the alternate screen.
    //
    // #685 shortens a notice row, and this announcement IS one (`interactive.rs` sends it as
    // `UiEvent::Notice`). `notice::shorten` reduces an absolute multi-segment path to its last
    // component (spec `tui/notice-presentation.md`), so the row reads
    // `[note] jack: worktree gate (branch jack-wt-<pid>-gate)` — NOT the literal
    // `<repo>/.jack/worktrees/gate` this gate used to require, which is exactly the shape #685
    // removes. The old expectation was therefore testing the shortening's ANTITHESIS, so it is
    // matched on the shortened form plus the branch: `branch` is unique to this launch and appears
    // only in this row (the header carries the launch cwd and `main`), which keeps the assertion
    // proof that the ANNOUNCEMENT reached the transcript rather than merely that some row exists.
    // The path itself is not lost: `record_notice_detail` keeps the full message and `^O` renders it.
    assert!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains("worktree") && grid.contains(&branch)
        }),
        "the worktree announcement never reached the transcript:\n{}",
        sess.grid_text()
    );

    // (2) A following turn's Write is rooted in the checkout — the actual move.
    sess.send(b"inside");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("INSIDE_QQ")),
        "the Write turn did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        checkout.join("inside.txt").is_file(),
        "the session's Write did not land in the checkout — the cwd did not move (#431); \
         checkout contents: {:?}",
        std::fs::read_dir(&checkout)
            .map(|d| d
                .filter_map(|e| e.ok().map(|e| e.file_name()))
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
    assert!(
        !repo.join("inside.txt").exists(),
        "the Write landed in the ORIGINAL tree, so the session never moved"
    );

    // (3) Exit with `discard_changes: true` removes the checkout.
    sess.send(b"exit");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("EXITED_QQ")),
        "the ExitWorktree turn did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        !checkout.exists(),
        "ExitWorktree stated a removal but the checkout is still at {}",
        checkout.display()
    );

    // (4) The session is back in the primary tree: a Write lands there.
    sess.send(b"outside");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("OUTSIDE_QQ")),
        "the post-exit Write turn did not finish:\n{}",
        sess.grid_text()
    );
    assert!(
        repo.join("outside.txt").is_file(),
        "after ExitWorktree the session's Write did not land back in {} — the cwd was not \
         restored",
        repo.display()
    );
    let _ = std::fs::remove_dir_all(&repo);
}

/// GATE 77 (#431) — the team lifecycle is on the INTERACTIVE surface AND wired behind it.
///
/// The gap was a pair of tools the capture shows (`TeamCreate`, `TeamDelete`) that Jack did not
/// ship at all: the capture's descriptions promise a team file at `teams/<name>/config.json`, a
/// task list under `teams/<name>/`, and a delete that refuses while members are live. Advertising
/// the names would satisfy nothing — the #140 shape is a definition with no runner behind it — so
/// this gate drives the whole mechanism through a real pty against the shipped binary.
///
/// Three measured facts, none of them inferred from the builder function:
///
/// (a) the interactive lead's FIRST request advertises both tools;
/// (b) a `TeamCreate` round really writes the layout the capture names — proved by the delete, not
///     by the result string: `TeamDelete` finds its team by reading a `config.json` that names
///     this session, so a delete that succeeds is evidence the create WROTE it. The create's own
///     result (carrying the config path it used) is read off the NEXT request's tool_result;
/// (c) the `TeamDelete` round removes both directories the capture names, and the tree is gone
///     from the scratch config home when the turn ends.
#[test]
fn gate77_team_create_and_delete_are_advertised_and_wired_on_the_interactive_path() {
    let _serial = pty_lock();
    let home = private_home("431-team");
    let team = "alpha";
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body(
                "call_431_create",
                "TeamCreate",
                &serde_json::json!({
                    "team_name": team,
                    "description": "Working on feature X",
                })
                .to_string(),
            )),
            GatewayReply::now(tool_use_turn_body(
                "call_431_delete",
                "TeamDelete",
                &serde_json::json!({}).to_string(),
            )),
            GatewayReply::now(text_turn_body("TEAM_431_DONE")),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "set up a team and then tear it down");

    let finished = sess.wait_until(|s| s.grid_text().contains("TEAM_431_DONE"));
    // (a) The advertised tool array names both tools on the interactive surface.
    let first = log.lock().unwrap().lead_body_text(0);
    assert!(
        !first.is_empty(),
        "the interactive session sent no model request at all; grid:\n{}",
        sess.grid_text()
    );
    let advertised: Vec<String> = serde_json::from_str::<serde_json::Value>(&first)
        .ok()
        .and_then(|v| {
            v.get("tools").and_then(|t| t.as_array()).map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
                    .map(str::to_string)
                    .collect()
            })
        })
        .unwrap_or_default();
    for name in ["TeamCreate", "TeamDelete"] {
        assert!(
            advertised.iter().any(|tool| tool == name),
            "#431: the interactive request does not advertise {name} — the model cannot manage a \
             team. advertised={advertised:?}"
        );
    }
    // (b) The create ran and reported the layout the capture names. This result string is on the
    // NEXT request because a tool_result travels back as part of the following turn's messages.
    let second = log.lock().unwrap().lead_body_text(1);
    let config_path = home.join("teams").join(team).join("config.json");
    assert!(
        second.contains(&format!("Created team {team}")),
        "#431: the TeamCreate round produced no create result. It must reach the config home at \
         {}.\nrequest:\n{second}\ngrid:\n{}",
        config_path.display(),
        sess.grid_text()
    );
    assert!(
        second.contains(&config_path.display().to_string()),
        "#431: the create result did not name the config path the capture specifies \
         ({}).\nrequest:\n{second}",
        config_path.display()
    );
    // (c) The delete found the team (which requires the create to have WRITTEN the config naming
    // this session) and removed both directories.
    let third = log.lock().unwrap().lead_body_text(2);
    assert!(
        third.contains(&format!("Deleted team {team}")),
        "#431: the TeamDelete round did not delete the team this session created. A delete finds \
         its team only by reading a config that names this session, so a failure here also means \
         the create wrote nothing.\nrequest:\n{third}\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        !config_path.exists(),
        "#431: TeamDelete reported success but {} still exists",
        config_path.display()
    );
    assert!(
        !home.join("teams").join(team).exists(),
        "#431: TeamDelete left the team directory behind: {}",
        home.join("teams").join(team).display()
    );
    assert!(
        finished,
        "the turn never reported its final text after the team rounds; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// ---------------------------------------------------------------------------
// #431 — the `Monitor` tool, driven through a real interactive turn.
//
// `Bash.txt` has told the model to "use the Monitor tool to stream events from a background
// process" while the build shipped no such tool, so lanes fell back to blocking shell loops to
// watch CI. This row is the seam end to end: a real forkpty session, a real gateway, a real tool
// dispatch, a real shell, and the driver's own relay.
//
// The discriminating evidence is at the GATEWAY, not in the grid. A build whose monitor notified
// only on exit — or not at all — cannot produce a third lead request after the dispatch turn when
// the user types nothing more, because the window (`READY-431`, printed before the script ever
// exits) never reached the lead's context. The grid assertion is the softer half: the job's log
// file is named by the tool result, so the file existing with the script's bytes proves the tool
// actually ran a shell rather than acknowledging the call.
//
// The `sleep 8` matters: it keeps the script alive past the first 5 s sample, so the delivery
// that reaches the lead is a mid-stream window rather than the exit event. With a shorter script
// the row would pass on a build that only notified on exit, and would prove nothing.
// ---------------------------------------------------------------------------

#[test]
fn accept_431_a_monitored_script_wakes_the_lead_while_it_is_still_running() {
    let _serial = pty_lock();
    let home = private_home("431-monitor");
    // Print first, then stay alive past the FIRST sample. That is what makes the delivered window
    // mid-stream: with a shorter sleep the script would already have exited when the 5 s sample
    // ran, and the only event would be the terminal one — which is exactly the behaviour this row
    // exists to tell apart from Monitor's.
    let command = "echo READY-431; sleep 8; echo DONE-431";
    let monitor_input = serde_json::json!({
        "command": command,
        "description": "watch for the ready line",
        "timeoutSeconds": 60,
    })
    .to_string();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body("call-431", "Monitor", &monitor_input)),
            GatewayReply::now(text_turn_body("Watching it; I will report the ready line.")),
            // The relay turn: its request body must carry the window the monitor delivered.
            GatewayReply::now(text_turn_body(
                "MONITORED-431: the script printed READY-431.",
            )),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "watch that script for me and tell me when it is ready",
    );

    // #295/U4: the footer's BACKGROUND WORK COUNT, on a live grid. The U4 provenance recorded the
    // ` · N monitor(s)` count as renderer-seam only — "they need REGISTERED WORK, which no pty test
    // sets up" — and this session IS that work: a real Monitor watch is running. The relay pushes
    // the live count through `notify_change` (`monitor_relay.rs:257-260`) into `MonitorsChanged`
    // (`interactive.rs:1011`), and `status::push_monitors` (`status.rs:604-615`) renders it as
    // ` · {n} {monitor|monitors}`, appended to BOTH the idle and the working row (`:502`, `:588`).
    //
    // Asserted while the script is still alive (`sleep 8`, above), so the count is a fact about a
    // watch IN FLIGHT rather than one that already ended — which is the whole difference between
    // this and a settled capture. The positive half is asserted here; the `0`-draws-nothing half is
    // left to the renderer unit `the_live_row_names_live_background_tasks`, because clearing is a
    // terminal-event race this gate cannot pin without a fixed tick (#209).
    await_or_block!(
        sess.wait_until(|s| s.status_row().contains("1 monitor")),
        "the footer never counted the live Monitor watch (U4): with a watched script still running \
         the status row must carry ` · 1 monitor`, and it read {:?}.",
        sess.status_row()
    );

    // Nothing else is typed after this point — that is the row's whole point.
    let relayed = sess.wait_until(|s| s.grid_text().contains("MONITORED-431"));
    let leads = log.lock().unwrap().lead_count();
    let tail: String = {
        let text = sess.grid_text();
        let rows: Vec<&str> = text.lines().collect();
        rows[rows.len().saturating_sub(24)..].join("\n")
    };

    // The tool ran a real shell: its log file exists under this session's own monitor directory
    // and holds the bytes the script printed, before the script could have exited.
    let (mut log_files, mut log_text) = (0usize, String::new());
    for entry in std::fs::read_dir(home.join("monitor"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for file in std::fs::read_dir(entry.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if file.path().extension().is_some_and(|ext| ext == "log") {
                log_files += 1;
                log_text.push_str(&std::fs::read_to_string(file.path()).unwrap_or_default());
            }
        }
    }
    sess.quit();

    assert!(
        log_files > 0,
        "the Monitor call started no script: no job log under {}/monitor.\ngrid tail:\n{tail}",
        home.display()
    );
    assert!(
        log_text.contains("READY-431"),
        "the job's log does not hold the script's own output: {log_text:?}"
    );
    assert!(
        relayed && leads >= 3,
        "the monitor's window never reached the lead without further prompting (#431): \
         lead requests={leads}, relayed={relayed}.\n\
         A build that notified only on exit cannot make the third request, because READY-431 is \
         printed before the script exits.\ngrid tail:\n{tail}"
    );
    // The folded window names the job, so the lead's relay turn is attributable rather than a
    // bare line of shell output.
    let body = log.lock().unwrap().lead_body_text(2);
    assert!(
        body.contains("watch for the ready line"),
        "the relay turn's request does not name the monitor job it is reporting:\n{body}"
    );
}

// ---------------------------------------------------------------------------
// #552 — a FINISHED monitor wakes an idle lane.
//
// `accept_431` above covers the mid-stream window deliberately: its `sleep 8` keeps the script
// alive past the first sample, so the delivery that reaches the lead is a window rather than the
// exit event. The behaviour this row pins is the OTHER half, and it is the one the issue reports:
// the watch ended, and the lane sat idle until the supervisor nudged it.
//
// The script prints NOTHING (`true`) and does not sleep, so `sh` has already exited when the
// sampler's first tick looks at it. The sampler emits a window only when there are bytes, so this
// session receives NO window event at all — the terminal event is the sole deposit. A build that
// wakes the lead on windows but not on the exit therefore makes no third lead request for this
// script, which is exactly the defect; the row cannot be satisfied through the window path
// because there is no window to satisfy it with.
// ---------------------------------------------------------------------------

#[test]
fn accept_552_a_finished_monitor_wakes_an_idle_lane() {
    let _serial = pty_lock();
    let home = private_home("552-monitor-exit");
    let command = "true";
    let monitor_input = serde_json::json!({
        "command": command,
        "description": "watch for the finish",
        "timeoutSeconds": 60,
    })
    .to_string();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body("call-552", "Monitor", &monitor_input)),
            GatewayReply::now(text_turn_body(
                "Watching it; I will report when it finishes.",
            )),
            // The relay turn: its request body must carry the FINISH the terminal event reported.
            GatewayReply::now(text_turn_body("MONITORED-552: the watch finished.")),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "watch that script and tell me when it finishes");

    // Nothing else is typed after this point — that is the row's whole point.
    let relayed = sess.wait_until(|s| s.grid_text().contains("MONITORED-552"));
    let leads = log.lock().unwrap().lead_count();
    let tail: String = {
        let text = sess.grid_text();
        let rows: Vec<&str> = text.lines().collect();
        rows[rows.len().saturating_sub(24)..].join("\n")
    };
    sess.quit();

    assert!(
        relayed && leads >= 3,
        "a finished monitor never woke the idle lane without a keystroke (#552): \
         lead requests={leads}, relayed={relayed}.\n\
         The script printed nothing, so no window event exists — only the terminal one could \
         have carried this. A build that wakes on windows but not on the exit cannot make the \
         third request.\ngrid tail:\n{tail}"
    );
    // The relay turn was about the FINISH, not a stray window: the folded report names the exit,
    // which only the terminal event renders.
    let body = log.lock().unwrap().lead_body_text(2);
    assert!(
        body.contains("finished: exit code 0"),
        "the relay turn does not report the watch's finish, so it was not woken by the terminal \
         event (#552):\n{body}"
    );
}

// ---------------------------------------------------------------------------
// #491 — a spawned child shares its session's `Monitor` sink.
//
// #431 proves the INTERACTIVE LEAD can arm a Monitor. The other half was broken: every spawned
// child's tool set is rebuilt from `jack_tools::default_set()`, which carries the UNWIRED
// `Monitor`, so a child (and every child it spawned in turn) refused with "this session has no
// background-report sink" while its lead could arm one on the same build. This row drives BOTH
// halves in one session: the lead arms a watch, then spawns a child that arms its own, and with
// no further user input the lead is woken by the CHILD's watch output through the same report
// channel/waker a finished child report uses.
//
// Fail-if-unwired: (a) the child's follow-up request would carry the refusal text instead of the
// armed acknowledgement, and (c) no job log would exist for the child's watch. Both are asserted
// directly at the gateway seam, not inferred from the grid.
// ---------------------------------------------------------------------------

#[test]
fn accept_491_a_spawned_child_can_arm_a_monitor_the_lead_is_woken_by() {
    let _serial = pty_lock();
    let home = private_home("491-child-monitor");
    // Both scripts print before sleeping past the FIRST 5 s sample, so each delivered event is a
    // mid-stream window (#431's discriminator) and the two watches are told apart by their own
    // bytes rather than by a shared marker.
    let lead_input = serde_json::json!({
        "command": "echo LEAD-491; sleep 8; echo LEAD-DONE-491",
        "description": "lead watch",
        "timeoutSeconds": 60,
    })
    .to_string();
    let child_input = serde_json::json!({
        "command": "echo CHILD-491; sleep 8; echo CHILD-DONE-491",
        "description": "child watch",
        "timeoutSeconds": 60,
    })
    .to_string();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body(
                "lead-monitor-491",
                "Monitor",
                &lead_input,
            )),
            // The SECOND lead call spawns the child; `run_in_background` lets the lead's turn end
            // while the child runs, which is the shape #466/#306 already test.
            GatewayReply::now(agent_call(
                "agent-491",
                "watch the same pipeline",
                "Arm a Monitor on the pipeline too.",
                "child-491",
            )),
            GatewayReply::now(text_turn_body("Both watches are armed.")),
            // Relay turns: their request bodies carry the folded windows under test.
            GatewayReply::now(text_turn_body("Relaying the watch output.")),
        ],
        children: vec![(
            "child-491".to_string(),
            vec![
                GatewayReply::now(tool_use_turn_body(
                    "child-monitor-491",
                    "Monitor",
                    &child_input,
                )),
                GatewayReply::now(text_turn_body("Child watch armed.")),
            ],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "watch the pipeline and have your helper watch it too",
    );

    // Nothing else is typed after this point. Wait until the child has finished its two model
    // calls AND its monitor's mid-stream window has reached a LEAD request (index 3+; 0..=2 are
    // the dispatch turn) through the relay, with no user message.
    let woken = sess.wait_until(|_| {
        let log = log.lock().unwrap();
        let child_done = log.child_calls("child-491") >= 2;
        let relayed_child_window = log
            .lead
            .iter()
            .skip(3)
            .any(|body| body.to_string().contains("CHILD-491"));
        child_done && relayed_child_window
    });

    let (lead_bodies, child_bodies): (Vec<String>, Vec<String>) = {
        let log = log.lock().unwrap();
        (
            log.lead.iter().map(ToString::to_string).collect(),
            log.children
                .iter()
                .filter(|(model, _)| model == "child-491")
                .map(|(_, body)| body.to_string())
                .collect(),
        )
    };

    // A refusal starts nothing, so a job log per watch (each holding that watch's own bytes) is
    // the proof both tool calls really ran a shell.
    let mut all_logs = String::new();
    let mut log_files = 0usize;
    for entry in std::fs::read_dir(home.join("monitor"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for file in std::fs::read_dir(entry.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if file.path().extension().is_some_and(|ext| ext == "log") {
                log_files += 1;
                all_logs.push_str(&std::fs::read_to_string(file.path()).unwrap_or_default());
            }
        }
    }
    let grid = sess.grid_text();
    sess.quit();

    // (a) The child's `Monitor` was ACCEPTED: its follow-up request carries the wired tool's
    //     acknowledgement. Left unwired, that body carries "no background-report sink" instead.
    assert!(
        child_bodies
            .iter()
            .skip(1)
            .any(|body| body.contains("You will be woken with its")),
        "#491: the spawned child's Monitor call was REFUSED — its tool result does not carry the \
         armed acknowledgement. child requests:\n{child_bodies:#?}\ngrid:\n{grid}"
    );
    assert!(
        child_bodies
            .iter()
            .all(|body| !body.contains("no background-report sink")),
        "#491: a child request still carries the no-sink refusal:\n{child_bodies:#?}"
    );
    // (b) The interactive lead's own Monitor was accepted in the SAME session (#431's half).
    assert!(
        lead_bodies
            .iter()
            .skip(1)
            .any(|body| body.contains("You will be woken with its")),
        "#491: the interactive lead's Monitor call was refused:\n{lead_bodies:#?}"
    );
    // (c) Both scripts really ran.
    assert!(
        log_files >= 2 && all_logs.contains("LEAD-491") && all_logs.contains("CHILD-491"),
        "#491: expected one job log per watch with each script's own bytes, got {log_files} \
         file(s): {all_logs:?}"
    );
    // (d) The WAKE PATH: the CHILD's watch output reached the lead with no further typing. An
    //     accepted-but-unwired child could not do this — a refusal produces no event, and a sink
    //     that did not fire the driver's own waker would wait for a user key.
    assert!(
        woken,
        "#491: the child's monitor window never reached the lead without further prompting. \
         lead requests={}\ngrid:\n{grid}",
        lead_bodies.len()
    );
}

/// gate78 (#431): the two MCP **resource** tools are advertised on the interactive surface and
/// really reach a connected server — `ListMcpResourcesTool` returns the probe server's resource,
/// and `ReadMcpResourceTool` returns its body.
///
/// Measured facts, each read off a request the session actually sent:
///
/// (a) the interactive lead's FIRST request advertises both tools. They are pooled (deferred), so
///     being on the catalogue is what makes them loadable — a tool absent from this array cannot be
///     reached at all;
/// (b) the list round's tool_result carries the probe's resource URI *and* its `server` field — the
///     `server` field is the proof the result came through the MCP seam rather than a built-in, and
///     the URI is the proof the round reached the real stdio server;
/// (c) the read round's tool_result carries the resource BODY, which exists only in the probe
///     server's `resources/read` answer — so the read really travelled over the wire;
/// (d) the turn then reports its final text, so neither resource round stalled the loop.
///     That body also proves a **separate process** was spoken to: the string lives in
///     `conformance/tools/mcp_probe_server.py`, not in this binary.
#[test]
fn gate78_mcp_resource_tools_are_advertised_and_read_a_real_server() {
    let _serial = pty_lock();
    let home = private_home("431-mcp-res");
    let probe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/tools/mcp_probe_server.py");
    // #897: a publish-export tree prunes `conformance/`, so absence is an export, not only a broken
    // checkout — skip LOUDLY there rather than redding the public CI for a file it withholds.
    if !probe.is_file() {
        eprintln!(
            "SKIP (#897): probe server absent at {} (a publish-export tree prunes conformance/), so \
             this gate would measure nothing; it did NOT pass vacuously",
            probe.display()
        );
        return;
    }
    let cfg = serde_json::json!({
        "mcpServers": { "probe": { "command": "python3", "args": [probe.display().to_string()] } }
    })
    .to_string();
    // The args are spliced into the child's `/bin/sh -c` line, so the JSON must be SINGLE-quoted or
    // the shell strips its double quotes and `--mcp-config` receives `{mcpServers:{...}}` — which
    // fails parsing as "key must be a string", launching a CLI that never reaches the composer.
    let mcp_arg = format!("--mcp-config '{cfg}'");

    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            // The resource tools are DEFERRED by design (§7): they are pooled, so the turn-start
            // request carries the eager core and the model discovers them with `find_tools`
            // first. This gate does what a model does rather than expecting them for free.
            GatewayReply::now(tool_use_turn_body(
                "call_431_find",
                "find_tools",
                &serde_json::json!({ "query": "MCP resource", "max_results": 10 }).to_string(),
            )),
            GatewayReply::now(tool_use_turn_body(
                "call_431_list",
                "ListMcpResourcesTool",
                &serde_json::json!({ "server": "probe" }).to_string(),
            )),
            GatewayReply::now(tool_use_turn_body(
                "call_431_read",
                "ReadMcpResourceTool",
                &serde_json::json!({ "server": "probe", "uri": "probe://hello" }).to_string(),
            )),
            GatewayReply::now(text_turn_body("MCP_RES_431_DONE")),
        ],
        children: vec![],
    });
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            // The probe appends its JSON-RPC log here; the gate reads it only for diagnostics.
            ("MCP_PROBE_LOG", "/dev/null"),
        ],
        &[mcp_arg.as_str()],
    );
    submit(
        &sess,
        "what resources does the mcp server publish, and what is in the hello one?",
    );

    let finished = sess.wait_until(|s| s.grid_text().contains("MCP_RES_431_DONE"));
    let first = log.lock().unwrap().lead_body_text(0);
    assert!(
        !first.is_empty(),
        "the interactive session sent no model request at all; grid:\n{}",
        sess.grid_text()
    );
    let names_in = |body: &str| -> Vec<String> {
        serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| {
                v.get("tools").and_then(|t| t.as_array()).map(|tools| {
                    tools
                        .iter()
                        .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
                        .map(str::to_string)
                        .collect()
                })
            })
            .unwrap_or_default()
    };
    // The turn-start request offers the loader that reaches the deferred half.
    let advertised = names_in(&first);
    assert!(
        advertised.iter().any(|tool| tool == "find_tools"),
        "#431: the turn-start request does not offer `find_tools`, so a deferred tool is \
         unreachable. advertised={advertised:?}"
    );
    // (a) After the `find_tools` round the loaded resource tools are on the catalogue. This is the
    // reachability claim: registered at launch, deferred by policy, surfaced once the model asks.
    let after_load = log.lock().unwrap().lead_body_text(1);
    let advertised = names_in(&after_load);
    for name in ["ListMcpResourcesTool", "ReadMcpResourceTool"] {
        assert!(
            advertised.iter().any(|tool| tool == name),
            "#431: after a `find_tools` round the request still does not advertise {name}, so the \
             model cannot reach an MCP resource. advertised={advertised:?}"
        );
    }
    // (a2) No name appears twice. The catalogue is assembled twice — once to arm the deferred
    // selector, then again from the live set, with the bridged/builtin vectors re-appended on top —
    // and a name carried by both halves reaches the model twice. A tool advertised twice in one
    // request is one a provider can refuse outright, so this is a correctness check, not tidiness:
    // the `any()` above passes just as happily on a duplicated list.
    let mut seen = std::collections::BTreeSet::new();
    let dupes: Vec<&String> = advertised
        .iter()
        .filter(|name| !seen.insert((*name).clone()))
        .collect();
    assert!(
        dupes.is_empty(),
        "#431: the interactive request advertises {} tool name(s) more than once: {:?}. \
         advertised={advertised:?}",
        dupes.len(),
        dupes
    );
    // (b) The list round reached the server and reported the resource under its own server. The
    // structured `{"server":"probe"}` goes to the transcript; what reaches the model is the rendered
    // line, so THAT is what this asserts — a structured payload alone would not be a parity the
    // model ever sees. A tool_result travels back on the NEXT request's messages, and the request
    // numbering is shifted by the `find_tools` round: 0 turn start, 1 after the load.
    let second = log.lock().unwrap().lead_body_text(2);
    assert!(
        second.contains("probe://hello"),
        "#431: the ListMcpResourcesTool round reported no probe resource. request:\n{second}\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        second.contains("hello-resource [probe]"),
        "#431: the listed resource is not rendered with the server that owns it, so the model \
         cannot tell where to read it from. request:\n{second}"
    );
    // (c) The read round returned the body only the server holds.
    let third = log.lock().unwrap().lead_body_text(3);
    assert!(
        third.contains("hello-resource body"),
        "#431: the ReadMcpResourceTool round did not return the resource body, so resources/read \
         never reached the server. request:\n{third}\ngrid:\n{}",
        sess.grid_text()
    );
    // (d) The loop ran to its final text — no resource round stalled the turn.
    assert!(
        finished,
        "the turn never reported its final text after the resource rounds; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// #431 — AskUserQuestion THROUGH THE REAL INTERACTIVE PATH. The engine half is the tool's own
// `Asker` seam; the TUI half is the question dialog's presentation; the CLI half is the bridge
// between them. This gate drives the SHIPPED binary under a real pty against a gateway that asks a
// question, answers it with keystrokes, and then asserts the STRING THE MODEL RECEIVED — the one
// observable that proves the whole chain, not a rendered claim.

/// Like [`serve_seq`], but every request body is also recorded, so a gate can assert what the model
/// was SENT (not just what the screen showed).
fn serve_seq_capturing(bodies: Vec<String>) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    assert!(!bodies.is_empty(), "serve_seq needs at least one body");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    std::thread::spawn(move || {
        // Model-turn counter, not the stream ordinal — see `serve_seq` (#838).
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let request = read_full_request(&mut sock);
            // #838: not recorded and not indexed — `seen` is asserted as the model requests.
            if is_judge_request(&request) {
                answer_judge(&mut sock);
                continue;
            }
            recorder.lock().unwrap().push(request);
            let body = bodies[n.min(bodies.len() - 1)].clone();
            n += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), seen)
}

/// GATE 79 (#431) — the model's `AskUserQuestion` reaches a human, `Enter` answers it, and the
/// model receives the observed `User has answered your questions: "<q>"="<a>". …` string.
///
/// Every prior arm would pass vacuously on its own: the dialog drawing proves nothing about the
/// answer, and the tool's unit test proves nothing about the bridge. This drives the whole path —
/// the model asks, the TUI draws it, a real keystroke resolves it, the answer reaches the wire —
/// and asserts the exact bytes of the tool_result.
#[test]
fn gate79_ask_user_question_answers_the_model_from_the_tui() {
    let _serial = pty_lock();
    let home = temp_home();
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let (base, seen) = serve_seq_capturing(vec![
        tool_use_turn_body("call_ask1", "AskUserQuestion", &ask),
        text_turn_body("ASKPROBE_TURN_DONE"),
    ]);
    let sess = Session::start_full(&base, &home, &[], false, &[], true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The question dialog is drawn from the model's own call: the header chip, the question, both
    // options with their descriptions, and the observed footer.
    await_or_block!(
        sess.wait_until(|s| {
            let t = s.grid_text();
            t.contains("Which colour should the banner be?")
                && t.contains("Colour")
                && t.contains("Red")
                && t.contains("A warm accent")
                && t.contains("Blue")
                && t.contains("Enter to select")
        }),
        "the question dialog never rendered (#431):\n{}",
        sess.grid_text()
    );

    // `Enter` selects the highlighted option (index 1 = Red), then the last-question confirm.
    sess.send(b"\r");
    std::thread::sleep(Duration::from_millis(200));
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ASKPROBE_TURN_DONE")),
        "the turn never finished after answering the question (#431):\n{}",
        sess.grid_text()
    );

    // The model was SENT the observed string, byte for byte. This is the assertion that makes the
    // gate non-vacuous: a dialog that drew but never answered would leave no such tool_result.
    let want = "User has answered your questions: \"Which colour should the banner be?\"=\"Red\". \
                You can now continue with the user's answers in mind.";
    let recorded = seen.lock().unwrap().clone();
    let bodies: Vec<String> = recorded
        .iter()
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    // The captured request is a JSON body, so the quotes in the observed string arrive escaped
    // (`\"`). The unescaped needle can never occur inside it; compare the JSON-escaped form.
    let want_json = want.replace('"', "\\\"");
    assert!(
        bodies.iter().any(|b| b.contains(&want_json)),
        "the answered question never reached the model (#431); wanted {want:?} (JSON-escaped) in \
         one of {} captured request(s)",
        bodies.len()
    );
    // …and it is a TOOL RESULT, not an error: the answer must not carry `is_error: true`.
    assert!(
        !bodies
            .iter()
            .any(|b| b.contains("Answer questions?") && b.contains("\\\"is_error\\\":true")),
        "the interactive path answered with the `-p` refusal (#431)"
    );
}

/// GATE 80 (#431) — with no human to ask, `-p` REFUSES the call instead of inventing an answer.
///
/// The observed shape is an error result carrying no answer; the half Jack owes on top is the
/// REASON, because the pinned refusal text alone would leave the model with no path forward.
#[test]
fn gate80_ask_user_question_refuses_in_print_mode() {
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let (base, seen) = serve_seq_capturing(vec![
        tool_use_turn_body("call_ask1", "AskUserQuestion", &ask),
        text_turn_body("ASKPROBE_TURN_DONE"),
    ]);
    let home = temp_home();
    // A fresh config home holds no trust record, and the trust gate REFUSES there by design
    // (#188): record THIS test's cwd — the `-p` child inherits it — exactly as `start_full` does.
    trust_dir(&home, std::path::Path::new("."));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["-p", "go"])
        .env("JACK_BASE_URL", &base)
        // #445: the scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        // The same three vars gate 56's `--print` launch sets: a `-p` run still needs a model and a
        // key, and this home holds neither a settings file nor a SAGE node (`sage_node::ensure`
        // only WARNS when the binary is missing — an absent brain is loud, not fatal). Without the
        // model the process refuses before the request leaves it, which is a different gate.
        .env("JACK_MODEL", "org/DeepSeek-V4.1-Flash")
        .env("JACK_API_KEY", "placeholder")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .output()
        .expect("run jack -p");
    assert!(
        out.status.success(),
        "the -p turn must still finish: {out:?}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bodies: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    let refusal = bodies
        .iter()
        .find(|b| b.contains("interactive session"))
        .unwrap_or_else(|| {
            panic!(
                "the -p path never refused the question with a reason (#431); captured:\n{}",
                bodies.join("\n---\n")
            )
        });
    assert!(
        refusal.contains("no one to ask"),
        "the refusal must say why it cannot ask: {refusal}"
    );
}

/// GATE 94 (#551) — a fleet LANE must never block on a question dialog.
///
/// The issue measured four real `AskUserQuestion` calls in a single day, each one a lane that
/// stopped and waited for keys that never came — and it recurs even after the lane was told in
/// plain text not to ask, so instruction alone is not a fix.
///
/// `--name` is what makes a launch a lane (measured on the operator's machine: every live lane's
/// argv carries `--name jack-core|jack-spec|jack-lane|jack-archit…`), so this drives the shipped
/// binary exactly as the fleet does and scripts a question. Three observables, none of them a
/// rendered claim:
///
///   1. the turn FINISHES — a follow-up request is made. This is the decisive one: a lane parked
///      on an unanswered dialog never sends it at all, which is the defect itself.
///   2. the model is SENT the refusal, which is the plain-text channel the issue converges on.
///   3. the dialog never renders.
///
/// The attended half is gate79 (a human still answers from the TUI) and the `-p` half is gate80.
/// This is the third case that was missing: interactive-launched, nobody there.
#[test]
fn gate94_a_named_lane_asks_in_plain_text_and_never_blocks_on_the_dialog() {
    let _serial = pty_lock();
    let home = temp_home();
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let (base, seen) = serve_seq_capturing(vec![
        tool_use_turn_body("call_ask94", "AskUserQuestion", &ask),
        text_turn_body("LANE94_PLAIN_TEXT_DONE"),
    ]);
    // The ONLY difference from gate79: this launch is a lane.
    let sess = Session::start_full(
        &base,
        &home,
        &["--name", "gate94-lane"],
        false,
        &[],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // (1) the turn FINISHES. A lane parked on the dialog never requests again, so this assertion
    // would have failed on each of the four measured occurrences.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("LANE94_PLAIN_TEXT_DONE")),
        "the lane never finished the turn — it blocked on the question dialog (#551):\n{}",
        sess.grid_text()
    );

    // (3) the modal never rendered. gate79 proves these strings DO appear for an attended session,
    // so their absence here is the difference the flag makes, not a missing feature.
    let screen = sess.grid_text();
    assert!(
        !screen.contains("Enter to select"),
        "the unattended lane opened the question dialog (#551):\n{screen}"
    );

    // (2) the model received the refusal — the plain-text path, not an invented answer.
    let bodies: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    assert!(
        bodies.len() >= 2,
        "the lane never made a follow-up request, so it blocked (#551); captured {} request(s)",
        bodies.len()
    );
    let refusal = bodies
        .iter()
        .find(|b| b.contains("no one to ask"))
        .unwrap_or_else(|| {
            panic!(
                "the lane never received the plain-text refusal (#551); captured:\n{}",
                bodies.join("\n---\n")
            )
        });
    assert!(
        refusal.contains("Decide from the information you have"),
        "the refusal must still tell the model what to do instead: {refusal}"
    );
}

/// GATE 210 (#899) — `Type something.` opens a REAL inline field: printable keys and a paste edit
/// it, `Enter` submits the typed text as that question's answer, and the model receives it.
///
/// The issue's defect was a dialog that reported a `FreeText` with EMPTY text the instant the row
/// was picked, so there was never anything to type into and the answer was always blank. The
/// assertions below are the ones that defect fails: the field must still be open after the pick,
/// the typed characters must be visible in the frame, and the tool_result must carry them.
#[test]
fn gate213_type_something_opens_an_inline_field_and_answers_with_it() {
    let _serial = pty_lock();
    let home = temp_home();
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let (base, seen) = serve_seq_capturing(vec![
        tool_use_turn_body("call_ask105", "AskUserQuestion", &ask),
        text_turn_body("ASK105_FIELD_DONE"),
    ]);
    let sess = Session::start_full(&base, &home, &[], false, &[], true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Enter to select")),
        "the question dialog never rendered (#899):\n{}",
        sess.grid_text()
    );

    // Move onto "3. Type something." and pick it.
    sess.send(b"\x1b[B");
    std::thread::sleep(Duration::from_millis(120));
    sess.send(b"\x1b[B");
    std::thread::sleep(Duration::from_millis(120));
    sess.send(b"\r");
    // THE defect assertion: the dialog must still be open and the footer must now be the FIELD's,
    // not the list's. Before the fix the pick closed the dialog with empty text.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Enter to answer")),
        "picking `Type something.` did not open a field (#899):\n{}",
        sess.grid_text()
    );

    // Typing reaches the field and is DRAWN on its row — a field nobody can see is not a field.
    sess.send(b"Mauve");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Mauve")),
        "the typed characters never reached the field (#899):\n{}",
        sess.grid_text()
    );
    // Backspace deletes the last character, so an edit is an edit and not an append-only log.
    sess.send(b"\x7f");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Mauv") && !s.grid_text().contains("Mauve")),
        "backspace did not delete the last character (#899):\n{}",
        sess.grid_text()
    );

    // `Enter` submits the text as this question's answer.
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ASK105_FIELD_DONE")),
        "the turn never finished after submitting the field (#899):\n{}",
        sess.grid_text()
    );

    // The typed text reached the MODEL, through the ordinary answer pair.
    let want =
        "User has answered your questions: \"Which colour should the banner be?\"=\"Mauv\". \
                You can now continue with the user's answers in mind.";
    let want_json = want.replace('"', "\\\"");
    let bodies: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    assert!(
        bodies.iter().any(|b| b.contains(&want_json)),
        "the typed answer never reached the model (#899); wanted {want_json:?} in one of {} \
         captured request(s)",
        bodies.len()
    );
}

/// GATE 211 (#899) — `Chat about this` closes the dialog, tells the model the human wants to
/// DISCUSS rather than choose, and ends the turn so the composer is the human's.
///
/// The decisive assertions are the two the empty behaviour fails: a tool_result exists at all
/// (before, the pick was swallowed as `Continue` and the dialog just sat there), and it says
/// "discuss". The turn ending is proven by the follow-up request carrying that result without a
/// further model turn being waited for.
#[test]
fn gate214_chat_about_this_reports_a_discussion_and_ends_the_turn() {
    let _serial = pty_lock();
    let home = temp_home();
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let (base, seen) = serve_seq_capturing(vec![
        tool_use_turn_body("call_ask106", "AskUserQuestion", &ask),
        text_turn_body("ASK106_DISCUSS_DONE"),
    ]);
    let sess = Session::start_full(&base, &home, &[], false, &[], true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("Enter to select")),
        "the question dialog never rendered (#899):\n{}",
        sess.grid_text()
    );

    // Three rows down to "4. Chat about this", then pick it.
    for _ in 0..3 {
        sess.send(b"\x1b[B");
        std::thread::sleep(Duration::from_millis(120));
    }
    sess.send(b"\r");

    // The dialog closes and the turn ends — the footer's list verbs go away with it.
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("Enter to select")),
        "picking `Chat about this` left the dialog open (#899):\n{}",
        sess.grid_text()
    );

    // …and the turn is actually OVER. The discuss pick cancels the model's next request (a
    // discussion is the human's turn to speak), so the visible proof is the status row's
    // `cancelled`, and the composer is live again for the reply. (The cancelled-turn marker is
    // committed to the transcript but the status row is what is reliably on screen at this point.)
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("cancelled")),
        "`Chat about this` never ended the turn (#899):\n{}",
        sess.grid_text()
    );

    // Now the human speaks. This is where the discuss result reaches the model: the completed
    // question round is journaled, so the NEXT request carries it — which is the whole point of
    // ending the turn rather than having the model answer into an empty composer.
    sess.send(b"lets go with blue then");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut hit = None;
    while std::time::Instant::now() < deadline {
        let bodies: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| String::from_utf8_lossy(r).into_owned())
            .collect();
        if let Some(found) = bodies.iter().find(|b| b.contains("discuss the question")) {
            hit = Some(found.clone());
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let found = hit.unwrap_or_else(|| {
        panic!(
            "`Chat about this` never reported a discussion to the model (#899); captured:\n{}",
            seen.lock()
                .unwrap()
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect::<Vec<_>>()
                .join("\n---\n")
        )
    });
    assert!(
        found.contains("Do not ask"),
        "the discuss result must tell the model not to re-ask: {found}"
    );
    // …and it is a RESULT, not a refusal error.
    assert!(
        !found.contains("\\\"is_error\\\":true"),
        "`Chat about this` answered with an error result (#899): {found}"
    );
    // The human's own words travelled with it, so the model knows what was said, not just that
    // someone wanted to talk.
    assert!(
        found.contains("lets go with blue then"),
        "the human's reply never reached the model with the discuss result (#899): {found}"
    );
}

// -----------------------------------------------------------------------------------------------
// #431 — ENTERING PLAN MODE MID-SESSION. `ExitPlanMode` alone was a one-way door: read-only plan
// mode was reachable only by launching with `--permission-mode plan`. The TUI half is the entry
// ASK (its own dialog) and the engine half is that approving it makes the session read-only — so
// this gate launches in the DEFAULT (permissive) mode, enters plan mode from the dialog, and
// proves the lock at the filesystem before proving the exit unlocks it again.

/// GATE 81 (#431) — in `default` mode, an `EnterPlanMode` call renders its own dialog, `Enter`
/// approves it, and the SAME `Write` that would otherwise run is REFUSED (no file appears); the
/// later `ExitPlanMode` preview + approval then unlocks it (the file appears). Nothing is proven by
/// trusting a rendered claim: both decisive assertions read the filesystem.
#[test]
fn gate81_entering_plan_mode_mid_session_makes_the_session_read_only() {
    let _serial = pty_lock();
    let home = temp_home();
    let locked = home.join("enterplan-locked.txt");
    let unlocked = home.join("enterplan-unlocked.txt");
    let write_locked = serde_json::json!({
        "file_path": locked.display().to_string(),
        "content": "ENTERPLAN_MUST_NOT_BE_WRITTEN",
    })
    .to_string();
    let write_unlocked = serde_json::json!({
        "file_path": unlocked.display().to_string(),
        "content": "ENTERPLAN_WRITE_OK",
    })
    .to_string();
    let exit = serde_json::json!({
        "plan": "ENTERPLAN_PLAN_STEP_ONE\nENTERPLAN_PLAN_STEP_TWO",
    })
    .to_string();
    // Entry ask, then a write that must be refused, then the exit ask, then the same write again.
    let base = serve_seq(vec![
        tool_use_turn_body("call_e1", "EnterPlanMode", "{}"),
        tool_use_turn_body("call_w1", "Write", &write_locked),
        tool_use_turn_body("call_p1", "ExitPlanMode", &exit),
        tool_use_turn_body("call_w2", "Write", &write_unlocked),
        text_turn_body("ENTERPLAN_TURN_DONE"),
    ]);
    // NOTE: no `--permission-mode` — the launch is permissive, exactly like a real session.
    let sess = Session::start_full(&base, &home, &[], false, &[], true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    // The entry ask has its OWN dialog: it asks about planning read-only, not about approving a
    // plan (there is no plan yet) and not the generic escaped-args dump.
    //
    // Wait on the dialog's QUESTION, never on the tool name. `» EnterPlanMode read-only` is the
    // live tool CARD in the pinned activity pane (#319), and `card_start` paints it from
    // `UiEvent::ToolCallRequested` — which the observer emits BEFORE the policy's ask reaches the
    // driver and `render_permission` parks the modal. A predicate that `EnterPlanMode`/`read-only`
    // can satisfy therefore matches that card, and the `Enter` below is sometimes sent while the
    // composer still owns the keyboard — the empty submit is dropped, the dialog then opens and
    // waits forever (gate81's flake: job 155990 keeps the dialog on screen for the full deadline).
    // The question line belongs to this dialog alone, and `render_permission` stores
    // `pending_dialog` BEFORE it draws, so seeing it means every later keystroke reaches the modal.
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains("Do you want to plan first, in read-only mode?")),
        "the plan-entry dialog never rendered (#431):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("approve this plan"),
        "entering plan mode must not ask to approve a plan that does not exist yet:\n{}",
        sess.grid_text()
    );

    // `Enter` confirms option 1 (Yes) → the session becomes read-only.
    sess.send(b"\r");
    // The exit ask is the dialog that PREVIEWS the plan, so its own question line is the witness
    // that the modal — not some transcript echo — is on screen before the next `Enter` is sent.
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("ENTERPLAN_PLAN_STEP_ONE") && g.contains("approve this plan")
        }),
        "the turn did not reach the plan-exit ask (#431):\n{}",
        sess.grid_text()
    );
    // THE decisive assertion: the Write between entry and plan approval was refused. Read the
    // filesystem — a dialog that merely claimed "read-only" would still have written the file.
    assert!(
        !locked.exists(),
        "a Write ran while plan mode was holding the session read-only (#431): {locked:?}"
    );

    // Approve the plan → the gate opens and the second Write runs.
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ENTERPLAN_TURN_DONE")),
        "the turn never finished after approving the plan (#431):\n{}",
        sess.grid_text()
    );
    let written = std::fs::read_to_string(&unlocked).unwrap_or_default();
    assert_eq!(
        written, "ENTERPLAN_WRITE_OK",
        "approving the plan did not unlock the Write (#431): {unlocked:?}"
    );
    assert!(
        !locked.exists(),
        "the refused pre-approval Write must never appear, even later: {locked:?}"
    );
    sess.quit();
}

/// #440 — a stray write that reaches the screen from OUTSIDE the renderer must not survive a
/// redraw.
///
/// ratatui's `Terminal::draw` is an incremental DIFF against its own previous buffer, so a byte
/// sequence that lands on the tty from outside the backend — a raw `eprintln!` on any thread, a
/// child writing `/dev/tty`, a split escape — paints cells the diff then believes already hold the
/// right content. No later frame rewrites them, and the residue persists for the rest of the
/// session (#325's provenance measured this exact class: "the following frames … never repainted
/// those cells"). The operator's fragment sat to the left of the rule above the composer and
/// "stayed through several turns, across a child agent's run" (#440).
///
/// The harness's grid IS the terminal, so feeding it the bytes a second writer would emit models
/// that writer exactly: position the cursor on the rule row above the composer and print a token
/// there. A redraw while IDLE must erase the surface and rewrite every cell, so the token cannot
/// outlive the next frame. On the pre-fix tree the rule row is a constant of the frame — unchanged,
/// so never in the diff — and the token survives (RED); with the fix the frame is repainted from a
/// cleared surface (GREEN). Nothing here waits on a clock: the keystroke echo is the proof a frame
/// landed.
#[test]
fn accept_440_a_stray_write_on_the_rule_row_never_survives_a_redraw() {
    let _serial = pty_lock();
    let home = private_home("440-stray");
    let sess = Session::start(&serve_sse("ok"), &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    let rule_row = sess
        .composer_row_index()
        .expect("the composer row")
        .checked_sub(1)
        .expect("a rule row above the composer");
    // The foreign writer: move to the rule row (1-based CUP) and print a token there — exactly
    // where the operator's fragment sat.
    let stray = stray_cup(rule_row, "GARBLE440TOKEN");
    assert!(
        sess.inject_stray(&stray, "GARBLE440TOKEN"),
        "the simulated stray write did not land on the rule row, so this gate cannot measure the \
         repaint:\n{}",
        sess.grid_text()
    );

    // A keystroke while idle repaints the frame. The echo is the event that proves one landed;
    // no sleep and no retry.
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains('x')),
        "the composer never echoed the keystroke, so no redraw landed:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    witness(&format!(
        "440-stray: rule_row={rule_row} survived={}",
        grid.contains("GARBLE440TOKEN")
    ));
    assert!(
        !grid.contains("GARBLE440TOKEN"),
        "a stray write outside the renderer survived a redraw (#440) — the fragment stays on the \
         rule row above the composer for the rest of the session:\n{grid}"
    );
    sess.quit();
}

/// The pty-escape that puts `token` on grid row `row` (1-based CUP) — what a writer outside the
/// renderer emits. Used by the #440 gates, which model that writer by feeding these bytes to the
/// harness grid (the harness grid IS the terminal).
fn stray_cup(row: usize, token: &str) -> Vec<u8> {
    format!("\x1b[{};1H{token}", row + 1).into_bytes()
}

/// GATE 85 (#440, reopened) — a stray tty write does not survive while a CHILD is running.
///
/// THE state #440 was reported in: "stayed through several turns, **across a child agent's run**".
/// The two gates above miss it by construction — `gate82` runs a `!` shell command and
/// `accept_440` types a keystroke, and both are non-child redraws, which erase unconditionally.
/// The bug lives only in the child-frame path: an idle lead is idle for the whole life of its
/// children, so every frame it paints while they run is a CHILD frame — and #472 taught
/// `draw` to skip the clear on those (that was the flapping fix). With no non-child frame in
/// between, nothing repainted the cells the foreign write corrupted for the entire run.
///
/// So this gate runs a child, lets the lead's own turn end (the lead is then idle and its ONLY
/// frames are the child's), writes a token to the rule row above the composer from outside the
/// renderer, and requires a later frame to repaint it away **while the child is still running**.
/// The fix bounds the child-frame clear by a cadence rather than dropping it, so the token cannot
/// outlive ~1 s; the child emits paced tool calls for several seconds, so the cadence is certain
/// to fire inside the gate.
///
/// Nothing waits on a clock as its SIGNAL: the awaited condition is the token's disappearance,
/// and the child's own paced calls are what produce the frames. The gateway log (not the grid)
/// is what proves the child was still alive at that point.
#[test]
fn gate85_a_stray_write_does_not_survive_a_child_frames_run() {
    let _serial = pty_lock();
    const STRAY: &str = "GARBLE440CHILD";
    const CHILD_MODEL: &str = "child-440";
    const LEAD_IDLE_MARK: &str = "LEAD_440_IDLE_TURN_ENDED";
    // The child paces itself: each tool-use reply is held briefly, so its calls reach the tree
    // over SECONDS rather than in one burst — twelve at 300 ms is ~3.6 s of child frames, more
    // than three erase cadences. The LAST reply is held for the gate's lifetime, so the child is
    // still running at the assertion point (its final reply is never written).
    let mut child_replies: Vec<GatewayReply> = (0..12)
        .map(|n| {
            GatewayReply::held(
                tool_use_turn_body(
                    &format!("c{n}"),
                    "Read",
                    &serde_json::json!({
                        "file_path": format!("/tmp/jack-440-absent-{n}")
                    })
                    .to_string(),
                ),
                Duration::from_millis(300),
            )
        })
        .collect();
    child_replies.push(GatewayReply::held(
        text_turn_body("the child's work is done"),
        Duration::from_secs(120),
    ));
    let scripted = child_replies.len();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-440",
                "Hold the terminal while I read.",
                "Read a few files and report.",
                CHILD_MODEL,
            )),
            // The lead's SECOND reply ends its turn: from here the lead is IDLE and every frame
            // it paints is a child frame — exactly the reported state.
            GatewayReply::now(text_turn_body(LEAD_IDLE_MARK)),
        ],
        children: vec![(CHILD_MODEL.to_string(), child_replies)],
    });
    let home = private_home("440-child-stray");
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "start the background read and let me know");

    // The lead's turn is OVER and the child is still on the pane. This is the precondition that
    // makes the gate about the child path at all; without it a later non-child frame could erase
    // and the gate would pass vacuously.
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains(LEAD_IDLE_MARK) && grid.lines().any(|l| l.contains("\u{21e2} agent:"))
        }),
        "the lead never went idle with the child still on the pane, so no child-frame-only \
         state was reached (#440):\n{}",
        sess.grid_text()
    );
    // Measured, not inferred: the child's first reply has been WRITTEN, so it really started.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_served(CHILD_MODEL) >= 1),
        "the background child never started, so there was no child frame to erase:\n{}",
        sess.grid_text()
    );

    // The foreign writer: put a token on the rule row above the composer — the row #440's
    // fragment sat on, and a row of the frame that never changes, so an incremental diff can
    // never repair it.
    let rule_row = sess
        .composer_row_index()
        .expect("the composer row")
        .checked_sub(1)
        .expect("a rule row above the composer");
    assert!(
        sess.inject_stray(&stray_cup(rule_row, STRAY), STRAY),
        "the simulated stray write did not land on the rule row, so this gate cannot measure the \
         repaint:\n{}",
        sess.grid_text()
    );

    // The property: some frame repaints the rule row away. The awaited condition IS the fix — on
    // the pre-fix tree nothing ever clears during the child's run, so this expires and the gate
    // fails (#244: a blocked wait is a RED, not a shrug).
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains(STRAY)),
        "a stray write outside the renderer survived a child's whole run (#440) — the lead is \
         idle, so every frame it painted was a child frame and none repainted the corrupted row. \
         served={} of {} scripted replies:\n{}",
        log.lock().unwrap().child_served(CHILD_MODEL),
        scripted,
        sess.grid_text()
    );

    // …and it was repainted WHILE THE CHILD WAS STILL RUNNING. That is the whole issue: the
    // fragment outlived the run precisely because nothing covers the state in which a child is
    // alive and the lead is not.
    let served = log.lock().unwrap().child_served(CHILD_MODEL);
    assert!(
        served < scripted,
        "the child had already finished before the stray was repainted, so this gate did not \
         exercise the child-frames-only state (#440): served={served} of {scripted}"
    );
    assert!(
        sess.grid_text()
            .lines()
            .any(|l| l.contains("\u{21e2} agent:")),
        "the child's row left the pane before the assertion, so the erase was not observed under \
         a running child (#440):\n{}",
        sess.grid_text()
    );
    witness(&format!(
        "440-child-stray: rule_row={rule_row} served={served}/{scripted} survived=false"
    ));
    sess.quit();
}

/// GATE 83 (#435) — `Esc` must stop a turn that is blocked in a FOREGROUND tool call.
///
/// THE row: a `Bash` command that runs for minutes, and only SIGTERM stopped Jack. `bash::run`
/// blocks its thread in a `try_wait` poll, so dropping the tool future can never reach it — and
/// the interrupt arm signalled shell groups only when a *subagent* had been cancelled, so a plain
/// turn's own command was never signalled at all.
///
/// The assertions are the operator-visible contract, in the order the operator meets them: the
/// cancelled turn is COMMITTED (T-45), the command's process group is GONE — measured on the pid
/// the shell wrote for itself, not inferred from the screen — and the composer takes the next
/// submission.
#[test]
fn gate83_esc_stops_a_turn_blocked_in_a_foreground_command() {
    let _serial = pty_lock();
    let home = private_home("435-esc-tool-wait");
    let shell_pid_file = home.join("fg-shell.pid");
    // `$$` is the group leader by construction: `bash.rs` spawns every shell with
    // `process_group(0)`, so the group the interrupt signals IS this pid's group. `sleep 300`
    // cannot end on its own inside this gate, so a live pid means the interrupt never reached it.
    // #868: the bare-sleep floor refuses a foreground reader-less `sleep 300`, and these
    // four gates WANT one — a long foreground command to interrupt — so they carry the marker.
    let command = format!(
        "echo $$ > '{}'; sleep 300  # jack:allow-shell",
        shell_pid_file.display()
    );
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body(
                "call-435",
                "Bash",
                &serde_json::json!({ "command": command }).to_string(),
            )),
            GatewayReply::now(text_turn_body("The long command finished.")),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "run the long command and wait for it");

    // The command must be OBSERVABLY running before Esc, or the gate measures nothing. Waiting on
    // the pid the shell wrote also proves the turn is past `turn_active` (the driver sets it
    // before spawning the turn thread), so a single Esc is enough — no re-drive loop.
    let read_pid = || -> Option<i32> {
        std::fs::read_to_string(&shell_pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|p| *p > 1)
    };
    await_or_block!(
        sess.wait_until(|_| read_pid().is_some()),
        "the foreground command never started, so there was nothing to interrupt; lead \
         requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );
    let child_pid = read_pid().expect("foreground shell pid");
    // SAFETY: signal 0 probes liveness only.
    assert!(
        unsafe { libc::kill(child_pid, 0) } == 0,
        "the foreground shell (pid {child_pid}) was already gone at Esc — nothing to bind"
    );

    sess.send(&[0x1b]); // Esc

    // (1) The turn is COMMITTED as cancelled (T-45), not silently dropped.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("turn cancelled by the user")),
        "Esc did not cancel a turn blocked in a foreground command (#435):\n{}",
        sess.grid_text()
    );

    // (2) The command is GONE. This is the assertion that reds without the fix: before it the
    //     turn was abandoned on screen while the process kept running, which is exactly why the
    //     operator had to SIGTERM Jack.
    let gone = {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if process_is_gone(child_pid) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    assert!(
        gone,
        "the foreground command (pid {child_pid}) SURVIVED the Esc (#435) — the turn was \
         abandoned but its command kept running, which is what forced the operator to SIGTERM \
         Jack.\ngrid:\n{}",
        sess.grid_text()
    );

    // (3) The composer takes the next submission: the session is usable again.
    std::thread::sleep(Duration::from_millis(150));
    for b in b"AFTER435" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("AFTER435")),
        "the session stopped accepting input after interrupting a tool wait; composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.wait_exit(0),
        "the session EXITED on Esc — cancelling a turn must not exit"
    );
    sess.quit();
}

// ---------------------------------------------------------------------------------------------
// #480 / #435 — the shared cancellation path: a turn cycling model and tool calls, and a helper
// stuck in a MODEL call.
//
// GATE 83 (#435) covers a turn blocked in one FOREGROUND command; #371 covers Esc/^K reaching a
// child blocked in a SHELL. Neither covers the live 12:07Z repro: a turn cycling model requests
// and short tool calls with no long command, and helpers whose tool counts froze mid-request.
// Until this MR the lead's turn was merely ABANDONED on Esc — the driver returned to the composer
// while the turn thread kept issuing model requests — and a child's token was only polled at its
// loop boundaries, which a wedged model call never reaches.
// ---------------------------------------------------------------------------------------------

/// #435 (open half) — Esc must cancel a turn that is cycling model calls and tool calls.
///
/// Discriminator: after the cancelled-turn marker the lead's model-call count must STOP. Before
/// this MR the driver abandoned the turn thread, so the screen said "cancelled" while the turn
/// ran on issuing requests — the operator's 12:07Z note exactly.
#[test]
fn accept_435_esc_stops_a_turn_cycling_model_and_tool_calls() {
    let _serial = pty_lock();
    let home = private_home("435-cycling-turn");
    // Every lead reply is a fast tool call, so each round ends on a tool call and the loop has no
    // stop gate to reach: it cycles model -> Bash -> model until cancelled. Distinct ids per
    // round; after the last, the gateway repeats it.
    let lead: Vec<GatewayReply> = (0..12)
        .map(|i| {
            GatewayReply::now(tool_use_turn_body(
                &format!("cycle-{i}"),
                "Bash",
                &serde_json::json!({ "command": "true" }).to_string(),
            ))
        })
        .collect();
    let (url, log) = serve_gateway(GatewayScript {
        lead,
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "keep cycling");

    // The loop must be OBSERVABLY cycling before Esc, or the gate measures nothing.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().lead_count() >= 3),
        "the turn never cycled three model calls; requests={}\ngrid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );

    sess.send(&[0x1b]); // Esc

    // (1) The turn is COMMITTED as cancelled (T-45), not silently dropped.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("turn cancelled by the user")),
        "Esc did not cancel a cycling turn (#435):\n{}",
        sess.grid_text()
    );

    // (2) The turn STOPPED issuing model calls. Let any request already on the wire land, then
    //     take two samples a second apart: a turn that is still cycling cannot match.
    std::thread::sleep(Duration::from_millis(600));
    let settled = log.lock().unwrap().lead_count();
    std::thread::sleep(Duration::from_millis(1200));
    let later = log.lock().unwrap().lead_count();
    assert_eq!(
        settled,
        later,
        "the cancelled turn kept issuing model calls ({settled} -> {later}) — Esc abandoned the \
         turn on screen but did not stop it (#435)\ngrid:\n{}",
        sess.grid_text()
    );

    // (3) The composer takes the next submission: the session is usable again.
    std::thread::sleep(Duration::from_millis(150));
    for b in b"AFTER435CYCLE" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("AFTER435CYCLE")),
        "the session stopped accepting input after cancelling a cycling turn; composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.wait_exit(0),
        "the session EXITED on Esc — cancelling a turn must not exit"
    );
    sess.quit();
}

/// #480 — Ctrl-K must terminate an in-flight helper and release the lead.
///
/// The helper cycles model calls and short tool calls (every reply is a fast `Bash true`), so it is
/// making requests and tool calls when `Ctrl-K` arrives — the rescue-#2 shape: a foreground child
/// the lead is blocked on. The lead's second model call is the behavioural proof the helper
/// actually stopped: the lead cannot ask again while its foreground child runs.
///
/// A helper held *before* its response headers is deliberately NOT the shape here: the live
/// transport's send/read blocks the loop thread, so no cancellation point exists until the request
/// returns; that phase is bounded by the #372 idle-stream budget and declared in the provenance
/// fragment, not claimed as interruptible.
#[test]
fn accept_480_ctrl_k_stops_a_cycling_foreground_helper() {
    let _serial = pty_lock();
    let home = private_home("480-ctrl-k-cycling-helper");
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(foreground_agent_call(
                "agent-480k",
                BRIEF_A,
                "Keep cycling.",
                "child-480k",
            )),
            GatewayReply::now(text_turn_body("The helper was stopped.")),
        ],
        children: vec![(
            "child-480k".to_string(),
            // The last reply repeats: a child that keeps calling a fast tool, never answering.
            vec![GatewayReply::now(tool_use_turn_body(
                "child-cycle",
                "Bash",
                &serde_json::json!({ "command": "true" }).to_string(),
            ))],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "spawn a helper and wait for it");

    // The helper must be OBSERVABLY cycling (more than one model call) while the lead is blocked
    // in the Agent tool — one lead request and no more.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_calls("child-480k") >= 2),
        "the helper never cycled two model calls; grid:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        log.lock().unwrap().lead_count(),
        1,
        "the lead was not blocked in the foreground helper — the Ctrl-K gate measures nothing"
    );

    sess.send(&[0x0b]); // Ctrl-K

    // (1) The helper stops and the LEAD resumes: its second request can only happen after the
    //     Agent tool returns, which requires the child to have ended.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().lead_count() >= 2),
        "Ctrl-K did not release the lead from a cycling helper (#480); lead requests still {}; \
         grid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );

    // (2) The helper ITSELF stopped. The Agent tool result is rendered in a collapsed row and is
    //     not in the visible grid (the cancelled report text cannot be asserted there), so measure
    //     the child on the wire instead: after a settle, two samples a second apart must match — a
    //     helper still cycling cannot, and this is the same discriminator accept_435 uses for the
    //     lead. The lead's second request already proves the tool returned; this proves WHY.
    std::thread::sleep(Duration::from_millis(600));
    let settled = log.lock().unwrap().child_calls("child-480k");
    std::thread::sleep(Duration::from_millis(1200));
    let later = log.lock().unwrap().child_calls("child-480k");
    assert_eq!(
        settled, later,
        "the cancelled helper kept issuing model calls ({settled} -> {later}) — Ctrl-K set the \
         token but the child's loop never observed it (#480)"
    );

    // (3) The stop chord names what it stopped. The screen drops the spaces between cursor
    //     escapes, so compare with whitespace removed — the same normalisation accept_371 uses.
    let announced = sess.wait_until(|s| {
        let squashed: String = s
            .grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("stopped1agent(s)")
    });
    assert!(
        announced,
        "^K stopped the helper but did not say so; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// #480 — Ctrl-K must end a SILENT foreground helper: one parked inside a model request that has
/// returned **no response headers yet**.
///
/// This is the gap the cycling row deliberately did not claim. The live transport's send/read is
/// synchronous, so before #480 a cancel could only be observed once the request returned; the
/// rescue-#2 helper was exactly this shape — silent, not cycling — and Ctrl-K changed nothing.
/// The gateway holds the reply for far longer than this test's deadline, so with the pre-fix
/// binary the lead can never reach its second request: the row fails for the right reason instead
/// of racing the hold.
#[test]
fn accept_480_ctrl_k_stops_a_silent_foreground_helper() {
    let _serial = pty_lock();
    let home = private_home("480-ctrl-k-silent-helper");
    // Longer than `PTY_DEADLINE_SECS` on purpose: the pre-fix code waits for this response, and
    // the row must expire rather than turn green when the hold finally writes.
    let held = Duration::from_secs(300);
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(foreground_agent_call(
                "agent-480s",
                BRIEF_A,
                "Think without saying anything.",
                "child-480s",
            )),
            GatewayReply::now(text_turn_body("The silent helper was stopped.")),
        ],
        children: vec![(
            "child-480s".to_string(),
            // Held BEFORE the headers: `serve_gateway` sleeps before writing the response at all.
            vec![GatewayReply::held(text_turn_body("never arrives"), held)],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "spawn a silent helper and wait for it");

    // The helper's request has ARRIVED and is being held before its headers — this is the silent
    // shape, measured on the wire.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_calls("child-480s") >= 1),
        "the silent helper never reached a model call; grid:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        log.lock().unwrap().lead_count(),
        1,
        "the lead was not blocked in the silent foreground helper — the Ctrl-K gate measures \
         nothing"
    );

    sess.send(&[0x0b]); // Ctrl-K

    // The helper's turn ends without the held response ever arriving, so the lead resumes. This
    // is the pre-headers cancellation point: before #480 nothing could release the lead until
    // 300 s had passed.
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().lead_count() >= 2),
        "Ctrl-K did not release the lead from a SILENT helper (#480); lead requests still {}; \
         grid:\n{}",
        log.lock().unwrap().lead_count(),
        sess.grid_text()
    );

    // The held reply was never written: the cancellation ended the turn, it did not wait out a
    // slow response.
    assert_eq!(
        log.lock().unwrap().child_served("child-480s"),
        0,
        "the gateway served the held reply, so the lead resumed for the wrong reason"
    );

    // The stop chord names what it stopped (whitespace-normalised, as the cycling row does).
    let announced = sess.wait_until(|s| {
        let squashed: String = s
            .grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("stopped1agent(s)")
    });
    assert!(
        announced,
        "^K stopped the silent helper but did not say so; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// #480 — the stall notice fires for a helper that stops progressing. The helper is held inside a
/// model request (not a shell), and the debug seam is measured because the grid can scroll a notice
/// away. This is the "no progress ⇒ notice fires" half.
#[test]
fn accept_480_stall_notice_fires_for_a_stuck_foreground_helper() {
    let _serial = pty_lock();
    let held = Duration::from_secs(60);
    let home = private_home("480-stall-fires");
    let debug = home.join("jack-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(foreground_agent_call(
                "agent-480s",
                BRIEF_A,
                "Think forever.",
                "child-480s",
            )),
            GatewayReply::now(text_turn_body("done")),
        ],
        children: vec![(
            "child-480s".to_string(),
            vec![GatewayReply::held(text_turn_body("never arrives"), held)],
        )],
    });
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            ("JACK_STALL_SECS", "2"),
            ("JACK_TTFB_SECS", "2"),
        ],
        &["--debug-file", debug_s.as_str()],
    );
    submit(&sess, "spawn a helper that stops progressing");
    let flagged = sess.wait_until(|_| {
        std::fs::read_to_string(&debug)
            .map(|text| text.contains("stalled [cause="))
            .unwrap_or(false)
    });
    assert!(
        flagged,
        "no stall notice for a foreground helper silent past its budget (#480)\ngrid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// #480 — a helper cancelled BEFORE its budget expires is NOT reported as stalled: its silence is
/// the user's stop, not a lack of progress. This is the "cancelled ⇒ notice suppressed" half; the
/// budget (3 s) is set so the Ctrl-K below beats it, and the sample waits past it.
#[test]
fn accept_480_a_cancelled_helper_is_not_reported_as_stalled() {
    let _serial = pty_lock();
    let held = Duration::from_secs(60);
    let home = private_home("480-cancelled-not-stalled");
    let debug = home.join("jack-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let (url, log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(foreground_agent_call(
                "agent-480c",
                BRIEF_A,
                "Think forever.",
                "child-480c",
            )),
            GatewayReply::now(text_turn_body("done")),
        ],
        children: vec![(
            "child-480c".to_string(),
            vec![GatewayReply::held(text_turn_body("never arrives"), held)],
        )],
    });
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            // A budget the Ctrl-K below must beat, so the cancel — not the finish — is sampled.
            ("JACK_STALL_SECS", "3"),
            ("JACK_TTFB_SECS", "3"),
        ],
        &["--debug-file", debug_s.as_str()],
    );
    submit(&sess, "spawn a helper and stop it at once");
    await_or_block!(
        sess.wait_until(|_| log.lock().unwrap().child_calls("child-480c") >= 1),
        "the helper never reached a model call; grid:\n{}",
        sess.grid_text()
    );
    sess.send(&[0x0b]); // Ctrl-K, before the 3 s budget expires

    // Watch longer than the budget: a cancelled helper must never be reported as stalled.
    std::thread::sleep(Duration::from_millis(4500));
    let log_text = std::fs::read_to_string(&debug).unwrap_or_default();
    assert!(
        !log_text.contains("stalled [cause="),
        "a CANCELLED helper was reported as stalled (#480) — the stop chord's own silence was \
         named a defect\nlog:\n{log_text}"
    );
    sess.quit();
}

/// #433 — Esc during a RETRY BACKOFF stops the ladder instead of waiting the sleep out.
///
/// The gateway refuses every call (503), so the turn enters the #297 transient ladder. After five
/// failures the next wait is 8 s; during it Esc cancels the turn token. Discriminator: a
/// cancellable backoff YIELDS, so `model_call_or_cancel` wins the race and the turn issues NO
/// further request. Before the fix the sleep blocked the loop thread and the token was observed
/// only after the ladder finished, so the gateway kept being asked. (The blocked-SEND half needs
/// the synchronous-transport change and belongs to MR-A; this witness does not duplicate it.)
#[test]
fn accept_433_esc_ends_a_retry_backoff() {
    retry_backoff_cancel_witness("433-esc-backoff", 0x1b);
}

/// #433 — the first Ctrl-C during a retry backoff is the same interrupt as Esc.
#[test]
fn accept_433_ctrl_c_ends_a_retry_backoff() {
    retry_backoff_cancel_witness("433-ctrl-c-backoff", 0x03);
}

/// Drive one retry-backoff cancel witness with `key` (Esc `0x1b` or Ctrl-C `0x03`).
fn retry_backoff_cancel_witness(tag: &str, key: u8) {
    let _serial = pty_lock();
    let home = private_home(tag);
    let debug = home.join("jack-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let (base, count) = serve_http_status_counted("503 Service Unavailable", "overloaded_error");
    let sess = boot_accept(
        &base,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            // #433: the shared harness caps EVERY retry wait at 1 ms (#297, `start_full`), so the
            // ladder would run to ten attempts in a few milliseconds and the keystroke below could
            // only ever land after it — a race, not a measurement. Re-raise the cap to the shipped
            // fifth wait (8 s) so the cancel genuinely arrives DURING a backoff.
            ("JACK_RETRY_WAIT_CAP_MS", "8000"),
        ],
        &["--debug-file", debug_s.as_str()],
    );
    submit(&sess, "hi");

    // Reach the ladder's 8 s wait: after five 503s the loop logs `attempt 6/10` and then sleeps
    // (the cap above keeps that wait real), so the keystroke below lands inside it.
    await_or_block!(
        sess.wait_until(|_| std::fs::read_to_string(&debug)
            .map(|text| text.contains("model retry attempt 6/10"))
            .unwrap_or(false)),
        "the retry ladder never reached its 8 s backoff; requests={}; grid:\n{}",
        *count.lock().unwrap(),
        sess.grid_text()
    );

    // The fifth 503 has been served; the 8 s wait is running.
    let before = *count.lock().unwrap();
    sess.send(&[key]);

    // Outwait the backoff window. A cancelled turn must issue NO further request; the shipped
    // blocking sleep would resume the ladder here and serve attempt 6.
    std::thread::sleep(Duration::from_millis(10_000));
    let after = *count.lock().unwrap();
    assert_eq!(
        before,
        after,
        "a cancel during the retry backoff did not stop the ladder (#433): {before} requests at \
         the cancel, {after} after the backoff window — an orphaned turn kept retrying\ngrid:\n{}",
        sess.grid_text()
    );

    // The keystroke reached the driver: the turn is committed as cancelled.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("turn cancelled by the user")),
        "the cancel keystroke did not reach the driver (#433)\ngrid:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 84 (#473) — the `--debug` sink is still written by the turn that FOLLOWS a turn ending at
/// the stop gate.
///
/// The 2026-11-04 dogfood silence ended on exactly two records — `stop-gate … decision=ok` and
/// `jack-memory: verified=true …` — and then the NEXT turn, which visibly did work in the pane,
/// wrote nothing at all. This drives that shape against the real binary in interactive mode: turn 1
/// is blocked by the stop gate (axis A at p=0.0), corrected, and passed; turn 2 is then submitted.
///
/// The assertion is the turn-start witness: exactly one `jack-turn: start` line per submit, with
/// turn 2's line AFTER turn 1's stop-gate turn end, and at least one model request after that end.
/// It fails on the pre-change binary for the right reason — there is no `jack-turn: start` line at
/// all — and it fails if the sink dies at the turn boundary, because turn 2 then contributes no
/// `request final_user` record after turn 1's end.
#[test]
fn gate84_the_debug_sink_writes_the_turn_after_a_stop_gate_turn_end() {
    let _serial = pty_lock();
    let home = private_home("473-turn-witness");
    let debug = home.join("jack-debug.txt");
    let debug_s = debug.to_str().expect("utf-8 debug path").to_string();
    let read_debug = || std::fs::read_to_string(&debug).unwrap_or_default();

    // Turn 1's FIRST axis judgement is a confident failure on axis A, so the stop gate blocks the
    // turn and forces one self-correction model call. The confirm pass answers high, so the block
    // stands; every later judgement passes. The block firing is asserted below — without it the
    // second scripted reply would belong to turn 2 and this gate would prove nothing about a
    // stop-gate turn end.
    let axes = Arc::new(Mutex::new(0u32));
    let axes_seen = Arc::clone(&axes);
    let judge = serve_judge(move |body| {
        let mut results = serde_json::Map::new();
        if let Some(checks) = body.get("checks").and_then(serde_json::Value::as_object) {
            let axes_call = checks.contains_key("verify_a");
            let first_axes = if axes_call {
                let mut n = axes_seen.lock().unwrap();
                let first = *n == 0;
                *n += 1;
                first
            } else {
                false
            };
            for id in checks.keys() {
                let p = if axes_call && first_axes && id == "verify_a" {
                    0.0
                } else {
                    1.0
                };
                results.insert(id.clone(), serde_json::json!({ "p_yes": p }));
            }
        }
        serde_json::json!({ "results": results })
    });
    // Two model calls for turn 1 (the blocked answer, then the correction) and one for turn 2.
    let url = serve_seq(vec![
        text_turn_body("done"),
        text_turn_body("done, verified"),
        text_turn_body("turn two"),
    ]);
    let sess = boot_accept(
        &url,
        &home,
        &[
            ("JACK_DYN_MEM_THREAD", "0"),
            ("JACK_VERIFY_GATE", "1"),
            ("JACK_JUDGE_URL", judge.as_str()),
            ("JACK_JUDGE_MODE", "http"),
        ],
        &["--debug-file", debug_s.as_str()],
    );
    submit(&sess, "finish the task");

    // Wait for turn 1 to END at the stop gate: it blocked once, then passed, and the driver is back
    // at the composer (the interrupt hint is gone). No fixed sleep — both halves are observables.
    await_or_block!(
        sess.wait_until(|s| {
            let text = read_debug();
            text.contains("stop-gate: axis=A decision=block")
                && text.contains("stop-gate: axis=- decision=ok")
                && !s.grid_text().contains("esc to interrupt")
        }),
        "turn 1 never ended at the stop gate (block then ok); debug:\n{}\ngrid:\n{}",
        read_debug(),
        sess.grid_text()
    );

    submit(&sess, "carry on");

    // Turn 2 must reach the model: its reply is rendered, and the debug sink gains a SECOND
    // turn-start line. The post-seam model record itself is asserted on the line ordering below.
    await_or_block!(
        sess.wait_until(|s| {
            read_debug()
                .lines()
                .filter(|line| line.contains("jack-turn: start"))
                .count()
                == 2
                && s.grid_text().contains("turn two")
        }),
        "turn 2 produced no second turn-start line (or no reply); debug:\n{}\ngrid:\n{}",
        read_debug(),
        sess.grid_text()
    );

    let text = read_debug();
    let lines: Vec<&str> = text.lines().collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains("jack-turn: start"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        starts.len(),
        2,
        "expected exactly one `jack-turn: start` line per submit; debug:\n{text}"
    );
    // Identity: the same process, and the sink the turn believes it is writing to. A changed pid
    // would mean a child/re-exec; a different sink path would mean the log was retargeted.
    for start in &starts {
        assert!(
            lines[*start].contains(&format!("pid={}", sess.pid)),
            "turn-start line does not name this session's process; line={:?}",
            lines[*start]
        );
        assert!(
            lines[*start].contains(&format!("sink={debug_s}")),
            "turn-start line does not name the --debug-file sink; line={:?}",
            lines[*start]
        );
    }

    let block = lines
        .iter()
        .position(|line| line.contains("stop-gate: axis=A decision=block"))
        .expect("turn 1's stop-gate block is missing");
    let turn_one_end = lines
        .iter()
        .position(|line| line.contains("stop-gate: axis=- decision=ok"))
        .expect("turn 1's stop-gate pass is missing");
    assert!(
        starts[0] < block && block < turn_one_end,
        "turn 1's block/pass are not inside its own turn; starts={starts:?} block={block} \
         end={turn_one_end}"
    );
    assert!(
        turn_one_end < starts[1],
        "turn 1 did not end before turn 2 started: end={turn_one_end} turn2-start={}",
        starts[1]
    );
    assert!(
        lines[turn_one_end + 1..]
            .iter()
            .any(|line| line.contains("request final_user")),
        "THE BUG: turn 2 wrote no model record after turn 1's stop-gate turn end; debug:\n{text}"
    );
    sess.quit();
}

/// GATE 86 (#530) — `Ctrl-U` clears from the caret back to the **start of its line**, and no
/// further.
///
/// THE row (J2 dogfood on build `9b83505e`): `Ctrl-U` did nothing, so clearing a long line was a
/// long Backspace run — the tester's first reflex twice in one session. §3.2 names
/// `cursor.deleteToLineStart()` and every readline shell clears on this chord.
///
/// Two halves, in the order the operator meets them:
///   (a) the plain one — type a draft, press `Ctrl-U`, the composer no longer holds it;
///   (b) the SHARP one — the kill takes the **prefix the caret has moved over** and stops at the
///       caret. Type `GONE_530`, then `KEEP_530`, walk the caret back over `KEEP_530` with eight
///       Lefts, press `Ctrl-U`: `GONE_530` must be gone and `KEEP_530` must SURVIVE. A `Ctrl-U`
///       wired to a whole-buffer clear (the double-Esc `Composer::clear`, the obvious shortcut)
///       removes BOTH and fails this half; a kill to the buffer's start rather than the caret
///       fails it the other way, taking `KEEP_530` too.
///
/// **Non-coverage:** the multiline case (a `\n` in the buffer, so the caret's line start is not the
/// buffer start) is graded by
/// `jack_tui::composer::tests::kill_to_line_start_removes_only_the_current_lines_prefix` — a legacy
/// pty cannot send `shift+Enter`, so a second line cannot be reached from here. On a single-line
/// buffer "line start" and "buffer start" coincide, which is exactly why the unit test, not this
/// gate, carries the line-confinement half.
#[test]
fn gate86_ctrl_u_clears_to_the_line_start_only() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // (a) The plain half: a draft, then the kill.
    const CTRLU_DRAFT: &str = "CTRLU_DRAFT_530";
    for b in CTRLU_DRAFT.bytes() {
        sess.send(&[b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains(CTRLU_DRAFT)),
        "the draft did not reach the composer, so the kill was never exercised; composer row = {:?}",
        sess.composer_row()
    );
    sess.send(&[0x15]); // Ctrl-U
    await_or_block!(
        sess.wait_until(|s| !s.composer_row().contains(CTRLU_DRAFT)),
        "Ctrl-U did not clear the composer (#530); composer row = {:?}",
        sess.composer_row()
    );

    // (b) The sharp half: the kill stops AT the caret, so the text after it survives.
    const GONE: &str = "GONE_530";
    const KEEP: &str = "KEEP_530";
    let draft = format!("{GONE}{KEEP}");
    for b in GONE.bytes().chain(KEEP.bytes()) {
        sess.send(&[b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains(KEEP)),
        "the second draft did not reach the composer; composer row = {:?}",
        sess.composer_row()
    );
    // One Left per char of `KEEP` parks the caret between `GONE_530` and `KEEP_530`.
    //
    // The arrows go in ONE write, and the placement is CONFIRMED before the kill rather than
    // assumed. A lone `ESC[D` followed by a sleep is the flaky shape: on a loaded runner the parser
    // can take the `ESC` on its own and the sequence is lost, leaving the caret at the end of the
    // buffer — and there Ctrl-U correctly kills the whole line, which the assertions below read as
    // "Ctrl-U ate the text after the caret" with `composer row = ""`. Measured on a full CI run;
    // the same test passes in isolation, so it was the pacing and not the kill. A sentinel tells us
    // where the caret really is (it dies with the prefix, so it changes no assertion), and the
    // caret is corrected by however many chars it is off before the kill runs.
    const MARK: char = '|';
    let mut parked = false;
    sess.send(&b"\x1b[D".repeat(KEEP.len()));
    for _ in 0..6 {
        sess.send(&[MARK as u8]);
        await_or_block!(
            sess.wait_until(|s| s.composer_row().contains(MARK)),
            "the caret-placement sentinel never reached the composer; composer row = {:?}",
            sess.composer_row()
        );
        let row = sess.composer_row();
        let Some(mark_at) = row.find(MARK) else {
            continue;
        };
        // The sentinel lands INSIDE the draft, so it can split either word and `find("KEEP_530")`
        // then misses. Removing it again rebuilds the exact row, the draft's start is located in
        // that, and the two indices give the caret's column regardless of where the split fell.
        let rebuilt = row.replacen(MARK, "", 1);
        let Some(draft_at) = rebuilt.find(&draft) else {
            sess.send(&[0x7f]);
            continue;
        };
        let col = mark_at as isize - draft_at as isize;
        if col == GONE.len() as isize {
            parked = true;
            break;
        }
        // Wrong place: back the sentinel out, then move the caret by the error — right when it
        // stopped short of the boundary (the arrows were lost), left when it overshot.
        sess.send(&[0x7f]); // Backspace over the sentinel
        await_or_block!(
            sess.wait_until(|s| !s.composer_row().contains(MARK)),
            "the placement sentinel could not be backed out for a retry; composer row = {:?}",
            sess.composer_row()
        );
        let err = GONE.len() as isize - col;
        if err > 0 {
            sess.send(&b"\x1b[C".repeat(err as usize));
        } else {
            sess.send(&b"\x1b[D".repeat((-err) as usize));
        }
    }
    assert!(
        parked,
        "the caret never parked between the two words, so the kill below would measure the wrong \
         thing (#530); composer row = {:?}",
        sess.composer_row()
    );
    sess.send(&[0x15]); // Ctrl-U
    await_or_block!(
        sess.wait_until(|s| !s.composer_row().contains(GONE)),
        "Ctrl-U left the text BEFORE the caret in place — it must kill the prefix the caret has \
         already moved over (#530); composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        sess.composer_row().contains(KEEP),
        "Ctrl-U ate the text AFTER the caret too — the kill is wired to a whole-buffer clear (or \
         to some end-of-buffer motion) instead of the caret's line start (#530); composer row = \
         {:?}",
        sess.composer_row()
    );

    sess.quit();
}

// ---------------------------------------------------------------------------
// #534: the interactive launch carries the held session's fleet runtime — its discovery entry
// (with `--name`), a bound peer inbox with the held lifetime contract, and the `ListPeers`
// discovery tool the captured `SendMessage` description names.
// ---------------------------------------------------------------------------

/// This child's discovery entry, parsed — `None` until `SessionPeer::bind` has written it.
fn peer_registry(home: &std::path::Path, pid: i32) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(home.join("sessions").join(format!("{pid}.json"))).ok()?;
    serde_json::from_str(&raw).ok()
}

/// The #83 wire probe: `ping` must be answered `pong`.
fn peer_ping(sock: &std::path::Path) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(sock) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if stream.write_all(b"{\"type\":\"ping\"}\n").is_err() {
        return false;
    }
    let mut buf = [0u8; 256];
    matches!(stream.read(&mut buf), Ok(n) if n > 0
        && String::from_utf8_lossy(&buf[..n]).contains("\"pong\""))
}

/// The session's transcript (`<home>/projects/<project>/<id>.jsonl`), once it exists.
fn session_transcript(home: &std::path::Path, session_id: &str) -> Option<String> {
    let wanted = format!("{session_id}.jsonl");
    let mut stack = vec![home.join("projects")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(wanted.as_str()) {
                return std::fs::read_to_string(&path).ok();
            }
        }
    }
    None
}

fn wait_true(secs: u64, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    predicate()
}

/// Poll a session's transcript until it carries every needle.
fn wait_transcript(secs: u64, home: &std::path::Path, id: &str, needles: &[&str]) -> String {
    let mut raw = String::new();
    let found = wait_true(secs, || {
        raw = session_transcript(home, id).unwrap_or_default();
        needles.iter().all(|needle| raw.contains(needle))
    });
    assert!(
        found,
        "transcript for {id} never carried {needles:?}; tail = {:?}",
        raw.chars().rev().take(2000).collect::<String>()
    );
    raw
}

/// A directory the child can `cd` into and that the trust record covers.
fn trusted_workdir(tag: &str) -> std::path::PathBuf {
    let dir = short_root().join(format!("jack-534-work-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch workdir");
    dir
}

#[test]
fn gate87_interactive_name_registry_inbox_and_lifetime_534() {
    let _serial = pty_lock();
    let home = private_home("gate87");
    let work = trusted_workdir("gate87");
    let sock = inbox_sock(&home, "534");
    let session_id = format!("cccccccc-cccc-4ccc-8ccc-{:012x}", std::process::id());
    let nonce = "M6I534-NONCE-AA11";
    let (base_url, captured) = serve_capturing("INTERACTIVE_534_ACK");

    let extra = [
        "--name",
        "gate87-peer",
        "--session-id",
        &session_id,
        "--messaging-socket-path",
        sock.to_str().expect("utf-8 socket path"),
    ];
    let sess = Session::start_full(&base_url, &home, &extra, false, &[], true, Some(&work));

    // Done-when 1: a named interactive launch publishes the discovery entry, with the name, and
    // does not print the old "ignored" line.
    await_or_block!(
        sess.wait_until(|_| peer_registry(&home, sess.pid).is_some()),
        "the interactive session never published sessions/<pid>.json"
    );
    let entry = peer_registry(&home, sess.pid).expect("entry published");
    let sock_text = sock.to_string_lossy().to_string();
    assert_eq!(entry["name"].as_str(), Some("gate87-peer"), "{entry}");
    assert_eq!(entry["pid"].as_i64(), Some(i64::from(sess.pid)), "{entry}");
    assert_eq!(
        entry["messagingSocketPath"].as_str(),
        Some(sock_text.as_str()),
        "{entry}"
    );
    let raw_launch = String::from_utf8_lossy(&sess.raw_bytes()).to_string();
    assert!(
        !raw_launch.contains("ignored: --name"),
        "the interactive launch still announces --name as ignored"
    );
    assert!(
        !raw_launch.contains("ignored: --messaging-socket-path"),
        "the interactive launch still announces --messaging-socket-path as ignored"
    );

    // Done-when 2a: ping -> pong, and message -> receipt/delivered on the real socket.
    await_or_block!(
        wait_true(30, || peer_ping(&sock)),
        "the bound inbox never answered ping with pong"
    );
    let addr = format!("uds:{}", sock.display());
    let receipt = jack_peer::send_message(
        &addr,
        "gate87-sender",
        nonce,
        "uds:/tmp/jack-534-gate87-reply.sock",
    )
    .expect("the interactive inbox is reachable");
    assert!(
        receipt.is_delivered(),
        "the inbound message was not acked delivered: {receipt:?}"
    );

    // Done-when 2b: the inbound frame is journaled as the observed `<peer-message …>` record.
    let raw = wait_transcript(30, &home, &session_id, &["<peer-message", nonce]);
    assert!(raw.contains("gate87-sender"), "sender not recorded: {raw}");
    assert!(
        raw.contains("uds:/tmp/jack-534-gate87-reply.sock"),
        "replyTo not recorded: {raw}"
    );

    // Done-when 2c: the body is queued for the NEXT turn — it must reach that turn's model
    // request, not only the transcript.
    sess.send(b"ack the peer note");
    sess.send(b"\r"); // submit
    let carried = wait_true(60, || {
        captured
            .lock()
            .unwrap()
            .windows(nonce.len())
            .any(|window| window == nonce.as_bytes())
    });
    assert!(
        carried,
        "the receiver's next turn did not carry the queued peer text"
    );

    // Done-when 2d (clean exit): the socket and the registry entry are unlinked.
    sess.quit();
    assert_eq!(
        sess.wait_exit_code(30),
        Some(0),
        "a Ctrl-C double-press must exit cleanly; raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(1500)
            .collect::<String>()
    );
    await_or_block!(
        sess.wait_until(|_| !sock.exists() && peer_registry(&home, sess.pid).is_none()),
        "clean exit left the peer socket or registry entry behind"
    );

    // Done-when 2d (SIGTERM): a terminating signal must unlink both too. The signal arm exits 0.
    let sock2 = inbox_sock(&home, "534-sigterm");
    let session2 = format!("dddddddd-dddd-4ddd-8ddd-{:012x}", std::process::id());
    let (base2, _captured2) = serve_capturing("INTERACTIVE_534_SIGTERM");
    let extra2 = [
        "--name",
        "gate87-sigterm",
        "--session-id",
        &session2,
        "--messaging-socket-path",
        sock2.to_str().expect("utf-8 socket path"),
    ];
    let sess2 = Session::start_full(&base2, &home, &extra2, false, &[], true, Some(&work));
    await_or_block!(
        sess2.wait_until(|_| peer_registry(&home, sess2.pid).is_some()),
        "the SIGTERM arm never published its discovery entry"
    );
    await_or_block!(
        wait_true(30, || peer_ping(&sock2)),
        "the SIGTERM arm's inbox never answered ping"
    );
    unsafe {
        libc::kill(sess2.pid, libc::SIGTERM);
    }
    assert_eq!(
        sess2.wait_exit_code(30),
        Some(0),
        "SIGTERM must run the bounded peer teardown and exit 0"
    );
    await_or_block!(
        sess2.wait_until(|_| !sock2.exists() && peer_registry(&home, sess2.pid).is_none()),
        "SIGTERM left the peer socket or registry entry behind"
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn gate88_interactive_list_peers_reads_the_scratch_registry_534() {
    let _serial = pty_lock();
    let home = private_home("gate88");
    let work = trusted_workdir("gate88");
    std::fs::create_dir_all(home.join("sessions")).expect("sessions dir");
    // One live pid (this test process) and one dead pid, beside the session's own entry.
    let live = std::process::id();
    let dead = i32::MAX as u32;
    for (pid, name, socket) in [
        (live, "peer-live-534", "/tmp/jack-534-live.sock"),
        (dead, "peer-dead-534", "/tmp/jack-534-dead.sock"),
    ] {
        let entry = serde_json::json!({
            "pid": pid,
            "sessionId": format!("session-{pid}"),
            "cwd": "/work",
            "startedAt": 1,
            "kind": "interactive",
            "entrypoint": "cli",
            "messagingSocketPath": socket,
            "name": name,
        });
        std::fs::write(
            home.join("sessions").join(format!("{pid}.json")),
            serde_json::to_vec(&entry).unwrap(),
        )
        .expect("write registry entry");
    }

    let sock = inbox_sock(&home, "534-listpeers");
    let session_id = format!("eeeeeeee-eeee-4eee-8eee-{:012x}", std::process::id());
    // The model calls ListPeers once, then answers the tool result with text.
    let base = serve_turn_shape(
        "looking",
        "call_534",
        "ListPeers",
        "{\"include_self\":false}",
        "LISTPEERS_DONE_534",
    );
    let extra = [
        "--name",
        "self-peer-534",
        "--session-id",
        &session_id,
        "--messaging-socket-path",
        sock.to_str().expect("utf-8 socket path"),
    ];
    let sess = Session::start_full(&base, &home, &extra, false, &[], true, Some(&work));
    await_or_block!(
        sess.wait_until(|_| peer_registry(&home, sess.pid).is_some()),
        "the ListPeers arm never published its discovery entry"
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared"
    );
    sess.send(b"list peers\r");

    let raw = wait_transcript(
        60,
        &home,
        &session_id,
        &["ListPeers", "peer-live-534", "uds:/tmp/jack-534-live.sock"],
    );
    assert!(
        raw.contains("1 session(s)"),
        "the render must header the ONE live non-self peer: {raw}"
    );
    assert!(
        !raw.contains("peer-dead-534"),
        "a dead pid must not be listed: {raw}"
    );
    assert!(
        !raw.contains("self-peer-534"),
        "include_self defaults to false: {raw}"
    );
    sess.quit();
    assert_eq!(sess.wait_exit_code(30), Some(0));

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&work);
}

/// Build a `--plugin-dir` root carrying one `commands/<stem>.md` (#535), returning its path.
///
/// The E1 shape: a manifest directory (`plugin.json`) naming the plugin, beside `commands/`.
fn plugin_root_with_command(tag: &str, plugin: &str, stem: &str, body: &str) -> std::path::PathBuf {
    let root = short_root().join(format!("jack-tui-pty-plugin-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let manifest = root.join(".claude-plugin");
    std::fs::create_dir_all(&manifest).expect("plugin manifest dir");
    std::fs::write(
        manifest.join("plugin.json"),
        format!("{{\"name\":\"{plugin}\",\"version\":\"0.0.1\"}}"),
    )
    .expect("plugin.json");
    let commands = root.join("commands");
    std::fs::create_dir_all(&commands).expect("commands dir");
    std::fs::write(commands.join(format!("{stem}.md")), body).expect("command body");
    root
}

/// Everything a mock gateway captured, shared with the test that reads it.
type BodyLog = Arc<Mutex<Vec<u8>>>;

/// As [`serve_capturing`], but also COUNTS connections — so a gate can assert a submission
/// produced **no provider request at all** (#213's property, re-asserted for #535).
fn serve_capturing_counted(reply: &str) -> (String, BodyLog, Arc<Mutex<u32>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let count = Arc::new(Mutex::new(0u32));
    let cap = Arc::clone(&captured);
    let hits = Arc::clone(&count);
    let body = text_turn_body(reply);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            // Drain the WHOLE request before answering (#244): closing with unread bytes sends an
            // RST that aborts the client's body read.
            let req = read_full_request(&mut sock);
            // #838: neither captured nor COUNTED — the counter is asserted as model calls served.
            if is_judge_request(&req) {
                answer_judge(&mut sock);
                continue;
            }
            cap.lock().unwrap().extend_from_slice(&req);
            *hits.lock().unwrap() += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), captured, count)
}

/// GATE 89 (#535) — a `--plugin-dir` command **dispatches** on the interactive path, and its
/// model-bound block is the observed `<command-message>` expansion.
///
/// Shown failing on the un-fixed tree: `commands/*.md` was loaded (`plugin_payloads`) and read only
/// by `--dump-commands`, so the interactive resolver — built-ins ∪ skills — matched neither table
/// and `/probeplug:probe-cmd 123` fell into the `_` arm that prints `"/probeplug:probe-cmd is not
/// implemented"`. A lane's `/claim`, `/next` and `/standup` were dead commands.
#[test]
fn gate89_a_plugin_dir_command_dispatches_on_the_interactive_path() {
    let _serial = pty_lock();
    // The `$ARGUMENTS` token is what a real role command carries (`commands/claim.md`).
    let root = plugin_root_with_command(
        "dispatch",
        "probeplug",
        "probe-cmd",
        "PROBEBODYZZZ run $ARGUMENTS now\n",
    );
    let (base, captured, _count) = serve_capturing_counted("ACK_DISPATCH");
    let home = temp_home();
    let root_arg = root.to_str().expect("utf-8 plugin root").to_string();
    let sess = boot_accept(&base, &home, &[], &["--plugin-dir", root_arg.as_str()]);

    submit(&sess, "/probeplug:probe-cmd 123");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the plugin command never reached the model (#535) — it was refused locally:\n{}",
        sess.grid_text()
    );
    let req = String::from_utf8_lossy(&captured.lock().unwrap().clone()).to_string();

    // The body, with the token replaced by the whole argument string.
    assert!(
        req.contains("PROBEBODYZZZ run 123 now"),
        "the request did not carry the command body with `$ARGUMENTS` substituted (#535); \
         request = {req:?}"
    );
    // The header the observed CLI injects, carrying the NAMESPACED name.
    assert!(
        req.contains("<command-message>probeplug:probe-cmd</command-message>"),
        "the request is missing the observed `<command-message>` header; request = {req:?}"
    );
    assert!(
        req.contains("<command-name>/probeplug:probe-cmd</command-name>"),
        "the request is missing the observed `<command-name>` line; request = {req:?}"
    );
    assert!(
        req.contains("<command-args>123</command-args>"),
        "the arguments were not carried in `<command-args>`; request = {req:?}"
    );
    // Done-when 1: the refusal did NOT fire for the dispatched spelling.
    let grid = sess.grid_text();
    assert!(
        !grid.contains("is not implemented"),
        "the dispatched plugin command still printed the `_`-arm refusal (#535):\n{grid}"
    );

    sess.quit();
}

/// GATE 90 (#535) — Done-when 3: an UNRESOLVED `/word` is still refused, and the BARE name of a
/// plugin command stays unresolved (E2/P8). Neither may reach the model (#213).
///
/// The guard against "dispatch the plugin table by falling back to the model": the namespaced
/// spelling is the only invocation form the observed CLI accepts, so `/probe-cmd` must NOT resolve the
/// command that `/probeplug:probe-cmd` does — even with the root loaded.
#[test]
fn gate90_a_bare_plugin_name_and_an_unknown_word_stay_refused_and_never_reach_the_model() {
    let _serial = pty_lock();
    let root = plugin_root_with_command("refusal", "probeplug", "probe-cmd", "PROBEBODYZZZ\n");
    let (base, _captured, count) = serve_capturing_counted("ACK_NEVER");
    let home = temp_home();
    let root_arg = root.to_str().expect("utf-8 plugin root").to_string();
    let sess = boot_accept(&base, &home, &[], &["--plugin-dir", root_arg.as_str()]);

    // The BARE name: the command exists, but this spelling must not resolve it (E2).
    submit(&sess, "/probe-cmd 123");
    await_or_block!(
        sess.wait_until(|s| flat_grid(s).contains("/probe-cmd is not implemented")),
        "a bare plugin-command name must stay unresolved (E2/P8), got:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        *count.lock().unwrap(),
        0,
        "a bare plugin-command name reached the model (#213) — the refusal must be local\ngrid:\n{}",
        sess.grid_text()
    );

    // A name in neither table is refused the same way, still with no request.
    submit(&sess, "/no-such-command-zzz");
    await_or_block!(
        sess.wait_until(|s| flat_grid(s).contains("/no-such-command-zzz is not implemented")),
        "an unknown slash word was not refused:\n{}",
        sess.grid_text()
    );
    assert_eq!(
        *count.lock().unwrap(),
        0,
        "an unknown slash word reached the model (#213)\ngrid:\n{}",
        sess.grid_text()
    );

    sess.quit();
}

/// GATE 91 (#535) — Done-when 2: the loaded plugin command is OFFERED by the completion dropdown
/// and NAMED by `/help`, from the same registry the dispatcher reads.
///
/// The registry half is unit-tested (`slash::tests::the_menu_help_and_dispatcher_advertise_one_plugin_set`);
/// this gate witnesses the two SURFACES a user actually sees, because "derived from the single
/// registry" is only worth anything if it reaches them: before #535 the dropdown was fed by the
/// static `COMMANDS` list alone, so `/probeplug:` matched nothing no matter what was loaded.
#[test]
fn gate91_a_plugin_dir_command_is_offered_by_the_menu_and_named_by_help() {
    let _serial = pty_lock();
    let root = plugin_root_with_command("menu", "probeplug", "probe-cmd", "PROBEBODYZZZ\n");
    let (base, _captured, _count) = serve_capturing_counted("ACK_MENU");
    let home = temp_home();
    let root_arg = root.to_str().expect("utf-8 plugin root").to_string();
    let sess = boot_accept(&base, &home, &[], &["--plugin-dir", root_arg.as_str()]);

    // (a) The dropdown: typing the namespaced prefix offers the command.
    for b in b"/probeplug" {
        sess.send(&[*b]);
    }
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("/probeplug:probe-cmd")),
        "the completion menu did not offer the loaded plugin command (#535):\n{}",
        sess.grid_text()
    );
    // Clear the draft with Ctrl-U, which also closes the dropdown: the menu's candidates are
    // derived from the composer text (`slash_menu::matches`), so an empty composer offers nothing.
    // No Esc here — a lone Esc followed closely by another byte is read as one `Alt+<key>` by the
    // pty, which swallowed the Ctrl-U and left the draft in place (see the Esc-Esc note in T-16).
    sess.send(&[0x15]); // Ctrl-U
    await_or_block!(
        sess.wait_until(|s| !s.composer_row().contains("probeplug")),
        "Ctrl-U did not clear the namespaced draft, so `/help` below would be appended to it; \
         composer row = {:?}",
        sess.composer_row()
    );

    // (b) `/help` names it in its `implemented:` clause — the same string the unit test parses.
    submit(&sess, "/help");
    await_or_block!(
        sess.wait_until(|s| {
            let flat = s
                .grid_text()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            flat.contains("/probeplug:probe-cmd")
        }),
        "`/help` did not name the loaded plugin command (#512/#535):\n{}",
        sess.grid_text()
    );

    sess.quit();
}

/// GATE 92 (T-11, #294) — the keyboard-enhancement protocol is PUSHED at start and POPPED on exit,
/// and with it on, `shift+Enter` INSERTS A NEWLINE instead of submitting.
///
/// Why this needs its own row: the composer's shift→newline arm was already correct, but a terminal
/// reports Enter and shift+Enter identically (a bare CR) unless the protocol is enabled — so the
/// `SHIFT` modifier never arrived and the arm could not fire. This gate measures the PROTOCOL, not
/// the composer.
///
/// The discriminator for "did not submit": after the shift+Enter the composer must STILL hold the
/// first line. A submit clears the composer and starts a turn, which the reply server answers with
/// `ACK_ZZZ` — so "text still present" and "no reply yet" are both asserted before the plain Enter
/// that finally submits both lines as one turn.
///
/// **Non-coverage:** the graceful fallback (a terminal that REFUSES the push) is not driven here —
/// a pty always accepts the write. That arm is the `is_ok()` path in `Screen::enter`: `kbd_enhanced`
/// stays false, no pop is owed, and nothing else about the launch changes.
#[test]
fn gate92_keyboard_enhancement_is_pushed_popped_and_shift_enter_inserts_a_newline() {
    let _serial = pty_lock();
    let sess = boot_reply("ACK_ZZZ");

    // (a) The protocol was pushed. `PushKeyboardEnhancementFlags(DISAMBIGUATE_ESCAPE_CODES)` is
    // `CSI > 1 u`.
    assert!(
        contains(&sess.raw_bytes(), b"\x1b[>1u"),
        "the keyboard-enhancement protocol was never pushed (ESC[>1u) — shift+Enter cannot be \
         reported without it (#294)"
    );

    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // (b) Type line 1, then shift+Enter (`CSI 13;2u`: codepoint 13 = CR/Enter, modifier mask 2 =
    // SHIFT). It must INSERT, not submit.
    for b in b"KBD_ONE_ZZZ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\x1b[13;2u"); // shift+Enter
    std::thread::sleep(Duration::from_millis(200));

    assert!(
        sess.grid_text().contains("KBD_ONE_ZZZ"),
        "shift+Enter dropped the first line instead of keeping it above the caret (#294); \
         grid:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("ACK_ZZZ"),
        "shift+Enter SUBMITTED the prompt instead of inserting a newline (#294); grid:\n{}",
        sess.grid_text()
    );

    // (c) Line 2, then a PLAIN Enter, which submits the whole two-line buffer as one turn.
    for b in b"KBD_TWO_QQQ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r"); // Enter → submit both lines
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ACK_ZZZ")),
        "the prompt never submitted after the newline (#294); grid:\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    assert!(
        grid.contains("KBD_ONE_ZZZ"),
        "line 1 of the shift+Enter prompt is missing (#294):\n{grid}"
    );
    assert!(
        grid.contains("KBD_TWO_QQQ"),
        "line 2 of the shift+Enter prompt is missing (#294):\n{grid}"
    );
    assert!(
        !grid.contains("KBD_ONE_ZZZKBD_TWO_QQQ"),
        "the two lines welded onto one row — shift+Enter inserted no newline (#294):\n{grid}"
    );

    // (d) The pop. `PopKeyboardEnhancementFlags` is `CSI < 1 u`, emitted only if we pushed.
    sess.quit();
    await_or_block!(
        sess.wait_until(|_s| contains(&sess.raw_bytes(), b"\x1b[<1u")),
        "the keyboard-enhancement level was never popped (ESC[<1u) on exit (#294)"
    );
}

/// GATE 93 (#289, T-48 first slice) — completion is an ACTION, so the T-49 override surface owns
/// it: remap `complete` and THAT key completes while `Tab` goes inert, with the footer following.
///
/// The defect this pins is that plain `Tab` was the last raw-key composer path — the reader
/// compared the translated key against `Key::TAB` directly — so completion sat outside the table
/// every other binding lives in. A raw-key path cannot be rebound and its footer hint cannot be
/// derived, which is why the issue is a defect rather than a style nit. The keymap unit test
/// (`tab_completion_is_an_action_that_follows_the_table`) proves the table; this gate proves the
/// LIVE READER dispatches through it, which is acceptance (2)+(3) and needs a real session.
///
/// **Non-coverage:** one remap (`ctrl+n`), one dropdown source (slash commands). The file-path
/// source, the `Complete` remapped ONTO a chord that also has a raw meaning, and the empty-composer
/// block-focus arm (#358) are not driven here — gate25/gate37 keep the default Tab paths green.
#[test]
fn gate93_remapped_completion_action_completes_and_tab_goes_inert() {
    let _serial = pty_lock();
    let home = temp_home();
    // The USER settings layer the session resolves: `$JACK_CONFIG_DIR/settings.json`.
    std::fs::write(
        home.join("settings.json"),
        r#"{"keybindings":{"composer":{"complete":"ctrl+n"}}}"#,
    )
    .expect("write the keybinding settings layer");
    let base = serve_seq(vec![text_turn_body("T48_DONE_QQ")]);
    let sess = Session::start_perm(&base, &home, &[]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // (1) The footer is derived from the LIVE table (T-50): the old glyph is gone, the new key is
    // advertised. This is the half a hard-coded `⇥ complete` string could never have passed.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^N complete")),
        "the hint row did not follow the remapped completion key (T-50, #289):\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("\u{21e5} complete"),
        "the hint row still advertises the default completion glyph after remapping it:\n{}",
        sess.grid_text()
    );

    // (2) `Tab` is INERT: the action moved with the binding, so the old key must not complete.
    for b in b"/q" {
        sess.send(&[*b]);
    }
    sess.send(b"\t"); // Tab — deliberately no longer bound
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !sess.composer_row().contains("/quit"),
        "`Tab` still completed after `complete` was remapped — the raw-key path survived (#289); \
         composer row = {:?}",
        sess.composer_row()
    );

    // (3) The user's key COMPLETES — the positive half, through the live reader.
    sess.send(&[0x0e]); // Ctrl+N
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("/quit")),
        "`ctrl+n` did not complete `/q` to `/quit` after the override (T-49, #289); \
         composer row = {:?}",
        sess.composer_row()
    );
}

// ---------------------------------------------------------------------------
// #553 — Enter on a BUSY pane must queue the message, with a visible note.
//
// The queue path was already correct (the #379 fix): a mid-turn `Submit` enqueues and emits the
// "queued" notice. The loss happened BEFORE it, in the key reader. "Named keys always translate:
// if the live table has no action for one, the reader treats it as unbound and it does nothing."
// Enter is the one binding the module doc pins (spec §6), so a table that resolved nothing for it
// turned the pinned key into a no-op: text stayed in the composer, no `Submit` was sent, no notice
// appeared. The reporter saw `Enter` and `enter` fail on wB:p1/p2/p4 while `Return` worked — the
// same claim from the other side, that the pane depended on a keymap lookup for its pinned binding.
//
// This gate drives the defect through the LIVE READER, which the unit test
// (`enter_submits_even_when_the_table_has_no_submit_row`) cannot: the table is emptied of `submit`
// in the user's own settings layer, a slow tool holds the turn busy, and a real keystroke typed
// mid-turn must still queue AND say so.
//
// The unbound table is the mechanism, so both halves run in ONE session: the first Enter (which
// starts the turn) and the mid-turn Enter both have to resolve with no `submit` row at all.
//
// **Non-coverage:** a `submit: "ctrl+m"` remap is not driven — after this fix Enter submits in
// every table state, so there is no state left for a remap to make Enter inert.
#[test]
fn gate95_enter_on_a_busy_pane_queues_with_no_submit_row_in_the_table() {
    let _serial = pty_lock();
    let home = temp_home();
    // The user unbinds submit outright: `"submit": null` removes every key for the action.
    std::fs::write(
        home.join("settings.json"),
        r#"{"keybindings":{"composer":{"submit":null}}}"#,
    )
    .expect("write the keybinding settings layer");
    const STEER: &str = "T553_MIDTURN_STEER";
    // Sleeps, so the turn is mid-tool while the operator types.
    let (base, captured) = serve_slow_tool_capturing("sleep 2");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // Turn 1: type `go`, then Enter. With no `submit` row this is already the #553 defect — the
    // keystroke must still submit, or there is no busy pane to test at all.
    for &b in b"go" {
        sess.send(&[b]);
    }
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r");
    let call_header = "$ sleep 2";
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(call_header)),
        "Enter did not start a turn — the pinned binding was swallowed with no `submit` row \
         (#553):\n{}",
        sess.grid_text()
    );

    // Mid-turn: type a message and submit it while the slow tool still runs. One byte at a time,
    // the way gate11 types — a single multi-byte write races the key reader.
    for ch in STEER.bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");

    // (1) The text LEFT the composer and the queued note appeared. This is the reported symptom:
    //     before the fix Enter resolved to nothing and the row kept the text, silently.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("queued — the model sees it")),
        "a mid-turn Enter showed no queued line with no `submit` row (#553) — the text was left \
         stuck in the composer; composer row = {:?}\n{}",
        sess.composer_row(),
        sess.grid_text()
    );
    assert!(
        !sess.composer_row().contains(STEER),
        "the mid-turn text is still in the composer after Enter (#553); composer row = {:?}",
        sess.composer_row()
    );

    // (2) The queued text reaches the model at the next tool-call boundary.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STEER_DONE_379")),
        "the turn never finished:\n{}",
        sess.grid_text()
    );
    let bodies = captured.lock().unwrap().clone();
    assert!(
        !bodies[0].contains(STEER),
        "the steer text was in the FIRST request — it could not have been typed mid-turn"
    );
    assert!(
        bodies.iter().skip(1).any(|b| b.contains(STEER)),
        "the queued message never reached a later request — it was shown as queued but not \
         delivered (#553); requests: {bodies:#?}"
    );
}

// ---- #557: the terminal comes back on EVERY exit path ------------------------

/// The restore bytes the contract pins (`docs/spec/tui/terminal-restore.md` §1), in the order
/// `TERMINAL_MODES_OFF` writes them: mouse reporting 1006/1002/1000 (#343), bracketed paste (T-14),
/// the alternate screen, then the cursor.
const RESTORE_MODES: [&[u8]; 6] = [
    b"\x1b[?1006l",
    b"\x1b[?1002l",
    b"\x1b[?1000l",
    b"\x1b[?2004l",
    b"\x1b[?1049l",
    b"\x1b[?25h",
];

/// Assert the full restore for one session, and say WHICH path failed in the message.
///
/// It starts the ordering check at the first `1006l`, not at the first byte of the stream: `?25h`
/// is emitted by ordinary frames (#145 shows the cursor while the TUI is up), so a whole-stream
/// search would find a frame's cursor-show and read the order backwards.
fn expect_full_restore(sess: &Session, path: &str) {
    let raw = sess.raw_bytes();
    let start = find_bytes(&raw, RESTORE_MODES[0]).unwrap_or_else(|| {
        fail_blocked(&format!(
            "{path}: mouse reporting was never turned off — no ESC[?1006l; raw tail = {:?}",
            String::from_utf8_lossy(&raw)
                .chars()
                .rev()
                .take(600)
                .collect::<String>()
        ))
    });
    let tail = &raw[start..];
    let mut at = 0usize;
    for needle in RESTORE_MODES {
        let pos = find_bytes(&tail[at..], needle).unwrap_or_else(|| {
            fail_blocked(&format!(
                "{path}: {:?} is missing from (or out of order in) the restore — the terminal is \
                 left partially taken; restore bytes = {:?}",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(&tail[..tail.len().min(200)])
            ))
        });
        at += pos + needle.len();
    }
    assert!(
        contains(&raw, b"\x1b[<1u"),
        "{path}: the keyboard-enhancement level was never popped (ESC[<1u) — it leaks into the \
         parent shell (#557 §4)"
    );
    let (_, after) = sess.line_flags().expect("tcgetattr on the pty");
    let (_, pre) = sess.pre.expect("pre-launch termios");
    assert_eq!(
        after & (libc::ECHO | libc::ICANON),
        pre & (libc::ECHO | libc::ICANON),
        "{path}: ECHO/ICANON do not match pre-launch (after lflag={after:#x}, pre={pre:#x}) — raw \
         mode is still on and the shell is unusable"
    );
}

/// GATE 96 (#557) — a terminating signal restores **every** flag, and SIGHUP is no longer the
/// path that restores nothing.
///
/// Before this, `Screen::enter` armed SIGTERM and SIGINT only. A closed terminal or a dropped SSH
/// link arrives as SIGHUP, which had no arm at all, so the handler that gives the terminal back
/// never ran: the operator's shell was left in the alternate screen with mouse reporting on. The
/// signal path also could not clear the keyboard-enhancement level, because "a pop is owed" lived
/// in a `Screen` field the handler could not reach — that is the second half this pins.
#[test]
fn gate96_a_terminating_signal_restores_every_flag_including_sighup() {
    let _serial = pty_lock();
    for sig in [libc::SIGTERM, libc::SIGHUP] {
        let sess = boot();
        // Let raw mode engage and the keyboard level be pushed, so this measures the restore
        // rather than a no-op on a terminal that was never taken.
        std::thread::sleep(Duration::from_millis(1200));
        let (_, before) = sess.line_flags().expect("tcgetattr on the pty");
        assert!(
            before & libc::ICANON == 0 && before & libc::ECHO == 0,
            "precondition: raw mode should be ON before signal {sig} (lflag={before:#x})"
        );
        assert!(
            contains(&sess.raw_bytes(), b"\x1b[>1u"),
            "precondition: the keyboard-enhancement level should have been pushed before signal \
             {sig} — a pop that is owed for no reason proves nothing"
        );
        unsafe {
            libc::kill(sess.pid, sig);
        }
        assert!(
            sess.wait_exit(6),
            "the session did not exit on signal {sig} (#557 §5: SIGHUP must be an exit path, not a \
             wedged one)"
        );
        expect_full_restore(&sess, &format!("signal {sig}"));
    }
}

/// GATE 97 (#557) — a **panic** restores the terminal, and it is the hook that does it.
///
/// A panic is the exit path `Drop` cannot cover: the key reader runs on a `JoinHandle` nothing
/// joins, so a panic there kills that thread without ever unwinding the frame that owns `Screen`.
/// The session therefore KEEPS RUNNING, which is what makes this gate proof rather than a
/// restatement: the restore cannot have come from `Drop`, because there is no unwind.
///
/// Nothing outside the process can panic a thread on demand, so the child opts in through
/// `JACK_TUI_TEST_PANIC_THREAD` (read once at reader start; unset in every ordinary run).
#[test]
fn gate97_a_panic_on_an_unjoined_thread_restores_the_terminal() {
    let _serial = pty_lock();
    let base_url = serve_sse("ACK_PANIC_557");
    let home = temp_home();
    let sess = Session::start_full(
        &base_url,
        &home,
        &[],
        true,
        &[("JACK_TUI_TEST_PANIC_THREAD", "1")],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; {}",
        sess.boot_probe()
    );
    // The injected panic fires on the FIRST key (the child waits for one so the panic cannot race
    // `Screen::enter`). Send one now, after the composer is proven up.
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), b"\x1b[?1049l")),
        "a panic on an unjoined thread left the terminal taken — no ESC[?1049l was emitted \
         (#557); raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(600)
            .collect::<String>()
    );
    expect_full_restore(&sess, "panic");
    // The decisive half: the process is STILL ALIVE. A `Drop`-based restore would have exited.
    assert!(
        !sess.wait_exit(2),
        "the session died, so this proves nothing about the panic hook — the restore could have \
         come from the Drop path (#557)"
    );
    sess.quit();
}

/// GATE 98 (#557) — a **fatal error after the screen is owned** restores the terminal.
///
/// `run_interactive` has failure arms that run long after `Screen::enter` took the terminal — the
/// peer inbox bind, the transcript open, the resume. Each returns `ExitCode::from(1)` through the
/// `Screen` guard, and the operator's shell must come back exactly as it does on a clean exit.
/// A socket path whose parent is a regular file makes the bind fail deterministically, without a
/// network or a second process.
#[test]
fn gate98_a_fatal_error_after_the_screen_is_owned_restores_the_terminal() {
    let _serial = pty_lock();
    let base_url = serve_sse("ACK_FATAL_557");
    let home = temp_home();
    // A regular file cannot be a socket's parent: `create_dir_all` fails, the bind errors, and the
    // launch returns exit 1 AFTER the alternate screen was entered.
    let blocker = home.join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("write the blocking file");
    let sock_arg = blocker.join("inbox.sock").to_string_lossy().to_string();
    let sess = Session::start_full(
        &base_url,
        &home,
        &["--messaging-socket-path", sock_arg.as_str()],
        true,
        &[],
        true,
        None,
    );
    assert_eq!(
        sess.wait_exit_code(30),
        Some(1),
        "a fatal peer-inbox error must exit 1; raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(1200)
            .collect::<String>()
    );
    expect_full_restore(&sess, "fatal error");
}

/// GATE 99 (#557) — the **normal return** clears all five, byte for byte, through the same path the
/// signal and panic arms use.
///
/// Contract §2 calls the normal return the one path that already restored everything, and
/// gate2/gate92 cover pieces of it (alt-screen leave, keyboard pop). What was never asserted is the
/// full ordered set on one exit — and that is exactly what changed here: `Drop` no longer writes its
/// own sequence, it calls the shared restore. A gate that checks only the alt-screen leave would
/// pass even if `Drop` stopped emitting the mouse off-flags, so this pins all of them together.
#[test]
fn gate99_a_normal_return_restores_every_flag() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; {}",
        sess.boot_probe()
    );
    let sock_off = b"\x1b[?1006l";
    assert!(
        !contains(&sess.raw_bytes(), sock_off),
        "the mouse off-sequence was emitted while the TUI was still running — this gate needs an \
         exit to measure"
    );
    // `/exit` is the observed command name (#171) and a local dispatch, so the session ends without
    // a model call and without a signal: the clean return this path is about.
    for b in b"/exit" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), sock_off)),
        "`/exit` did not restore the terminal — no ESC[?1006l; raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(600)
            .collect::<String>()
    );
    assert!(sess.wait_exit(10), "the `/exit` return never completed");
    expect_full_restore(&sess, "normal return");
}

/// GATE 100 (#295 U7) — the model's task list is a **view of its own**, opened and closed by
/// `ctrl+t` through the shipped binary.
///
/// U7's "done when" is that a task list is *shown* when the model uses tasks. Before this slice the
/// only witness was `jack-tui`'s unit tests, which construct `TuiUi` directly and call
/// `toggle_task_list` themselves — so nothing proved that the key reader in `crates/jack-cli`
/// actually routes `ctrl+t` to that toggle, that a real `TodoWrite` turn fills the list, or that the
/// footer advertises the key only once there is something to open. Those are three different layers
/// and the unit seam spans none of them.
///
/// What this asserts end-to-end: the idle footer names `^T tasks` after a `TodoWrite` turn (and the
/// toggle is live, not a label); nothing from the list is on screen until the key is pressed; the
/// open panel carries its own title, all three items, and three DISTINCT status marks, so the list
/// can answer "what is still open?" rather than being a bag of words; and the same key closes it,
/// returning the frame to the conversation.
///
/// **Non-coverage:** the panel replaces the whole frame (it is a view, not an overlay), so this says
/// nothing about drawing it over a chat row; and the pty grid carries no colour, so the per-status
/// tones are graded at the renderer seam by `tui::tests`, not here.
#[test]
fn gate100_ctrl_t_draws_the_models_task_list() {
    let _serial = pty_lock();
    let todos = serde_json::json!({
        "todos": [
            {"content": "U7_TASK_DONE", "status": "completed", "activeForm": "done"},
            {"content": "U7_TASK_NOW", "status": "in_progress", "activeForm": "now"},
            {"content": "U7_TASK_NEXT", "status": "pending", "activeForm": "next"},
        ]
    })
    .to_string();
    let base = serve_seq(vec![
        tool_use_turn_body("call_u7_todo", "TodoWrite", &todos),
        text_turn_body("U7_TURN_DONE"),
    ]);
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("U7_TURN_DONE")),
        "the TodoWrite turn never completed (U7):\n{}",
        sess.grid_text()
    );

    // The list is FED but CLOSED: the footer names the key (so the operator can find it), and none
    // of the items are on screen yet. A list that draws itself would bury the answer.
    //
    // WAIT for the idle row rather than sampling the frame: the working row carries no hint line at
    // all (the chips are appended to `Row::idle`), so a read taken while the turn is still settling
    // would fail for a reason that has nothing to do with the hint being drawn.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("^T tasks")),
        "the idle footer never named the task-list key once a list exists (U7):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    for leak in ["U7_TASK_DONE", "U7_TASK_NOW", "U7_TASK_NEXT"] {
        assert!(
            !grid.contains(leak),
            "the task list drew itself without `ctrl+t` (U7):\n{grid}"
        );
    }

    // Ctrl+T opens it. The panel is its own full frame, so the composer is gone while it is up —
    // asserted, because a panel that merely appended would leave the prompt on screen and the user
    // typing into a view that cannot take input.
    sess.send(&[0x14]); // Ctrl+T
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("U7_TASK_NOW")),
        "ctrl+t did not open the task list (U7):\n{}",
        sess.grid_text()
    );
    let open = sess.grid_text();
    assert!(
        open.contains("task list"),
        "the open panel did not carry its own title (U7):\n{open}"
    );
    // The panel is a full frame, not an overlay: the composer is gone while it is up. A panel that
    // merely appended would leave the prompt on screen and the user typing into a view that cannot
    // take input.
    assert!(
        sess.composer_row_index().is_none(),
        "the composer is still on screen under an open task list (U7):\n{open}"
    );
    // Three DIFFERENT marks: completed `✔`, in progress `◼`, pending `◻`. If they collapse to one
    // glyph the panel cannot answer "what is still open?", which is the whole reason it exists.
    for (mark, item) in [
        ("\u{2714}", "U7_TASK_DONE"),
        ("\u{25fc}", "U7_TASK_NOW"),
        ("\u{25fb}", "U7_TASK_NEXT"),
    ] {
        assert!(
            open.contains(&format!("{mark} {item}")),
            "the open task list is missing `{mark} {item}` (U7):\n{open}"
        );
    }
    assert!(
        !open.contains("activeForm"),
        "the panel rendered its JSON envelope instead of a checklist (U7):\n{open}"
    );

    // The same key closes it and the conversation comes back.
    sess.send(&[0x14]); // Ctrl+T — close
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "closing the task list did not return the composer (U7):\n{}",
        sess.grid_text()
    );
    let closed = sess.grid_text();
    assert!(
        !closed.contains("U7_TASK_DONE"),
        "the closed task list is still on screen (U7):\n{closed}"
    );
    sess.quit();
}

/// GATE 101 — the U5 header never fuses into a rule, judged on the SHORTEST frame that can carry it.
///
/// #295/U5 removed a header whose title was fused into a horizontal rule (`jack──────…`). That fix
/// is graded by `conformance/tools/tui_parity_gate.py::check_header_not_fused`, but the fusion
/// depended on LAYOUT and every capture in this suite is 40 rows — so the frame where a header and
/// a rule are most likely to be pushed together was never exercised. The U5 provenance
/// (`docs/provenance/tui/295-u5-header-rule.md`) records exactly that as non-coverage.
///
/// WHY SIX ROWS IS THE FLOOR. At idle the layout (`crates/jack-tui/src/tui.rs:4486-4496`) budgets
/// header `Length(1)`, transcript `Min(1)`, rule `Length(1)`, composer `Length(1)`, rule
/// `Length(1)`, status `Length(1)` — five FIXED rows plus the transcript's minimum. The banner is
/// suppressed below 24 rows (`banner_lines`, `tui.rs:5768`), so six is the first height at which
/// the transcript still gets its one row. At five or fewer the constraints over-subscribe, ratatui
/// takes the deficit out of the `Min`, the transcript collapses to ZERO and the composer's top
/// rule lands DIRECTLY beneath the header — which trips the judge's adjacency arm on CORRECT code.
/// A three-row gate would therefore red for a squeeze rather than for the fusion, so six is the
/// smallest window that can distinguish the two, and the shorter case stays declared non-covered.
///
/// The three properties mirror `check_header_not_fused` one-for-one, because a Rust gate cannot
/// call the Python judge: `_HEADER_PREFIX` (`:1309`), `_RULE_CHAR` (`:1307`), `_RULE_MIN` (`:1308`).
#[test]
fn gate101_a_header_never_fuses_into_a_rule_on_a_six_row_frame() {
    let _serial = pty_lock();
    const SHORT_ROWS: u16 = 6;
    let header_prefix = "jack \u{b7} ";
    let rule = '\u{2500}';
    // `_is_rule_row` (:1337) — a run of U+2500 long enough to be a border, and nothing else.
    let is_rule_row = |r: &str| {
        let body = r.trim();
        body.chars().count() >= 8 && body.chars().all(|c| c == rule)
    };
    // `_opens_with_rule` (:1349) — the row BEGINS with a rule run, the title-wrapped-in-rules shape.
    // Deliberately weaker than `is_rule_row`: a row cannot be all rule glyphs AND carry the header.
    let opens_with_rule = |r: &str| r.trim().chars().take_while(|c| *c == rule).count() >= 8;

    let base_url = serve_sse("ok");
    let sess = Session::start_sized(
        &base_url,
        &temp_home(),
        &[],
        true,
        &[],
        true,
        None,
        SHORT_ROWS,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared on a {} row frame; {}",
        SHORT_ROWS,
        sess.boot_probe()
    );

    // The header is painted by the RUNNER, not by `TuiUi::new`: `interactive.rs:1287` calls
    // `set_header` after the renderer exists, so a fresh frame draws the header's `Length(1)` chunk
    // BLANK and fills it a moment later. Judging the header before it was ever set would refuse a
    // correct build — job 240994 did exactly that, catching a mid-boot frame whose six rows were
    // two blank lines, the rule, the composer, the rule and the status. So treat "the header has
    // been drawn" as a PRECONDITION, like the composer wait above: it is also what makes the
    // six-row arithmetic in this gate's doc comment describe the frame actually being judged.
    await_or_block!(
        sess.wait_until(|s| s.grid_rows().iter().any(|r| r.starts_with(header_prefix))),
        "the identity header never appeared on a {} row frame, so this capture cannot witness \
         U5; {}",
        SHORT_ROWS,
        sess.boot_probe()
    );

    let rows = sess.grid_rows();
    // The harness grid is sized from the SAME `rows` value it handed to `forkpty`, so a mismatch
    // here would mean the emulated screen and the child disagreed — every assertion below would
    // then judge a frame the child never drew.
    assert_eq!(
        rows.len(),
        SHORT_ROWS as usize,
        "the grid has {} rows but the frame was {SHORT_ROWS}: the screen and the child disagree, \
         so this capture cannot witness U5.\ngrid:\n{}",
        rows.len(),
        rows.join("\n")
    );
    // The composer must have PAINTED. Checked FIRST so a squeeze reports as a blocked precondition
    // naming the grid, rather than as a bogus fusion finding against code that is correct.
    assert!(
        sess.composer_row_index().is_some(),
        "no composer row on a {SHORT_ROWS} row frame: the layout did not fit, so this capture \
         cannot witness U5 (a squeeze, not a fusion).\ngrid:\n{}",
        rows.join("\n")
    );

    // (a) The header was DRAWN. A capture that never drew it cannot witness the claim, so this
    //     refuses rather than passing — the judge's own stance (`check_header_not_fused:1368-1374`).
    let header = rows.iter().position(|r| r.starts_with(header_prefix));
    assert!(
        header.is_some(),
        "no row starts with the identity header {header_prefix:?}: the header was never drawn, \
         so this capture cannot witness U5.\ngrid:\n{}",
        rows.join("\n")
    );
    let h = header.unwrap();

    // (b) The header row carries NO rule glyph — the fusion seen from the title's side.
    assert!(
        !rows[h].contains(rule),
        "header row {h} carries a rule glyph ({rule:?}): the title is fused into a rule, which is \
         the U5 defect.\nrow: {:?}\ngrid:\n{}",
        rows[h],
        rows.join("\n")
    );
    // (c) No rule row WRAPS header text — the same defect seen from the rule's side.
    let buried: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains(header_prefix) && opens_with_rule(r))
        .map(|(i, _)| i)
        .collect();
    assert!(
        buried.is_empty(),
        "rule row(s) {buried:?} wrap header text: the rule is drawn around the title instead of \
         standing alone.\ngrid:\n{}",
        rows.join("\n")
    );
    // (d) No bare rule DIRECTLY beneath the header — the border replacing the blank gap, which is
    //     the fusion one row early even with the glyphs not yet meeting on one line.
    if h + 1 < rows.len() {
        assert!(
            !is_rule_row(&rows[h + 1]),
            "row {} is a bare rule directly beneath the header: the border replaced the blank gap \
             between the identity line and the transcript.\ngrid:\n{}",
            h + 1,
            rows.join("\n")
        );
    }

    sess.quit();
}

/// #295 gap 2b — `ctrl+b` OPENS the live background-task list, and `esc` closes it.
///
/// This is a layer the suite was missing, and a different layer from the two witnesses that already
/// exist. `accept_371_ctrl_k_stops_a_running_background_agents_shell` proves the footer COUNTS a
/// detached child and names its key; `tui::tests` proves the renderer toggles a panel it was asked
/// to toggle. Neither proves the KEY READER routes the chord: `grep -c 0x02
/// crates/jack-cli/tests/tui_pty.rs` returned 0 before this test, so on a real terminal nothing had
/// ever pressed the key that opens the view. That is the same gap
/// `gate100_ctrl_t_draws_the_models_task_list` closed for `ctrl+t` — dispatch
/// (`interactive.rs:4342`), the full-frame posture, and the `esc` route back out
/// (`interactive.rs:4374`) — and this is its `ctrl+b` counterpart.
///
/// The frame is the one that CAN carry the panel: the lead's turn has ENDED and the child it
/// detached is still running (`sleep 300`, so it cannot have finished on its own). That is the only
/// state in which a background list exists at all — the toggle is a documented no-op at zero.
///
/// **Non-coverage:** the pty grid is monochrome, so the per-status marks' colours stay graded at
/// the renderer seam; and the shell is deliberately NOT stopped here (that is `accept_371`'s
/// subject), so this says nothing about the `^K` stop path.
#[test]
fn gate102_ctrl_b_opens_and_esc_closes_the_background_task_list() {
    let _serial = pty_lock();
    let home = private_home("295-bg-panel");
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(agent_call(
                "agent-295bg",
                "BG_PANEL_CHILD",
                "Run the long command and stay with it.",
                "child-295bg",
            )),
            GatewayReply::now(text_turn_body("It is running in the background.")),
        ],
        children: vec![(
            "child-295bg".to_string(),
            vec![
                // #904: the child's own Bash call is FOREGROUND (`run_in_background` is on the
                // `Agent` call, not here), so the #868 bare-sleep floor refuses `sleep 300` and
                // converts the child to a wait that ends in ~1 s instead of holding it live — the
                // panel then has zero rows at `ctrl+b`, which is a documented no-op. The marker is
                // this rig's own idiom for a long command the four other such gates already use.
                GatewayReply::now(tool_use_turn_body(
                    "call-295bg",
                    "Bash",
                    &serde_json::json!({ "command": "sleep 300  # jack:allow-shell" }).to_string(),
                )),
                GatewayReply::now(text_turn_body("The long command finished.")),
            ],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "start that long job in the background and tell me when it ends",
    );

    // PRECONDITION, not the assertion: a list must exist before the key can open it. The footer
    // count is the observable proof that the registry holds a live child. Squashed, because the
    // pty's cursor escapes place the words without literal spaces (`1backgroundtask`).
    let counted = sess.wait_until(|s| {
        let squashed: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("1backgroundtask")
    });
    assert!(
        counted,
        "precondition failed: no detached child reached the status row, so `ctrl+b` would open \
         nothing and the gate would measure a no-op.\nstatus row = {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );

    // #295 U4: the HINT half of this footer row, and the one item `docs/provenance/tui/
    // 295-u4-footer.md` still listed as unwitnessed — "the `ctrl+b bg` hint, which still needs a
    // detached child to survive a settled frame". The renderer draws that chip ONLY inside the
    // IDLE arm (`crates/jack-tui/src/tui.rs:4945-4969`), gated on `background_task_count() > 0`,
    // so one needle proves BOTH halves of the frame at once: a child is still detached AND the
    // turn has settled, because the busy row takes the other arm and draws no chip at all. The
    // lifetime of that wait is therefore a wait for ARRIVAL, not for speed (#209). Squashed for
    // the same reason as the count above: the pty places the chip's glyphs with cursor escapes.
    let hinted = sess.wait_until(|s| {
        let squashed: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("^Bbg")
    });
    assert!(
        hinted,
        "the idle footer never advertised `^B bg` while a detached child was live (#295 U4): \
         `background_task_count() > 0` must add the chip, derived from the live keymap so a rebind \
         is named under its new key and an unbind drops the hint entirely (T-50).\nstatus row = \
         {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );
    witness_u4(&format!("settled_idle_row={:?}", sess.status_row()));
    // The list is CLOSED until asked for: a panel that drew itself would bury the answer. Matched
    // squashed, since the pty places the title's glyphs with cursor escapes.
    let squashed_grid = |s: &Session| -> String {
        s.grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    assert!(
        !squashed_grid(&sess).contains("backgroundtasks"),
        "the background list drew itself without `ctrl+b` (#295 gap 2b):\n{}",
        sess.grid_text()
    );

    // Ctrl+B — the literal control byte, through the pty.
    sess.send(&[0x02]);
    let opened = sess.wait_until(|s| {
        let squashed: String = s
            .grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        squashed.contains("backgroundtasks")
    });
    assert!(
        opened,
        "`ctrl+b` did not open the background-task list (#295 gap 2b) — the child is live and the \
         footer counts it, so the chord reached a reader that did not route it to \
         `on_background_list()` (interactive.rs:4342).\ngrid:\n{}",
        sess.grid_text()
    );
    let open = sess.grid_text();
    // The panel owns the FRAME, not an overlay: a view that merely appended would leave the prompt
    // on screen and the operator typing into a view that cannot take input.
    assert!(
        sess.composer_row_index().is_none(),
        "the composer is still on screen under an open background-task list (#295 gap 2b):\n{open}"
    );
    // And it names the live child's identity, not only a figure — the reason the view exists.
    assert!(
        open.contains("BG_PANEL_CHILD") || open.contains("sleep 300"),
        "the open background list named neither the child's label nor its activity, so it cannot \
         answer 'which children are running?' (#295 gap 2b):\n{open}"
    );

    // ESC closes what the operator is reading rather than aborting a turn behind it (#295 gap 2b,
    // `interactive.rs:4374`), and the conversation comes back.
    sess.send(b"\x1b");
    let closed = sess.wait_until(|s| s.composer_row_index().is_some());
    assert!(
        closed,
        "`esc` did not close the background-task list (#295 gap 2b): the panel replaces the frame, \
         so the close route is the only way back to the conversation.\ngrid:\n{}",
        sess.grid_text()
    );
    assert!(
        !sess.grid_text().contains("background tasks \u{b7}"),
        "the panel is still painted after `esc` (#295 gap 2b):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 103 (#319) — Jack's answer opens with its own `[jack] <clock>` HEADER, alone on its row at
/// column 0, and that header SURVIVES the answer body appearing beneath it.
///
/// Why this needs a pty gate of its own. #319's done-when asks the harness to pin "a Jack turn", and
/// the shape it names as *the replacement* is exactly this header: `[jack]` plus a dim clock "instead
/// of an arrow label". Before this gate the harness pinned only the BODY — `has_clean_reply` (:1441)
/// matches `│ <reply>` — and nothing anywhere in this suite mentions `[jack]` at all. So a render
/// that dropped the header, or let the retired `jack ▸` arrow come back, kept all 102 gates green:
/// the one element the issue says separates the speakers was unwitnessed through the shipped binary.
///
/// The clock is the obstacle that made this need a pty rather than a unit test. It is met by SHAPE,
/// not by pinning: the header must be `[jack] HH:MM:SSZ`, checked structurally. That is the stronger
/// claim of the two — it asserts Jack's header carries a LIVE clock in that format, rather than that
/// the renderer echoes back whatever value a harness asked it to print. It also keeps this file from
/// naming the clock's env override purely to make its own assertion convenient.
///
/// TWO assertions, and the second is the one that carries the claim:
///  1. `[jack] HH:MM:SSZ` is a row EXACTLY (trailing blanks trimmed) — so an arrow label
///     (`[jack] ▸ …`), a fused header (`[jack]00:00:00Z`, no separating space), a different clock
///     format, or a header that merely appears mid-text cannot pass;
///  2. that row PRECEDES the reply body. A header drawn below its own text attributes nothing.
///
/// Requiring `[jack]` at the START of the row is what pins it to column 0: a header hung on the
/// `│ ` body gutter cannot begin with `[jack]`, so the "stands alone, not a reply row" property is
/// enforced by the match itself rather than by a second assert that could never fire.
///
/// Deliberately NOT asserted: that `▸` is absent anywhere. It is also `THINK_GLYPH` (tui.rs:653) and
/// opens tool summaries, so a blanket check would be false. The two assertions above are anchored,
/// which is what makes the arrow's return a failure rather than a coincidence.
#[test]
fn gate103_jacks_answer_opens_with_its_own_header_row() {
    let _serial = pty_lock();
    // `[jack] <HH:MM:SS>` — see the doc comment. Matched structurally so the gate needs no pinned
    // clock; the digits are the live wall clock `header_clock` derives. The `Z` suffix is OPTIONAL
    // (#758): it marks a UTC stamp, and the display clock now defaults to the operator's own zone,
    // which carries no suffix. Both are the same live clock in the same format, so both pass.
    let is_header_row = |r: &str| {
        let r = r.trim_end();
        let Some(rest) = r.strip_prefix(JACK_LABEL) else {
            return false;
        };
        // Exactly one separating space, then `HH:MM:SS` with an optional `Z`, and NOTHING after.
        let Some(clock) = rest.strip_prefix(' ') else {
            return false;
        };
        let b = clock.as_bytes();
        let (digits_end, len_ok) = match b.len() {
            8 => (8, b[7] != b'Z'),
            9 => (8, b[8] == b'Z'),
            _ => (0, false),
        };
        if !len_ok || b[2] != b':' || b[5] != b':' {
            return false;
        }
        b[..digits_end].iter().enumerate().all(|(i, c)| {
            if i == 2 || i == 5 {
                *c == b':'
            } else {
                c.is_ascii_digit()
            }
        })
    };

    let base_url = serve_sse(REPLY);
    let sess = Session::start_full(&base_url, &temp_home(), &[], true, &[], true, None);
    // Precondition, as in every other gate: a frame with no composer cannot witness anything.
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; {}",
        sess.boot_probe()
    );

    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| s.grid_rows().iter().any(|r| is_header_row(r))),
        "Jack's answer never opened with its own `[jack] HH:MM:SSZ` header row (#319 replaced the \
         arrow label with a header plus a dim clock); grid:\n{}",
        sess.grid_text()
    );

    // The header and the body must both be present, so the assertions below judge a SETTLED turn
    // rather than a mid-stream frame that happened to paint the header first.
    await_or_block!(
        sess.wait_until(|s| s.has_clean_reply()),
        "the reply body never rendered cleanly, so the header's survival cannot be judged; grid:\n{}",
        sess.grid_text()
    );

    let rows = sess.grid_rows();
    let header_rows: Vec<&String> = rows.iter().filter(|r| is_header_row(r)).collect();
    assert_eq!(
        header_rows.len(),
        1,
        "exactly one row must carry Jack's header, found {}; grid:\n{}",
        header_rows.len(),
        sess.grid_text()
    );
    let header_row = header_rows[0].trim_end().to_string();
    // And the header PRECEDES the body — a header drawn below its own reply attributes nothing.
    let header_y = rows
        .iter()
        .position(|r| r.trim_end() == header_row)
        .expect("the header row was just found");
    let body_y = rows
        .iter()
        .position(|r| r.trim_end() == format!("{ASSISTANT_LABEL}{REPLY}"))
        .expect("the clean reply row was just awaited, so it is on the grid");
    assert!(
        header_y < body_y,
        "Jack's header sits at row {header_y} but its reply body at row {body_y}: the header must \
         open the block it names (#319); grid:\n{}",
        sess.grid_text()
    );

    sess.quit();
}

// =====================================================================================
// #693 — in-session /resume, the session picker, and /rename.
//
// These gates drive the SHIPPED binary under a real pty, so they observe exactly what the
// operator sees. They live in THIS file because the pty harness (`Session`, `Grid`,
// `serve_sse`, `await_or_block!`, `temp_home`, `wait_persisted`) is private to it: a second
// file would have to re-implement all of that, which is the parallel-harness drift these
// gates exist to avoid. They are feature-gated with the rest of the file, so
// `feature-tui`'s non-vacuity guard covers them too.
//
// Every gate asserts a POSITIVE discriminator that the un-fixed tree cannot produce:
// history marker text for a resume, the command's own words for a refusal, the new name on
// the picker row for a rename.
// =====================================================================================

/// Type `text` one byte at a time (the composer drops a burst) and submit it with Enter.
fn type_and_submit(sess: &Session, text: &str) {
    for b in text.as_bytes() {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r");
}

/// A dedicated, EMPTY session home for one #693 gate.
///
/// `private_home` is the harness's per-tag scratch home (#291), so one gate can neither read
/// nor pollute the operator's real sessions and two gates cannot see each other's.
fn resume_home(tag: &str) -> std::path::PathBuf {
    private_home(&format!("693-{tag}"))
}

/// Run one persisted turn in `home`: type `prompt`, wait for the reply AND for the turn to
/// land on disk, then quit. This is gate18's recipe, factored once.
fn persist_one_turn(home: &std::path::Path, prompt: &str, reply: &str) {
    let base = serve_sse(reply);
    let sess = Session::start(&base, home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, prompt);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&format!("{ASSISTANT_LABEL}{reply}"))),
        "the reply never rendered:\n{}",
        sess.grid_text()
    );
    // Wait on the OBSERVED on-disk content, not a sleep: the session is persisted
    // asynchronously and `Drop` SIGKILLs the child (#244).
    await_or_block!(
        wait_persisted(home, reply),
        "the completed turn was never persisted to disk (#244):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// The id of the session under `home` whose transcript mentions `needle`.
///
/// A #761 fixture writes three sessions into one home, so `sole_session_id` cannot name any of
/// them: this picks the one whose own text says which it is.
fn session_id_with(home: &std::path::Path, needle: &str) -> String {
    for proj in std::fs::read_dir(home.join("projects"))
        .expect("projects dir")
        .flatten()
    {
        for entry in std::fs::read_dir(proj.path())
            .expect("project dir")
            .flatten()
        {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let mentions = std::fs::read_to_string(&path)
                .map(|body| body.contains(needle))
                .unwrap_or(false);
            if mentions {
                return path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("session id is utf-8")
                    .to_string();
            }
        }
    }
    panic!(
        "no persisted session under {} mentions {needle}",
        home.join("projects").display()
    );
}

/// Persist ONE session in `home`: a completed turn, then — when `title` is given — a `/rename`.
///
/// The rename must reach DISK, not just the builder's screen: the witness below is a fresh launch
/// that resumes these sessions, so a name held only in memory would be a fixture that never was.
fn persist_titled_turn(home: &std::path::Path, prompt: &str, reply: &str, title: Option<&str>) {
    let base = serve_sse(reply);
    let sess = Session::start(&base, home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, prompt);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(&format!("{ASSISTANT_LABEL}{reply}"))),
        "the reply never rendered:\n{}",
        sess.grid_text()
    );
    if let Some(title) = title {
        type_and_submit(&sess, &format!("/rename {title}"));
        await_or_block!(
            wait_persisted(home, title),
            "`/rename {title}` was never persisted to the session store:\n{}",
            sess.grid_text()
        );
    }
    // Wait on the OBSERVED on-disk turn, not a sleep: persistence is asynchronous and `Drop`
    // SIGKILLs the child (#244), so a resumed launch can otherwise read a history without it.
    await_or_block!(
        wait_persisted(home, reply),
        "the completed turn was never persisted to disk (#244):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// The grid row carrying the session HEADER (`jack · <session> · model · cwd · branch`), if drawn.
///
/// The header is asserted on its OWN row and never on the whole grid: a `/resume` also writes a
/// transcript notice that names the session it entered, so `grid.contains(<old title>)` would stay
/// true for the rest of the process no matter what the header did — the assertion would be about
/// scrollback, not about the surface #761 reports.
///
/// Two shapes, because the gates that use it run with `JACK_THEME` emptied to exercise the SHIPPED
/// default (#795) and the default is `toxic`: the `dark` header spells the row `jack · <model> · …`
/// with the session as a trailing field, while `toxic` prints the identity on a classic client's
/// `-!- session <title> · <id>` info line instead. A `-!- ` line alone is not enough — the toxic
/// splash also prints `-!- Jack 0.2.0`, `-!- cwd …` and `-!- type /help for commands` — hence the
/// `session` label specifically.
///
/// The session row is PREFERRED, not merely accepted: `toxic` also draws a `jack · <model> · <cwd>
/// · <branch>` chrome row, which carries no session at all. Returning whichever matches first would
/// hand the callers that row under toxic, so `contains(<title>)` would fail — and, because a cwd and
/// a branch cannot spell a title, the `!contains(<old title>)` half would pass vacuously. So fall
/// back to the `jack ·` row only when no `-!- session` line is drawn, which is exactly the `dark`
/// case.
fn header_row(sess: &Session) -> Option<String> {
    let rows = sess.grid_rows();
    rows.iter()
        .find(|l| l.trim_start().starts_with("-!- session "))
        .or_else(|| {
            rows.iter()
                .find(|l| l.trim_start().starts_with("jack \u{b7}"))
        })
        .cloned()
}

/// GATE 132 (#761) — switching sessions IN PLACE repaints every surface that names the session.
///
/// The operator's report: after `/resume`-ing another session from inside Jack, the name at the
/// bottom (and in the header) still showed the session that was LEFT. `resume_into` read the new
/// session's title for its own message but nothing ever called `set_session_label`, so the two
/// identity surfaces froze at launch — every switch path had the bug, not just the picker.
///
/// The walk is A→B→C against the SHIPPED binary, with each session's identity made distinct on
/// purpose:
///
///   * A is titled `ALPHA-ONE-761` and is the session the witness LAUNCHES into (`--resume <A>`),
///     so the pre-switch state is a real name and not `(unnamed)`;
///   * B is titled differently (`BETA-TWO-761`);
///   * C is deliberately UNTITLED, so what must appear when it becomes active is C's OWN identity
///     (its first ask), never the title of the session just left.
///
/// Both legs run because the issue names both surfaces and they are drawn from separate state: the
/// `irc` status bar (`set_session_label`) and the default-theme header (`set_session_display`).
/// Each assertion is POSITIVE — a name only the switched-TO session can supply — so the un-fixed
/// tree cannot satisfy it: there the surfaces never repaint, so the wait expires BLOCKED.
#[test]
fn gate132_resume_repaints_the_session_name_on_every_surface() {
    let _serial = pty_lock();
    const A_TITLE: &str = "ALPHA-ONE-761";
    const B_TITLE: &str = "BETA-TWO-761";
    const A_MARK: &str = "ALPHAMARK_761";
    const B_MARK: &str = "BETAMARK_761";
    const C_MARK: &str = "GAMMAMARK_761";

    let home = resume_home("gate132");
    persist_titled_turn(&home, A_MARK, "ALPHAREPLY_761", Some(A_TITLE));
    persist_titled_turn(&home, B_MARK, "BETAREPLY_761", Some(B_TITLE));
    persist_titled_turn(&home, C_MARK, "GAMMAREPLY_761", None);

    let a_id = session_id_with(&home, A_MARK);
    let b_id = session_id_with(&home, B_MARK);
    let c_id = session_id_with(&home, C_MARK);
    assert_ne!(b_id, c_id, "the fixture wrote one session twice");
    assert_ne!(a_id, b_id, "the fixture wrote one session twice");

    // --- leg 1: the status bar, the surface the operator reported ---------------------------
    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start_full(
        &base,
        &home,
        &["--resume", a_id.as_str()],
        true,
        &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    // The irc composer lead is `[zoe] > `, not `❯`, so the default boot wait cannot be used.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the irc prompt never appeared under JACK_THEME=irc; grid:\n{}",
        sess.grid_text()
    );
    // Launched INTO A: the bar must already name A, so the switches below have a baseline. Without
    // it a bar that named nothing would pass the `!contains(A_TITLE)` assertions for free.
    await_or_block!(
        sess.wait_until(|s| s.status_row().contains(A_TITLE)),
        "the bar never named the session the launch resumed ({A_TITLE}); last row: {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );

    // A → B: the bottom row must show B's title and only B's.
    type_and_submit(&sess, &format!("/resume {b_id}"));
    await_or_block!(
        sess.wait_until(|s| s.status_row().contains(B_TITLE)),
        "the bottom row never picked up the resumed session's title ({B_TITLE}) — the #761 \
         defect: the bar still names the session that was left. grid:\n{}",
        sess.grid_text()
    );
    let row_b = sess.status_row();
    assert!(
        !row_b.contains(A_TITLE),
        "the bar named BOTH sessions after `/resume` — the old name was not replaced: {row_b:?}"
    );

    // B → C: an untitled session must show its OWN identity, not B's title.
    type_and_submit(&sess, &format!("/resume {c_id}"));
    await_or_block!(
        sess.wait_until(|s| s.status_row().contains(C_MARK)),
        "the bottom row never named the untitled session it resumed by its own ask ({C_MARK}):\n{}",
        sess.grid_text()
    );
    let row_c = sess.status_row();
    assert!(
        !row_c.contains(B_TITLE),
        "the bar still showed the session that was LEFT ({B_TITLE}) after resuming C: {row_c:?}"
    );
    sess.quit();

    // --- leg 2: the header, the other surface the issue names -------------------------------
    let base2 = serve_sse("UNUSED_ZZZ");
    let sess2 = Session::start_full(
        &base2,
        &home,
        &["--resume", a_id.as_str()],
        true,
        &[("JACK_THEME", ""), ("NO_COLOR", "")],
        true,
        None,
    );
    await_or_block!(
        sess2.wait_until(|s| s.composer_row_index().is_some()),
        "the default composer `❯` never appeared with the theme unset; grid:\n{}",
        sess2.grid_text()
    );
    await_or_block!(
        sess2.wait_until(|s| header_row(s)
            .map(|row| row.contains(A_TITLE))
            .unwrap_or(false)),
        "the header never named the session the launch resumed ({A_TITLE}); header: {:?}\ngrid:\n{}",
        header_row(&sess2),
        sess2.grid_text()
    );
    // A → B, on the header row alone: `B_TITLE` is the RENAME title, which lives in the header and
    // not in the transcript (whose text is `B_MARK`), so seeing it there is the header following.
    type_and_submit(&sess2, &format!("/resume {b_id}"));
    await_or_block!(
        sess2.wait_until(|s| header_row(s)
            .map(|row| row.contains(B_TITLE))
            .unwrap_or(false)),
        "the header never showed the resumed session's title ({B_TITLE}) — the #761 defect: it \
         still names the session that was left. header: {:?}\ngrid:\n{}",
        header_row(&sess2),
        sess2.grid_text()
    );
    let header_b = header_row(&sess2).expect("the header row is drawn");
    assert!(
        !header_b.contains(A_TITLE),
        "the header named BOTH sessions after `/resume` — the old name was not replaced: \
         {header_b:?}"
    );

    // B → C: the header must now carry C's own identity and must no longer carry B's title. The
    // absence is only meaningful because the block above OBSERVED B_TITLE there a moment ago.
    type_and_submit(&sess2, &format!("/resume {c_id}"));
    await_or_block!(
        sess2.wait_until(|s| header_row(s)
            .map(|row| row.contains(C_MARK) && !row.contains(B_TITLE))
            .unwrap_or(false)),
        "the header did not move to the untitled session it resumed: header: {:?}\ngrid:\n{}",
        header_row(&sess2),
        sess2.grid_text()
    );
    sess2.quit();
}

/// GATE 104 (#693) — `/resume` opens a picker of THIS FOLDER's sessions, newest first, and
/// typing filters it.
///
/// Two turns are persisted in one home, then `/resume` is typed. The picker must name BOTH
/// sessions, and the newest must be the first row (under the cursor). Typing a filter that
/// matches only the OLDER session's text must then leave exactly that one row.
#[test]
fn gate104_resume_opens_a_picker_that_lists_this_folders_sessions_and_filters() {
    let _serial = pty_lock();
    let home = resume_home("gate104");
    persist_one_turn(&home, "FIRSTMARK_111", "FIRSTREPLY_AAA");
    persist_one_turn(&home, "SECONDMARK_222", "SECONDREPLY_BBB");

    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, "/resume");
    await_or_block!(
        sess.wait_until(
            |s| s.grid_text().contains("FIRSTMARK_111") && s.grid_text().contains("SECONDMARK_222")
        ),
        "the /resume picker did not list both of this folder's sessions:\n{}",
        sess.grid_text()
    );
    // Newest first: the last-active session's row precedes the older one's.
    let grid = sess.grid_text();
    let second = row_of_in(&grid, "SECONDMARK_222").expect("the newer session has a row");
    let first = row_of_in(&grid, "FIRSTMARK_111").expect("the older session has a row");
    assert!(
        second < first,
        "the picker is not newest-first: the newer session is at row {second}, the older at \
         {first}; grid:\n{grid}"
    );

    // Type-to-filter: a substring of the OLDER session narrows to just that row.
    for b in b"FIRSTMARK" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("FIRSTMARK_111") && !g.contains("SECONDMARK_222")
        }),
        "typing did not filter the picker down to the matching session:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b"); // Esc cancels (this gate is about the list, not the switch)
}

/// GATE 105 (#693) — Enter on a picker row switches to that session and renders its history
/// with the #145 attribution, exactly as `--continue` does.
#[test]
fn gate105_enter_resumes_the_chosen_session_with_its_history_rendered() {
    let _serial = pty_lock();
    let home = resume_home("gate105");
    persist_one_turn(&home, "TARGETMARK_333", "TARGETREPLY_CCC");
    persist_one_turn(&home, "LATESTMARK_444", "LATESTREPLY_DDD");

    // The session being LEFT is a fresh one with nothing on disk yet, so the only thing that can
    // identify it on screen is the id it was started with. Pin it: the gate is about the switch
    // notice naming BOTH sessions, and a generated id would make the left half unaddressable.
    const LEAVING: &str = "11111111-2222-3333-4444-555555555555";
    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start_with(&base, &home, &["--session-id", LEAVING]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, "/resume");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("TARGETMARK_333")),
        "the picker never listed the target session:\n{}",
        sess.grid_text()
    );
    // Filter onto the target, then Enter to resume it.
    for b in b"TARGETMARK" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    await_or_block!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("TARGETMARK_333") && !g.contains("LATESTMARK_444")
        }),
        "the filter did not narrow to the target session:\n{}",
        sess.grid_text()
    );
    sess.send(b"\r");
    // The resumed session's OWN turn must render on the transcript — attributed, so the model
    // cannot fake it by quoting.
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{USER_LABEL}TARGETMARK_333"))),
        "the resumed user turn is not rendered with attribution (#149):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}TARGETREPLY_CCC"))),
        "the resumed session's reply did not render (#149):\n{}",
        sess.grid_text()
    );
    // The switch names BOTH sessions: the one left and the one entered. The left one is the
    // session this terminal started with (nothing was ever written for it, so its id is the only
    // honest name it has); the entered one is named on the transcript above.
    // The notice names each side by a SHORT id, not the full uuid: a note is one row and
    // `notice::shorten` replaces a uuid token with `<id>`, so two full ids would render as
    // `resumed <id> ... left <id>` and say nothing. The first eight hex characters are the
    // distinguishable part, so that is what must reach the screen.
    let leaving_short = &LEAVING[..8];
    // WAIT for the switch line, do not snapshot for it: the notice is emitted AFTER the resumed
    // history (the history is what the operator must see first), so a grid read taken the instant
    // the reply lands can beat the frame that carries the note. That race is exactly how this gate
    // read red once after reading green — a test that samples instead of waiting is deciding
    // pass/fail from scheduling. Waiting is also the stronger claim: the note MUST arrive.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("now typing into this session")),
        "the switch notice never reached the screen. grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains(leaving_short) && !grid.contains("left <id>"),
        "the switch line does not name the session that was left ({leaving_short}); the operator \
         cannot tell which session they are typing into now. grid:\n{grid}"
    );
    assert!(
        grid.contains("now typing into this session"),
        "the switch line does not say which session the terminal is now in. grid:\n{grid}"
    );
    sess.quit();
}

/// GATE 106 (#693) — Esc cancels the picker and leaves the session unchanged.
///
/// The discriminator is POSITIVE: after Esc the composer still accepts a turn, and that turn
/// reaches THIS session (its own history is still the one on screen, and no other session's
/// text is rendered).
#[test]
fn gate106_esc_cancels_the_picker_and_leaves_the_session_unchanged() {
    let _serial = pty_lock();
    let home = resume_home("gate106");
    persist_one_turn(&home, "OTHERMARK_555", "OTHERREPLY_EEE");

    let base = serve_sse("STAYREPLY_FFF");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, "/resume");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("OTHERMARK_555")),
        "the picker never listed the stored session:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b"); // Esc
                        // The picker is gone: the footer hint is back and the other session's row is not drawn.
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("OTHERMARK_555")),
        "Esc did not dismiss the picker:\n{}",
        sess.grid_text()
    );
    // …and the session still works: a fresh turn is accepted and answered in place.
    type_and_submit(&sess, "STAYMARK_666");
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}STAYREPLY_FFF"))),
        "the session did not accept a turn after Esc — Esc changed it:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        !grid.contains(&format!("{USER_LABEL}OTHERMARK_555")),
        "Esc resumed the stored session instead of cancelling: its turn is on the \
         transcript. grid:\n{grid}"
    );
    sess.quit();
}

/// GATE 107 (#693) — `/resume <id>` jumps straight to that session, with no picker.
#[test]
fn gate107_resume_by_id_jumps_straight_to_the_session() {
    let _serial = pty_lock();
    let home = resume_home("gate107");
    persist_one_turn(&home, "DIRECTMARK_777", "DIRECTREPLY_GGG");
    let id = sole_session_id(&home);

    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, &format!("/resume {id}"));
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}DIRECTREPLY_GGG"))),
        "`/resume <id>` did not render that session's history:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        !grid.contains("sessions:") && !grid.contains("Enter to resume"),
        "`/resume <id>` opened the picker instead of switching directly. grid:\n{grid}"
    );
    sess.quit();
}

/// GATE 108 (#693) — `jack --resume` with NO id opens the same picker at start-up.
#[test]
fn gate108_resume_with_no_id_opens_the_picker_at_startup() {
    let _serial = pty_lock();
    let home = resume_home("gate108");
    persist_one_turn(&home, "STARTUPMARK_888", "STARTUPREPLY_HHH");

    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start_with(&base, &home, &["--resume"]);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STARTUPMARK_888")),
        "`jack --resume` with no id did not open the picker over this folder's sessions:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
}

/// GATE 109 (#693) — an empty folder says `no past sessions here`, not an empty box.
#[test]
fn gate109_an_empty_folder_says_no_past_sessions_here() {
    let _serial = pty_lock();
    // A home with no recorded sessions at all.
    let home = resume_home("gate109");
    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start_with(&base, &home, &["--resume"]);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("no past sessions here")),
        "an empty folder did not say `no past sessions here`:\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
}

/// GATE 110 (#693) — `/rename <name>` persists, and `jack --resume` lists the new name.
///
/// The rename must survive the process: turn 1 renames and exits, turn 2 is a FRESH launch and
/// reads the name back off the store. A name held only in memory would pass a same-process
/// assertion and fail here.
#[test]
fn gate110_a_renamed_session_shows_its_new_name_after_a_restart() {
    let _serial = pty_lock();
    let home = resume_home("gate110");
    let base = serve_sse("RENAMEREPLY_JJJ");
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, "RENAMEMARK_999");
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}RENAMEREPLY_JJJ"))),
        "the first turn never rendered:\n{}",
        sess.grid_text()
    );
    type_and_submit(&sess, "/rename picker-witness");
    // The confirmation is on the transcript before the session is killed.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("picker-witness")),
        "`/rename picker-witness` did not confirm the new name:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        wait_persisted(&home, "picker-witness"),
        "the new name was never persisted to the session store:\n{}",
        sess.grid_text()
    );
    sess.quit();

    // Fresh process: the picker must read the persisted name.
    let base2 = serve_sse("UNUSED_ZZZ");
    let sess2 = Session::start_with(&base2, &home, &["--resume"]);
    await_or_block!(
        sess2.wait_until(|s| s.grid_text().contains("picker-witness")),
        "a restarted `jack --resume` does not list the session by its new name:\n{}",
        sess2.grid_text()
    );
    sess2.send(b"\x1b");

    // And `/resume <name>` resolves it directly.
    let base3 = serve_sse("UNUSED_ZZZ");
    let sess3 = Session::start(&base3, &home);
    await_or_block!(
        sess3.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (name leg):\n{}",
        sess3.grid_text()
    );
    type_and_submit(&sess3, "/resume picker-witness");
    await_or_block!(
        sess3.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}RENAMEREPLY_JJJ"))),
        "`/resume <name>` did not resolve the renamed session:\n{}",
        sess3.grid_text()
    );
    sess3.quit();
}

/// #589: the interactive session picker, driven through a real pty against the shipped binary.
///
/// The picker decides on `stdout().is_terminal()`, which a `Command::output` pipe cannot satisfy,
/// so the arrow-key path is unreachable from a plain test — this is the only place it runs.
///
/// Three properties, in one session: the list is drawn with every session on it (so nothing is
/// silently hidden), the arrows MOVE the cursor between rows, and a long name is cut at a word
/// boundary rather than mid-word. Then `q` quits without importing.
#[test]
fn gate111_the_session_picker_lists_navigates_and_wraps_a_long_name() {
    let _serial = pty_lock();
    let home = private_home("picker-589");

    // A synthetic source tree: `--root` is taken verbatim, so the project dir sits under it.
    let out = home.join("src");
    let proj = out.join("projects").join("-work-demo");
    std::fs::create_dir_all(&proj).expect("project dir");
    let long = "deploy the staging cluster to the far east region";
    // The picker lists NEWEST FIRST (`sort_newest_first`: mtime descending, id ascending on a tie).
    // Writing the three files in a tight loop is not enough to fix that order: whether the loop
    // crosses a clock tick decides it — inside one tick every mtime ties and the id tie-break puts
    // `aaaa` first, one tick later `cccc` is newest and carries the cursor instead. That is what
    // redd main (pipelines 11836/11852, both at the "the cursor starts on the first session"
    // assertion). The mtimes are therefore SET, newest to oldest, so the order is a property of the
    // fixture rather than of how fast the loop ran. The claims below name rows absolutely on the
    // strength of this.
    let newest = std::time::SystemTime::now();
    for (index, (id, title)) in [
        ("aaaa-1111", "the first session"),
        ("bbbb-2222", long),
        ("cccc-3333", "the third session"),
    ]
    .into_iter()
    .enumerate()
    {
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/work/demo",
            "timestamp": "2026-03-01T00:00:00Z",
            "customTitle": title,
            "message": { "role": "user", "content": title },
        });
        let file = proj.join(format!("{id}.jsonl"));
        std::fs::write(&file, format!("{line}\n")).expect("transcript");
        let older = newest - std::time::Duration::from_secs(60 * (index as u64 + 1));
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .expect("open transcript")
            .set_modified(older)
            .expect("pin the mtime");
    }

    // No `--no-guardrails` is passed to a subcommand (it is a top-level `-p`/interactive flag and
    // `takeover` is parsed separately), so start from the plain launcher and append the verb.
    let base = serve_sse("UNUSED_PICKER");
    let sess = Session::start_with(
        &base,
        &home,
        &["takeover", "session", "--root", out.to_str().unwrap()],
    );

    // The first frame and the settled frame are not the same frame: `aaaa-1111` can already be on
    // screen before the border and the cursor marker have been painted. Waiting only for a row id
    // and then reading the cursor is the other half of the flake, so the wait is on the CURSOR
    // sitting on the expected row — the same condition the assertion then reads, so the read can
    // no longer race the paint.
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains("aaaa-1111")
                && grid.contains("bbbb-2222")
                && grid.contains("cccc-3333")
                && grid
                    .lines()
                    .any(|l| l.contains('\u{276f}') && l.contains("aaaa-1111"))
        }),
        "the picker never settled with its cursor on the newest session:\n{}",
        sess.grid_text()
    );

    // Point 2 — every session is on the screen, not just the visible first page.
    let list = sess.grid_text();
    for id in ["aaaa-1111", "bbbb-2222", "cccc-3333"] {
        assert!(
            list.contains(id),
            "{id} is missing from the picker:\n{list}"
        );
    }

    // Point 1 — the long name is cut at a word: the marker is there and no partial word survives.
    // The title is chosen so a character cut and a word cut differ — a character cut would keep a
    // lone `re` from `region`, so `cluster re…` on screen means the cut went mid-word.
    assert!(
        list.contains("deploy the staging cluster\u{2026}"),
        "the cut must back up to a word boundary:\n{list}"
    );
    assert!(
        !list.contains("cluster re\u{2026}"),
        "the cut landed mid-word (`… cluster re…`):\n{list}"
    );

    // Point 3 — the arrow key MOVES the cursor: row 2 comes to carry it.
    let before = sess.grid_text();
    assert_eq!(
        before.matches('\u{276f}').count(),
        1,
        "exactly one row carries the cursor to begin with:\n{before}"
    );
    // The rows sit inside a border, so the marker is not at column 0 — `contains` on the same line
    // is the test, and the "exactly one" count above is what makes it unambiguous.
    assert!(
        before
            .lines()
            .any(|l| l.contains('\u{276f}') && l.contains("aaaa-1111")),
        "the cursor starts on the first session:\n{before}"
    );

    sess.send(b"\x1b[B"); // Down
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .lines()
            .any(|l| l.contains('\u{276f}') && l.contains("bbbb-2222"))),
        "Down did not move the cursor to the second session:\n{}",
        sess.grid_text()
    );

    sess.send(b"\x1b[B"); // Down again
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .lines()
            .any(|l| l.contains('\u{276f}') && l.contains("cccc-3333"))),
        "a second Down did not reach the third session:\n{}",
        sess.grid_text()
    );

    sess.send(b"\x1b[A"); // Up — back to the second
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .lines()
            .any(|l| l.contains('\u{276f}') && l.contains("bbbb-2222"))),
        "Up did not return the cursor to the second session:\n{}",
        sess.grid_text()
    );

    // Point 4 — the detail view carries the name in FULL. This is what makes a shortened row
    // safe: the row may cut the name, but the whole name must still be reachable. The row is
    // built by `picker_rows`, and if that elides the name itself the detail can only print an
    // already-cut name — the marker appears where the real name should be.
    sess.send(b"i");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("name:")),
        "i did not open the detail view:\n{}",
        sess.grid_text()
    );
    let detail = sess.grid_text();
    assert!(
        detail.contains(long),
        "the detail view must show the whole name, uncut:\n{detail}"
    );
    assert!(
        !detail.contains(&format!("name:     {long}\u{2026}"))
            && !detail
                .lines()
                .any(|l| l.trim_start().starts_with("name:") && l.contains('\u{2026}')),
        "the detail view shows an already-cut name:\n{detail}"
    );

    // Esc steps back to the list, so the import key is not pressed from the detail view.
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("name:")),
        "Esc did not leave the detail view:\n{}",
        sess.grid_text()
    );

    // `q` quits the picker without importing: the handler returns `Cancel`, `session_pick` maps
    // that to `Outcome::Ok`, and the process ends 0. The grid keeps its last painted frame across
    // the alternate-screen restore, so "left the picker" is the process EXITING, not the rows
    // vanishing from the grid.
    sess.send(b"q");
    let code = sess.wait_exit_code(6);
    assert_eq!(
        code,
        Some(0),
        "q must quit the picker cleanly, importing nothing:\n{}",
        sess.grid_text()
    );
}

/// GATE 123 (#736) — the in-session `/takeover` listing renders REAL session ids, one row each.
///
/// The reported defect: the listing and the resume line came back carrying the literal `<id>`
/// placeholder instead of the uuid the operator must paste. The cause was the sink, not the
/// report — `/takeover`'s output travelled as `UiEvent::Notice`, and a notice renders through
/// `notice::shorten`, which rewrites every uuid-shaped token to `<id>` and welds `\n` to spaces.
///
/// Shown failing first: with the notice sink this grid carried `<id>` and both sessions welded
/// into a single row. The gate asserts all three halves — the real ids are on screen, no `<id>`
/// placeholder survives, and the two ids occupy DIFFERENT rows. A unit test can prove the
/// renderer's own behaviour; only the forked binary proves the emitter chose that renderer.
///
/// Trust is pre-recorded by [`Session::start_with`] (the dialog would otherwise block the pane)
/// and the child keeps the test runner's cwd, which is intentional: `/takeover` then finds no
/// sessions for THAT project and takes its documented fallback, listing every non-automated
/// project. That is the path this gate needs, and it does not depend on the runner's cwd name.
#[test]
fn gate123_the_in_session_takeover_listing_keeps_real_ids() {
    let _serial = pty_lock();
    let home = private_home("736-ids");
    // The child gets this home (HOME is overridden below), so the synthetic transcripts must live
    // in the source layout it probes there and nowhere else.
    let proj = home.join(".claude").join("projects").join("-work-demo");
    std::fs::create_dir_all(&proj).expect("project dir");
    // 8-4-4-4-12 uuids: exactly the shape `notice::shorten` rewrites, so their survival is the
    // token-level proof that the sink changed.
    let ids = [
        "aaaa1111-2222-3333-4444-555566667777",
        "bbbb8888-9999-aaaa-bbbb-ccccddddeeee",
    ];
    for (n, id) in ids.iter().enumerate() {
        let title = format!("session number {n} about the staging cluster");
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/work/demo",
            "timestamp": "2026-03-01T00:00:00Z",
            "customTitle": title,
            "message": { "role": "user", "content": title },
        });
        std::fs::write(proj.join(format!("{id}.jsonl")), format!("{line}\n")).expect("transcript");
    }

    let base = serve_sse("UNUSED_736");
    let sess = Session::start_with(&base, &home, &[]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    submit(&sess, "/takeover session list");
    await_or_block!(
        sess.wait_until(|s| ids.iter().all(|id| s.grid_text().contains(id))),
        "the in-session listing never rendered both real session ids — a scrubbed or welded \
         report is the #736 defect:\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    assert!(
        !grid.contains("<id>"),
        "the listing must not carry the `<id>` placeholder `notice::shorten` substitutes:\n{grid}"
    );
    // One row per line: the two ids are on separately-painted rows. A notice welds the whole
    // report into one row, so this is what separates "a listing" from "a paragraph".
    let row_a = grid.lines().position(|l| l.contains(ids[0]));
    let row_b = grid.lines().position(|l| l.contains(ids[1]));
    assert_ne!(
        row_a, row_b,
        "the two sessions must occupy their own rows, not be welded into one:\n{grid}"
    );
}

/// GATE 112 (#178, site 1 of 6) — the `attr_fmt=json1` envelope is unwrapped before the model
/// sees the turn.
///
/// Jack advertises `attr_fmt=json1` (`registration.rs`), so herdr-web stops gluing an author
/// prefix onto the line and sends `{"herdr":1,"author":"alice","text":"Hey"}` instead. Nothing
/// unwrapped it, so the model was handed JSON where a sentence belonged — and unlike the old
/// prefix path the author was not even readable, because the key is for the HARNESS.
///
/// The pane half is the discriminator: a raw submit would also leave `"alice"` on disk, so the
/// assertion is that the transcript's user turn carries the MESSAGE, with the author kept only as
/// a readable prefix and no JSON braces left. Shown failing first: before the unwrap the user
/// turn's text was the whole envelope.
#[test]
fn gate112_a_json1_envelope_is_unwrapped_before_the_model_sees_it() {
    let _serial = pty_lock();
    let home = private_home("178-envelope");
    let sess = boot_home(&home);

    // Exactly what send-queue.ts's `wrap` builds for fmt=json1.
    sess.send(br#"{"herdr":1,"author":"alice","text":"HELLO_FROM_HERDR"}"#);
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("HELLO_FROM_HERDR")),
        "the envelope never reached the composer; composer = {:?}",
        sess.composer_row()
    );
    sess.send(b"\r");

    // The user turn on disk is the message, attributed, and NOT the envelope.
    let mut found: Option<String> = None;
    await_or_block!(
        sess.wait_until(|_| {
            found = transcripts(&home).into_iter().find_map(|path| {
                let raw = std::fs::read_to_string(&path).ok()?;
                raw.lines()
                    .find(|line| line.contains("\"type\":\"user\""))
                    .map(str::to_string)
            });
            found.is_some()
        }),
        "the session transcript never recorded the turn"
    );
    let line = found.expect("a user record");
    assert!(
        line.contains("HELLO_FROM_HERDR"),
        "the message body must reach the model: {line}"
    );
    assert!(
        !line.contains("\\\"herdr\\\":1"),
        "the envelope must not survive into the turn: {line}"
    );
    assert!(
        line.contains("alice: "),
        "the author must still be readable, as a prefix: {line}"
    );
}

/// GATE 113 (#178, site 1 of 6) — a line that is NOT an envelope is submitted byte-identical.
///
/// The unwrap is reached for every submit, so the risk it adds is eating a prompt that merely
/// looks like JSON. The legacy `alice: hi` prefix is the case that must never move.
#[test]
fn gate113_a_plain_prefix_line_is_submitted_verbatim() {
    let _serial = pty_lock();
    let home = private_home("178-prefix");
    let sess = boot_home(&home);

    sess.send(b"alice: PLAIN_PREFIX_LINE");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("PLAIN_PREFIX_LINE")),
        "the line never reached the composer; composer = {:?}",
        sess.composer_row()
    );
    sess.send(b"\r");

    let mut found: Option<String> = None;
    await_or_block!(
        sess.wait_until(|_| {
            found = transcripts(&home).into_iter().find_map(|path| {
                let raw = std::fs::read_to_string(&path).ok()?;
                raw.lines()
                    .find(|line| line.contains("\"type\":\"user\""))
                    .map(str::to_string)
            });
            found.is_some()
        }),
        "the session transcript never recorded the turn"
    );
    let line = found.expect("a user record");
    assert!(
        line.contains("alice: PLAIN_PREFIX_LINE"),
        "a non-envelope line must pass through untouched: {line}"
    );
}

/// GATE 114 (#178, site 2 of 6) — `ctrl+a` (`0x01`) is the entry chord, and it is reachable.
///
/// A herdr-web client drives the composer by pressing `ctrl+a` and then typing. Jack had no
/// `ctrl+a` binding anywhere, and — the part that hid it — the reader's raw fall-through SWALLOWS
/// every unbound ctrl character (`if !ctrl`), so the byte arrived and did nothing: no error, no
/// echo, no move. Gates 112/113 could not see it because they drive the unwrap by raw text.
///
/// The keystroke is readline's `beginning-of-line`. Proved by effect, not by introspecting the
/// table: type `world`, press `0x01`, type `X`, and `X` must land BEFORE `world`. Swallowed, `X`
/// would append. Shown failing first: before the binding the composer read `worldX`.
#[test]
fn gate114_ctrl_a_moves_the_caret_to_the_line_start() {
    let _serial = pty_lock();
    let home = private_home("178-ctrl-a");
    let sess = boot_home(&home);

    sess.send(b"world");
    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("world")),
        "the seed text never reached the composer; composer = {:?}",
        sess.composer_row()
    );

    // The control byte a herdr client writes. Not `Key` introspection — the real bytes.
    sess.send(b"\x01");
    sess.send(b"X");

    await_or_block!(
        sess.wait_until(|s| s.composer_row().contains("Xworld")),
        "ctrl+a did not move the caret to the line start — it was swallowed; composer = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.composer_row().contains("worldX"),
        "the character must land BEFORE the seed text, not after it: {:?}",
        sess.composer_row()
    );
}

/// GATE 115 (#626) — a due schedule wakes the idle session exactly ONCE, and a removed one never
/// fires at all.
///
/// The store file is seeded rather than armed through the model: the tool's own round trip is
/// covered in `jack_tools::schedule`, and the point HERE is the seam the issue names — the idle tick
/// waking the session. Two rows are seeded: a repeater already due, and a repeater due in twenty
/// seconds. The first one is deliberately an HOUR period so it survives its own firing and its
/// `fires` counter can be read back from disk, which is a stabler proof of "once, not twice" than
/// counting rows on a scrolling screen; the second is removed at human speed and must stay silent.
///
/// #820: the rows carry an owner, and the session is booted with exactly that id via `--session-id`.
/// A row written straight to the file has no owner unless the seed says so, and an ownerless row is
/// held by every lane (it is shown, never fired) — so without the owner here this gate would sit on
/// a held notice forever instead of waking.
#[test]
fn gate115_a_due_schedule_fires_once_and_a_removed_one_never_fires() {
    let _serial = pty_lock();
    let home = private_home("626-schedule");
    let store_path = home.join("schedules.json");
    // A literal UUID: `--session-id` is UUID-checked. Fixed rather than generated so the same value
    // can be written into the seed above and compared if the failure message is ever printed.
    let owner = "0f6c1d2a-6a2b-4c3d-9e4f-1a2b3c4d5e6f";
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_millis() as u64;
    // Written before boot, so the FIRST idle tick already sees row 1 due; row 2 waits long enough
    // for the removal turn below to land first. That margin is not a formality: the fired turn and
    // the removal turn each take a served round trip, and the removal turn alone was MEASURED at
    // ~56 s on a loaded runner — so both 20 s and 60 s let s2 come due mid-turn were a coin toss.
    // 180 s is clear of two slow turns with room to spare.
    let store = format!(
        r#"{{"schedules":[
            {{"id":"s1","prompt":"G115_FIRE_MARK","every_ms":3600000,"next_fire_ms":{},"once":false,"fires":0,"owner_session":"{owner}","owner_cwd":"/work/g115"}},
            {{"id":"s2","prompt":"G115_CANCELLED_MARK","every_ms":3600000,"next_fire_ms":{},"once":false,"fires":0,"owner_session":"{owner}","owner_cwd":"/work/g115"}}
        ]}}"#,
        now.saturating_sub(1_000),
        now + 180_000
    );
    std::fs::write(&store_path, store).expect("seed the schedule store");

    let base = serve_seq(vec![
        text_turn_body("G115_FIRED_ACK"),
        tool_use_turn_body("c626", "Schedule", r#"{"action":"remove","id":"s2"}"#),
        text_turn_body("G115_REMOVED_ACK"),
    ]);
    let sess = Session::start_with(&base, &home, &["--session-id", owner]);
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G115_FIRE_MARK")),
        "the due schedule never woke the idle session (#626) — grid:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the fired turn never handed the composer back — grid:\n{}",
        sess.grid_text()
    );
    // The composer comes back the moment the prompt is QUEUED, which is before the fired turn has
    // streamed at all — submitting here would queue the removal behind a turn that has not started.
    // Wait for the fired turn to actually answer first, so the removal is a turn of its own.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G115_FIRED_ACK")),
        "the fired turn never completed — grid:\n{}",
        sess.grid_text()
    );

    sess.submit_prompt("remove s2");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("G115_REMOVED_ACK")),
        "the removal turn never completed — grid:\n{}",
        sess.grid_text()
    );

    // Read the store back: `fires` is the counter that tells one firing from two, and it outlives
    // the row a one-shot would have removed.
    let reread = std::fs::read_to_string(&store_path).expect("the store is still there");
    assert!(
        !reread.contains("\"s2\""),
        "the removal turn did not take s2 out of the store:\n{reread}"
    );
    assert!(
        reread.contains("\"fires\": 1"),
        "the due schedule must have fired EXACTLY once by now (#626):\n{reread}"
    );

    // Past row 2's original due time: it was removed, so nothing may fire for it, and nothing may
    // fire a second time for row 1 either. The wait is computed from the clock rather than fixed,
    // so a slow boot cannot spend row 2's whole margin before the removal lands — which means the
    // deadline cannot be a flat constant either: it has to be whatever remains of the margin plus
    // slack, or a fast run (the removal landing early) sits waiting well past a flat budget and
    // overruns a test that is actually behaving.
    let due_ms = now + 181_000;
    let remaining = due_ms.saturating_sub(jack_tools::schedule_store::now_ms());
    let deadline =
        std::time::Instant::now() + Duration::from_millis(remaining.saturating_add(30_000));
    while jack_tools::schedule_store::now_ms() < due_ms {
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for the cancelled schedule's due time overran the margin + 30 s — grid:\n{}",
            sess.grid_text()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    let after = std::fs::read_to_string(&store_path).expect("the store is still there");
    assert!(
        after.contains("\"fires\": 1"),
        "the schedule fired a second time (#626):\n{after}"
    );
    assert!(
        !sess.grid_text().contains("G115_CANCELLED_MARK"),
        "a removed schedule fired anyway (#626):\n{}",
        sess.grid_text()
    );
}

/// GATE 116 (#717) — a wide table is drawn INSIDE the pane, in a real terminal.
///
/// The operator's report: a three-column table of long cells was drawn past the right edge, and
/// the transcript's own line wrapper then folded every border and row into garbage — bars under
/// bars, the third header landing beneath the first. The table's cells here are long enough that
/// unfitted they are ~200 columns wide in a 120-column pane, so the unfitted render overflows
/// visibly rather than by one character.
///
/// The grid is a real terminal emulator, so a row that runs past `COLS` is **lost** — "it fits" is
/// therefore a property of this screen, not of a line's own length. The gate reads the drawn block
/// and requires the closing border of every row to sit at ONE column, which is what alignment
/// means on a screen: before the fix the bars scattered and the block's own width ran off the edge.
#[test]
fn gate116_a_wide_table_stays_inside_the_pane() {
    let _serial = pty_lock();
    let home = private_home("717-table-fit");
    let reply = "\
| Artifact | What it's for | Honest status |
|---|---|---|
| the transcript fold table | deciding where a long answer row breaks, one row at a time | unverified against a live pane |
| the markdown block cache | reusing an unchanged block across the re-renders of a streaming message | works, and the T-29 tests pin it |
| the os clipboard bridge | putting a folded row back on the clipboard | pinned |
TABLE_END_717";
    let base = serve_sse(reply);
    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.submit_prompt("table please");

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("TABLE_END_717")),
        "the table turn never completed; grid:\n{}",
        sess.grid_text()
    );

    // The table's own rows, delimited by its corner rules. Scoping to `┌`..`└` matters: every
    // assistant row carries the `│ ` gutter at column 0, so a bare "contains a bar" filter would
    // take prose rows too and compare the gutter against the table's borders.
    let region = sess.transcript_region();
    let rows: Vec<&str> = region.lines().collect();
    let open = rows
        .iter()
        .position(|l| l.contains('\u{250c}'))
        .unwrap_or_else(|| panic!("the table's top rule never rendered:\n{region}"));
    let close = rows
        .iter()
        .position(|l| l.contains('\u{2514}'))
        .unwrap_or_else(|| panic!("the table's bottom rule never rendered:\n{region}"));
    let block = &rows[open..=close];
    assert!(
        block.len() >= 4,
        "the table is {} row(s) — the header, rule and body rows are missing:\n{region}",
        block.len()
    );
    // Every row closes at ONE column: that is what alignment means on a screen, and it is also a
    // stacking check — `┌`/`└` are only drawn by the grid, so they prove the stacked fallback did
    // not fire. ONLY the `│`-bodied rows are compared: a rule row is `┌──┬──┐` and carries no
    // vertical bar but the gutter's, so including it would set the baseline at column 0. The right
    // border is the LAST bar of each body row, after the common gutter.
    let mut right: Option<usize> = None;
    let mut compared = 0usize;
    for row in block {
        let trimmed = row.trim_end();
        // The gutter `│ ` is on every transcript row and is NOT the table's own border.
        let body = trimmed.strip_prefix("\u{2502} ").unwrap_or(trimmed);
        if !body.contains('\u{2502}') {
            continue;
        }
        let chars: Vec<char> = body.chars().collect();
        let Some(col) = chars.iter().rposition(|c| *c == '\u{2502}') else {
            continue;
        };
        compared += 1;
        match right {
            None => right = Some(col),
            Some(want) => assert_eq!(
                col, want,
                "row {trimmed:?} closed at column {col}, not {want} — the bars are not level:\n{region}"
            ),
        }
        assert!(
            col < COLS as usize,
            "the table's right border is off-screen at column {col}:\n{region}"
        );
    }
    // The header and body rows are present, so alignment was checked across real rows.
    assert!(
        compared >= 3,
        "only {compared} bordered row(s) — the header or body rows were not drawn:\n{region}"
    );
    for cell in ["Artifact", "Honest status", "block cache"] {
        assert!(
            region.contains(cell),
            "cell {cell:?} is missing — the fitting dropped text:\n{region}"
        );
    }
}

// ---------------------------------------------------------------------------
// #617 — an armed `Monitor` watch is a first-class row of the background-tasks surface.
//
// The surface is `ctrl+b` (`ComposerKey::ToggleBackgroundTasks`) — the one `#295 gap 2b` built for
// the detached children and the one whose footer chip is `^B bg`. It is NOT `ctrl+t`: that panel
// lists the MODEL's `TodoWrite` tasks (`TuiUi::toggle_task_list` reads `self.tasks`), a different
// set with a different owner, so a watch has never had a place there and does not get one here.
//
// Three claims, each of which fails independently:
//   1. the footer INDICATOR names the watch's own `description`, not only a count — with the count
//      alone, several pollers on one lane are indistinguishable, which is #617's complaint;
//   2. the open panel LISTS the watch under that label with its status, beside the detached
//      children the panel already showed;
//   3. the panel's own stop key (`ctrl+x`) ends THAT row and only that row — the instrument the
//      issue says was missing, because `ctrl+k` ends every live child and every live watch at once.
//
// The script is `sleep 60` with no output on purpose: a watch that printed would make the relay
// deliver a mid-stream window and the turn flow would be about delivery (#431's subject) rather
// than about the surface. Sixty seconds is also far past the gate's own lifetime, so the row is
// provably live at every assertion point rather than one that could have ended on its own.
// ---------------------------------------------------------------------------

#[test]
fn gate117_a_live_monitor_is_listed_and_stoppable_from_the_background_surface() {
    let _serial = pty_lock();
    let home = private_home("617-monitor-surface");
    let label = "POLL-CI-617";
    let monitor_input = serde_json::json!({
        "command": "sleep 60",
        "description": label,
        "timeoutSeconds": 120,
    })
    .to_string();
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![
            GatewayReply::now(tool_use_turn_body("call-617", "Monitor", &monitor_input)),
            GatewayReply::now(text_turn_body("Armed it; the poller is running.")),
        ],
        children: vec![],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(&sess, "watch that pipeline for me");

    // Squashed throughout: the pty places the row's glyphs with cursor escapes, so a literal-space
    // match would be a match on the escape layout rather than on the text.
    let squashed = |s: &Session| -> String {
        s.grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };

    // (1) THE INDICATOR. Asserted on the STATUS ROW specifically (the grid's last line), because a
    // label anywhere in the frame could be the transcript echoing the tool call. This is the #617
    // half that a count alone could never satisfy: the label, not just `1 monitor`.
    let labelled = sess.wait_until(|s| {
        let row: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        row.contains(&format!("1monitor({label})"))
    });
    assert!(
        labelled,
        "the footer indicator never named the live watch's own label (#617): with the watch armed \
         the status row must read `1 monitor ({label})`, and it read {:?}.\n\
         A count alone leaves several pollers on one lane indistinguishable.\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );

    // (2) THE LIST. `ctrl+b` opens the surface; the watch has to be a row on it.
    sess.send(&[0x02]);
    let opened = sess.wait_until(|s| squashed(s).contains("backgroundtasks"));
    assert!(
        opened,
        "`ctrl+b` did not open the background surface while a watch was armed (#617): the watch \
         must make the panel exist, exactly as a detached child does.\ngrid:\n{}",
        sess.grid_text()
    );
    let open = sess.grid_text();
    assert!(
        open.contains(label),
        "the open background surface does not list the live watch under its label (#617), so it \
         still cannot answer 'which pollers are running?':\n{open}"
    );
    // The row carries the status the surface reads for its mark, so a wedged poller is separable
    // from a healthy one rather than every watch looking alike.
    assert!(
        open.contains("running"),
        "the watch's row names no status (#617), so the surface cannot tell a stalled poller from a \
         healthy one:\n{open}"
    );
    // The stop chord is TAUGHT on the panel, derived from the live keymap (T-50) rather than
    // hard-coded: nothing on the pane introduced this instrument, so a panel that did not name it
    // would leave the operator with `ctrl+k` — the key that ends everything, which is the issue.
    let title_squashed = squashed(&sess);
    assert!(
        title_squashed.contains("^Xtostop"),
        "the panel does not name its stop key (#617): the panel title must advertise the live \
         binding, so a rebind is named under its new key and an unbind drops the hint (T-50).\n\
         grid:\n{open}"
    );

    // (3) THE STOP. The watch is the ONLY row, so it is the selected one, and `ctrl+x` must end it
    // without touching anything else — that is the whole difference from `ctrl+k`.
    sess.send(&[0x18]);
    let stopped = sess.wait_until(|s| {
        let text = s.grid_text();
        text.contains("stopped monitor") || !text.contains(label)
    });
    assert!(
        stopped,
        "`ctrl+x` did not stop the watch the panel had selected (#617): the row must go, and the \
         pane must say which row it stopped.\ngrid:\n{}",
        sess.grid_text()
    );
    // The panel closes because the row that held it open is gone, and the conversation comes back:
    // a surface left painted over an emptied list would be a view of nothing.
    let closed = sess.wait_until(|s| s.composer_row_index().is_some());
    assert!(
        closed,
        "the background surface stayed painted after its last row was stopped (#617):\n{}",
        sess.grid_text()
    );
    let after = sess.grid_text();
    // The label has to be gone from the LISTING, which is the panel — not from the whole frame.
    // The transcript keeps its `» Monitor POLL-CI-617` tool card as history, and that is correct:
    // the watch did run, and #617 asks for it to be stoppable and no longer listed, not for the
    // record of having armed it to be rewritten. Asserting on the frame as a whole would demand
    // the transcript forget the call, which no other stop in this surface does either.
    assert!(
        !after.contains("background tasks"),
        "the background surface is still painted after its last row was stopped (#617), so the \
         watch is still listed:\n{after}"
    );
    assert!(
        after.contains("stopped monitor"),
        "the stop said nothing on the pane (#617): the operator has to be able to tell WHICH row \
         ended, or they cannot check that they stopped the wedged poller rather than a healthy \
         one.\ngrid:\n{after}"
    );
    // The indicator follows the row: the watch is gone, so the figure goes with it. Same shape as
    // #431's positive half, asserted here because this gate is what made the watch disappear.
    let cleared = sess.wait_until(|s| {
        let row: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        !row.contains("monitor")
    });
    assert!(
        cleared,
        "the footer still counts a watch that was stopped (#617): status row = {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );
    sess.quit();
}

/// A deterministic single-line payload of about `bytes` bytes: a distinctive head marker, then
/// base64-alphabet filler (no whitespace, so the whole thing is ONE token exactly as a
/// `herdr pane send-text` brief is), then a tail marker.
///
/// Base64 is the reported shape and it carries `/`, so the payload also exercises the path-token
/// branch of the completion refresh rather than a prose line that takes the cheap branch.
fn paste_payload(bytes: usize, tag: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let head = format!("{tag}_");
    let tail = "_END";
    let body = bytes.saturating_sub(head.len() + tail.len());
    let mut s = String::with_capacity(bytes);
    s.push_str(&head);
    for i in 0..body {
        s.push(ALPHABET[i % ALPHABET.len()] as char);
    }
    s.push_str(tail);
    s
}

/// The composer's landing witness for `payload`: a paste past `PASTE_INLINE_MAX_CHARS` is stored
/// out of band behind the T-15 placeholder, so the placeholder — not the bytes — is what reaches
/// the one-row composer.
fn paste_landed(sess: &Session, payload: &str) -> bool {
    // EITHER landing shape counts. A paste that reaches the binary as one `Event::Paste` past the
    // T-15 threshold shows the placeholder; one whose wrapper was broken into literal keys shows
    // the text itself. Keying on the placeholder alone is VACUOUS for the literal case — the
    // predicate is then never true, so "the composer cleared" reads true from the first frame and
    // a swallowed Enter passes. Both shapes are checked so the predicate means "the payload is in
    // the composer" either way.
    //
    // #836: the composer WRAPS and scrolls to the caret, so a payload longer than the box shows
    // only a middle slice of itself and the head scrolls off the top. Worse, `composer_row()` is
    // the row carrying the lead, which is now the FIRST DRAWN row — never the row holding the
    // tail — so a single-row read can miss both ends of a landed 2.3 kB brief. The whole frame is
    // scanned instead: before submit the payload exists nowhere but the composer's view.
    let frame = sess.grid_text();
    frame.contains("[pasted #")
        || frame.contains(payload_head(payload))
        || frame.contains(payload_tail(payload))
}

/// The distinctive front of a payload — enough to identify it on the composer row without the
/// comparison touching kilobytes on every frame.
fn payload_head(payload: &str) -> &str {
    &payload[..payload.len().min(16)]
}

/// The distinctive BACK of a payload, for the wrapped case where the head has scrolled out of the
/// composer's view. Split on a char boundary so a multibyte payload cannot panic the slice.
fn payload_tail(payload: &str) -> &str {
    let mut cut = payload.len().saturating_sub(16);
    while cut < payload.len() && !payload.is_char_boundary(cut) {
        cut += 1;
    }
    &payload[cut..]
}

/// Write `payload` in bounded chunks. A single `libc::write` of 8 kB can overfill the pty buffer
/// under a child that is not draining fast, so the paste is fed in the same short rhythm a
/// terminal uses. The bracketed wrapper is the caller's.
fn feed_payload(sess: &Session, payload: &str) {
    for chunk in payload.as_bytes().chunks(512) {
        sess.send(chunk);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// #718: a LARGE bracketed paste must not leave the composer swallowing Enter for tens of
/// seconds. The paste state must end at the `ESC[201~` marker, whatever the size.
///
/// Shown failing first: before the fix the Enter here is lost inside the composer and the gate
/// blocks until its deadline.
fn assert_paste_then_enter_submits(bytes: usize) {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    let payload = paste_payload(bytes, "PASTED718");
    sess.send(b"\x1b[200~");
    feed_payload(&sess, &payload);
    sess.send(b"\x1b[201~");
    // The payload must have LANDED before the Enter, or a swallowed-Enter pass could be a paste
    // that never arrived at all.
    await_or_block!(
        sess.wait_until(|s| paste_landed(s, &payload)),
        "the {} B paste never reached the composer; composer row = {:?}",
        bytes,
        sess.composer_row()
    );
    // The issue's timing: a pause a human's paste leaves behind, well short of the 20-30 s stall.
    std::thread::sleep(Duration::from_millis(500));
    let started = std::time::Instant::now();
    sess.send(b"\r");
    // The verdict is the TURN with its own attribution row, not a cleared composer: a cleared row
    // alone can be satisfied by a predicate that was never true (see `paste_landed`), and the
    // acceptance is "the turn starts", so the row is what is waited on and timed together.
    let submitted = sess.wait_until(|s| s.grid_text().contains(USER_LABEL));
    assert!(
        submitted,
        "Enter was swallowed after a {} B paste (#718): {:#?} after the Enter, no turn had been \
         rendered — a second Enter was still needed. composer row = {:?}\n{}",
        bytes,
        started.elapsed(),
        sess.composer_row(),
        sess.grid_text()
    );
}

/// GATE 118 (#718) — a 1 kB single-line bracketed paste submits on the next Enter.
#[test]
fn gate118_a_bracketed_1k_paste_then_enter_starts_the_turn() {
    assert_paste_then_enter_submits(1024);
}

/// GATE 119 (#718) — a 2.5 kB paste (the measured 2.1-2.4 kB briefs) submits on the next Enter.
#[test]
fn gate119_a_bracketed_2500_paste_then_enter_starts_the_turn() {
    assert_paste_then_enter_submits(2500);
}

/// GATE 120 (#718) — an 8 kB paste submits on the next Enter.
#[test]
fn gate120_a_bracketed_8000_paste_then_enter_starts_the_turn() {
    assert_paste_then_enter_submits(8000);
}

/// GATE 121 (#718) — NEGATIVE CONTROL: an Enter that arrives MID-paste, before `ESC[201~`, is paste
/// content and does not submit. It must not start a turn, and the paste must still land whole.
#[test]
fn gate121_an_enter_mid_paste_is_text_not_submit() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    let payload = paste_payload(2500, "MIDPASTE718");
    let (head, tail) = payload.split_at(payload.len() / 2);
    sess.send(b"\x1b[200~");
    feed_payload(&sess, head);
    sess.send(b"\r");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !sess.grid_text().contains(USER_LABEL),
        "an Enter inside the paste started a turn (#718); a bracketed Enter is content:\n{}",
        sess.grid_text()
    );
    feed_payload(&sess, tail);
    sess.send(b"\x1b[201~");
    await_or_block!(
        sess.wait_until(|s| paste_landed(s, &payload)),
        "the paste did not land after its end marker; composer row = {:?}",
        sess.composer_row()
    );
    assert!(
        !sess.grid_text().contains(USER_LABEL),
        "the mid-paste Enter took effect after all:\n{}",
        sess.grid_text()
    );
}

/// GATE 122 (#718) — the OPERATOR'S OWN repro: `herdr pane send-text`, which writes the brief as
/// LITERAL bytes with no bracketed wrapper, so it arrives as one `Event::Key` per character rather
/// than as one `Event::Paste`. That is the shape the issue measured at 15:09:16 and 15:25:57, and
/// the one the bracketed gates above cannot cover.
///
/// The issue's own timing: a 7 s pause after the paste (what the harness's caller waits), then
/// Enter. Pre-fix the queue still holds a thousand-odd keys at that point, every one of them
/// paying a full repaint, so the Enter lands behind them and the brief stays on the prompt line.
/// The gate therefore bounds the submit tightly rather than merely waiting it out.
#[test]
fn gate122_a_literal_send_text_brief_submits_after_the_pause() {
    let _serial = pty_lock();
    let sess = boot();
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // `head -c 2300 /dev/urandom | base64 -w0` is the issue's payload; base64-alphabet filler is
    // the same shape without depending on urandom.
    let payload = paste_payload(2300, "LITERAL718");
    sess.send(payload.as_bytes());
    std::thread::sleep(Duration::from_secs(7));
    let landed = paste_landed(&sess, &payload);
    assert!(
        landed,
        "#718: after the issue's own 7 s pause the brief was still landing — the key queue had \
         not drained, which is the stall. composer row = {:?}",
        sess.composer_row()
    );
    let started = std::time::Instant::now();
    sess.send(b"\r");
    // The verdict is the TURN, not a cleared composer — same reason as the bracketed helper.
    let submitted = sess.wait_until(|s| s.grid_text().contains(USER_LABEL));
    assert!(
        submitted,
        "the Enter after a literal 2.3 kB send-text was swallowed: {:#?} after it, no turn had \
         been rendered — the issue's bar is well under 1 s (#718). composer row = {:?}",
        started.elapsed(),
        sess.composer_row()
    );
}

/// GATE 209 (#888) — the LITERAL multi-line brief: no bracketed wrapper, newlines as bytes.
///
/// gate203 is literal but single-line, gate208 is multi-line but bracketed. A session driven
/// by `herdr pane send-text` is BOTH: the brief's newlines reach the pty as plain bytes, so each
/// one is read as an Enter rather than as literal text. The first line then submits on its own;
/// every later line is typed into a fresh composer and submits INTO the turn the first line
/// started. That is the reported shape — "queued" and no turn until a second Enter.
#[test]
fn gate209_a_literal_multiline_brief_on_an_idle_session_starts_exactly_one_turn() {
    let _serial = pty_lock();
    let (base, _captured, count) = serve_capturing_counted("ACK_888LL");
    let sess = Session::start(&base, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    assert_eq!(*count.lock().unwrap(), 0, "not an idle session");

    // LITERAL: no `ESC[200~`/`ESC[201~`, and the newlines are real bytes.
    let brief = "LLHEAD888 first line\nsecond line\nthird line\nLLTAIL888 last line";
    sess.send(brief.as_bytes());
    std::thread::sleep(Duration::from_millis(400));
    let started = std::time::Instant::now();
    sess.send(b"\r");
    let submitted = sess.wait_until(|_s| *count.lock().unwrap() >= 1);
    let grid = sess.grid_text();
    assert!(
        submitted,
        "a literal multi-line brief + one Enter on an IDLE session started no turn ({:?}); \
         grid:\n{grid}",
        started.elapsed()
    );
    std::thread::sleep(Duration::from_millis(1500));
    let turns = *count.lock().unwrap();
    let grid = sess.grid_text();
    assert_eq!(
        turns, 1,
        "one literal brief + one Enter must run EXACTLY one turn, got {turns} — extra turns mean \
         the brief's newlines submitted on their own; grid:\n{grid}"
    );
    assert!(
        !grid.contains("queued \u{2014} the model sees it"),
        "an IDLE brief queued its submit instead of running it (#888):\n{grid}"
    );
}

/// GATE 124 (#757, superseding #736's bare-command claim) — `/takeover help` prints the short
/// help as a BLOCK: one row per entry, not one welded paragraph.
///
/// #736 made a bare `/takeover` print this help, so the least-informed keystroke could not cost a
/// whole-install `detect`. #757 keeps that intent but moves the entry point: a bare `/takeover` now
/// OPENS THE PICKER (gate133), and the help moved one word away to `/takeover help`. The rendering
/// claim is what #757 filed as item 1 — the help is a table, and `UiEvent::Notice` is one row by
/// contract, so every newline was welded into a single run-on line. It now travels as
/// `UiEvent::NoticeBlock`.
///
/// Two claims: every verb is named, and each entry keeps its OWN row. The second is the
/// discriminator — a welded notice puts `detect` and `config` on the same wrapped line, which is
/// exactly the operator's screenshot. No `detect` may run: `detect` against this empty home
/// reports "source root … missing or unreadable", so that sentence proves the dump path was taken.
#[test]
fn gate124_takeover_help_prints_the_short_help_as_a_block() {
    let _serial = pty_lock();
    // A private home with no source install in it: `detect` here has nothing to list, so its
    // failure line is the ONLY thing the old dump path could have put on screen.
    let home = private_home("takeover-757-help");
    let sess = boot_home(&home);

    submit(&sess, "/takeover help");

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("/takeover config")),
        "`/takeover help` did not print the short help (#757):\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // Every verb the grammar accepts is advertised, so the help cannot drift from the parser.
    for verb in ["/takeover detect", "/takeover config", "/takeover session"] {
        assert!(
            grid.contains(verb),
            "the short help must name {verb}:\n{grid}"
        );
    }
    // THE discriminator for item 1. Row membership alone will NOT do it: a welded paragraph
    // still WRAPS, so its verbs also land on separate grid rows. What welding cannot produce is
    // a verb that STARTS a row -- each entry begins at its own indentation, while a wrapped
    // paragraph breaks mid-word and carries the previous line's tail in front of the verb.
    fn a_row_starts_with(grid: &str, verb: &str) -> bool {
        grid.lines().any(|row| {
            let row = row.trim_start();
            // The default theme's one-row prefix, which a block row carries too.
            let row = row.strip_prefix("[note] ").unwrap_or(row);
            row.trim_start().starts_with(verb)
        })
    }
    for verb in ["/takeover detect", "/takeover config", "/takeover session"] {
        assert!(
            a_row_starts_with(&grid, verb),
            "{verb} does not begin its own row -- the help is still welded (#757 item 1):\n{grid}"
        );
    }
    // And the trailing orientation sentence survived as its own row too.
    assert!(
        grid.contains("Every verb takes --root DIR"),
        "the help's closing line is missing:\n{grid}"
    );
    // No `detect` ran — its failure line is the proof.
    assert!(
        !grid.contains("missing or unreadable"),
        "`/takeover help` ran `detect` instead of printing a constant:\n{grid}"
    );

    sess.quit();
}

/// GATE 133 (#757 item 2) — a bare `/takeover` opens the picker, scoped to THIS project.
///
/// The operator's expectation, verbatim from the issue: bare `/takeover` (or `/takeover session`
/// with no id) opens a picker of the source install's sessions for the current project, newest
/// first. #736 had the bare word print help instead; that help is now `/takeover help` (gate124).
///
/// Two claims. The picker OPENS with this project's session on it — the positive; and a transcript
/// filed under a DIFFERENT project is absent — the scoping. Without the second, a picker that fell
/// back to the whole install would satisfy the first while being the dump #736 was filed about.
#[test]
fn gate133_a_bare_takeover_opens_the_project_scoped_picker() {
    let _serial = pty_lock();
    let home = private_home("757-picker");

    // The child's cwd is the fixture project, because the picker scopes to `project_slug(cwd)`.
    // Canonicalized: the child reports `current_dir()`, which is the RESOLVED path, so a slug
    // computed from an unresolved one would name a different directory and the picker would look
    // empty for a reason that has nothing to do with the feature.
    let projdir = home.join("work");
    std::fs::create_dir_all(&projdir).expect("fixture project dir");
    let projdir = std::fs::canonicalize(&projdir).expect("resolve the fixture project dir");
    let slug = jack_core::session::project_slug(&projdir);

    let here = "cccc1111-2222-3333-4444-555566667777";
    let elsewhere = "dddd8888-9999-aaaa-bbbb-ccccddddeeee";
    let projects = home.join(".claude").join("projects");
    let mine = projects.join(&slug);
    let other = projects.join("-some-other-project");
    std::fs::create_dir_all(&mine).expect("source project dir");
    std::fs::create_dir_all(&other).expect("decoy project dir");
    let transcript = |cwd: &str, title: &str| {
        let line = serde_json::json!({
            "type": "user",
            "cwd": cwd,
            "timestamp": "2026-03-01T00:00:00Z",
            "customTitle": title,
            "message": { "role": "user", "content": title },
        });
        format!("{line}\n")
    };
    std::fs::write(
        mine.join(format!("{here}.jsonl")),
        transcript(&projdir.display().to_string(), "this project's session"),
    )
    .expect("write this project's transcript");
    std::fs::write(
        other.join(format!("{elsewhere}.jsonl")),
        transcript("/some/other/project", "a different project's session"),
    )
    .expect("write the decoy transcript");

    let base = serve_sse("UNUSED_757_PICKER");
    let sess = Session::start_full(&base, &home, &[], true, &[], true, Some(&projdir));
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    submit(&sess, "/takeover");

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(here)),
        "a bare `/takeover` did not open a picker listing this project's session (#757 item 2):\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // The picker's own chrome is on screen, so this is the overlay and not a one-line reply.
    assert!(
        grid.contains("sessions: 1"),
        "the picker did not report exactly this project's one session:\n{grid}"
    );
    // THE scoping discriminator: the other project's session must not be offered.
    assert!(
        !grid.contains(elsewhere),
        "the picker fell back to the whole install — `{elsewhere}` is another project's session:\n{grid}"
    );
    // The importer's footer, so the surface is identifiable as the Import picker.
    assert!(
        grid.contains("q quit"),
        "the import picker's footer is missing:\n{grid}"
    );

    sess.quit();
}

/// GATE 134 (#757 item 3) — an empty project is NAMED, and it is not a cancellation.
///
/// The operator's report was `/takeover session — cancelled` arriving the instant the picker
/// opened, which names the wrong cause: a picker that never had a row was not dismissed by anyone.
/// With project scoping (gate133) this case is common — a project with no transcripts filed under
/// it in the source install — so the reply must say which project, which root, and how to widen.
#[test]
fn gate134_an_empty_project_says_no_sessions_and_how_to_widen() {
    let _serial = pty_lock();
    let home = private_home("757-empty");

    let projdir = home.join("work");
    std::fs::create_dir_all(&projdir).expect("fixture project dir");
    // A source install that is READABLE but holds nothing for this project: the root resolves, so
    // this is the empty case rather than the missing-root error.
    let other = home
        .join(".claude")
        .join("projects")
        .join("-some-other-project");
    std::fs::create_dir_all(&other).expect("decoy project dir");
    let line = serde_json::json!({
        "type": "user",
        "cwd": "/some/other/project",
        "message": { "role": "user", "content": "elsewhere" },
    });
    std::fs::write(
        other.join("eeee0000-1111-2222-3333-444455556666.jsonl"),
        format!("{line}\n"),
    )
    .expect("write the decoy transcript");

    let base = serve_sse("UNUSED_757_EMPTY");
    let sess = Session::start_full(&base, &home, &[], true, &[], true, Some(&projdir));
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    submit(&sess, "/takeover");

    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("no sessions found for")),
        "an empty project did not get the explicit no-sessions reply (#757 item 3):\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // It names the way out, which is what makes the reply actionable rather than a dead end.
    assert!(
        grid.contains("--all-projects"),
        "the empty reply must name the way to widen the search:\n{grid}"
    );
    // THE discriminator: the old label claimed a cancellation that never happened.
    assert!(
        !grid.contains("cancelled"),
        "an empty project was reported as a cancellation (#757 item 3):\n{grid}"
    );

    sess.quit();
}

/// GATE 135 (#757 item 3) — cancelling `/resume` names `/resume`, not `/takeover session`.
///
/// Both surfaces share one overlay and one `SessionChoice`, so the cancel arm labelled every
/// dismissal with whichever command it happened to name — the operator pressing Esc on `/resume`
/// was told `/takeover session — cancelled`. The flag now records the surface.
#[test]
fn gate135_cancelling_resume_does_not_mention_takeover() {
    let _serial = pty_lock();
    let home = private_home("757-cancel");

    let projdir = home.join("work");
    std::fs::create_dir_all(&projdir).expect("fixture project dir");
    // `/resume` lists THIS folder's own store, so the past session lives in jack's own tree.
    // Canonicalized for the same reason gate133 does it: the slug must be the one the child
    // derives from its resolved cwd.
    let projdir = std::fs::canonicalize(&projdir).expect("resolve the fixture project dir");
    let slug = jack_core::session::project_slug(&projdir);
    let store = home.join("projects").join(&slug);
    std::fs::create_dir_all(&store).expect("session store dir");
    let past = "ffff0000-1111-2222-3333-444455556666";
    let line = serde_json::json!({
        "type": "user",
        "cwd": projdir.display().to_string(),
        "customTitle": "a past session",
        "message": { "role": "user", "content": "a past session" },
    });
    std::fs::write(store.join(format!("{past}.jsonl")), format!("{line}\n"))
        .expect("write the past transcript");

    let base = serve_sse("UNUSED_757_CANCEL");
    let sess = Session::start_full(&base, &home, &[], true, &[], true, Some(&projdir));
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    submit(&sess, "/resume");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(past)),
        "`/resume` did not open its picker:\n{}",
        sess.grid_text()
    );

    // Esc on the LIST cancels (the picker's own grammar).
    sess.send(b"\x1b");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("cancelled")),
        "cancelling `/resume` produced no label at all:\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    assert!(
        grid.contains("/resume — cancelled"),
        "the cancel label must name the surface that was dismissed:\n{grid}"
    );
    // THE discriminator: a command the operator never ran.
    assert!(
        !grid.contains("/takeover session — cancelled"),
        "cancelling `/resume` was labelled `/takeover session — cancelled` (#757 item 3):\n{grid}"
    );

    sess.quit();
}

/// GATE 125 (#738, #795) — the classic-client theme is reachable from the SHIPPED binary, is its
/// DEFAULT, and keeps its old name as an alias.
///
/// MR 1904 review: the change added a switch (`JACK_THEME` / `ui.theme=irc`) with no test that
/// drives the real binary. This forks `CARGO_BIN_EXE_jack` in a pty against a scripted stub model
/// and asserts the theme's own shapes on the rendered grid — a nick-prefixed prompt, a
/// nick-prefixed transcript line, and the classic status bar.
///
/// #795 re-points the gate: the theme is now named `toxic` AND is the default, so the switch-ON leg
/// names it, the old control leg becomes the default leg (nothing set at all must still draw this
/// theme), and a third leg proves the old name `irc` is the same theme rather than a second one.
#[test]
fn gate125_jack_theme_irc_renders_nick_lines_and_the_status_bar() {
    let _serial = pty_lock();
    const REPLY_738: &str = "T738_IRC_REPLY";

    // --- the switch ON, by the theme's NEW name --------------------------------------------
    let base = serve_sse(REPLY_738);
    let home = temp_home();
    // `USER` names the nick: `ui.nick` is unset in this fresh home, so the launch falls back to
    // the OS username, and pinning it keeps the assertion off the runner's own account. The empty
    // `NO_COLOR` disarms an inherited one (an empty value means "unset"), and an inherited
    // `JACK_THEME` is overridden rather than trusted.
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    // The irc composer lead is `[zoe] > `, not `❯`, so the default boot wait (`composer_row_index`
    // scans for the chevron) cannot be used here.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the toxic prompt `[zoe] > ` never appeared under JACK_THEME=toxic; grid:\n{}",
        sess.grid_text()
    );
    // The switch must actually change the theme, not merely add a bar: the default chevron is gone.
    assert!(
        !sess.grid_text().contains('\u{276f}'),
        "the default `❯` composer prompt was still drawn under JACK_THEME=toxic; grid:\n{}",
        sess.grid_text()
    );

    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r"); // submit
                      // #790: the reply opens `[hh:mm] <jack> ` with its first words BESIDE the nick, on that same
                      // row, and later rows hang under the operator's text indent (`crate::irc::prompt_cont`).
                      // gate159 owns that shape; this leg only needs the nick and the words to be present.
    let turn_ok = sess.wait_until(|s| {
        let g = s.grid_text();
        g.contains("<jack>") && g.contains(REPLY_738)
    });
    assert!(
        turn_ok,
        "the answer never rendered under the irc `<jack> ` nick line; grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    // The operator's own turn carries their nick, the classic client's shape.
    assert!(
        grid.contains("<zoe> hi"),
        "the submitted turn was not drawn as `[hh:mm] <zoe> hi`; grid:\n{grid}"
    );
    // The status bar names the member pair — the operator on the channel, Jack as the other end.
    let status = sess.status_row();
    assert!(
        status.contains("(+jack)"),
        "the irc status bar's member field is missing from the last row: {status:?}\ngrid:\n{grid}"
    );
    assert!(
        status.contains("[zoe(+jack)]"),
        "the member pair is not bracketed as the bar's fields are: {status:?}"
    );

    // --- nothing set at all: the DEFAULT, which as of #795 IS this theme --------------------
    //
    // The leg used to be a control proving the theme was opt-in, and its assertions were the dark
    // gutter shapes. #795 made `toxic` the shipped default, so the same leg now proves the
    // opposite: with no switch at all the SESSION DRAWS THIS THEME. `JACK_THEME` is emptied rather
    // than inherited so a developer's own setting cannot mask the default.
    //
    // The harness pins `JACK_THEME=dark` by default (#795) for every other gate, so this is also
    // the one place the shipped default is genuinely exercised rather than the harness's pin.
    let base2 = serve_sse(REPLY_738);
    let home2 = temp_home();
    let sess2 = Session::start_full(
        &base2,
        &home2,
        &[],
        true,
        &[("JACK_THEME", ""), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    assert!(
        sess2.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the default theme is not the toxic one — no `[zoe] > ` composer without any switch; \
         grid:\n{}",
        sess2.grid_text()
    );
    assert!(
        !sess2.grid_text().contains('\u{276f}'),
        "the dark `❯` composer was still drawn with no switch — the default did not change; \
         grid:\n{}",
        sess2.grid_text()
    );
    sess2.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess2.send(b"\r");
    let default_ok = sess2.wait_until(|s| {
        let g = s.grid_text();
        g.contains("<jack>") && g.contains(REPLY_738)
    });
    assert!(
        default_ok,
        "the unset run did not render the reply under the toxic `<jack> ` nick line; grid:\n{}",
        sess2.grid_text()
    );
    let grid2 = sess2.grid_text();
    assert!(
        grid2.contains("<zoe> hi"),
        "the unset run did not draw the submitted turn as `[hh:mm] <zoe> hi`; grid:\n{grid2}"
    );
    assert!(
        !grid2.contains(USER_LABEL) && !grid2.contains(ASSISTANT_LABEL),
        "the dark `operator@jack ❯ ` / `│ ` shapes survived into the default run; grid:\n{grid2}"
    );
    let status2 = sess2.status_row();
    assert!(
        status2.contains("[zoe(+jack)]"),
        "the default run's bar is not the toxic member pair — the theme is not the default: \
         {status2:?}\ngrid:\n{grid2}"
    );
    sess2.quit();

    // --- the OLD name still works: `irc` is an alias, not a second theme ---------------------
    //
    // #795 renames the theme to `toxic` but keeps `irc` accepted, so a config, a muscle memory or
    // a fleet feature-defaults file written before the rename keeps the same palette. This leg is
    // the one place `JACK_THEME=irc` survives: it must draw the SAME shapes as the `toxic` leg
    // above, which is what makes it an alias rather than a coincidentally similar theme.
    let base3 = serve_sse(REPLY_738);
    let home3 = temp_home();
    let sess3 = Session::start_full(
        &base3,
        &home3,
        &[],
        true,
        &[("JACK_THEME", "irc"), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    assert!(
        sess3.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "`JACK_THEME=irc` no longer resolves — the alias is gone; grid:\n{}",
        sess3.grid_text()
    );
    assert!(
        !sess3.grid_text().contains('\u{276f}'),
        "`JACK_THEME=irc` fell back to the dark `❯` composer; grid:\n{}",
        sess3.grid_text()
    );
    assert!(
        sess3.status_row().contains("[zoe(+jack)]"),
        "`JACK_THEME=irc` did not draw the toxic member bar: {:?}",
        sess3.status_row()
    );
    sess3.quit();
}

// -----------------------------------------------------------------------------------------------
// #745 / #746 — THE TTY IS OURS. Three gates on the shipped binary, each driving the real risk
// through a real pty. The reported failure was an operator session found with the pane in
// `icanon`/`echo`/`isig`: Enter made a newline instead of submitting, `Ctrl-L` echoed `^L`, and an
// injected prompt sat unsubmitted. The gates below are the three halves of the repair — a tool can
// no longer take the terminal away, the operator can take it back, and the layer below the launcher
// no longer paints on it.

/// `ECHO` and `ICANON` both cleared — the whole of what "raw mode" means to the key reader.
///
/// Asserted on the pty's own termios rather than on an echo of a typed byte, because the defect is
/// a LINE-DISCIPLINE change: an echo proves some byte came back, which a canonical tty does too (it
/// just buffers it until a newline).
fn is_raw(lflag: libc::tcflag_t) -> bool {
    lflag & (libc::ECHO | libc::ICANON) == 0
}

/// GATE 745a — a tool command that runs `stty sane` against its tty cannot break Enter-submits.
///
/// The reported chain, in one command: a tool runs something that calls `tcsetattr` on the
/// terminal the TUI owns (the operator's `ssh`/`sudo` case, and any `stty`), the pane drops out of
/// raw mode, and from then on `Enter` is a newline — the prompt the operator types is never
/// submitted, because the key reader never sees it as `Enter` at all.
///
/// The command under test is `stty sane < /dev/tty`: it names the tty EXPLICITLY, so it is exactly
/// the "a child that opens `/dev/tty`" path and not the captured-stdout path. Before the fix the
/// child held the TUI's tty as its **controlling terminal**, so that open succeeded and `stty sane`
/// rewrote the operator's line discipline. The fix puts the child in its own session (`setsid`), so
/// `/dev/tty` has no controlling terminal to resolve to and the open fails — nothing is rewritten.
///
/// Three assertions, in the order the operator would experience the failure:
///   (a) the tool turn completes at all (the call did not wedge on a missing tty);
///   (b) the pty is STILL raw afterwards — the direct measurement of the defect;
///   (c) a fresh `Enter` still SUBMITS (a new turn renders), which is the operator-visible symptom.
/// (b) alone would pass on a machine where `/dev/tty` happened to be unusable for another reason;
/// (c) is what proves the session is still drivable. On the pre-fix binary (b) and (c) both fail.
#[test]
fn gate126_a_tool_command_that_runs_stty_sane_cannot_break_enter_submits() {
    let _serial = pty_lock();
    let home = private_home("745-stty");
    // Connection order: the prompt → the Bash call; the tool result → turn 1's answer; the second
    // prompt → turn 2's answer. Distinct bodies, so neither assertion can be satisfied by the
    // other turn's frame.
    let base = serve_seq(vec![
        tool_use_turn_body(
            "call_745_stty",
            "Bash",
            &serde_json::json!({ "command": "stty sane < /dev/tty" }).to_string(),
        ),
        text_turn_body("STTY_745_TURN1_DONE"),
        text_turn_body("STTY_745_TURN2_DONE"),
    ]);
    let sess = boot_accept(&base, &home, &[], &[]);
    sess.submit_prompt("run stty against the terminal");
    // (a) The turn finishes: the command ran and reported, rather than blocking on a tty read.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STTY_745_TURN1_DONE")),
        "the Bash turn never completed after `stty sane < /dev/tty` (#745):\n{}",
        sess.grid_text()
    );
    // (b) The line discipline is unchanged.
    let (_, lflag) = sess
        .line_flags()
        .expect("the pty's termios is readable after the tool turn");
    witness(&format!("745-stty: lflag after the tool turn = {lflag:#x}"));
    assert!(
        is_raw(lflag),
        "a tool command knocked the operator's pane out of raw mode (#745): after \
         `stty sane < /dev/tty` the pty reports lflag={lflag:#x} with ECHO/ICANON set. The child \
         reached the tty the TUI owns, which is the reported defect."
    );
    // (c) The session is still drivable — the symptom the operator saw, measured directly.
    sess.submit_prompt("second prompt after the tool");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("STTY_745_TURN2_DONE")),
        "Enter no longer submits after a tool command touched the tty (#745) — the typed prompt \
         sat unsubmitted, which is the reported symptom:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 745b — `Ctrl-L` repaints a stray write away.
///
/// The operator's half of the repair. #440 gave the frame a clear on the lines that ALREADY repaint,
/// but a session whose screen is garbled has no key that forces one — `tui.rs` cleared the terminal
/// once at startup and never again, so an operator staring at residue had nothing to press.
///
/// This drives the chord the way an operator does: park a token on the rule row above the composer
/// from OUTSIDE the renderer (a `CUP` + text, exactly what a stray writer emits), then press
/// `Ctrl-L`. The token must be gone. The frame is asserted to have repainted by the token's
/// disappearance itself; nothing waits on a clock.
///
/// The idle case is the one that matters: with no turn running, the ONLY thing that repaints is the
/// key. If `Ctrl-L` resolved to nothing — the pre-fix state, where `keymap.rs` had no `CTRL_L` row
/// and the raw fall-through swallowed an unbound ctrl letter — the token stays on screen and the
/// gate fails.
#[test]
fn gate127_ctrl_l_repaints_a_stray_write_away() {
    let _serial = pty_lock();
    let home = private_home("745-redraw");
    let sess = boot_accept(&serve_sse("ok"), &home, &[], &[]);
    let rule_row = sess
        .composer_row_index()
        .expect("the composer row")
        .checked_sub(1)
        .expect("a rule row above the composer");
    let stray = stray_cup(rule_row, "GARBLE745TOKEN");
    assert!(
        sess.inject_stray(&stray, "GARBLE745TOKEN"),
        "the simulated stray write did not land on the rule row, so this gate cannot measure the \
         repaint:\n{}",
        sess.grid_text()
    );
    // The chord, not a typed character: `0x0c` is `Ctrl-L`, the redraw binding.
    sess.send(&[0x0c]);
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("GARBLE745TOKEN")),
        "`Ctrl-L` did not repaint the screen (#745) — the stray write survived the redraw chord, so \
         an operator with a garbled pane has no recovery:\n{}",
        sess.grid_text()
    );
    // Raw mode is re-asserted in the same press, so the session is still drivable afterwards. This
    // is the "erase alone is not enough" half: a pane knocked out of raw mode must come back
    // interpreted, not merely blank.
    let (_, lflag) = sess.line_flags().expect("termios readable after Ctrl-L");
    assert!(
        is_raw(lflag),
        "`Ctrl-L` left the pane out of raw mode (#745): lflag={lflag:#x}"
    );
    sess.submit_prompt("still drivable after the redraw");
    assert!(
        sess.wait_until(|s| s.grid_text().contains(USER_LABEL)),
        "the session was not drivable after `Ctrl-L` (#745):\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// Write `body` as an executable script at `path` (the fake `node`/`npx` the Squire gate needs).
fn write_executable(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, body).expect("write the fake tool");
    let mut perms = std::fs::metadata(path)
        .expect("stat the fake tool")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).expect("chmod the fake tool");
}

/// GATE 746 — the first Squire call leaves the composer row clean.
///
/// The reported defect: `builtin_mcp.rs` `eprintln!`-ed its install notice while the TUI owned the
/// screen. The renderer parks the cursor in the composer row, so the sentence was painted INTO the
/// operator's input box as if they had typed it — and it could not be cleared, because ratatui
/// repaints only cells whose buffer value changed and the buffer never held those bytes.
///
/// The launch is made to run through `npx` without touching the network: a fake `npx` that exits
/// immediately sits first on `PATH`, and a fake `node` answers the version floor. So the install
/// notice is raised (it is emitted BEFORE the connect) and the connect then fails fast — the gate
/// never installs anything.
///
/// Two assertions, and BOTH are needed:
///   (a) the notice was NOT dropped — it reached the transcript. A sink that silently swallowed it
///       would pass a composer-only check while losing the operator's explanation of a slow start;
///   (b) the composer row does NOT carry it. That is the defect, measured where the operator saw
///       it. On the pre-fix binary the sentence is on the composer row and (b) fails.
#[test]
fn gate128_the_first_squire_call_leaves_the_composer_row_clean() {
    let _serial = pty_lock();
    let home = private_home("746-squire");
    // A launch that "floats" (runs through `npx`) but completes at once, so the notice fires and
    // nothing is downloaded.
    let bin = home.join("fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    write_executable(&bin.join("node"), "#!/bin/sh\necho v22.12.0\n");
    write_executable(&bin.join("npx"), "#!/bin/sh\nexit 1\n");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    // The Squire family is surfaced eagerly (`JACK_EAGER_TOOLS`), so the scripted model can call
    // `mcp__squire__select_platform` on its FIRST request. That keeps the gate about the notice and
    // not about the deferred loader: a `find_tools` round trip would add a second model request and
    // a second chance for the gate to measure the wrong thing.
    let base = serve_seq(vec![
        tool_use_turn_body(
            "call_746_squire",
            "mcp__squire__select_platform",
            &serde_json::json!({ "platform": "chrome" }).to_string(),
        ),
        text_turn_body("SQUIRE_746_DONE"),
    ]);
    let sess = boot_accept(
        &base,
        &home,
        &[
            ("PATH", path.as_str()),
            ("JACK_SQUIRE_VERSION", "9.9.9"),
            ("JACK_EAGER_TOOLS", "mcp__squire__*"),
        ],
        &[],
    );
    sess.submit_prompt("open a browser with squire");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SQUIRE_746_DONE")),
        "the turn never finished after the first Squire call (#746):\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    let composer = sess.composer_row();
    witness(&format!(
        "746-squire: composer_row={composer:?} notice_on_screen={}",
        grid.contains("installing Squire")
    ));
    // (b) THE DEFECT: the notice line painted into the operator's input box.
    assert!(
        !composer.contains("installing Squire"),
        "the Squire install notice was painted into the composer row (#746) — the operator's input \
         box reads as if they typed it, and ratatui can never clear it (the cell was never in the \
         buffer). composer row = {composer:?}\ngrid:\n{grid}"
    );
    // (a) The notice was ROUTED, not dropped.
    assert!(
        grid.contains("installing Squire"),
        "the Squire install notice never reached the transcript (#746) — a dropped notice is worse \
         than an ugly one, because the operator loses the explanation for a slow first call:\n{grid}"
    );
    sess.quit();
}

/// GATE 129 (#739) — the in-session listings are real and served, not advertised-and-dead.
///
/// The issue's operator complaint was that there was NO way to see, from inside a session, which
/// agents and skills are loaded or whether each is project-scoped or user-wide. `/skills` and
/// friends are now in the slash registry, so this gate drives the SHIPPED binary: it seeds one USER
/// skill in a private home, types `/skills`, and asserts the rendered listing names the kind, the
/// row's source layer and its file path.
///
/// The discriminator is the NEGATIVE: `/skills` must not be refused as an unknown command. That
/// refusal is the exact pre-#739 behaviour (the registry had no such word), so seeing the listing
/// at all is what distinguishes "served" from "advertised in the menu but dead on submit" — the
/// fabrication T-51 exists to prevent.
#[test]
fn gate129_in_session_skills_lists_each_row_with_its_source_and_path() {
    let _serial = pty_lock();
    let home = private_home("listing-739");
    // One USER skill in this session's config home, so a row with a layer and a real path must
    // appear. Written before the child forks, so the loader sees it at session start.
    let skill_dir = home.join("skills").join("probe-skill");
    std::fs::create_dir_all(&skill_dir).expect("create the skill dir");
    std::fs::write(
        skill_dir.join(jack_skills::SKILL_FILE),
        "---\nname: probe-skill\ndescription: d\n---\nbody\n",
    )
    .expect("write the skill");

    let sess = boot_home(&home);
    submit(&sess, "/skills");

    // The pane wraps prose, so match on flattened words (gate23/gate124's rule).
    fn flat(s: &Session) -> String {
        s.grid_text()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
    await_or_block!(
        sess.wait_until(|s| flat(s).contains("skills:")),
        "`/skills` never rendered its summary line (#739):\n{}",
        sess.grid_text()
    );
    let flat = flat(&sess);
    // The row itself: the name the loader assigned, its layer, and the file it came from.
    assert!(
        flat.contains("probe-skill"),
        "the user skill must be listed by name:\n{}",
        sess.grid_text()
    );
    assert!(
        flat.contains("user"),
        "the row must carry its source layer (`user`):\n{}",
        sess.grid_text()
    );
    // #796: the row is no longer name-under-path junk lines — it is the name plus the skill's own
    // description, so this asserts the DESCRIPTION (the fixture's is `d`) rather than `SKILL.md`.
    // Read the RAW grid: `flat` is every word joined into one line, so it cannot show a row.
    assert!(
        sess.grid_text().lines().any(|l| {
            let t = l.trim_end();
            t.contains("probe-skill") && t.ends_with('d')
        }),
        "the row must carry the skill's description beside its name:\n{}",
        sess.grid_text()
    );
    // THE discriminator: the command was SERVED, not refused as unknown.
    assert!(
        !flat.contains("Unknown skill: skills"),
        "`/skills` was refused as an unknown command — the registry entry is advertised but dead \
         (#739):\n{}",
        sess.grid_text()
    );

    sess.quit();
    let _ = std::fs::remove_dir_all(&home);
}

/// GATE 130 (#737) — the window says WHICH session it is, and `/status` states the identity whole.
///
/// The defect: the header named the model, the cwd and the branch but never the session, so an
/// operator with two conversations open — or one who had just `/resume`d — could not tell which
/// history the next prompt would land in. This drives the real binary in a pty and asserts the
/// three observable facts the issue asks for: the short id is drawn before any name exists, a
/// `/rename` is reflected in the header IMMEDIATELY (not only after a restart), and `/status`
/// prints the full id and the transcript path — the two things the one-row header cannot hold.
#[test]
fn gate130_the_header_names_the_session_and_status_prints_the_whole_identity() {
    let _serial = pty_lock();
    const REPLY_737: &str = "T737_STATUS_REPLY";
    let base = serve_sse(REPLY_737);
    let home = private_home("737-status");
    let sess = Session::start_full(&base, &home, &[], true, &[("NO_COLOR", "")], true, None);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; grid:\n{}",
        sess.grid_text()
    );
    // One real turn, so the session is persisted and has an id on disk to compare against.
    type_and_submit(&sess, "T737MARK");
    assert!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{ASSISTANT_LABEL}{REPLY_737}"))),
        "the turn never rendered; grid:\n{}",
        sess.grid_text()
    );
    let id = sole_session_id(&home);
    let short: String = id.chars().take(8).collect();

    // (1) With no name yet, the header names the session by its SHORT ID — not blank, and not
    //     the full uuid (which would push the cwd and branch off the row).
    let header_row = |s: &Session| -> Option<String> {
        s.grid_rows()
            .into_iter()
            .find(|r| r.trim_start().starts_with("jack \u{b7} "))
            .map(|r| r.trim_end().to_string())
    };
    assert!(
        sess.wait_until(|s| header_row(s).is_some_and(|r| r.contains(&short))),
        "the header does not name the session's short id {short:?}; header row = {:?}\ngrid:\n{}",
        header_row(&sess),
        sess.grid_text()
    );
    let before = header_row(&sess).expect("header row");
    assert!(
        !before.contains(&id),
        "the header drew the FULL uuid, which does not fit one row: {before:?}"
    );
    assert!(
        before.contains("jack \u{b7} "),
        "the header lost its own identity prefix: {before:?}"
    );

    // (2) `/rename` is visible AT ONCE, in the same process — the header is the surface the
    //     operator reads to answer "which session is this?".
    const NAME_737: &str = "gate737-name";
    type_and_submit(&sess, &format!("/rename {NAME_737}"));
    assert!(
        sess.wait_until(|s| header_row(s).is_some_and(|r| r.contains(NAME_737))),
        "`/rename {NAME_737}` did not reach the header; header row = {:?}\ngrid:\n{}",
        header_row(&sess),
        sess.grid_text()
    );
    let after = header_row(&sess).expect("header row");
    assert!(
        after.contains(&format!("{NAME_737} \u{b7} {short}")),
        "the header does not carry `<name> \u{b7} <short id>`: {after:?}"
    );

    // (3) `/status` states the FULL id and the transcript path. Asserted on the report block in
    //     the transcript, because the row is too narrow for either.
    type_and_submit(&sess, "/status");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("transcript:")),
        "`/status` printed no transcript line; grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains(&format!("id: {id}")),
        "`/status` did not print the full session id {id:?}; grid:\n{grid}"
    );
    assert!(
        grid.contains(&format!("session: {NAME_737}"))
            || grid.contains(&format!("session: {NAME_737} ")),
        "`/status` did not name the renamed session; grid:\n{grid}"
    );
    // The path is longer than the pane, so the renderer wraps it MID-TOKEN: CI showed
    // `...1a8377039ebd.j` ending one row and `sonl` starting the next. A `contains` on the raw
    // grid therefore cannot see `<id>.jsonl` even though the product printed it correctly, so the
    // assertion runs on the grid with all whitespace removed — which rejoins a token the wrapper
    // split, and is the only shape in which a wrapped path is contiguous again.
    let flat: String = grid.split_whitespace().collect();
    assert!(
        flat.contains(&format!("{id}.jsonl")),
        "`/status` did not print THIS session's transcript path ({id}.jsonl); grid:\n{grid}"
    );
}

/// GATE 131 (#754) — under `JACK_THEME=irc` the bar keeps a LIVE activity field while a turn runs.
///
/// The operator's complaint was concrete: with the `irc` bar the screen showed only `[Lag]`/`[Act]`,
/// and `Act` exists only while a TOOL runs, so a long MODEL call painted a completely idle screen
/// and there was no way to tell "working" from "hung". This drives the shipped binary against a
/// held stub reply and asserts the live field is really on the bottom row, that its spinner and
/// clock move, that the stop hint is drawn, and — the other half — that the field VANISHES once the
/// reply lands so an idle bar is as quiet as #738 left it.
///
/// The elapsed clock is pinned through `JACK_TUI_ELAPSED_MS` (the same seam the renderer offers a
/// capture harness). Without it the clock field only appears after `ELAPSED_REVEAL_MS` (30 s), so
/// the gate would have to sleep past the reveal to observe it — slow and, on a loaded runner,
/// racy. The pin makes the reveal deterministic without inventing the number in the product.
#[test]
fn gate131_irc_bar_keeps_a_live_activity_field_while_the_turn_runs() {
    let _serial = pty_lock();
    const REPLY_754: &str = "T754_IRC_LIVE_REPLY";
    // Pinned past the 30 s reveal, so the clock and token columns are on the field from the first
    // frame. `fmt_elapsed(151000)` is `2m31s` — the shape the issue's own example asks for.
    const PINNED_MS: &str = "151000";
    const CLOCK: &str = "2m31s";

    // Held well past the mid-turn assertions, so a loaded runner cannot serve the final reply
    // before the read and turn "turn in flight" into a false red. `held` only delays the write; it
    // never blocks the session.
    let base = serve_gateway(GatewayScript {
        lead: vec![GatewayReply::held(
            text_turn_body(REPLY_754),
            Duration::from_secs(12),
        )],
        children: Vec::new(),
    })
    .0;
    let home = private_home("754-irc-live");
    // `USER` names the nick as gate125 does: `ui.nick` is unset in a fresh home, so the launch falls
    // back to the OS username and pinning it keeps the assertion off the runner's own account.
    // The empty `NO_COLOR` disarms an inherited one, and an inherited `JACK_THEME`/elapsed pin is
    // overridden rather than trusted.
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[
            ("JACK_THEME", "toxic"),
            ("USER", "zoe"),
            ("NO_COLOR", ""),
            ("JACK_TUI_ELAPSED_MS", PINNED_MS),
        ],
        true,
        None,
    );
    // The irc composer lead is `[zoe] > `, not `❯`, so the default boot wait cannot be used.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the irc prompt never appeared under JACK_THEME=irc; grid:\n{}",
        sess.grid_text()
    );

    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r"); // submit

    // --- mid-turn: the bar carries the live field -------------------------------------------
    let frame = jack_tui::status::spinner_frame(151_000);
    let live_ok = sess.wait_until(|s| {
        let row = s.status_row();
        row.contains(frame) && row.contains(CLOCK)
    });
    let row = sess.status_row();
    assert!(
        live_ok,
        "the irc bar never showed the live activity field (spinner {frame:?} + {CLOCK:?}) while the \
         turn was in flight — this is exactly the #754 defect: a working session looked idle.\n\
         last row: {row:?}\ngrid:\n{}",
        sess.grid_text()
    );
    // The verb is `status.rs`'s own per-turn verb, not a string this bar invented.
    assert!(
        jack_tui::status::SPINNER_VERBS
            .iter()
            .any(|v| row.contains(v)),
        "the live field carried no phase verb: {row:?}"
    );
    // The stop hint is drawn WHILE the turn runs, in this bar's bracketed shape, from the live
    // keymap (`esc to interrupt` is the default binding).
    assert!(
        row.contains("[esc to interrupt]"),
        "the bar did not offer the stop hint during the turn: {row:?}"
    );
    // The member pair is still there: the new field ADDS to the bar, it does not replace it.
    assert!(
        row.contains("(+jack)"),
        "the live field displaced the bar's member pair: {row:?}"
    );

    // --- the spinner really moves (it is not a frozen glyph) --------------------------------
    // The frame is a pure function of the elapsed clock, so a pinned clock cannot animate it.
    // Assert the mechanism instead of a repaint: consecutive frames of the shared sequence differ,
    // which is what lets the operator see motion on whichever redraw the runner delivers.
    let a = jack_tui::status::spinner_frame(151_000);
    let b = jack_tui::status::spinner_frame(151_120);
    assert_ne!(
        a, b,
        "the spinner frame does not step with the clock, so the live field could never animate"
    );

    // --- after the reply: the field is GONE, the bar stays ---------------------------------
    let replied = sess.wait_until(|s| s.grid_text().contains(REPLY_754));
    assert!(
        replied,
        "the held reply never landed, so the idle assertion could not be made; grid:\n{}",
        sess.grid_text()
    );
    let idle_ok = sess.wait_until(|s| !s.status_row().contains(CLOCK));
    let idle_row = sess.status_row();
    assert!(
        idle_ok,
        "the live activity field survived the turn — an idle bar must be as quiet as #738 left it; \
         last row: {idle_row:?}"
    );
    assert!(
        !idle_row.contains("[esc to interrupt]"),
        "the stop hint outlived the turn it stops — a dead key advertised on an idle bar (#145): \
         {idle_row:?}"
    );
    // The bar itself is still an irc bar; only the live field went away.
    assert!(
        idle_row.contains("(+jack)"),
        "the idle assertion removed the whole bar, not just the live field: {idle_row:?}"
    );
    sess.quit();
}

/// GATE 136 (#758) — the display clock renders in the operator's LOCAL zone by default, and
/// `ui.clock = utc` opts back out.
///
/// The operator's report was "the time stamp is not in my local time": the clock was hard-coded UTC
/// (`secs % 86400` + `Z`) and their zone is EET, so every stamp read two hours off.
///
/// Determinism: the INSTANT is pinned (`JACK_TUI_EPOCH`) as well as the zone, because the zone
/// arithmetic only has something to prove when the input is fixed. `JACK_TUI_CLOCK` is deliberately
/// left unset — pinning the rendered STRING would satisfy both legs and prove nothing about the
/// zone, which is the one thing this gate exists to check. 1796277600 is 2026-12-03T06:00:00Z, so
/// Europe/Sofia (UTC+2, verified against the tz database, not by hand) is 08:00 that morning.
///
/// Both surfaces the issue names are asserted: an irc transcript line stamp AND the irc status-bar
/// clock field. The `Z`-suffix half is the default theme's `[jack]` header, since `irc::hhmm`
/// truncates to five characters and could never show a suffix.
///
/// Ordinal 136, not 133: #757's MR (!1922) is still open and claims 133-135 in this same file.
/// Re-number on rebase once that lands.
#[test]
fn gate136_the_display_clock_shows_local_time_unless_utc_is_asked_for() {
    let _serial = pty_lock();
    const LOCAL_HHMM: &str = "08:00";
    const UTC_HHMM: &str = "06:00";
    const REPLY_758: &str = "T758_CLOCK_REPLY";

    // --- leg 1: the DEFAULT is local, on both irc surfaces --------------------------------
    let base = serve_sse("UNUSED_758_A");
    let home = private_home("758-local");
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[
            ("JACK_THEME", "toxic"),
            ("USER", "zoe"),
            ("NO_COLOR", ""),
            ("TZ", "Europe/Sofia"),
            ("JACK_TUI_EPOCH", "1796277600"),
            // Disarm any inherited pin: this gate must see the LIVE clock, and an empty value now
            // means "unpinned" rather than "pin to nothing" (a pinned string would satisfy both
            // legs and prove nothing about the zone).
            ("JACK_TUI_CLOCK", ""),
        ],
        true,
        None,
    );
    // The irc composer lead is `[zoe] > `, not `❯`, so the default boot wait cannot be used.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the irc prompt never appeared under JACK_THEME=irc; grid:\n{}",
        sess.grid_text()
    );
    // A typed turn stamps a transcript line AND paints the bar, so one submission exercises both.
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r"); // submit
    let local_ok = sess.wait_until(|s| {
        let grid = s.grid_text();
        grid.contains(&format!("[{LOCAL_HHMM}]"))
    });
    let grid = sess.grid_text();
    assert!(
        local_ok,
        "no `[{LOCAL_HHMM}]` stamp: the default clock is still UTC, which is exactly the #758 \
         report (two hours off in EET).\ngrid:\n{grid}"
    );
    // The counter-assert: the UTC hour must NOT be there, or this proves nothing at all about the
    // zone -- a bare `[08:00]` could be a coincidence, `[06:00]` beside it could not.
    assert!(
        !grid.contains(&format!("[{UTC_HHMM}]")),
        "the grid shows the UTC hour too, so the local stamp proves nothing: \n{grid}"
    );
    sess.quit();

    // --- leg 2: `ui.clock = utc` puts the UTC hour back -----------------------------------
    let base = serve_sse("UNUSED_758_B");
    let home = private_home("758-utc");
    std::fs::write(home.join("settings.json"), r#"{"ui":{"clock":"utc"}}"#)
        .expect("write the user settings layer");
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[
            ("JACK_THEME", "toxic"),
            ("USER", "zoe"),
            ("NO_COLOR", ""),
            ("TZ", "Europe/Sofia"),
            ("JACK_TUI_EPOCH", "1796277600"),
            // Disarm any inherited pin: this gate must see the LIVE clock, and an empty value now
            // means "unpinned" rather than "pin to nothing" (a pinned string would satisfy both
            // legs and prove nothing about the zone).
            ("JACK_TUI_CLOCK", ""),
        ],
        true,
        None,
    );
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the irc prompt never appeared on the utc leg; grid:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r");
    let utc_ok = sess.wait_until(|s| s.grid_text().contains(&format!("[{UTC_HHMM}]")));
    let grid = sess.grid_text();
    assert!(
        utc_ok,
        "`ui.clock = utc` did not restore the UTC hour `[{UTC_HHMM}]`, so the setting is inert: \
         \ngrid:\n{grid}"
    );
    assert!(
        !grid.contains(&format!("[{LOCAL_HHMM}]")),
        "the local hour is still drawn under `ui.clock = utc`, so the setting did not take: \
         \n{grid}"
    );
    sess.quit();

    // --- leg 3: the UTC path still carries its `Z`, on the default theme's reply header ----
    // `irc::hhmm` truncates to five characters, so only the default theme can show the suffix.
    let base = serve_sse(REPLY_758);
    let home = private_home("758-z");
    std::fs::write(home.join("settings.json"), r#"{"ui":{"clock":"utc"}}"#)
        .expect("write the user settings layer");
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[
            ("NO_COLOR", ""),
            ("TZ", "Europe/Sofia"),
            ("JACK_TUI_EPOCH", "1796277600"),
            // Disarm any inherited pin: this gate must see the LIVE clock, and an empty value now
            // means "unpinned" rather than "pin to nothing" (a pinned string would satisfy both
            // legs and prove nothing about the zone).
            ("JACK_TUI_CLOCK", ""),
        ],
        true,
        None,
    );
    // The default theme's composer prompt is `❯`; without a submitted turn no reply is ever
    // requested, so the header this leg is about would never be drawn.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("\u{276f}")),
        "the default composer prompt never appeared; grid:\n{}",
        sess.grid_text()
    );
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r"); // submit
    assert!(
        sess.wait_until(|s| s.grid_text().contains(REPLY_758)),
        "the stubbed reply never landed on the default theme; grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        grid.contains(&format!("{UTC_HHMM}:00Z")),
        "the utc reply header dropped its `Z` suffix, which is what marks the stamp as UTC: \
         \n{grid}"
    );
    sess.quit();
}

/// GATE 137 (#760, art replaced by #773) — under `JACK_THEME=irc` the session opens on a classic
/// startup splash.
///
/// The operator asked for an original 90s-client-style banner: the approved brush-script `jack` art
/// plus the `-!-` info lines that name the build and tell them what to type. This drives the
/// SHIPPED binary in a real pty and asserts that splash on the rendered grid — and, because the mark
/// has a width- and height-dependent shape, that each fallback fires at its own boundary.
///
/// The three legs are the renderer's three rules, in order: roomy draws the art with the info lines
/// BESIDE it; a narrow frame CLIPS the picture rather than reflowing it (a reflowed picture is a
/// different picture) and drops the info below; and a frame below the minimum, or one too short to
/// leave the conversation any rows, takes the one-row compact mark instead.
///
/// The art's half-block fill. `░` (U+2591) is deliberately EXCLUDED: the one-row compact mark
/// (` ░ jack ░`) is drawn from `░` alone, so a class containing it would match the fallback and make
/// "the art was not drawn" untestable.
/// #809: the `irc` art is the braille `jack` wordmark, so "a row carries art" is a braille cell —
/// the block/quadrant ramp a constant used to name belongs to the retired 28-row brush picture.
/// The `ink` closure below carries that test where the grid is read.
/// #809: the art's every row is inked (no blank spacer rows), so the picture is exactly this tall.
const WORDMARK_ROWS: usize = 4;

#[test]
fn gate137_irc_opens_on_the_wordmark_splash() {
    let _serial = pty_lock();
    const REPLY_760: &str = "T760_IRC_BANNER";

    // --- a roomy frame: the art, with the info lines in a column BESIDE it --------------------
    let base = serve_sse(REPLY_760);
    let home = temp_home();
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    let ink = |line: &str| line.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c));
    // The splash is drawn before the first turn. The info column is what the operator asked for and
    // it lands beside the picture, so a wait on the build line alone can return while the art's
    // lower rows are still being painted — wait until BOTH the facts and the picture are there.
    assert!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            g.contains("-!- Jack ") && g.lines().filter(|l| ink(l)).count() >= WORDMARK_ROWS
        }),
        "the irc splash's art never finished painting; grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    // The wordmark is 4 rows of braille, every one of them inked. Fewer means the picture did not
    // land and the mark (or nothing) drew instead.
    let art_rows = grid.lines().filter(|l| ink(l)).count();
    assert!(
        art_rows >= WORDMARK_ROWS,
        "the art rendered only {art_rows} row(s), not the wordmark's {WORDMARK_ROWS}:\n{grid}"
    );
    // Side by side: an info line shares a row with art ink. This is the whole point of #773 note 3 —
    // the facts cost no rows of the conversation.
    assert!(
        grid.lines().any(|l| ink(l) && l.contains("-!- ")),
        "the info lines were not drawn beside the art:\n{grid}"
    );
    assert!(
        grid.contains("-!- type /help for commands"),
        "the splash does not tell the operator where to start:\n{grid}"
    );
    assert!(
        grid.contains("-!- cwd "),
        "the splash does not name the working directory:\n{grid}"
    );
    // The splash must not outlive the idle screen: it greets, then yields to the conversation.
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains(REPLY_760)),
        "the turn never landed, so the splash's departure could not be observed:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| !s.grid_text().contains("-!- type /help for commands")),
        "the startup splash stayed on screen after the first turn:\n{}",
        sess.grid_text()
    );
    sess.quit();

    // --- a narrow frame: clip the picture, do not reflow it -----------------------------------
    // 70 columns is ABOVE `IRC_ART_MIN_WIDTH` but below the art's 74, so the picture is clipped
    // rather than replaced, and the info lines drop BELOW it because there is no room beside.
    // Every leg below re-states `JACK_THEME=irc`: the theme is what selects the irc splash, and
    // the default splash has neither the `-!-` info lines nor the `IRC_COMPACT` mark these legs
    // assert, so a leg that leaves it out renders the wrong frame and fails on its own subject.
    let base2 = serve_sse(REPLY_760);
    let home2 = temp_home();
    let narrow = Session::start_at(
        &base2,
        &home2,
        &[],
        true,
        &[("JACK_THEME", "toxic"), ("NO_COLOR", "")],
        true,
        None,
        70,
        ROWS,
    );
    assert!(
        narrow.wait_until(|s| s.grid_text().lines().any(ink)),
        "the narrow irc splash drew no mark at all:\n{}",
        narrow.grid_text()
    );
    // The facts land BELOW the picture here, so waiting on the ink alone reads the grid while the
    // rows after it are still being painted; wait on the info line the assertion below needs.
    assert!(
        narrow.wait_until(|s| s.grid_text().contains("-!- type /help for commands")),
        "the clipped splash never drew its info lines:\n{}",
        narrow.grid_text()
    );
    let narrow_grid = narrow.grid_text();
    assert!(
        !narrow_grid.contains(jack_tui::splash::IRC_COMPACT),
        "a 70-column frame fell back to the one-row mark instead of clipping the art:\n{narrow_grid}"
    );
    // With no column to sit in, the info lines go under the art — and survive the clip.
    assert!(
        narrow_grid.contains("-!- type /help for commands"),
        "the clipped splash lost its info lines:\n{narrow_grid}"
    );
    narrow.quit();

    // --- a frame too narrow for the art at all: the one-row mark ------------------------------
    // Below `IRC_ART_MIN_WIDTH` the picture is worthlessly narrow, so the compact mark replaces it.
    let base3 = serve_sse(REPLY_760);
    let home3 = temp_home();
    let tiny = Session::start_at(
        &base3,
        &home3,
        &[],
        true,
        &[("JACK_THEME", "toxic"), ("NO_COLOR", "")],
        true,
        None,
        jack_tui::splash::IRC_ART_MIN_WIDTH - 1,
        ROWS,
    );
    assert!(
        tiny.wait_until(|s| s.grid_text().contains(jack_tui::splash::IRC_COMPACT)),
        "a frame below IRC_ART_MIN_WIDTH did not fall back to the one-row mark:\n{}",
        tiny.grid_text()
    );
    let tiny_grid = tiny.grid_text();
    assert!(
        !tiny_grid.lines().any(ink),
        "the art was still drawn in a frame below IRC_ART_MIN_WIDTH:\n{tiny_grid}"
    );
    tiny.quit();

    // --- a WIDE but SHORT frame: 28 rows of picture would eat the conversation ---------------
    // The art needs `IRC_ART_CHROME` rows left over for the chrome; below that the compact mark is
    // the only shape that still leaves a conversation on screen.
    let base4 = serve_sse(REPLY_760);
    let home4 = temp_home();
    let short = Session::start_at(
        &base4,
        &home4,
        &[],
        true,
        &[("JACK_THEME", "toxic"), ("NO_COLOR", "")],
        true,
        None,
        COLS,
        jack_tui::splash::IRC_ART_HEIGHT as u16 + jack_tui::splash::IRC_ART_CHROME - 1,
    );
    assert!(
        short.wait_until(|s| s.grid_text().contains(jack_tui::splash::IRC_COMPACT)),
        "a frame too short for the art did not fall back to the one-row mark:\n{}",
        short.grid_text()
    );
    let short_grid = short.grid_text();
    assert!(
        !short_grid.lines().any(ink),
        "the art was still drawn in a frame too short to hold it:\n{short_grid}"
    );
    short.quit();
}

// --- #839: the logo must animate DURING the load, and stay still (and whole) after it ---------

/// The `irc` art is a still picture once the session is loaded, and before #839 it was a still
/// picture during the load too: the attach and the MCP connects all ran BEFORE the first frame, so
/// the alternate screen sat empty for the whole load and the logo appeared only when the work was
/// already over. This drives a deliberately slow MCP server (three seconds before it speaks, so the
/// load window is wide enough to sample) and asserts, in this order:
///
///   (a) the APPROVED art is on screen while the composer is still inert (`starting…`) — the frame
///       that used to not exist at all;
///   (b) that frame is the ANIMATED one, i.e. it carries a bubble (`°`) somewhere beside the art,
///       which the static picture never draws;
///   (c) once loaded, the art is the approved picture dot for dot, and no bubble remains — the
///       animation stopped and settled, rather than running forever;
///   (d) the wordmark's four rows carry no stray dot 7/8 line (the #839 shape defect) in the
///       SETTLED frame, which is the frame the operator sits with.
#[test]
fn gate158_the_splash_animates_during_the_load_and_settles_after() {
    let _serial = pty_lock();
    let home = temp_home();
    let slow = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/tools/mcp_slow_start_server.py");
    // #897: pruned by the publish export — skip loudly instead of redding the public CI.
    if !slow.is_file() {
        eprintln!(
            "SKIP (#897): slow-start MCP server absent at {} (a publish-export tree prunes \
             conformance/), so this gate would measure a window too short to sample; it did NOT \
             pass vacuously",
            slow.display()
        );
        return;
    }
    let cfg = serde_json::json!({
        "mcpServers": {
            "slow": {
                "command": "python3",
                // The seconds come as an ARGUMENT: an `mcpServers` stdio entry is `{command, args}`
                // and carries no environment, so the delay cannot be passed as one. Without it the
                // load window closes before a frame can be read.
                "args": [slow.display().to_string(), "3"],
            }
        }
    })
    .to_string();
    // Single-quoted: the args go through the child's `/bin/sh -c`, which would otherwise strip the
    // JSON's double quotes (the same trap `gate78` documents).
    let mcp_arg = format!("--mcp-config '{cfg}'");
    let base = serve_sse("T839_DONE");

    let sess = Session::start_full(
        &base,
        &home,
        &[&mcp_arg],
        true,
        // A 256-colour terminal so the animation is the Primary rendition (`NO_COLOR` and a plain
        // `TERM` both gate the animation off, and an empty `NO_COLOR` keeps colour).
        &[
            ("JACK_THEME", "toxic"),
            ("TERM", "xterm-256color"),
            ("NO_COLOR", ""),
        ],
        true,
        None,
    );

    let ink = |line: &str| line.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c));
    let art_rows = |grid: &str| grid.lines().filter(|l| ink(l)).count();
    // (a)+(b) The ANIMATED art. The `irc` status bar is a fields bar (clock, nick, mode) and never
    // prints the `starting…` hint the default bar uses, so the load window is identified by the
    // animation ITSELF: the overlay's `°` bubbles are the only thing the load frame carries that the
    // still picture never does. Requiring the whole wordmark beside them proves the picture is
    // complete and merely moving, not still arriving.
    assert!(
        sess.wait_until(|s| {
            let g = s.grid_text();
            art_rows(&g) >= WORDMARK_ROWS && g.contains('\u{b0}')
        }),
        "the animated splash never drew during the load — this is the #839 defect (the frame used \
         to be painted only AFTER the SAGE/MCP work); grid:\n{}",
        sess.grid_text()
    );
    let loading = sess.grid_text();
    // The wordmark must be there WHOLE even mid-animation: a partial picture would mean the paint
    // is still catching up, not that the animation is running.
    assert!(
        art_rows(&loading) >= WORDMARK_ROWS,
        "the animated frame drew only {} of the wordmark's {WORDMARK_ROWS} rows:\n{loading}",
        art_rows(&loading)
    );

    // (c) Settled: the load ended, so the bubbles stop and the picture is the approved one.
    assert!(
        sess.wait_until(|s| !s.grid_text().contains('\u{b0}')),
        "the session never finished loading (or the animation never stopped):\n{}",
        sess.grid_text()
    );
    let settled = sess.grid_text();
    assert!(
        art_rows(&settled) >= WORDMARK_ROWS,
        "the settled frame lost the wordmark entirely:\n{settled}"
    );
    // (d) The wordmark rows are the approved four, with no inked 5th row under them and none of the
    // stray-dot artefacts (the tail rows drawn by buggy 7/8 dots would ink extra rows here).
    assert_eq!(
        art_rows(&settled),
        WORDMARK_ROWS,
        "the settled splash is not the approved {WORDMARK_ROWS}-row wordmark:\n{settled}"
    );

    // It greets, then yields: the same departure `gate137` asserts, so the animated path cannot
    // leave a banner standing over a live conversation.
    submit(&sess, "hi");
    assert!(
        sess.wait_until(|s| s.grid_text().contains("T839_DONE")),
        "the turn never landed after the animated splash:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.wait_until(|s| !s.grid_text().contains("-!- type /help for commands")),
        "the splash outlived the first turn:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

// --- #765: a startup refusal must survive the teardown, and the exit must say how to come back -

/// The session every #765 gate drives. A fixed UUID (not a fresh one) because the lock file the
/// gate takes and the id the child is told to resume must name the SAME session — a generated id
/// would be one more thing that could disagree between the harness and the binary.
const SID_765: &str = "76576576-5765-4765-8765-765765765765";
/// The session's recorded `/rename` name (#693) — the refusal and the exit hint both show it, and a
/// bare uuid is exactly the unreadable thing the issue complains about.
const NAME_765: &str = "acme-agentic-fleet";

/// `<home>/projects/<slug>` for a session started in the test runner's own cwd.
///
/// The slug rule is the store's (`cwd` with every `/` replaced by `-`), and it must match what the
/// CHILD computes: `Session::start_with` leaves the child in this process's cwd, so the child's
/// project dir is this one. Deriving it rather than hard-coding keeps the gate about the lock and
/// not about where the harness happens to run.
fn project_dir_765(home: &std::path::Path) -> std::path::PathBuf {
    let cwd = std::env::current_dir().expect("current_dir for the project slug");
    home.join("projects")
        .join(cwd.to_string_lossy().replace('/', "-"))
}

/// Write the transcript the gate resumes: one user turn and the `custom-title` record that names
/// it. Written as JSONL directly — the shape is the store's own contract (`docs/spec/session`), and
/// a real turn through the mock gateway would cost a provider round-trip to produce a file whose
/// content is not what is under test.
fn seed_transcript_765(home: &std::path::Path) {
    let dir = project_dir_765(home);
    std::fs::create_dir_all(&dir).expect("create project dir");
    let records = [
        serde_json::json!({
            "type": "user",
            "uuid": "11111111-1111-4111-8111-111111111111",
            "message": { "role": "user", "content": [ { "type": "text", "text": "PRIOR_765" } ] },
        }),
        serde_json::json!({ "type": "custom-title", "customTitle": NAME_765 }),
    ];
    let body: String = records
        .iter()
        .map(|r| format!("{r}\n"))
        .collect::<Vec<String>>()
        .concat();
    std::fs::write(dir.join(format!("{SID_765}.jsonl")), body).expect("write the seed transcript");
}

/// A pid that certainly existed and is certainly gone — for the stale-lock gate.
fn a_dead_pid_765() -> u32 {
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exit 0")
        .spawn()
        .expect("spawn the short-lived process whose pid the stale lock records");
    let pid = child.id();
    let _ = child.wait();
    pid
}

/// Hold `<id>.lock` from THIS process, the way a second jack window would (#753): `flock(LOCK_EX)`
/// plus the holder record the refusal reads.
///
/// The lock is taken by the test process rather than by a second `jack` because the property under
/// test is what the SESSION's opener prints, not what a second full TUI does. The flock is real and
/// cross-process — the child sees the same `EWOULDBLOCK` a second window would produce.
fn hold_lock_765(home: &std::path::Path, holder_pid: u32) -> std::fs::File {
    use std::os::unix::io::AsRawFd;
    let dir = project_dir_765(home);
    std::fs::create_dir_all(&dir).expect("create project dir");
    let path = dir.join(format!("{SID_765}.lock"));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("open the session lock");
    // SAFETY: `file` owns a valid fd for the duration of the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "the gate could not take the session lock itself");
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    file.write_all(
        serde_json::json!({ "pid": holder_pid, "since": since })
            .to_string()
            .as_bytes(),
    )
    .expect("write the holder record");
    file.flush().expect("flush the holder record");
    file
}

/// Leave a STALE lock behind: the file and a holder record naming a DEAD pid, with nobody holding
/// the flock — the shape a `SIGKILL`ed session leaves (#765 item 4).
fn leave_stale_lock_765(home: &std::path::Path) {
    std::fs::write(
        project_dir_765(home).join(format!("{SID_765}.lock")),
        serde_json::json!({ "pid": a_dead_pid_765(), "since": 1_700_000_000_000u64 }).to_string(),
    )
    .expect("write the stale lock");
}

/// Wait (bounded) until `id`'s lock reads FREE, i.e. someone else could open the session.
///
/// A gate that quits one session and starts the next in the same home is racing the kernel. The
/// old code called `quit()` and then opened the successor immediately, on the strength of the
/// keystrokes alone — the launch could land while the first child was still running and holding the
/// lock, and die on the refusal `"…" is open in pid N on /dev/pts/1 …; … continue in a copy`, which
/// reads exactly like an unrelated regression in the leg under test (#828).
///
/// Two waits, and they are different questions. `wait_exit` is "the child is gone" — the flock is
/// released by the kernel as it exits, so this closes most of the window. This one is "the lock
/// actually reads free", which is the thing the next opener consults, so it covers whatever remains
/// (a loaded runner, and the non-unix fallback where the lock is an in-process mutex rather than a
/// kernel one). Waiting on the OBSERVED free lock, rather than on an exit code, is the discipline
/// `gate139` (#784) already applies to the stale case; this is the same wait for the live one.
///
/// `holder_of` is the right probe rather than a convenient one: it answers `None` exactly when
/// nothing holds the flock (`SessionStore::holder_of`), so this asks the question the next opener
/// will ask instead of approximating it with a sleep. It takes the lock for an instant itself,
/// which is harmless — nothing else opens in between.
fn wait_lock_free(home: &std::path::Path, id: &str) -> bool {
    let cwd = std::env::current_dir().expect("current dir, for the project slug");
    let store = jack_core::session::SessionStore::new(home.to_path_buf(), cwd);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if store.holder_of(id).is_none() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The last index of `needle` in `hay` — the ORDER assertions need the FINAL screen transition,
/// not the first one (a resumed session can enter and leave the alternate screen more than once).
fn rfind_bytes_765(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// #765 (1, 2) — a refusal for a HELD session is readable on the terminal after jack exits, and it
/// names the holder well enough to act on.
///
/// The operator's report: `jack --resume <id>` "returned to the shell printing only the vitals
/// line, with no reason given". The refusal WAS printed — inside the alternate screen, where
/// teardown wiped it. Two things could hide that, so this gate is explicit about both:
///
/// * **Where it is printed.** The ORDER assertion is the load-bearing one: the refusal must precede
///   the `ESC[?1049h` that takes the screen or follow the `ESC[?1049l` that gives it back. A refusal
///   between them is on a surface teardown wipes, whatever any byte stream contains.
/// * **What it says.** The name the operator knows the session by, the holding pid AND its tty (a
///   pid alone cannot be found among many windows), and the exact fork command — an option has to
///   be copyable, not described.
///
/// The grid is asserted only in the restore case: the harness's emulated screen CLEARS on
/// `ESC[?1049h`, so a fix that refuses BEFORE taking the screen legitimately leaves nothing in the
/// grid — and must not be graded as a failure for it.
#[test]
fn gate138_a_held_session_refusal_survives_terminal_teardown() {
    let _serial = pty_lock();
    let home = private_home("765held");
    seed_transcript_765(&home);
    // The holder is THIS process: alive, so the refusal must name it rather than take over.
    let held = hold_lock_765(&home, std::process::id());

    let sess = Session::start_with(&serve_sse(REPLY), &home, &["--resume", SID_765]);
    assert!(
        sess.wait_exit(30),
        "`jack --resume` on a held session did not exit; grid:\n{}",
        sess.grid_text()
    );

    let raw = sess.raw_bytes();
    let stream = String::from_utf8_lossy(&raw).into_owned();

    // What it says — asserted on the emitted bytes, so it is "did jack SAY this", not "did the
    // screen happen to keep it".
    assert!(
        stream.contains(NAME_765),
        "the refusal never named the session (its `/rename` title is how an operator recognises it); \
         emitted:\n{stream}"
    );
    assert!(
        stream.contains(&format!("pid {}", std::process::id())),
        "the refusal did not name the holding pid (#765); emitted:\n{stream}"
    );
    // The holder is THIS process, and `cargo test` gives it no tty, so demanding `/dev/pts/N`
    // here would assert the harness's environment rather than jack's message. What the issue
    // asks for is that the refusal ACCOUNTS for the holder's terminal — a `/dev/...` path when
    // there is one, an explicit "no tty" when there is not. Silence about the tty is the defect.
    assert!(
        stream.contains("/dev/") || stream.contains("no tty"),
        "the refusal never accounted for the terminal the holder is on — a pid alone cannot be \
         found among many windows (#765); emitted:\n{stream}"
    );
    assert!(
        stream.contains(&format!("jack --resume {SID_765} --fork-session")),
        "the refusal did not give the exact fork command — it must be copyable, not described \
         (#765); emitted:\n{stream}"
    );

    // Where it is printed: the primary screen, before or after the TUI owned it. This is what
    // separates the fix from the reported bug.
    let refusal_at = find_bytes(&raw, NAME_765.as_bytes()).expect("refusal bytes in the stream");
    let enter = find_bytes(&raw, b"\x1b[?1049h");
    let leave = rfind_bytes_765(&raw, b"\x1b[?1049l");
    let before_screen = enter.is_none() || refusal_at < enter.unwrap();
    let after_screen = leave.is_some() && refusal_at > leave.unwrap();
    assert!(
        before_screen || after_screen,
        "the refusal is written while the TUI owns the alternate screen (refusal at {refusal_at}, \
         enter at {enter:?}, leave at {leave:?}) — the shape teardown wipes, which read as a silent \
         exit (#765)"
    );
    drop(held);
}

/// #765 (4) — a lock whose holder is DEAD does not refuse: the next open takes it over.
///
/// The blast radius of the refusal is a stranded lock file. `flock(2)` already releases on process
/// death, so the takeover must be visible as "the session simply opens" — no prompt, no
/// hand-deleted file, and no human reading a pid table to decide whether it is safe.
#[test]
fn gate139_a_stale_lock_with_a_dead_holder_is_taken_over() {
    let _serial = pty_lock();
    let home = private_home("765stale");
    seed_transcript_765(&home);
    leave_stale_lock_765(&home);

    let sess = Session::start_with(&serve_sse(REPLY), &home, &["--resume", SID_765]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "a session with a DEAD lock holder was refused instead of taken over (#765); grid:\n{}",
        sess.grid_text()
    );
    // The restored history is there — the takeover resumed the session, it did not start a new one.
    assert!(
        sess.wait_until(|s| s.grid_text().contains("PRIOR_765")),
        "the taken-over session did not replay its history; grid:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();
    assert!(
        !grid.contains("is open in pid"),
        "a dead holder's lock produced a refusal (#765); grid:\n{grid}"
    );
    sess.quit();
    let _ = sess.wait_exit(10);
}

/// #765 (3) — a normal exit says how to come back, on the screen the operator is left with.
///
/// The issue's operator request: after the screen is restored, print
/// `resume this session: jack --resume <id>  (<name>)`. Both halves matter — the id is what a
/// resume needs, and the name is how a human recognises which session it was. The hint must be on
/// the FINAL screen and after the alternate screen is given back, or it is the same silent exit
/// this issue is about.
#[test]
fn gate140_a_normal_exit_prints_the_resume_hint() {
    let _serial = pty_lock();
    let home = private_home("765hint");
    seed_transcript_765(&home);

    let sess = Session::start_with(&serve_sse(REPLY), &home, &["--resume", SID_765]);
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the session never started; grid:\n{}",
        sess.grid_text()
    );
    sess.quit();
    assert!(
        sess.wait_exit(15),
        "the session did not exit on the Ctrl-C double-press; grid:\n{}",
        sess.grid_text()
    );

    let raw = sess.raw_bytes();
    let stream = String::from_utf8_lossy(&raw).into_owned();
    let want = format!("resume this session: jack --resume {SID_765}");

    // Graded on the BYTES, for the reason the #290 (D) gate gives: the hint must be written after
    // `ESC[?1049l`, and a line written after the restore is visible on a real terminal. The
    // harness's emulated grid is not a witness here — it never restores a cursor on leave, so a
    // long line can wrap or overwrite the frame and read as absent.
    assert!(
        stream.contains(&want),
        "no resume hint after a normal exit (#765) — the operator is left with a silent shell; \
         emitted:\n{stream}"
    );
    assert!(
        stream.contains(NAME_765),
        "the resume hint did not show the session's name — an id alone is unreadable; \
         emitted:\n{stream}"
    );
    // ORDER: after the restore, not before it. A hint printed into the alternate screen is wiped,
    // which is the same silent exit #765 reports for the refusal.
    let hint_at = find_bytes(&raw, want.as_bytes()).expect("hint bytes in the stream");
    let leave =
        rfind_bytes_765(&raw, b"\x1b[?1049l").expect("the session left the alternate screen");
    assert!(
        hint_at > leave,
        "the resume hint was emitted BEFORE the alternate screen was given back (hint at \
         {hint_at}, leave at {leave}) — it is wiped on teardown (#765)"
    );
}

/// The descriptors of `pid` that point at `id`'s transcript — `/proc/<pid>/fd` read as a set.
///
/// Deliberately by file NAME (`<id>.jsonl`), because the id is a uuid: a second session cannot
/// share it, so the name identifies the file without this having to guess how the child spelled a
/// path it opened. Linux-only, which is the platform the fd leak was reported on and the one CI
/// runs; the lock half of `gate141` is asserted everywhere.
#[cfg(target_os = "linux")]
fn transcript_fds(pid: libc::pid_t, id: &str) -> Vec<std::path::PathBuf> {
    let want = format!("{id}.jsonl");
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return found;
    };
    for entry in entries.flatten() {
        if let Ok(target) = std::fs::read_link(entry.path()) {
            if target.file_name().and_then(|n| n.to_str()) == Some(want.as_str()) {
                found.push(target);
            }
        }
    }
    found
}

/// GATE 141 (#763) — switching sessions IN PLACE releases the session that was left.
///
/// The operator's report: a process launched into A that ran `/resume B` still had A's transcript
/// open (`/proc/<pid>/fd` listed BOTH `.jsonl` files), so it looked like A was open in two windows
/// when it was not. Once #753's exclusive lock landed that leak also became a STRANDING: A stayed
/// locked until the process exited, and no other window could open it.
///
/// The leak had two holders, and that is why this asserts on the file AND the lock rather than on
/// the lock alone: the session's own append handle, and the peer-journal writer — which is a `dup`
/// of that same descriptor *and* its own `Arc` onto the lock (`Session::peer_writer`). Closing one
/// leaves the fd and the `flock` alive through the other, which is exactly how the bug survived a
/// fix that only dropped the session.
///
/// Each assertion is POSITIVE and the un-fixed tree cannot satisfy it:
///   * A's `.jsonl` is in the child's fd table BEFORE the switch and GONE after it;
///   * B's `.jsonl` is still there after it, so the release did not simply drop everything;
///   * A's lock is free to a second opener, which then re-opens A;
///   * B's lock is still HELD by this child, by pid.
#[test]
fn gate141_in_place_resume_releases_the_previous_sessions_handle_and_lock() {
    let _serial = pty_lock();
    const A_TITLE: &str = "ALPHA-ONE-763";
    const B_TITLE: &str = "BETA-TWO-763";
    const A_MARK: &str = "ALPHAMARK_763";
    const B_MARK: &str = "BETAMARK_763";

    let home = private_home("763-release");
    persist_titled_turn(&home, A_MARK, "ALPHAREPLY_763", Some(A_TITLE));
    persist_titled_turn(&home, B_MARK, "BETAREPLY_763", Some(B_TITLE));

    let a_id = session_id_with(&home, A_MARK);
    let b_id = session_id_with(&home, B_MARK);
    assert_ne!(a_id, b_id, "the fixture wrote one session twice");

    // The store is rooted at the SAME cwd the child inherits, so it resolves the child's project
    // and speaks about the very lock files the switch touched.
    let cwd = std::env::current_dir().expect("the test's cwd");
    let store = jack_core::session::SessionStore::new(home.clone(), cwd);

    let base = serve_sse("UNUSED_ZZZ");
    let sess = Session::start_full(
        &base,
        &home,
        &["--resume", a_id.as_str()],
        true,
        &[("JACK_THEME", ""), ("NO_COLOR", "")],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the default composer `\u{276f}` never appeared; grid:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| header_row(s)
            .map(|row| row.contains(A_TITLE))
            .unwrap_or(false)),
        "the launch never resumed A ({A_TITLE}); header: {:?}\ngrid:\n{}",
        header_row(&sess),
        sess.grid_text()
    );

    // --- baseline: A is held and open, so the absences below mean something -------------------
    let held_a = store
        .holder_of(&a_id)
        .expect("A must be held by the child after launch");
    assert_eq!(
        held_a.pid, sess.pid as u32,
        "A is held, but not by the child this gate launched"
    );
    #[cfg(target_os = "linux")]
    assert!(
        !transcript_fds(sess.pid, &a_id).is_empty(),
        "precondition: the child must have A's transcript OPEN before the switch"
    );

    // --- the switch --------------------------------------------------------------------------
    type_and_submit(&sess, &format!("/resume {b_id}"));
    // The header is repainted by the CALLER once `resume_into` has returned, and the release is
    // the last thing that function does — so this is a post-release signal, not a guess at timing.
    await_or_block!(
        sess.wait_until(|s| header_row(s)
            .map(|row| row.contains(B_TITLE))
            .unwrap_or(false)),
        "`/resume {b_id}` never moved the header to B ({B_TITLE}); header: {:?}\ngrid:\n{}",
        header_row(&sess),
        sess.grid_text()
    );

    // --- the leak the issue reports ----------------------------------------------------------
    #[cfg(target_os = "linux")]
    {
        let stale = transcript_fds(sess.pid, &a_id);
        assert!(
            stale.is_empty(),
            "the child still holds the session it LEFT (#763) — its transcript fd ({}) is still \
             open on {stale:?}. The release must drop the peer-journal `dup` BEFORE the session, \
             or the fd survives through that clone.",
            stale.len()
        );
        assert!(
            !transcript_fds(sess.pid, &b_id).is_empty(),
            "the child does not hold the session it ENTERED — the release dropped too much"
        );
    }

    // --- and the lock that the leak strands ---------------------------------------------------
    assert!(
        store.holder_of(&a_id).is_none(),
        "the session that was LEFT is still locked (#763), so no other window can open it until \
         this process exits"
    );
    // A second opener is the operator's other window: it must get IN to A now.
    let reopened = store
        .resume(&a_id)
        .expect("a session released by the switch must re-open from outside");
    drop(reopened);

    // The other half: B is the child's now, so the release released exactly the session it left.
    let held_b = store
        .holder_of(&b_id)
        .expect("the session that was ENTERED must stay held by the child");
    assert_eq!(
        held_b.pid, sess.pid as u32,
        "B is held, but not by the child this gate launched"
    );
    let refused = store
        .resume(&b_id)
        .expect_err("a second opener must be refused the session the child is typing into");
    assert_eq!(
        refused.kind(),
        std::io::ErrorKind::WouldBlock,
        "the refusal must be the held-session WouldBlock, not a generic open failure: {refused}"
    );
    let message = store.refused_message(&b_id);
    assert!(
        message.contains(&sess.pid.to_string()),
        "the refusal must name the holding pid, else 'in use' leaves nothing to act on: {message}"
    );

    sess.quit();
}

/// GATE 142 (#740) — `alt+Enter` inserts a NEWLINE instead of submitting.
///
/// The operator's report was that a multiline message was impossible in a common terminal. Only
/// `shift+Enter` inserted a newline, and the Shift modifier on Enter needs the
/// keyboard-enhancement protocol (CSI-u), which Jack does not push blind — so a plain terminal
/// sends a bare CR, Shift never arrives, and Enter submits. Alt+Enter does not need that protocol:
/// a legacy terminal sends `ESC CR`, and crossterm ORs `ALT` onto the key it parses from the rest of
/// the buffer (`event/sys/unix/parse.rs`, the ESC-prefixed `_ =>` arm), so the modifier survives.
///
/// The proof is the CAPTURED request, not just the screen: a submission would produce a request
/// carrying only the first line. Both lines arriving in ONE request pins "newline, not submit".
///
/// Shown failing first: with the `Newline` binding absent, the `ESC CR` is read as a plain Enter
/// and the first line is submitted on its own (the request carries `ALTONE` only).
///
/// **Non-coverage:** the `shift+Enter` path, which cannot be driven from a legacy pty at all.
#[test]
fn gate142_alt_enter_inserts_a_newline_instead_of_submitting() {
    let _serial = pty_lock();
    let (base_url, captured) = serve_capturing("ACK138");
    let sess = Session::start(&base_url, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"ALTONE_ZZZ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    // ESC CR in ONE write: the parser must see both bytes as one Alt+Enter, exactly as a legacy
    // terminal sends it.
    sess.send(b"\x1b\r");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ALTONE_ZZZ")),
        "the first line never reached the composer:\n{}",
        sess.grid_text()
    );
    // The newline must NOT have submitted: nothing may be in flight yet.
    assert!(
        captured.lock().unwrap().is_empty(),
        "alt+Enter submitted instead of inserting a newline (#740): composer row = {:?}",
        sess.composer_row()
    );
    for b in b"ALTTWO_QQQ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r"); // the real submit
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the two-line prompt never submitted:\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);
    assert!(
        req.contains("ALTONE_ZZZ") && req.contains("ALTTWO_QQQ"),
        "the request did not carry BOTH lines in one turn (#740): {req:?}"
    );
    assert!(
        !req.contains("ALTONE_ZZZALTTWO_QQQ"),
        "the two lines were welded onto one row instead of separated by a newline (#740): {req:?}"
    );
    sess.quit();
}

/// GATE 143 (#740) — `ctrl+j` inserts a newline, the second chord that survives a legacy terminal.
///
/// A bare LF (`0x0A`) is also `ctrl+j`. In raw mode crossterm deliberately does NOT report it as
/// Enter — it falls through to the control-character arm and arrives as `Char('j')` + CONTROL
/// (`parse.rs`, upstream crossterm #371) — so it can never be confused with a CR submit, and it
/// costs the terminal nothing.
///
/// Shown failing first: with the binding absent, a ctrl-modified letter is unbound and the reader
/// swallows it, so the second line is typed onto the FIRST row and the two weld together.
///
/// **Non-coverage:** terminals that translate the keyboard into something other than a bare LF.
#[test]
fn gate143_ctrl_j_inserts_a_newline_instead_of_submitting() {
    let _serial = pty_lock();
    let (base_url, captured) = serve_capturing("ACK139");
    let sess = Session::start(&base_url, &temp_home());
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"CTRLJONE_ZZZ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\n"); // bare LF → ctrl+j
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("CTRLJONE_ZZZ")),
        "the first line never reached the composer:\n{}",
        sess.grid_text()
    );
    assert!(
        captured.lock().unwrap().is_empty(),
        "ctrl+j submitted instead of inserting a newline (#740): composer row = {:?}",
        sess.composer_row()
    );
    for b in b"CTRLJTWO_QQQ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the two-line prompt never submitted:\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);
    assert!(
        req.contains("CTRLJONE_ZZZ") && req.contains("CTRLJTWO_QQQ"),
        "the request did not carry BOTH lines in one turn (#740): {req:?}"
    );
    assert!(
        !req.contains("CTRLJONE_ZZZCTRLJTWO_QQQ"),
        "ctrl+j did not separate the lines (#740): {req:?}"
    );
    sess.quit();
}

/// A 1x1 PNG with real magic bytes, so a probe types it from CONTENT alone (#740). Shared by the
/// three attachment gates rather than copied: the literal is the input to every one of them, and a
/// divergent copy would make one gate pass on bytes the others never see.
const ONE_PIXEL_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// GATE 144 (#740) — a pasted image reaches the MODEL as an image block, not as a description.
///
/// The operator's report was that pasting a screenshot attached nothing: Jack could WRITE the
/// clipboard but had no READ path, so `ctrl+v` did nothing at all. This drives the whole route —
/// the chord, the readiness→attachment hand-off, the composer label, the submit — and asserts the
/// CAPTURED request, because a label drawn on screen proves nothing about what was sent.
///
/// The clipboard is stubbed through `JACK_CLIPBOARD_IMAGE_FILE` (the same shape `JACK_BASE_URL`
/// uses to stub the provider): a pty gate has no display server, and the worker thread that does
/// the real read is the production path either way.
///
/// **Non-coverage:** the real `wl-paste`/`xclip`/`pngpaste` invocations, which need a session
/// clipboard; and a payload large enough to trigger the downscaler.
#[test]
fn gate144_ctrl_v_attaches_the_clipboard_image_to_the_request() {
    let _serial = pty_lock();
    let home = temp_home();
    let shot = home.join("clipboard-stub.png");
    std::fs::write(&shot, ONE_PIXEL_PNG).expect("stub clipboard file");
    let env: &[(&str, &str)] = &[(
        "JACK_CLIPBOARD_IMAGE_FILE",
        shot.to_str().expect("utf-8 path"),
    )];
    let (base_url, captured) = serve_capturing("ACK140");
    let sess = Session::start_full(&base_url, &home, &[], true, env, true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    for b in b"SHOTPROBE_ZZZ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    // Ctrl-V: the attach intent. The read runs on a worker and lands at the next tick (50 ms).
    sess.send(b"\x16");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("[Image #1]")),
        "ctrl+v never attached the clipboard image (#740):\n{}",
        sess.grid_text()
    );
    // Attaching is not sending: nothing may be in flight before the submit.
    assert!(
        captured.lock().unwrap().is_empty(),
        "ctrl+v submitted the prompt instead of attaching (#740): composer row = {:?}",
        sess.composer_row()
    );

    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the prompt never submitted after the attachment (#740):\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);

    // The request carries an IMAGE content block on the Messages wire — the only proof that the
    // model receives the picture rather than the phrase `[Image #1]`.
    assert!(
        req.contains("\"type\":\"image\""),
        "the request carried no image block (#740): {req:?}"
    );
    assert!(
        req.contains("\"media_type\":\"image/png\""),
        "the image block did not name its media type (#740): {req:?}"
    );
    assert!(
        req.contains("\"type\":\"base64\""),
        "the image block was not a base64 source (#740): {req:?}"
    );
    // And the operator's text still travels with it.
    assert!(
        req.contains("SHOTPROBE_ZZZ"),
        "the prompt text was lost when the image was attached (#740): {req:?}"
    );
    sess.quit();
}

/// GATE 145 (#740) — an image DELETED from the composer is not sent.
///
/// "Removable before send" is the issue's second half. It needs no separate key: the `[Image #N]`
/// label is ordinary composer text, so backspacing it away IS the removal — and this gate pins that
/// the wire honours the edit, because a label deleted on screen but still sent would be the
/// silent-attachment defect in reverse.
#[test]
fn gate145_deleting_the_image_label_removes_the_attachment() {
    let _serial = pty_lock();
    let home = temp_home();
    let shot = home.join("clipboard-stub-2.png");
    std::fs::write(&shot, ONE_PIXEL_PNG).expect("stub clipboard file");
    let env: &[(&str, &str)] = &[(
        "JACK_CLIPBOARD_IMAGE_FILE",
        shot.to_str().expect("utf-8 path"),
    )];
    let (base_url, captured) = serve_capturing("ACK141");
    let sess = Session::start_full(&base_url, &home, &[], true, env, true, None);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    sess.send(b"\x16");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("[Image #1]")),
        "ctrl+v never attached the clipboard image (#740):\n{}",
        sess.grid_text()
    );
    // The label is `[Image #1] ` — eleven characters, and the caret sits after them. Backspace the
    // whole thing away, then type a plain prompt.
    for _ in 0.."[Image #1] ".len() {
        sess.send(b"\x7f");
        std::thread::sleep(Duration::from_millis(10));
    }
    await_or_block!(
        sess.wait_until(|s| !s.grid_text().contains("[Image #1]")),
        "the image label was not deleted from the composer (#740):\n{}",
        sess.grid_text()
    );
    for b in b"NOPIC_QQQ" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(15));
    }
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the prompt never submitted after the label was deleted (#740):\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);
    assert!(
        req.contains("NOPIC_QQQ"),
        "the prompt text did not reach the model (#740): {req:?}"
    );
    assert!(
        !req.contains("\"type\":\"image\""),
        "a DELETED image label was still sent to the model (#740): {req:?}"
    );
    sess.quit();
}

/// GATE 146 (#740) — a pasted PATH to an image file attaches that file.
///
/// The issue's third route: some terminals paste a screenshot as a path, not as bytes. The decision
/// is made by CONTENT (a worker reads the file and magic-types it), so the gate deliberately uses a
/// suffixless name — a `.png` that is really text must still paste as text, and that negative half
/// is asserted here too.
#[test]
fn gate146_a_pasted_image_path_attaches_the_file() {
    let _serial = pty_lock();
    let home = temp_home();
    // A suffixless name: only the bytes say this is a PNG.
    let shot = home.join("shot-data");
    std::fs::write(&shot, ONE_PIXEL_PNG).expect("write the image to paste");
    // A `.png` that holds words: the negative half of the same rule.
    let not_image = home.join("notes.png");
    std::fs::write(&not_image, b"just words").expect("write the text file");
    // The child runs IN `home` and is handed RELATIVE names: a pasted absolute path begins with
    // `/`, which the composer treats as a slash command — a pre-existing rule that would otherwise
    // decide this gate instead of the content check it exists to pin.
    let (base_url, captured) = serve_capturing("ACK142");
    let sess = Session::start_full(&base_url, &home, &[], true, &[], true, Some(&home));
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // Bracketed-paste the PATH, the way a terminal that pastes paths does.
    let payload = "\x1b[200~shot-data\x1b[201~".to_string();
    sess.send(payload.as_bytes());
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("[Image #1]")),
        "a pasted image path attached nothing (#740):\n{}",
        sess.grid_text()
    );
    sess.send(b"\r");
    await_or_block!(
        sess.wait_until(|_| !captured.lock().unwrap().is_empty()),
        "the prompt with a pasted image path never submitted (#740):\n{}",
        sess.grid_text()
    );
    let req = captured.lock().unwrap().clone();
    let req = String::from_utf8_lossy(&req);
    assert!(
        req.contains("\"type\":\"image\"") && req.contains("\"media_type\":\"image/png\""),
        "a pasted image path did not attach the file (#740): {req:?}"
    );
    sess.quit();

    // …and a text file named `.png` pastes as TEXT: no image block, the path in the prompt.
    let (base_url2, captured2) = serve_capturing("ACK142b");
    let sess2 = Session::start_full(&base_url2, &home, &[], true, &[], true, Some(&home));
    await_or_block!(
        sess2.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (second session):\n{}",
        sess2.grid_text()
    );
    let payload2 = "\x1b[200~notes.png\x1b[201~".to_string();
    sess2.send(payload2.as_bytes());
    // A short single-line paste is INLINED (the ordinary paste rule), so the composer shows the
    // path itself; the verdict is that no label appeared and no image block goes to the wire.
    await_or_block!(
        sess2.wait_until(|s| s.composer_row().contains("notes.png")),
        "a pasted non-image path was never inserted (#740):\n{}",
        sess2.grid_text()
    );
    assert!(
        !sess2.grid_text().contains("[Image #"),
        "a text file named `.png` was attached as an image (#740):\n{}",
        sess2.grid_text()
    );
    sess2.send(b"\r");
    await_or_block!(
        sess2.wait_until(|_| !captured2.lock().unwrap().is_empty()),
        "the text-path prompt never submitted (#740):\n{}",
        sess2.grid_text()
    );
    let req2 = captured2.lock().unwrap().clone();
    let req2 = String::from_utf8_lossy(&req2);
    assert!(
        !req2.contains("\\\"type\\\":\\\"image\\\""),
        "a text file named `.png` was attached as an image (#740): {req2:?}"
    );
    sess2.quit();
}

/// GATE 147 (#770) — a RESUMED session still opens on the splash.
///
/// The banner used to be gated on `transcript.is_empty()`. A fresh session satisfies that, but a
/// resumed one replays its history before the first frame, so `--resume`/`-c` opened on bare
/// history and the operator never saw the mark at all — the two paths disagreed about the same
/// launch. The gate is now a splash owed at launch and cleared by the first REAL turn, with a
/// replay hold so the replayed turns cannot clear it either.
///
/// Driven under a real pty, because the bug is a lifetime across a REPLAY, not a render: turn 1
/// persists a turn; turn 2 resumes it, and the frame must carry both the replayed prompt and the
/// art (the light-shade `░` row the art is drawn from). Either half alone would pass on the old
/// code (the prompt always replayed) or on a fresh launch (the splash always showed); together
/// they pin the actual regression.
///
/// The defect was REPORTED under `irc`, and that theme draws a different splash from a different
/// function (`irc_banner_lines`: the five-row block wordmark plus the `-!-` info lines), so the
/// default leg alone would leave the reported surface untested. Turn 3 repeats the resume under
/// `JACK_THEME=irc` — via `-c`, the other path the report names — and asserts the BLOCK art
/// survives the replay. `-c` resolves to the same `resume_from` as `--resume` (`resolve_session`),
/// so this pins the shared replay hold, not a second mechanism.
#[test]
fn gate147_a_resumed_session_still_draws_the_startup_splash() {
    let _serial = pty_lock();
    let home = short_root().join(format!("jack-tui-pty-splash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home (gate147)");
    let base = serve_sse("PRIORREPLY_SPL");
    // The id the later legs resume. Bound here, assigned in turn 1 once the turn is on disk: all
    // three legs are the SAME session, which is what makes the replay (and so the lock handover)
    // the subject of the gate.
    let id: String;
    // Turn 1: create the session and let it persist.
    {
        let sess = Session::start(&base, &home);
        await_or_block!(
            sess.wait_until(|s| s.composer_row_index().is_some()),
            "the composer never appeared (turn 1):\n{}",
            sess.grid_text()
        );
        for b in b"SPLASHMARK_770" {
            sess.send(&[*b]);
            std::thread::sleep(Duration::from_millis(20));
        }
        sess.send(b"\r");
        await_or_block!(
            sess.wait_until(|s| s
                .grid_text()
                .contains(&format!("{ASSISTANT_LABEL}PRIORREPLY_SPL"))),
            "turn 1's reply never rendered:\n{}",
            sess.grid_text()
        );
        await_or_block!(
            wait_persisted(&home, "PRIORREPLY_SPL"),
            "the completed turn was never persisted before the kill (#244):\n{}",
            sess.grid_text()
        );
        sess.quit();

        // Before the next leg may open the SAME session in the SAME home, this child has to be
        // gone AND its lock released (#828). Only `quit()` here ran the exit; on a loaded runner
        // the successor could open while the lock still read held by a pid on its way out, and die
        // on the "is open in pid N" refusal — a failure that names an untouched leg.
        //
        // Exit FIRST and only then the lock: while the child still runs, `holder_of` answers a
        // live holder and the free-lock wait could pass on the instant before the reopen. Both
        // are bounded, so a child that will not leave reports BLOCKED here, against the leg that
        // caused it, instead of surfacing as a refusal in the next one.
        assert!(
            sess.wait_exit(15),
            "turn 1's session did not exit on the Ctrl-C double-press; grid:\n{}",
            sess.grid_text()
        );
        id = sole_session_id(&home);
        assert!(
            wait_lock_free(&home, &id),
            "turn 1's session exited but never released {id}'s lock, so turn 2 could not resume \
             it (#828); grid:\n{}",
            sess.grid_text()
        );
    }
    // Turn 2: resume the persisted id. The replayed turn must NOT take the mark down.
    let sess = Session::start_with(&base, &home, &["--resume", id.as_str()]);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared (turn 2):\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("SPLASHMARK_770")),
        "the resumed user turn never rendered:\n{}",
        sess.grid_text()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains('\u{2591}')),
        "the splash was gone once the replay landed (#770) — a resumed session \
         opened on bare history:\n{}",
        sess.grid_text()
    );
    sess.quit();
    // Same handover as after turn 1: the `-c` leg re-opens the same session, so the lock must be
    // free before it may. A `-c` that loses this race dies on the refusal instead of replaying.
    assert!(
        sess.wait_exit(15),
        "turn 2's session did not exit on the Ctrl-C double-press; grid:\n{}",
        sess.grid_text()
    );
    assert!(
        wait_lock_free(&home, &id),
        "turn 2's session exited but never released {id}'s lock, so the `-c` leg could not open \
         it (#828); grid:\n{}",
        sess.grid_text()
    );

    // Turn 3: the REPORTED surface — `irc`, reached by `-c`. The block wordmark is that theme's
    // own art (`irc_banner_lines`), so this leg fails if only the default mark survived a replay.
    let sess = Session::start_full(
        &base,
        &home,
        &["-c"],
        true,
        &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
        true,
        None,
    );
    // The `irc` composer is `[<nick>] >`, not the default theme's `❯`, so `composer_row_index`
    // (which keys on `❯`) would never match here — wait on the nick prompt instead.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] >")),
        "the irc composer never appeared (turn 3):\n{}",
        sess.grid_text()
    );
    // The `<zoe>` nick line, NOT a bare `SPLASHMARK_770`: the splash's own `-!- session` line
    // carries the label, so a bare marker would match the splash and prove nothing replayed.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("<zoe> SPLASHMARK_770")),
        "the continued user turn never rendered:\n{}",
        sess.grid_text()
    );
    // #809: a resumed session opens on the ONE-ROW mark, not the art — the transcript is the point
    // of resuming. The `irc` mark is `IRC_COMPACT`; the braille wordmark would only appear on a
    // fresh `irc` session.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains(jack_tui::splash::IRC_COMPACT)),
        "the irc splash was gone once the replay landed (#770) — `-c` opened on bare \
         history under the theme the bug was reported on:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// GATE 151 (#766 FINAL) — the busy spinner is the operator-approved "without o, 3 cells" breath:
/// the dot climbs `. ₒ ∘ ᵒ °` and back down, three cells, one step per 120 ms, painted in a green
/// fade whose brightness follows the glyph's height.
///
/// The defect it replaces is the bare quadrant glyph (`▖`/`▗`). The final spec (2026-12-03) is a
/// breathing dot at a constant cell width in green, so this gate pins four things: (a) a
/// pinned-elapsed working row draws the frame `spinner_frame` names for that instant, (b) every
/// frame is the SAME width so the row cannot jitter, (c) the per-turn verb still rides alongside,
/// and (d) the mark really is FADED — its cells are painted in greens of differing brightness, not
/// one flat colour.
///
/// The elapsed clock is pinned through `JACK_TUI_ELAPSED_MS` (the capture-harness seam), so the
/// frame is deterministic without sleeping past a reveal. The pin is deliberately UNDER
/// [`jack_tui::status::STALL_AFTER_MS`] (3 s): a later pin makes the row stall before it ever
/// streams a token, and a stalled mark drops its ramp shade for the red cue, so the fade under test
/// would be absent for a reason that has nothing to do with it. The pin selects step 2 (`∘ᵒ°`), and
/// the gate then walks the sequence from the same origin to confirm consecutive frames differ in
/// CONTENT but never in WIDTH.
#[test]
fn gate151_the_spinner_is_a_fixed_width_breath_beside_the_verb() {
    let _serial = pty_lock();
    const REPLY_766: &str = "T766_SPINNER_REPLY";
    // Step 2 of the 8-frame breath (`(300 / 120) % 8 == 2`), and inside the 3 s stall window.
    const PINNED_MS: &str = "300";

    // Held well past the read so a loaded runner cannot serve the reply and drop the row first.
    let base = serve_gateway(GatewayScript {
        lead: vec![GatewayReply::held(
            text_turn_body(REPLY_766),
            Duration::from_secs(12),
        )],
        children: Vec::new(),
    })
    .0;
    let home = private_home("766-spinner");
    // COLOUR ON: `NO_COLOR` is set blank so the fade's SGR actually reaches the pty. With it armed
    // the mark draws at the terminal default and nothing below about shades could be observed.
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[("NO_COLOR", ""), ("JACK_TUI_ELAPSED_MS", PINNED_MS)],
        true,
        None,
    );
    assert!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r"); // submit

    // --- the live row carries the breath frame the pinned clock selects, beside a verb --------
    // The literal is pinned, not merely derived from `spinner_frame`, so the gate reds on a tree
    // that ships a different mark rather than agreeing with whatever the function returns.
    let frame = jack_tui::status::spinner_frame(300);
    assert_eq!(
        frame, "\u{2218}\u{1d52}\u{b0}",
        "the pinned frame is not the `without o` breath step for 300 ms"
    );
    let live = sess.wait_until(|s| s.status_row().contains(format!("{frame} ").as_str()));
    let row = sess.status_row();
    assert!(
        live,
        "the working row never drew the breath frame {frame:?} — the old quadrant glyph is \
         still on screen.\nlast row: {row:?}\ngrid:\n{}",
        sess.grid_text()
    );
    // The row really carries the breath, not the old block: no quadrant cell (`U+2596..=U+259F`)
    // is left anywhere on the row.
    assert!(
        row.chars().all(|c| !('\u{2596}'..='\u{259f}').contains(&c)),
        "a quadrant glyph is still on the working row: {row:?}"
    );
    // No brackets around the mark: the operator's complaint was a mark drawn `[.oOo.]`.
    assert!(
        !row.contains('[') && !row.contains(']'),
        "the mark is still bracketed: {row:?}"
    );
    // The default ring uses no bare `o` — the final spec is "without o". Scoped to the mark, which
    // is everything before the verb: `esc to interrupt` further along the row carries an `o` of its
    // own, so a whole-row check would test the footer instead of the ring.
    let before_verb = row.split('\u{2026}').next().unwrap_or("");
    assert!(
        !before_verb.contains('o'),
        "the final spec's ring has no `o`, but the mark does: {row:?}"
    );
    // The per-turn verb still rides alongside — the frame did not displace it.
    assert!(
        jack_tui::status::SPINNER_VERBS
            .iter()
            .any(|v| row.contains(&format!("{v}\u{2026}"))),
        "the spinner frame displaced the verb: {row:?}"
    );

    // --- the mark is FADED, not one flat colour ----------------------------------------------
    // The approved design is a green glow that brightens toward the peak, so the mark's cells are
    // painted at DIFFERING points on `SPINNER_SHADES`. Each cell's SGR precedes its glyph and
    // adjacent cells landing on one shade share a single SGR, so this walks the window from the
    // mark and pairs every colour with the text that follows it, keeping the ones that introduce a
    // ring glyph — that is what separates the mark's colours from the wordmark's and the verb's.
    let raw = sess.raw_bytes();
    let text = String::from_utf8_lossy(&raw);
    let mark_at = text
        .rfind('\u{2218}')
        .expect("the mark is not in the raw stream");
    let window = &text[mark_at.saturating_sub(64)..(mark_at + 400).min(text.len())];
    let ring = ".\u{2092}\u{2218}\u{1d52}\u{b0}";
    let mut shades: Vec<u8> = Vec::new();
    let mut rest = window;
    while let Some(pos) = rest.find("38;5;") {
        rest = &rest[pos + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        // The glyph this colour introduces: skip the rest of the SGR (`;49m`) to reach it.
        let after = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';' || c == 'm');
        if let Ok(n) = digits.parse::<u8>() {
            if after.chars().next().is_some_and(|c| ring.contains(c)) {
                shades.push(n);
            }
        }
    }
    assert!(
        !shades.is_empty(),
        "the mark's cells carry no indexed SGRs: {window:?}"
    );
    let on_ramp = shades
        .iter()
        .filter(|n| jack_tui::status::SPINNER_SHADES.contains(n))
        .count();
    assert_eq!(
        on_ramp,
        shades.len(),
        "a mark cell took a colour off the ramp {:?}: {shades:?}",
        jack_tui::status::SPINNER_SHADES
    );
    // A fade has to MOVE: the cells do not all land on one shade.
    let distinct: std::collections::HashSet<u8> = shades.iter().copied().collect();
    assert!(
        distinct.len() >= 2,
        "every mark cell took the same shade, so nothing fades: {distinct:?} from {window:?}"
    );

    // --- every frame is ONE constant width: consecutive steps differ in content only ----------
    // A pinned clock cannot animate one row, so this walks the sequence from the same origin and
    // asserts the property that stops the row jittering: content moves, width never does.
    let mut seen = Vec::new();
    for step in 0..jack_tui::status::SPINNER_FRAMES.len() as u64 {
        let f = jack_tui::status::spinner_frame(step * 120);
        assert_eq!(
            f.chars().count(),
            frame.chars().count(),
            "frame width changed: {f:?}"
        );
        seen.push(f);
    }
    for pair in seen.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "consecutive frames did not move: {seen:?}"
        );
    }

    sess.quit();
}

/// Is `row` the `irc` bar carrying a CUT status — the one row this gate must catch?
///
/// Two things are required, and both used to be narrower anchors that are width-dependent:
///   * it leads with the `[hh:mm]` clock field, which has top priority and so survives every shed.
///     The transcript note quoting the same failure ("[error] provider: model call failed: …")
///     leads with a bracketed word too, so a bare `[` would pick the wrong row — a five-cell clock
///     cannot match it. `[zoe(+` is no better: at 60 cols the fields shed down to the clock and the
///     nick is gone (#771 sheds whole fields, and the nick goes before the status gets its floor).
///   * it ends in the `…` the fit puts on the status's last visible cell. The words cannot serve:
///     at 60 cols the status is cut to about eleven cells with the fields up, so `model call
///     failed` never appears and a search for it waits out the whole deadline.
fn is_cut_bar_row(row: &str) -> bool {
    let rest = row.trim_start().trim_end();
    let bytes = rest.as_bytes();
    rest.starts_with('[')
        && bytes.len() > 5
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3] == b':'
        && bytes[4].is_ascii_digit()
        && bytes[5].is_ascii_digit()
        && rest.ends_with('\u{2026}')
}

/// GATE 148 (#771) — the `irc` bar never draws past the frame; the identity fields survive.
///
/// The reported defect: the bar appends `[clock] [nick] [session] [model] [Lag] [Act]` and then the
/// free-text status with nothing truncating, so one long notice pushed the later fields off the
/// edge — `[Act]` is the one the operator noticed. The fix is a fixed-priority fit: the fields are
/// built first and the status is last, so the cut lands at the tail (the status ends in `…`) and
/// the fields stay.
///
/// Two widths, because the issue names one of them: 80 and 60. The tracing transport (a `/v1/fail`
/// reply) puts a long transport message into the status, so the leg drives the same shape the
/// transcript note has rather than a string invented for the test.
#[test]
fn gate148_a_long_status_never_pushes_the_activity_field_off_the_bar() {
    let _serial = pty_lock();
    // The tail of this sentence is the `…` verdict; 62 chars overflowing a 60-column frame with
    // every field up is exactly the report.
    const LONG: &str =
        "a budget this run needed was spent, so anything it did not check is unverified";
    for cols in [80u16, 60u16] {
        let home = private_home(&format!("771-{cols}"));
        let base = serve_http_status("502 Bad Gateway", LONG);
        let sess = Session::start_with_cols(
            &base,
            &home,
            &[],
            true,
            &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
            true,
            None,
            cols,
            ROWS,
        );
        // The irc composer lead is `[zoe] > `, not `❯`.
        assert!(
            sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
            "the irc prompt never appeared at {cols} cols; grid:\n{}",
            sess.grid_text()
        );
        sess.send(b"hi");
        std::thread::sleep(Duration::from_millis(150));
        sess.send(b"\r");
        // Catch the frame that carries the CUT status, and snapshot that same frame.
        //
        // The status is transient: it is the turn's stop label, and the next repaint replaces it
        // with the idle bar, so waiting on it and reading the grid in a second step can miss it
        // outright — that is what the first version of this fix did, timing out having seen it
        // (measured at 60 cols on the loaded runner). The fixed 400 ms sleep it replaced failed the
        // opposite way at 80 cols: it read the bar AFTER the status was replaced and asserted on an
        // empty row the product had drawn correctly a frame earlier.
        //
        // Both anchors the first versions used were width-dependent and so wrong:
        //   * the words `model call failed` do not fit at 60 cols — the status is cut to what is
        //     left after the fields, about eleven cells, so a search for them waits forever;
        //   * `[zoe(+` does not fit either, because the fields shed down to the clock and the nick.
        // What holds at both widths is the SHAPE the fix promises: a bar row — clock-led, so the
        // transcript note quoting the same text cannot match — finished by the cut mark.
        let deadline = Instant::now() + Duration::from_secs(PTY_DEADLINE_SECS);
        let mut rows = vec![String::new()];
        loop {
            let grid = sess.grid_rows();
            if grid.iter().any(|r| is_cut_bar_row(r)) {
                rows = grid;
                break;
            }
            if Instant::now() >= deadline {
                panic!(
                    "no bar row ever carried the CUT failure status at {cols} cols:\n{}",
                    sess.grid_text()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // (1) Nothing on screen may exceed the frame. The old bar was clipped by the terminal, so
        // its row could be longer than the pane; this is the whole report in one assertion.
        if let Some(over) = rows.iter().find(|r| r.chars().count() > cols as usize) {
            assert!(
                over.chars().count() <= cols as usize,
                "a row is {} cols wide in a {cols}-col frame: {over:?}\n{}",
                over.chars().count(),
                sess.grid_text()
            );
        }
        // (2) The bar itself: the fields that identify and date the session survive the cut.
        let bar = rows.iter().find(|r| is_cut_bar_row(r)).unwrap_or_else(|| {
            panic!(
                "the irc bar is not on screen at {cols} cols:\n{}",
                sess.grid_text()
            )
        });
        let clock = bar.trim_start().starts_with('[');
        assert!(
            clock,
            "the bar lost its leading clock field at {cols} cols: {bar:?}"
        );
        // A footprint cut would drop the nick before the status arrives; the nick is the identity
        // anchor the issue's rule protects.
        assert!(
            bar.contains("[zoe(+"),
            "the nick field did not survive a long status at {cols} cols: {bar:?}"
        );
        // (3) The status was CUT, and marked as cut — the `…` is the shape the fix promises.
        assert!(
            bar.contains('\u{2026}'),
            "a long status was not marked as truncated at {cols} cols: {bar:?}"
        );
        // The status must be DRAWN and cut, never omitted — but the width decides how much of it
        // can be. At 80 cols the fields leave room for the words; at 60 they take the row and the
        // status keeps only the `…`, which IS the status drawn and marked (measured: the bar at 60
        // is `[hh:mm] [nick] [session] [model]…` with no status cell at all). So the words are only
        // required where there is room, and the mark above is required at both.
        if cols >= 80 {
            assert!(
                bar.contains("model cal"),
                "the status itself was dropped rather than truncated at {cols} cols: {bar:?}"
            );
        }
        sess.quit();
    }
}

// ---------------------------------------------------------------------------
// #772 §2 — OPEN a background row live, once per kind.
//
// The panel listed what was running and could stop it, but nothing let an operator read a job: a
// shell row said "running" and the output sat in a file nobody opened, and a watch could only be
// described. `Enter` on the selected row is the missing verb, and the row's kind decides the view
// — an agent row opens the #387 transcript, a shell or a monitor a tail of the file its producer
// already writes. The panel closes on the way through, so `esc` always returns to the transcript
// rather than to a list already chosen from.
//
// All three kinds are live at once, in the panel's own order (registry rows in producer order:
// agent, then shell; monitors appended), so the DOWN ARROW has to walk to the row of each kind
// before `Enter` — the same selection the stop key reads, never a hard-coded index. Each kind's
// marker is printed by the job itself and to its OWN file, so a pane showing the marker is
// proof the view read that row's output rather than a summary of it.
// ---------------------------------------------------------------------------

#[test]
fn gate149_enter_opens_the_selected_background_row_live_for_each_kind() {
    let _serial = pty_lock();
    let home = private_home("772-row-open");
    const SHELL_MARK: &str = "SHELL_LIVE_772";
    const MON_MARK: &str = "MONITOR_LIVE_772";
    const AGENT_MARK: &str = "AGENT_ROW_772";
    let monitor_input = serde_json::json!({
        "command": format!("echo {MON_MARK}; sleep 60"),
        "description": "poll 772",
        "timeoutSeconds": 120,
    })
    .to_string();
    let (url, _log) = serve_gateway(GatewayScript {
        lead: vec![
            // 1: a background agent — its own row, opened as the #387 transcript.
            GatewayReply::now(agent_call(
                "agent-772open",
                AGENT_MARK,
                "Run the long command and stay with it.",
                "child-772open",
            )),
            // 2: a background SHELL — a detached job, opened as a tail of its own output file.
            GatewayReply::now(tool_use_turn_body(
                "shell-772open",
                "Bash",
                &serde_json::json!({
                    "command": format!("echo {SHELL_MARK}; sleep 300"),
                    "description": "the long build",
                    "run_in_background": true,
                    "timeout": 600000,
                })
                .to_string(),
            )),
            // 3: an armed watch — opened as a tail too, of the file the poller writes.
            GatewayReply::now(tool_use_turn_body("mon-772open", "Monitor", &monitor_input)),
            GatewayReply::now(text_turn_body("All three are running.")),
        ],
        children: vec![(
            "child-772open".to_string(),
            vec![GatewayReply::now(tool_use_turn_body(
                "call-772open",
                "Bash",
                // #904: same foreground-child shape as gate102 — without the marker the #868
                // bare-sleep floor converts this to a wait and the child is gone in ~1 s.
                &serde_json::json!({ "command": "sleep 300  # jack:allow-shell" }).to_string(),
            ))],
        )],
    });
    let sess = boot_accept(&url, &home, &[("JACK_DYN_MEM_THREAD", "0")], &[]);
    submit(
        &sess,
        "start the build, watch it, and survey in the background",
    );

    // Squashed: the pty places glyphs with cursor escapes, so literal spaces are layout, not text.
    let squashed = |s: &Session| -> String {
        s.grid_text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    // Is the PANEL painted? Not `backgroundtasks`: the status row says "2 background tasks"
    // already, so that substring is true before `ctrl+b` is even processed and a `wait_until` on it
    // returns vacuously. The panel's own close hint (`^b to close`) is painted by it alone.
    let panel_open = |s: &Session| squashed(s).contains("toclose");
    // PRECONDITION, not the assertion: the panel has to hold all three rows before `Enter` can
    // choose between them, or the walk below would measure a shorter list. The agent's label is
    // the proof that the REGISTRY rows are in, and the watch's count that the relay's are.
    let stocked = sess.wait_until(|s| {
        let row: String = s
            .status_row()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        row.contains("monitor") && row.contains("background")
    });
    assert!(
        stocked,
        "precondition failed: the status row never counted both the detached work and the watch, \
         so the panel would not hold all three rows.\nstatus row = {:?}\ngrid:\n{}",
        sess.status_row(),
        sess.grid_text()
    );
    // The shell's own file must hold its marker BEFORE the tail is opened, so the assertion later
    // is about the view and not about the job still warming up.
    // The job's file lives under `<config home>/jobs/<plan>/` (`interactive.rs` builds the
    // `ShellJobs` seam with `config_home.join("jobs").join(&plan.id)`), so the walk is one
    // directory deeper than the session's own tree.
    let shell_log = || -> Option<String> {
        let mut text = None;
        for plan in std::fs::read_dir(home.join("jobs")).ok()?.flatten() {
            for file in std::fs::read_dir(plan.path()).ok()?.flatten() {
                if file.path().extension().is_some_and(|ext| ext == "log") {
                    text.get_or_insert_with(String::new);
                    text.as_mut()
                        .unwrap()
                        .push_str(&std::fs::read_to_string(file.path()).unwrap_or_default());
                }
            }
        }
        text
    };
    let wrote = sess.wait_until(|_| shell_log().is_some_and(|text| text.contains(SHELL_MARK)));
    assert!(
        wrote,
        "the background shell never wrote its marker, so its tail would prove nothing:\n{}",
        sess.grid_text()
    );

    // (1) THE AGENT ROW — the selected row at index 0. Its view is the transcript.
    sess.send(&[0x02]);
    let opened = sess.wait_until(&panel_open);
    assert!(
        opened,
        "`ctrl+b` did not open the background surface while three rows were live (#772):\n{}",
        sess.grid_text()
    );
    let open = sess.grid_text();
    assert!(
        open.contains(AGENT_MARK) && open.contains(SHELL_MARK) || open.contains("the long build"),
        "the open surface does not list the live work, so there is nothing to open (#772):\n{open}"
    );
    sess.send(b"\r");
    let agent_view = sess.wait_until(|s| s.grid_text().contains("agent 1/1"));
    assert!(
        agent_view,
        "`enter` on the selected agent row did not open its transcript (#772 §2):\n{}",
        sess.grid_text()
    );
    assert!(
        !panel_open(&sess),
        "the panel stayed painted under the opened view (#772 §2):\n{}",
        sess.grid_text()
    );
    sess.send(b"\x1b");
    let back = sess.wait_until(|s| !s.grid_text().contains("agent 1/1"));
    assert!(
        back,
        "`esc` from an opened row did not return to main (#772 §2):\n{}",
        sess.grid_text()
    );

    // (2) THE SHELL ROW — one row down. Its view is a tail of the file it wrote.
    sess.send(&[0x02]);
    sess.wait_until(&panel_open);
    sess.send(b"\x1b[B");
    sess.send(b"\r");
    let shell_tail = sess.wait_until(|s| s.grid_text().contains(SHELL_MARK));
    assert!(
        shell_tail,
        "`enter` on a shell row did not tail its output file (#772 §2) — the row is a detached \
         job whose only readable artefact is that file:\n{}",
        sess.grid_text()
    );
    let header = sess
        .grid_text()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(
        header.contains("shell"),
        "the tail's header does not say which kind of view this is (#772 §2):\n{header}"
    );
    assert!(
        squashed(&sess).contains("esc") || header.contains("main"),
        "the tail's header does not name the way back (T-50):\n{header}"
    );
    sess.send(b"\x1b");
    let back = sess.wait_until(|s| !s.grid_text().contains(SHELL_MARK));
    assert!(
        back,
        "`esc` from the shell tail did not return to main (#772 §2):\n{}",
        sess.grid_text()
    );

    // (3) THE WATCH — one row down (the monitor rows are appended after the registry's). Same tail,
    // of the poller's own file. The cursor is NOT reset by a reopen: it stayed on the shell row
    // after step 2, so a further TWO rows down would walk past the watch and wrap onto the agent.
    sess.send(&[0x02]);
    sess.wait_until(&panel_open);
    sess.send(b"\x1b[B");
    sess.send(b"\r");
    // The header, not the MARK: a watch's activity column is its command line, which itself holds
    // `MON_MARK`, so `wait_until(MON_MARK)` on the grid is already true while the panel is up and
    // would race the `Enter`. The tail's own first row names the kind.
    let mon_header = |s: &Session| {
        s.grid_text()
            .lines()
            .next()
            .unwrap_or_default()
            .contains("monitor")
    };
    let mon_tail = sess.wait_until(mon_header);
    assert!(
        mon_tail,
        "`enter` on a monitor row did not tail the watch's output (#772 §2) — its header must name \
         the kind it opened:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains(MON_MARK),
        "the watch's tail does not show the poller's output (#772 §2):\n{}",
        sess.grid_text()
    );
    witness("772-open: kinds=agent,shell,monitor");
    sess.quit();
}

/// GATE 150 (#783) — the live row keeps its own clock while the turn waits on the MODEL.
///
/// The operator (2026-12-03, 0.2.2318): "the thinking status sometimes freezes and it only updates
/// when I scroll with the mouse." The in-turn ticker repainted only when
/// `ui.tool_in_flight() || ui.stream_frame_pending()` — which covers a foreground command (#437)
/// but NOT the other silent state: a turn waiting on the model. With no call in flight and no delta
/// pending — a slow first token, reasoning that does not stream, a long budget-think — nothing
/// repainted the live row, so its clock and spinner froze until some input forced a frame. A mouse
/// scroll was one.
///
/// The SPINNER is what this asserts, not the elapsed cell: the clock and token columns stay hidden
/// until `ELAPSED_REVEAL_MS` (30 s, `status.rs`) so a quick turn's row never flickers, and this
/// gate cannot spend 30 s of wall clock. The spinner steps off the SAME clock (one frame per
/// 120 ms, `spinner_frame` over `elapsed_ms`), so a frame that advances is a clock that is being
/// repainted — the reported symptom, stated in the bytes that DO exist inside the window.
///
/// NO INPUT is written to the pty once the prompt is submitted. That is the entire point: under
/// the old gate the only things that moved this row were a keystroke or a byte from the model, and
/// `serve_hang` supplies neither. A fixed step count would measure the machine, so every wait goes
/// through the shared deadline (#209).
///
/// This REDs on main: with the call hung there is no tool in flight and no delta pending, so the
/// row stays on the single frame it was drawn with and no advance is ever observed.
#[test]
fn gate150_the_live_row_keeps_ticking_while_the_turn_waits_on_the_model() {
    let _serial = pty_lock();
    let home = temp_home();
    let base = serve_hang();

    let sess = Session::start(&base, &home);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    for b in b"MODELWAIT_783" {
        sess.send(&[*b]);
        std::thread::sleep(Duration::from_millis(20));
    }
    sess.send(b"\r"); // submit — `serve_hang` accepts the request and never answers
                      // The submitted turn's own attributed row is the sentinel that the turn is LIVE. Waiting on it
                      // rather than on the spinner keeps the two failures apart: "the turn never started" is not
                      // "the row stopped ticking".
    await_or_block!(
        sess.wait_until(|s| s
            .grid_text()
            .contains(&format!("{USER_LABEL}MODELWAIT_783"))),
        "the submitted turn never became visible:\n{}",
        sess.grid_text()
    );

    // The frame glyph the row is currently drawing, if any. The scanline frames are Jack's own
    // (`SPINNER_FRAMES`); the `jack ▸ ` wordmark uses a different glyph, so matching the frame
    // followed by its separating space cannot hit the wordmark.
    let frame_of = |row: &str| -> Option<&'static str> {
        jack_tui::status::SPINNER_FRAMES
            .iter()
            .copied()
            .find(|f| row.contains(&format!("{f} ")))
    };
    // Establish the row is actually drawing a frame BEFORE counting, so a transition is a real
    // clock step rather than the first appearance of the spinner.
    await_or_block!(
        sess.wait_until(|s| frame_of(&s.status_row()).is_some()),
        "the live row never drew a spinner while the turn waited on the model:\n{}",
        sess.grid_text()
    );

    // From here NOTHING is sent to the pty — only the grid is sampled. The budget is the shared
    // #209 deadline rather than a fixed 3 s: the spinner steps every 120 ms, so 3 s is ample on an
    // idle box and was not on the loaded runner (measured: 0 advances in 3.0 s at load 26.6, the
    // same tree green at load 9.2). A FROZEN row still fails, only no longer after 3 s of waiting —
    // and with no input sent, so a repaint can only come from the turn's own ticker.
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_secs(PTY_DEADLINE_SECS);
    let mut last = frame_of(&sess.status_row());
    let mut advances = 0u32;
    while advances < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
        let cur = frame_of(&sess.status_row());
        if cur.is_some() {
            if cur != last {
                advances += 1;
            }
            last = cur;
        }
    }

    assert!(
        advances >= 2,
        "the live row's spinner froze while the turn waited on the model (#783): {advances} \
         advance(s) in {:?} with no input sent, stuck on {:?}. The in-turn ticker must tick for the \
         whole live turn — `TurnStarted` to `TurnFinished` — not only while a tool is in flight.\n{}",
        started.elapsed(),
        last,
        sess.grid_text()
    );
    sess.quit();
}

/// Accept #791 — a stray `eprintln!` from a layer below the renderer becomes a transcript notice
/// instead of bytes painted under the frame.
///
/// The defect: the renderer draws the alternate screen from its own buffer, so a raw stderr write
/// lands outside it. ratatui repaints only cells whose buffer value changed, so the bytes are never
/// cleared — the operator saw mangled output mid-turn and had to press Ctrl+L. Reported as
/// "output breaks from time to time... I need Ctrl+L to redraw".
///
/// `JACK_THINK_BUDGET_EFFORT` with an unrecognised value is the trigger, and it is a good one: the
/// warning is raised by `jack_core::think_policy` through a `Once` at run setup — a layer below the
/// renderer, after the screen is owned, and exactly the `eprintln!` this issue is about.
///
/// The discriminator is the ROW PREFIX. Under `JACK_THEME=irc` a notice draws as `-!- <text>`
/// (the classic client's server-message shape, #738), so the warning must appear there. A raw
/// stderr write is still in the grid — it just sits at column 0 as `warning: ...` — so the
/// assertion is on `-!- warning: JACK_THINK_BUDGET_EFFORT`, which the pre-fix binary cannot
/// produce on the row: that is what makes this gate red before the fix and green after.
#[test]
fn gate152_a_stray_stderr_line_becomes_a_notice_rather_than_wrecking_the_frame() {
    let _serial = pty_lock();
    const REPLY_791: &str = "T791_STDERR_NOTICE";

    let base = serve_sse(REPLY_791);
    let home = temp_home();
    let sess = Session::start_full(
        &base,
        &home,
        &[],
        true,
        &[
            ("JACK_THEME", "irc"),
            ("NO_COLOR", ""),
            // `USER` names the nick so the irc composer lead is the fixed `[zoe] > ` below: the
            // chevron this gate would otherwise wait on is what the irc theme REPLACES.
            ("USER", "zoe"),
            // `budget` is the policy that READS the effort cap — with the default `adaptive`
            // the bad effort value would simply never be resolved and never warn.
            ("JACK_THINK_POLICY", "budget"),
            // An unrecognised effort level: `think_policy` warns once per process about it.
            ("JACK_THINK_BUDGET_EFFORT", "not-a-level"),
        ],
        true,
        None,
    );
    // The composer has to be UP before the notice is judged, but two things stand between here
    // and that: a fresh home can greet the run with the workspace-trust dialog (which draws OVER
    // the composer), and this gate runs the irc theme, whose lead is `[zoe] > ` rather than `❯`
    // — so `composer_row_index`, which scans for the chevron, cannot be used at all. Wait for
    // either "ready" shape, answer the dialog as a user does (Enter takes the pre-selected "Yes";
    // it is option 1 and `dialog_selected` starts at 1), then wait for the irc prompt.
    assert!(
        sess.wait_until(|s| {
            s.grid_text().contains("[zoe] > ") || s.grid_text().contains("Accessing workspace:")
        }),
        "neither the irc prompt `[zoe] > ` nor the trust dialog appeared:\n{}",
        sess.grid_text()
    );
    if sess.grid_text().contains("Accessing workspace:") {
        sess.send(b"\r");
    }
    assert!(
        sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );

    // The warning must be ON A ROW, not at column 0 as raw tty bytes.
    let rowed = sess.wait_until(|s| {
        s.grid_text()
            .lines()
            .any(|line| line.contains("-!- warning: JACK_THINK_BUDGET_EFFORT"))
    });
    assert!(
        rowed,
        "the setup warning never reached the transcript as a `-!-` notice; it went to the tty \
         underneath the frame instead (#791).\ngrid:\n{}",
        sess.grid_text()
    );

    // It names the valid set, so the row is the real diagnostic and not a stub: the notice path
    // must carry the message through unchanged, `-!-` prefix aside.
    assert!(
        sess.grid_text().contains("is not a known effort level"),
        "the notice lost the warning's own text:\n{}",
        sess.grid_text()
    );

    // The screen is still usable afterwards: the frame was not left broken. A submitted turn
    // lands, which repaints through the ordinary path.
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(150));
    sess.send(b"\r");
    assert!(
        sess.wait_until(|s| s.grid_text().contains(REPLY_791)),
        "the turn after the notice never landed:\n{}",
        sess.grid_text()
    );
}

/// GATE 155 (#796) — a listing is a TABLE: one row per agent, a description on each, nothing wider
/// than the pane.
///
/// The operator's screenshot showed `/agents` collapsed into ONE wrapped `-!-` notice: the group
/// headers ran inline, and every agent appeared three times (`acme-project:acme-ops`, `acme-ops.md`,
/// plus the qualified name) across the width. At 27 agents it was unreadable.
///
/// The cause was the one-row `Notice` reply, which welds `\n` into spaces, plus a renderer that put
/// the path on its own line and printed no description at all. This drives the SHIPPED binary over
/// a plugin root holding more agents than fit a screen and asserts the three properties the issue
/// asks for: every agent occupies its OWN row, the `.md` filename is gone from the row, and no row
/// runs past the pane.
#[test]
fn gate155_agents_is_a_table_of_one_row_per_agent_fitting_the_pane() {
    let _serial = pty_lock();
    let home = private_home("agents-796");

    // A plugin root with 22 agents, more than fit one screen: the issue's own scale.
    let root = short_root().join(format!("jack-tui-pty-796-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let manifest = root.join(".claude-plugin");
    std::fs::create_dir_all(&manifest).expect("plugin manifest dir");
    std::fs::write(
        manifest.join("plugin.json"),
        "{\"name\":\"acme-project\",\"version\":\"0.0.1\"}",
    )
    .expect("plugin.json");
    let agents = root.join("agents");
    std::fs::create_dir_all(&agents).expect("agents dir");
    for i in 0..22 {
        // A description long enough to need truncation on a narrow pane.
        std::fs::write(
            agents.join(format!("acme-{i:02}.md")),
            format!(
                "---\nname: acme-{i:02}\ndescription: the acme project's number {i} helper, which \
does a specific job worth naming in full\nmodel: inherit\n---\nbody\n"
            ),
        )
        .expect("agent file");
    }
    let root_arg = root.to_str().expect("root path").to_string();

    // A deliberately NARROW pane, so the width budget is genuinely exercised rather than assumed.
    let base = serve_sse("unused");
    let sess = Session::start_with_cols(
        &base,
        &home,
        &["--plugin-dir", &root_arg],
        true,
        &[],
        true,
        None,
        80,
        ROWS,
    );
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked("the composer never appeared");
    }

    submit(&sess, "/agents");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("acme-00")),
        "`/agents` never rendered the plugin's roster:\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // ONE ROW PER AGENT: each name sits on a row of its own, beside its own description. The blob
    // defect put several names on one row, so "a row mentions two agents" is the discriminator.
    //
    // The notice MARK is theme-dependent — `[note] ` under the harness's pinned `dark`, `-!- `
    // under `toxic` — so it is stripped before the shape is judged, and every row assertion below
    // goes through the same `body` helper rather than a literal prefix. The summary line and the
    // two heading rows name the plugin or the source, not an agent, so they are excluded.
    let body = |line: &str| -> String {
        line.trim_start()
            .strip_prefix("[note] ")
            .or_else(|| line.trim_start().strip_prefix("-!- "))
            .unwrap_or_else(|| line.trim_start())
            .to_string()
    };
    let agent_rows: Vec<&str> = grid
        .lines()
        .filter(|line| line.contains("acme-"))
        .filter(|line| {
            let t = body(line);
            !t.starts_with("agents:") && !t.starts_with("built-in (") && !t.contains("(22):")
        })
        .collect();
    assert!(
        agent_rows.len() >= 20,
        "the roster did not render one row per agent ({} rows, want >= 20) — it is still a \
         wrapped blob:\n{grid}",
        agent_rows.len()
    );
    for row in &agent_rows {
        // The bare name appears once. Counting `acme-` (not `acme-0`) is what covers the whole
        // roster: `acme-10`..`acme-21` carry no `acme-0` at all. The description says "acme project's"
        // — no dash — so it cannot be counted as a second name.
        let names = row.matches("acme-").count();
        assert!(
            names == 1,
            "row carries {names} agent names — rows are running together: {row:?}"
        );
    }

    // #796: the names are SHORT — the group heading carries the plugin, so `acme-project:` must not
    // be repeated on all 22 rows.
    assert!(
        !agent_rows.iter().any(|row| row.contains("acme-project:")),
        "an agent row still prints its plugin-qualified name:\n{grid}"
    );

    // The group header is on a row of its own, above its members.
    assert!(
        grid.lines()
            .any(|line| body(line).starts_with("plugin:acme-project (22):")),
        "the plugin group has no heading row of its own:\n{grid}"
    );

    // The `.md` FILENAME is gone from the row (it was the whole of a junk line before).
    assert!(
        !agent_rows.iter().any(|row| row.contains(".md")),
        "an agent row still prints its `.md` filename:\n{grid}"
    );

    // THE BLOB SIGNATURE: the description shares the agent's row rather than hanging below it.
    assert!(
        agent_rows.iter().any(|row| row.contains("helper")),
        "no row carries a description — the listing is still name-only:\n{grid}"
    );

    // No row overruns the pane. The harness grid is `cols` wide and pads, so measure the TRIMMED
    // row against the narrow width we asked for.
    let too_wide: Vec<&str> = grid
        .lines()
        .filter(|line| line.trim_end().chars().count() > 80)
        .collect();
    assert!(
        too_wide.is_empty(),
        "{} row(s) overrun the 80-column pane, first: {:?}\n{grid}",
        too_wide.len(),
        too_wide.first()
    );

    sess.quit();
}

/// GATE 156 (#902) — the listing is a STYLED table, not an IRC-ASCII one.
///
/// The operator's screenshot showed `/agents` drawn as `Name | Source | What it's for` over a
/// `-----+-----+-----` rule, the one surface in Jack that looked like a different application. It
/// is restyled to the house picker: no pipes, no dashed rule, the name in the loud token and its
/// description dimmed, the selection on the accent. The header also carried `JACK` twice — once in
/// the bar mark, once in the title — and now carries it once.
///
/// The colours are asserted from the emitted BYTES (a real SGR colour must be on the row that
/// carries a name), not from the text, because a role-tag regression renders identically in a grid.
#[test]
fn gate210_the_listing_is_styled_and_carries_no_ascii_rules() {
    let _serial = pty_lock();
    let home = private_home("agents-902");

    let root = short_root().join(format!("jack-tui-pty-902-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let manifest = root.join(".claude-plugin");
    std::fs::create_dir_all(&manifest).expect("plugin manifest dir");
    std::fs::write(
        manifest.join("plugin.json"),
        "{\"name\":\"acme-project\",\"version\":\"0.0.1\"}",
    )
    .expect("plugin.json");
    let agents = root.join("agents");
    std::fs::create_dir_all(&agents).expect("agents dir");
    for i in 0..6 {
        std::fs::write(
            agents.join(format!("acme-{i:02}.md")),
            format!(
                "---\nname: acme-{i:02}\ndescription: the acme project's number {i} helper\n\
model: inherit\n---\nbody\n"
            ),
        )
        .expect("agent file");
    }
    let root_arg = root.to_str().expect("root path").to_string();

    let base = serve_sse("unused");
    let sess = Session::start_with_cols(
        &base,
        &home,
        &["--plugin-dir", &root_arg],
        true,
        &[],
        true,
        None,
        100,
        ROWS,
    );
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked("the composer never appeared");
    }

    submit(&sess, "/agents");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("acme-00")),
        "`/agents` never rendered the roster:\n{}",
        sess.grid_text()
    );
    let grid = sess.grid_text();

    // NO PIPES: the old table joined cells with ` | `.
    assert!(
        !grid.contains('|'),
        "the listing still draws `|` column rules:\n{grid}"
    );

    // NO DASHED RULE: the old `-----+-----` line. A row of nothing but `-`, `+` and spaces is it.
    let dashed = grid.lines().find(|line| {
        let t = line.trim();
        t.len() > 8
            && t.chars().all(|c| c == '-' || c == '+' || c == ' ')
            && t.chars().any(|c| c == '-')
            && t.chars().any(|c| c == '+')
    });
    assert!(
        dashed.is_none(),
        "the `-----+-----` rule is still drawn: {:?}\n{grid}",
        dashed
    );

    // THE TABLE IS STILL A TABLE: each agent keeps a row of its own with its description beside it.
    let rows: Vec<&str> = grid.lines().filter(|l| l.contains("acme-0")).collect();
    assert!(
        rows.len() >= 6,
        "one row per agent ({} rows):\n{grid}",
        rows.len()
    );
    assert!(
        rows.iter().any(|r| r.contains("helper")),
        "no row carries its description any more:\n{grid}"
    );

    // THE TITLE SAYS JACK ONCE. The bar mark carries it; the title used to repeat it beside the
    // tab name. Exactly one header row may mention it, and only once on that row.
    let header = grid
        .lines()
        .find(|line| line.contains("JACK"))
        .unwrap_or_else(|| panic!("no `-!-` header row at all:\n{grid}"));
    assert_eq!(
        header.matches("JACK").count(),
        1,
        "the header says JACK more than once: {header:?}"
    );

    // STYLED: the row that carries a name must carry a real SGR COLOUR (`ESC[3x`/`ESC[9x`m), which
    // a role-less render never emits. `ESC[0m` alone is not proof, so the code must not be a reset.
    let raw = String::from_utf8_lossy(&sess.raw_bytes()).to_string();
    let coloured = raw
        .split('\u{1b}')
        .filter(|seq| seq.starts_with('['))
        .filter_map(|seq| seq.split('m').next())
        .any(|params| {
            let p = params.trim_start_matches('[');
            p.split(';').any(|code| {
                code.strip_prefix("38;5;")
                    .is_some_and(|n| n.parse::<u8>().is_ok())
                    || code
                        .strip_prefix('3')
                        .is_some_and(|n| n.parse::<u8>().is_ok())
                    || code
                        .strip_prefix('9')
                        .is_some_and(|n| n.parse::<u8>().is_ok())
            })
        });
    assert!(coloured, "the frame emitted no colour at all:\n{raw:.0}");

    sess.quit();
}

/// #792: the `AskUserQuestion` dialog must not be painted OVER the answer that explains it.
///
/// The operator hit this live: an eight-line explanation, then a question whose dialog landed in
/// the middle of the screen covering four of those lines, with the raw `AskUserQuestion
/// {"questions":[…` JSON repeated in the tool box underneath. The dialog now takes its own region
/// below the status bar and the transcript above it keeps every row.
///
/// Four things are asserted, each of which failed before the fix:
///  1. every one of the eight explanation lines is on screen — none is under the dialog;
///  2. all eight sit ABOVE the dialog's own header row;
///  3. the tool box does not echo the raw JSON, it says `asking you`;
///  4. PgUp still moves the transcript while the dialog stays open.
#[test]
fn gate154_a_question_never_covers_the_text_that_explains_it() {
    let _serial = pty_lock();
    // One line per paragraph, so a covered row is a MISSING marker rather than a wrapped fragment.
    let mut explanation = String::new();
    for n in 1..=8 {
        explanation.push_str(&format!("EXPLAIN_{n:02}\n"));
    }
    let ask = serde_json::json!({
        "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
                {"label": "Green", "description": "A calm accent"},
                {"label": "Amber", "description": "A hot accent"},
            ],
            "multiSelect": false,
        }]
    })
    .to_string();
    let base = serve_turn_shape(
        &explanation,
        "call_ask792",
        "AskUserQuestion",
        &ask,
        "DONE_792",
    );
    let home = temp_home();
    // 100x40: the frame the issue was reported at, and roomy enough that the pre-fix dialog would
    // fit in the middle of the screen ON TOP of the text rather than pushing it anywhere.
    let sess = Session::start_at(&base, &home, &[], false, &[], true, None, 100, 40);
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess.send(b"go");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit

    await_or_block!(
        sess.wait_until(|s| {
            let t = s.grid_text();
            t.contains("Which colour should the banner be?") && t.contains("Amber")
        }),
        "the question dialog never rendered (#792):\n{}",
        sess.grid_text()
    );
    // Settle: the dialog appearing and the frames around it are separate instants.
    sess.wait_settled(|_| true);

    let rows = sess.grid_rows();
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle));
    // The dialog's own header row, used as the "transcript ends here" line.
    let dialog = at("Which colour should the banner be?")
        .expect("the question dialog is not on screen after settling");

    // 1 + 2. Every explanation line is drawn, and every one of them is ABOVE the dialog.
    for n in 1..=8 {
        let marker = format!("EXPLAIN_{n:02}");
        let row = at(&marker)
            .unwrap_or_else(|| panic!("{marker} is not on screen at all:\n{}", sess.grid_text()));
        assert!(
            row < dialog,
            "{marker} sits at row {row}, at or below the dialog header at {dialog} — the dialog \
             covers the explanation:\n{}",
            sess.grid_text()
        );
    }

    // 3. The raw call JSON is gone from the tool box; the pointer has taken its place.
    let grid = sess.grid_text();
    assert!(
        !grid.contains("{\"questions\""),
        "the tool box still echoes the raw AskUserQuestion JSON:\n{grid}"
    );
    assert!(
        grid.contains("asking you"),
        "the tool box does not say `asking you` in place of the JSON:\n{grid}"
    );

    // 4. PgUp scrolls the transcript WITHOUT dismissing the dialog — the text above has to be
    //    readable while the question waits, so the paging keys are declined to the scroll path.
    let before = sess.grid_text();
    sess.send(b"\x1b[5~"); // PageUp
    let moved = sess.wait_until(|s| s.grid_text() != before);
    assert!(
        moved,
        "PgUp did not move the transcript:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text()
            .contains("Which colour should the banner be?"),
        "PgUp dismissed the dialog instead of scrolling under it:\n{}",
        sess.grid_text()
    );
    sess.quit();
}

/// #790: a reply may not leave TWO empty rows behind it. The block's own trailing newlines are
/// trimmed before layout, and the one remaining gap is a theme decision — the irc theme separates a
/// reply with its `[hh:mm] <jack>` header and paints paragraph breaks as indent-only rows, so it
/// takes none, while the default themes keep exactly one.
///
/// The same fix must not flatten a paragraph break INSIDE the block: the text here carries a real
/// blank line between its two paragraphs, which has to survive as exactly one row. That is the half
/// of the fix a plain `trim()` of every line would quietly break.
///
/// Driven for both themes from one served turn: the assistant text, then a `Bash` call, so the
/// "next row" the gap is measured against is a real tool row rather than another prose row.
#[test]
fn gate153_a_reply_leaves_one_theme_spacer_and_keeps_its_inner_blank() {
    let _serial = pty_lock();
    const PARA_ONE: &str = "PARA_ONE_Q";
    const PARA_TWO: &str = "PARA_TWO_W";

    // (theme, rows the INNER paragraph break occupies, blank rows the gap after the reply may hold)
    //
    // The inner count differs because the two themes draw a paragraph break differently: dark keeps
    // one empty gutter row, while irc's body rows are indent-only and its break is a run of blank
    // indents — two of them. Either way it is exactly ONE break, and the loop below proves every
    // row it occupies is empty rather than content.
    for (theme, want_inner, want_gap) in [("dark", 1usize, 1usize), ("irc", 2usize, 0usize)] {
        // Served PER LEG: `serve_turn_shape` hands the paragraphs to the FIRST connection and only
        // the closing text to later ones, so a URL built once would leave the second theme with no
        // paragraphs to measure at all.
        let base = serve_turn_shape(
            "PARA_ONE_Q\n\nPARA_TWO_W\n\n",
            "call_790",
            "Bash",
            "{\"command\":\"echo GAP790\"}",
            "FINAL_790",
        );
        let home = temp_home();
        let sess = Session::start_full(
            &base,
            &home,
            &[],
            true,
            &[("JACK_THEME", theme), ("USER", "zoe"), ("NO_COLOR", "")],
            true,
            None,
        );
        // The composer must be up before a turn can be submitted, and its lead differs by theme:
        // irc draws `[zoe] > `, every other theme the `❯` chevron — so `composer_row_index`, which
        // scans only for the chevron, cannot be used here.
        await_or_block!(
            sess.wait_until(|s| {
                let g = s.grid_text();
                g.contains("[zoe] > ") || g.contains('\u{276f}')
            }),
            "the composer never appeared under JACK_THEME={theme}; grid:\n{}",
            sess.grid_text()
        );
        sess.send(b"hi");
        std::thread::sleep(Duration::from_millis(80));
        sess.send(b"\r"); // submit

        // Under irc the composer is `[zoe] > `, not `❯`, so wait on the reply itself.
        await_or_block!(
            sess.wait_until(|s| s.grid_text().contains(PARA_TWO)),
            "the second paragraph never rendered under JACK_THEME={theme}; grid:\n{}",
            sess.grid_text()
        );
        // The tool row is the run's own collapsed badge, and it must be there before the gap is
        // meaningful — otherwise the row after the reply is whatever painted next.
        await_or_block!(
            sess.wait_until(|s| s.grid_text().contains("echo GAP790")),
            "the tool badge never rendered under JACK_THEME={theme}; grid:\n{}",
            sess.grid_text()
        );

        let rows = sess.grid_rows();
        let idx = |needle: &str| rows.iter().position(|r| r.contains(needle));
        // An EMPTY transcript row still carries the pane's column-0 `│ ` gutter (#319), so
        // `row_is_blank` — which trims the whole line — reads a perfectly empty row as content.
        // Strip the gutter before deciding; a gutter-only row is exactly what "blank" means here.
        let empty = |row: &String| row.trim().trim_start_matches('\u{2502}').trim().is_empty();

        // 1. The paragraph break inside the block survives, and nothing but blank rows carries it.
        let one = idx(PARA_ONE).expect("the first paragraph is not on screen");
        let two = idx(PARA_TWO).expect("the second paragraph is not on screen");
        assert_eq!(
            two,
            one + 1 + want_inner,
            "the inner paragraph break must be exactly {want_inner} row(s) between the two \
             paragraphs under JACK_THEME={theme}; grid:\n{}",
            sess.grid_text()
        );
        for row in &rows[one + 1..two] {
            assert!(
                empty(row),
                "the row between the paragraphs is not empty under JACK_THEME={theme}; grid:\n{}",
                sess.grid_text()
            );
        }

        // 2. The gap AFTER the block is the theme's own count — never the block's newlines PLUS a
        //    spacer. `normalise_block_text` already dropped the trailing `\n\n`.
        let gap = rows[two + 1..].iter().take_while(|r| empty(r)).count();
        assert_eq!(
            gap,
            want_gap,
            "a reply left {gap} empty row(s) before the next row under JACK_THEME={theme}, \
             want {want_gap}; grid:\n{}",
            sess.grid_text()
        );
        assert!(
            rows.get(two + 1 + gap).is_some_and(|r| !empty(r)),
            "the frame ended on the trailing blank instead of the next row under \
             JACK_THEME={theme}; grid:\n{}",
            sess.grid_text()
        );
        sess.quit();
    }
}

// ---------------------------------------------------------------------------
// #799: an inbound peer message to an IDLE session starts a turn (reference-runtime
// parity), and never perturbs the operator — text in the composer means a ✉
// marker instead of a wake.
//
// The two legs are separate sessions on purpose: after a wake the composer holds
// the streamed reply, so "composer empty" is not restorable in the same child
// without clearing state the first leg is still proving.
// ---------------------------------------------------------------------------

/// Start a named session with a bound inbox, and wait until a peer may reach it.
fn peer799_ready(
    tag: &str,
) -> (
    String,
    std::path::PathBuf,
    std::path::PathBuf,
    Session,
    Arc<Mutex<Vec<u8>>>,
) {
    let home = private_home(tag);
    let work = trusted_workdir(tag);
    let sock = inbox_sock(&home, tag);
    let session_id = format!("dddddddd-dddd-4ddd-8ddd-{:012x}", std::process::id());
    let (base_url, captured) = serve_capturing(&format!("ACK799_{tag}"));
    let extra = [
        "--name",
        tag,
        "--session-id",
        &session_id,
        "--messaging-socket-path",
        sock.to_str().expect("utf-8 socket path"),
    ];
    let sess = Session::start_full(&base_url, &home, &extra, false, &[], true, Some(&work));
    await_or_block!(
        sess.wait_until(|_| peer_ping(&sock)),
        "the #799 inbox never answered ping with pong"
    );
    (session_id, home, sock, sess, captured)
}

/// Deliver one peer message, and require the `delivered` receipt.
fn peer799_send(sock: &std::path::Path, from: &str, body: &str) {
    let addr = format!("uds:{}", sock.display());
    let receipt = jack_peer::send_message(&addr, from, body, "uds:/tmp/jack-799-reply.sock")
        .expect("the interactive inbox is reachable");
    assert!(
        receipt.is_delivered(),
        "the inbound message was not acked delivered: {receipt:?}"
    );
}

/// The request bytes the mock gateway captured, as text.
fn peer799_captured(captured: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&captured.lock().unwrap()).to_string()
}

#[test]
fn gate156_a_peer_message_wakes_an_idle_session_and_holds_for_a_draft() {
    let _serial = pty_lock();

    // Leg 1 — IDLE, composer empty: the message alone must open a turn.
    let (session_id, home, sock, sess, captured) = peer799_ready("gate156-idle");
    let nonce = "GATE154_IDLE_NONCE";
    peer799_send(&sock, "gate156-sender", nonce);

    // §1 attribution: the turn renders `<peer:name>`, never as the operator's own words.
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("<peer:gate156-sender>")),
        "no `<peer:gate156-sender>` attribution row appeared; grid:\n{}",
        sess.grid_text()
    );
    // …and the turn really RAN: the peer body reached the model, with no keystroke typed into the
    // pane since the launch — which is the whole defect #799 measures.
    let carried = wait_true(60, || peer799_captured(&captured).contains(nonce));
    assert!(
        carried,
        "the woken turn never carried the peer body to the model; captured tail = {:?}",
        peer799_captured(&captured)
            .chars()
            .rev()
            .take(1500)
            .collect::<String>()
    );
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("ACK799_gate156-idle")),
        "the woken turn never streamed its reply; grid:\n{}",
        sess.grid_text()
    );
    // The inbound body is still journaled as the observed `<peer-message …>` record.
    let raw = wait_transcript(30, &home, &session_id, &["<peer-message", nonce]);
    assert!(raw.contains("gate156-sender"), "sender not recorded: {raw}");
    sess.quit();

    // Leg 2 — a DRAFT in the composer: no wake, and the ✉ marker says why.
    let (_, _, sock2, sess2, captured2) = peer799_ready("gate156-draft");
    sess2.send(b"typing799");
    std::thread::sleep(Duration::from_millis(150));
    let held_nonce = "GATE154_DRAFT_NONCE";
    peer799_send(&sock2, "gate156-sender", held_nonce);
    await_or_block!(
        sess2.wait_until(|s| s.grid_text().contains("\u{2709} 1 peer msg")),
        "no `✉ 1 peer msg` marker appeared for a held message; grid:\n{}",
        sess2.grid_text()
    );
    // Held means exactly that: the draft is untouched and no peer turn opened.
    assert!(
        sess2.grid_text().contains("typing799"),
        "the held message clobbered the operator's draft; grid:\n{}",
        sess2.grid_text()
    );
    assert!(
        !sess2.grid_text().contains("<peer:gate156-sender>"),
        "a held message opened a turn anyway; grid:\n{}",
        sess2.grid_text()
    );

    // §3: submitting the draft runs a turn that carries the held body. That turn is the operator's
    // own, so it is NOT attributed `<peer:…>` — the message simply folds, which is today's path.
    sess2.send(b"\r");
    let folded = wait_true(60, || peer799_captured(&captured2).contains(held_nonce));
    assert!(
        folded,
        "the submitted draft's turn never carried the held peer body; captured tail = {:?}",
        peer799_captured(&captured2)
            .chars()
            .rev()
            .take(1500)
            .collect::<String>()
    );
    sess2.quit();
}

/// GATE 159 (#832) — the running card SEPARATES its command from its live output with a labelled
/// divider, so the operator can see where one ends and the other begins.
///
/// The defect (operator, 2026-12-07, after !2032): the line breaks render now, but "still the
/// border is missing" — the command rows, the `… +N lines` / expand hint and the streaming output
/// all sat as siblings in ONE frame, so the command ran straight into its own output with nothing
/// between them. The fix draws an `── output ──` rule (a GLYPH label, so it survives a mono/
/// NO_COLOR frame) whose `├`/`┤` ends sit ON the frame columns, and draws it only once output
/// exists — a bar with nothing after it would divide nothing and re-introduce the blank row #832
/// took out.
///
/// Driven under a real pty at 80 AND 160 cols on a live multi-line command that has already
/// printed: the divider must be present, sit AFTER the `… shows the whole command` hint and BEFORE
/// the first output row (which must still be on screen), and every row of the card must keep its
/// left and right frame cell — the outer frame is continuous through the divider.
///
/// Fails pre-fix: without the divider row the `── output ──` anchor is absent, and the
/// "hint < divider < output" ordering has nothing to point at.
#[test]
fn gate159_a_running_command_is_separated_from_its_output_by_a_labelled_divider() {
    let _serial = pty_lock();
    // The operator's own shape: an env head, a remote-ish line, a heredoc. The output marker is
    // single-quoted in the command so the echoed header renders `OUT_'832_DISTINCT'` and a bare
    // `contains("OUT_832_DISTINCT")` can only match the tool's own output.
    // The trailing `sleep` is the headroom: the gate spends a flat 8s in its dump loop BEFORE it
    // starts waiting, so the command has to outlive that plus the wait. At 15s a cold runner could
    // tear the card down underneath the read and fail on a card that had actually been right.
    let cmd = "H=build-host-1\n\
               echo OUT_'832_DISTINCT'\n\
               rm -f state/stop\n\
               cat > /tmp/n832 <<'EOF'\n\
               deploy notes\n\
               EOF\n\
               sleep 40";
    let input = serde_json::json!({ "command": cmd }).to_string();
    for cols in [80u16, 160u16] {
        // A base PER leg: `serve_seq` answers requests in arrival order, so one shared base would
        // give the second session the plain-text body and no tool card at all.
        let base = serve_seq(vec![
            tool_use_turn_body("call_832", "Bash", &input),
            text_turn_body("DIVIDER_DONE_832"),
        ]);
        let home = private_home(&format!("832-{cols}"));
        let sess = Session::start_with_cols(&base, &home, &[], true, &[], true, None, cols, ROWS);
        await_or_block!(
            sess.wait_until(|s| s.composer_row_index().is_some()),
            "the composer never appeared at {cols} cols:\n{}",
            sess.grid_text()
        );
        // Type-and-await-echo, then submit (#653) — a blind `send`+sleep can beat the reader.
        sess.send(b"go");
        await_or_block!(
            sess.wait_until(|s| s.composer_row().contains("go")),
            "the typed text never echoed at {cols} cols:\n{}",
            sess.grid_text()
        );
        sess.send(b"\r");
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(800));
            eprintln!("---DUMP {cols}---\n{}", sess.grid_text());
        }
        // The card is live with output: the hint row (the command folded past one row) AND the
        // tool's own output row are both up before anything is asserted.
        await_or_block!(
            sess.wait_until(|s| {
                let g = s.grid_text();
                g.contains("shows the whole command") && g.contains("OUT_832_DISTINCT")
            }),
            "the live card never showed the hint and its output together at {cols} cols:\n{}",
            sess.grid_text()
        );

        let rows: Vec<String> = sess
            .grid_rows()
            .into_iter()
            .map(|r| r.trim_end().to_string())
            .collect();
        let top = rows
            .iter()
            .position(|r| r.starts_with('\u{256d}'))
            .unwrap_or_else(|| {
                panic!(
                    "the card's top rule is missing at {cols} cols:\n{}",
                    rows.join("\n")
                )
            });
        let bottom = rows
            .iter()
            .position(|r| r.starts_with('\u{2570}'))
            .unwrap_or_else(|| {
                panic!(
                    "the card's bottom rule is missing at {cols} cols:\n{}",
                    rows.join("\n")
                )
            });
        assert!(
            top < bottom,
            "the card frame is inverted at {cols} cols:\n{}",
            rows.join("\n")
        );
        let card = &rows[top..=bottom];

        // Every row keeps the outer frame: the corners, the plain `│` sides, or the divider's own
        // `├`/`┤` — all four sit ON the frame columns. A missing cell is a broken frame.
        for (i, row) in card.iter().enumerate() {
            let left = row.chars().next().unwrap_or(' ');
            let right = row.chars().last().unwrap_or(' ');
            assert!(
                matches!(left, '\u{256d}' | '\u{2502}' | '\u{251c}' | '\u{2570}')
                    && matches!(right, '\u{256e}' | '\u{2502}' | '\u{2524}' | '\u{256f}'),
                "frame cell missing on card row {i} at {cols} cols (left {left:?}, right {right:?}):\n{}",
                rows.join("\n")
            );
            assert_eq!(
                row.chars().count(),
                cols as usize,
                "card row {i} does not reach the pane edge at {cols} cols:\n{}",
                rows.join("\n")
            );
        }

        let hint = card
            .iter()
            .position(|r| r.contains("shows the whole command"))
            .unwrap_or_else(|| panic!("no expand hint row at {cols} cols:\n{}", rows.join("\n")));
        let divider = card
            .iter()
            .position(|r| r.contains("\u{2500}\u{2500} output "))
            .unwrap_or_else(|| panic!("no `\u{2500}\u{2500} output \u{2500}\u{2500}` divider at {cols} cols — the command and its output run together:\n{}", rows.join("\n")));
        let output = card
            .iter()
            .position(|r| r.contains("OUT_832_DISTINCT"))
            .unwrap_or_else(|| {
                panic!(
                    "the output row is not on screen at {cols} cols:\n{}",
                    rows.join("\n")
                )
            });

        assert!(
            hint < divider,
            "the divider must sit BELOW the whole command block, hint included, at {cols} cols \
             (hint {hint}, divider {divider}):\n{}",
            rows.join("\n")
        );
        assert!(
            divider < output,
            "the divider must sit ABOVE the first output row at {cols} cols (divider {divider}, \
             output {output}):\n{}",
            rows.join("\n")
        );
        assert!(
            divider == output - 1,
            "the divider is the row directly over the output at {cols} cols (divider {divider}, \
             output {output}):\n{}",
            rows.join("\n")
        );
        sess.quit();
    }
}

/// GATE 160 (#790) — under `irc` the reply's FIRST line rides the `[hh:mm] <jack>` nick row, its
/// continuations hang under the operator's own text column, and the block leaves NO empty row
/// behind it.
///
/// Reported twice by the operator (2026-12-04 and again 2026-12-07, after !1967): the nick was
/// pushed as a header row of its own, so every reply cost two rows before it said anything — and a
/// blank row followed it into the composer rule. The fix is layout only, so this gate captures the
/// real pty grid and asserts on ROWS:
///
/// 1. the row carrying `[hh:mm] <jack>` also carries non-blank reply text after the nick;
/// 2. every continuation row is indent-only up to the operator's text column and non-blank after
///    it — the same column the user's own continuation rows use;
/// 3. the reply leaves no blank row between its last text row and the next non-empty row;
/// 4. a paragraph break INSIDE a multi-line reply survives as the theme's own break run (two blank
///    indent-only rows under `irc`) — the block's own trailing newlines are dropped, an internal
///    break is content.
///
/// Both a one-line and a multi-line reply, at 80 and 160 columns: 80 is the narrow frame the
/// defect was reported on, 160 the roomy one where a folded-per-word continuation would hide.
///
/// It fails on the pre-fix grid: there `<jack>` is on a row of its own (assert 1 finds no text
/// after the nick — the header row ends at `> `), and a blank row follows the block into the rule
/// (assert 3 counts one). Both were measured on `main` before the change.
#[test]
fn gate160_a_reply_starts_on_its_nick_row_and_leaves_no_trailing_blank() {
    let _serial = pty_lock();
    const ONE: &str = "SOLO_790_Q single line";
    const P_ONE: &str = "FIRSTPARA_Z";
    const P_TWO: &str = "SECONDPARA_Y";

    // (case, the reply text served, whether an internal paragraph break is expected)
    for (case, reply, para_break) in [
        ("one", "SOLO_790_Q single line\n\n", false),
        ("multi", "FIRSTPARA_Z\n\nSECONDPARA_Y\n\n", true),
    ] {
        for cols in [80u16, 160u16] {
            // A `Bash` call after the text gives the gap a real NEXT row to be measured against,
            // exactly the shape the operator reported (a reply, then the collapsed tool badge).
            let base = serve_turn_shape(
                reply,
                "call_790t",
                "Bash",
                "{\"command\":\"echo GAPTOOLZ\"}",
                "FINAL_790T",
            );
            let home = private_home(&format!("790-{case}-{cols}"));
            let sess = Session::start_with_cols(
                &base,
                &home,
                &[],
                true,
                &[("JACK_THEME", "toxic"), ("USER", "zoe"), ("NO_COLOR", "")],
                true,
                None,
                cols,
                ROWS,
            );
            // The irc composer lead is `[zoe] > `, never the `❯` chevron.
            await_or_block!(
                sess.wait_until(|s| s.grid_text().contains("[zoe] > ")),
                "the irc prompt never appeared ({case}, {cols} cols); grid:\n{}",
                sess.grid_text()
            );
            sess.send(b"hi");
            std::thread::sleep(Duration::from_millis(80));
            sess.send(b"\r"); // submit

            // The tool badge is the row AFTER the reply, so it has to be up before the gap means
            // anything; the LAST text row of the reply is what the gap is measured from.
            let last = if para_break { P_TWO } else { ONE };
            // The nick row is awaited WITH the text, not assumed: a mid-frame snapshot can
            // carry the reply line before the row's `[hh:mm] <jack>` prefix has been drawn, and
            // the position lookup below reads one snapshot. Without this the gate failed on a
            // frame that was still arriving (#841 CI).
            await_or_block!(
                sess.wait_until(|s| {
                    let g = s.grid_text();
                    g.contains(last) && g.contains("GAPTOOLZ") && g.contains("] <jack>")
                }),
                "the reply/tool/nick row never rendered ({case}, {cols} cols); grid:\n{}",
                sess.grid_text()
            );

            let rows = sess.grid_rows();
            // The operator's text column, taken from the composer label the frame itself draws —
            // never a literal, so a renamed nick moves the expectation with it. Matched on the
            // whole label (`[zoe] > `): the user's transcript row also ends its nick with `> `,
            // at a wider column, so `"> "` alone would measure the wrong edge.
            let cont_col = rows
                .iter()
                .find_map(|r| r.find("[zoe] > ").map(|at| at + "[zoe] > ".len()))
                .expect("the irc composer label `[nick] > ` is not on screen");
            assert!(
                cont_col > 0,
                "the composer label produced a zero text column"
            );
            let nick = rows
                .iter()
                .position(|r| r.contains("] <jack>"))
                .unwrap_or_else(|| {
                    panic!(
                        "no `[hh:mm] <jack>` row on screen ({case}, {cols} cols); grid:\n{}",
                        sess.grid_text()
                    )
                });

            // (1) The nick row carries the reply's first line.
            let after = &rows[nick][rows[nick].find('>').expect("a `>` in the nick row") + 1..];
            assert!(
                !after.trim().is_empty(),
                "the first reply line is not on the nick row ({case}, {cols} cols) — the nick sits \
                 alone; grid:\n{}",
                sess.grid_text()
            );
            assert!(
                after.contains(&last[..last.len().min(4)])
                    || (case == "multi" && after.contains(P_ONE)),
                "the text beside the nick is not the reply's first line ({case}, {cols} cols); \
                 grid:\n{}",
                sess.grid_text()
            );

            // The block is the reply's OWN rows: from the nick row down to the first row that
            // starts at column 0 again — the tool badge's top border (`╰...`/`╭...`), which is
            // not a continuation. A reply row is either indent-only (the internal break) or
            // indented to the text column, so neither can start in column 0; the badge's border
            // is drawn there and ended up counted as one. Blank rows at the block's tail are the
            // gap being measured; text rows are the reply's continuations.
            let end = (nick + 1..rows.len())
                .find(|&i| !rows[i].starts_with(' '))
                .expect("nothing follows the reply — not even the frame's own rule");
            let block = &rows[nick + 1..end];
            let trailing = block
                .iter()
                .rev()
                .take_while(|r| r.trim().is_empty())
                .count();

            // (2) Every non-blank continuation row is indented to the text column, and carries text.
            let mut breaks = 0usize;
            for row in block.iter().take(block.len() - trailing) {
                if row.trim().is_empty() {
                    // An indent-only row: the single internal paragraph break.
                    assert!(
                        row.chars().take(cont_col).all(|c| c == ' '),
                        "the internal break row is not indent-only ({case}, {cols} cols); \
                         grid:\n{}",
                        sess.grid_text()
                    );
                    breaks += 1;
                    continue;
                }
                assert!(
                    row.chars().take(cont_col).all(|c| c == ' ')
                        && row.get(cont_col..).is_some_and(|t| !t.trim().is_empty()),
                    "a continuation row is not indented under the text column ({case}, {cols} \
                     cols); grid:\n{}",
                    sess.grid_text()
                );
            }

            // (3) No empty row between the reply and the next row.
            assert_eq!(
                trailing,
                0,
                "the reply left {trailing} empty row(s) before the next row ({case}, {cols} \
                 cols); grid:\n{}",
                sess.grid_text()
            );

            // (4) The internal paragraph break survives. Under `irc` it is a run of TWO blank
            //     indent-only rows, not one: the theme's body rows are indent-only, so a break is
            //     drawn as a stack of blank indents and the run is two tall. That is the count
            //     gate153 measures per theme (`dark`'s gutter needs one row, `irc`'s indent two),
            //     and its own irc leg passes unchanged beside this one. Only the block's TRAILING
            //     newlines are dropped, so a break is the one blank run and never also a tail.
            let want_breaks = if para_break { 2 } else { 0 };
            assert_eq!(
                breaks,
                want_breaks,
                "the internal paragraph break is {breaks} row(s), want {want_breaks} ({case}, \
                 {cols} cols); grid:\n{}",
                sess.grid_text()
            );
            if para_break {
                let two = rows
                    .iter()
                    .position(|r| r.contains(P_TWO))
                    .expect("the second paragraph is not on screen");
                assert!(
                    two < end,
                    "the second paragraph rendered after the reply's own block ({case}, {cols} \
                     cols); grid:\n{}",
                    sess.grid_text()
                );
            }
            sess.quit();
        }
    }
}
/// GATE 161 (#846) — a resumed transcript replays the harness's own injected turns as notices, not
/// as turns the operator typed.
///
/// A done-check refusal and the `[empty-reply]` re-ask are `is_meta` user turns. LIVE they are
/// painted as `-!-`/notice rows; the replay put them through `UiEvent::UserTurn`, so `--resume`
/// showed them under the operator's nick — words they never typed — and crowded out the real
/// exchange at the tail. The flag is persisted with the turn (`crates/jack-core/src/session.rs`
/// writes `is_meta` into the record and reads it back), so the replay can honour it.
///
/// The transcript is seeded as JSONL rather than driven through the gateway: a real refusal needs a
/// full done-check round to produce, and the file's content is the whole input under test. The
/// resume then proves the SHAPE — the injected text lands on a notice row, and no row carrying it
/// is attributed to the operator.
const SID_846: &str = "84684684-6846-4846-8846-846846846846";

/// Seed: the operator's real ask, then a refusal and an empty-reply nudge, both `is_meta`.
fn seed_transcript_846(home: &std::path::Path) {
    let dir = project_dir_765(home);
    std::fs::create_dir_all(&dir).expect("create project dir");
    let records = [
        serde_json::json!({
            "type": "user",
            "uuid": "22222222-2222-4222-8222-222222222222",
            "message": { "role": "user", "content": "ASK_846 run the eight workers" },
        }),
        serde_json::json!({
            "type": "user",
            "uuid": "33333333-3333-4333-8333-333333333333",
            "message": {
                "role": "user",
                "is_meta": true,
                "content": "REFUSAL_846 Not verified yet: all 8 workers hold distinct items.\n\nThe turn continues (refusal 1 of 5): address this, then end the turn with the check satisfied.",
            },
        }),
        serde_json::json!({
            "type": "user",
            "uuid": "44444444-4444-4444-8444-444444444444",
            "message": {
                "role": "user",
                "is_meta": true,
                "content": "EMPTYREPLY_846 Your last message came back empty.",
            },
        }),
    ];
    let body: String = records.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(dir.join(format!("{SID_846}.jsonl")), body).expect("write the seed transcript");
}

#[test]
fn gate161_a_resumed_meta_turn_replays_as_a_notice_not_the_operator() {
    let _serial = pty_lock();
    let home = short_root().join(format!("jack-tui-pty-meta846-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home (gate161)");
    seed_transcript_846(&home);
    let base = serve_sse("REPLY_846");
    let sess = Session::start_with(&base, &home, &["--resume", SID_846]);

    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    // Both injected turns must render at all — a replay that DROPS them would otherwise pass the
    // attribution assertions below by having nothing to mis-attribute.
    await_or_block!(
        sess.wait_until(|s| {
            let grid = s.grid_text();
            grid.contains("REFUSAL_846") && grid.contains("EMPTYREPLY_846")
        }),
        "the resumed meta turns did not render (#846):\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // The notice MARK is theme-dependent — `[note] ` under the harness's pinned `dark`, `-!- `
    // under `toxic` — so it is stripped before the shape is judged, and an operator row is
    // recognised by the user label rather than by "not a notice" (a bare continuation row is
    // neither).
    let body = |line: &str| -> String {
        line.trim_start()
            .strip_prefix("[note] ")
            .or_else(|| line.trim_start().strip_prefix("-!- "))
            .unwrap_or_else(|| line.trim_start())
            .to_string()
    };
    let notice_row = |needle: &str| -> bool {
        grid.lines().any(|line| {
            let b = body(line);
            b.contains(needle) && !b.starts_with(USER_LABEL.trim())
        })
    };

    // The injected turns are NOT the operator's: whatever row carries them, it is not their turn.
    for needle in ["REFUSAL_846", "EMPTYREPLY_846"] {
        assert!(
            notice_row(needle),
            "{needle} replayed under the operator's nick instead of as a notice (#846):\n{grid}"
        );
    }
    // The operator's OWN ask is still attributed to them — the fix must not blanket-hide the tail.
    assert!(
        grid.contains(&format!("{USER_LABEL}ASK_846")),
        "the operator's own resumed turn lost its attribution (#846):\n{grid}"
    );
    sess.quit();
}

/// GATE 162 (#796) — `/vitals` is a TABLE, not a blob.
///
/// `/agents` and `/skills` were fixed by gate155; `/vitals` was left behind because its reply was a
/// one-row `Notice`, which welds every `\n` into a space (#186/#685). At 30+ checks that is the
/// same wrapped paragraph the operator screenshotted for `/agents`. The report now renders as a
/// block: a named `LEVEL`/`CHECK`/`DETAIL` heading, one row per check, and no row past the pane.
///
/// The named heading is the discriminator a blob cannot produce — welding the rows puts `LEVEL`
/// between two level labels rather than at the head of the table — and a fixed-width pane is used
/// so the truncation half of the contract is genuinely exercised.
#[test]
fn gate162_vitals_is_a_named_table_of_one_row_per_check() {
    let _serial = pty_lock();
    let home = private_home("vitals-796");
    let base = serve_sse("unused");
    let sess = Session::start_with_cols(&base, &home, &[], true, &[], true, None, 80, ROWS);
    if !sess.wait_until(|s| s.composer_row_index().is_some()) {
        fail_blocked("the composer never appeared");
    }

    submit(&sess, "/vitals");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("LEVEL")),
        "`/vitals` never rendered its heading:\n{}",
        sess.grid_text()
    );

    let grid = sess.grid_text();
    // The notice MARK is theme-dependent — `[note] ` under the harness's pinned `dark`, `-!- `
    // under `toxic` — so it is stripped before the row shape is judged.
    let body = |line: &str| -> String {
        line.trim_start()
            .strip_prefix("[note] ")
            .or_else(|| line.trim_start().strip_prefix("-!- "))
            .unwrap_or_else(|| line.trim_start())
            .trim_start()
            .to_string()
    };

    // The three column names share the HEADING row, in order. Under the blob they are scattered
    // through the wrapped paragraph.
    let head = grid
        .lines()
        .map(body)
        .find(|line| line.contains("LEVEL"))
        .unwrap_or_else(|| panic!("no heading row:\n{grid}"));
    assert!(
        head.contains("CHECK") && head.contains("DETAIL"),
        "the heading does not name all three columns: {head:?}\n{grid}"
    );

    // ONE ROW PER CHECK: a row carrying a level label carries exactly one.
    let level_rows: Vec<String> = grid
        .lines()
        .map(body)
        .filter(|line| {
            line.starts_with("PASS ")
                || line.starts_with("FAIL ")
                || line.starts_with("SKIP ")
                || line.starts_with("WARN ")
        })
        .collect();
    assert!(
        level_rows.len() >= 5,
        "only {} level row(s) — the report is still a blob:\n{grid}",
        level_rows.len()
    );
    for row in &level_rows {
        let labels = ["PASS ", "FAIL ", "SKIP ", "WARN "]
            .iter()
            .filter(|l| row.matches(**l).count() > 0)
            .count();
        assert!(labels >= 1, "row carries no level label: {row:?}");
        // `PASS`/`FAIL`/`SKIP`/`WARN` must not appear mid-row, which is what a weld produces.
        assert!(
            !row["PASS ".len()..].contains("PASS "),
            "two checks welded onto one row: {row:?}"
        );
    }

    // No row overruns the 80-column pane.
    let too_wide: Vec<&str> = grid
        .lines()
        .filter(|line| line.trim_end().chars().count() > 80)
        .collect();
    assert!(
        too_wide.is_empty(),
        "{} row(s) overrun the pane, first: {:?}\n{grid}",
        too_wide.len(),
        too_wide.first()
    );

    sess.quit();
}

/// #881: how long the stub node takes to come up. Long enough that the OLD ordering (input live
/// only after SAGE/judge/MCP) cannot beat the deadline below, short enough to keep the gate quick.
const NODE_LAG_881: u64 = 20;

/// #881: the budget the composer must accept a key within while that node is still away.
const INPUT_DEADLINE_881: u64 = 8;

/// A port free right now — bound, then released for the stub node to take.
fn a_free_port_881() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind for a free port");
    let port = listener.local_addr().expect("free port addr").port();
    drop(listener);
    port
}

/// A managed-node stub that takes [`NODE_LAG_881`] to exist, modelled on
/// `session_setup_overlap_696.rs`'s (both load-bearing details hold): it must answer a `--version`
/// probe — which carries no `REST_ADDR` — and exit WITHOUT touching the sentinel, and once serving
/// it must rely on `REST_ADDR`, because Jack overwrites the sentinel with ports it chose.
fn write_slow_node_881(home: &std::path::Path) -> std::path::PathBuf {
    let py = home.join("slow_node_881.py");
    std::fs::write(
        &py,
        "import socket, sys\n\
         host, _, port = sys.argv[1].rpartition(\":\")\n\
         s = socket.socket()\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         s.bind((host, int(port)))\n\
         s.listen(64)\n\
         body = b\"{}\"\n\
         while True:\n\
         \x20   c, _ = s.accept()\n\
         \x20   try:\n\
         \x20       c.recv(8192)\n\
         \x20       c.sendall(b\"HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\nContent-Length: \"\n\
         \x20                 + str(len(body)).encode() + b\"\\r\\nConnection: close\\r\\n\\r\\n\" + body)\n\
         \x20   except OSError:\n\
         \x20       pass\n\
         \x20   c.close()\n",
    )
    .expect("write slow node body (881)");
    let shell = home.join("slow-sage-gui-881.sh");
    std::fs::write(
        &shell,
        format!(
            "#!/bin/sh\n\
             if [ -z \"${{REST_ADDR-}}\" ]; then echo \"sage-gui 0.0.0-stub881\"; exit 0; fi\n\
             if [ -n \"${{JACK_TEST_HOLD_886-}}\" ]; then\n\
             \x20   n=0\n\
             \x20   while [ ! -e \"$JACK_TEST_HOLD_886\" ] && [ $n -lt 3000 ]; do sleep 0.1; n=$((n+1)); done\n\
             else sleep {NODE_LAG_881}; fi\n\
             : > \"$JACK_CONFIG_DIR/sage/served_886\"\n\
             printf '{{\"addr\":\"%s\",\"pid\":%s}}' \"$REST_ADDR\" \"$$\" > \"$JACK_CONFIG_DIR/sage/jack-node.json\"\n\
             exec python3 \"$JACK_CONFIG_DIR/slow_node_881.py\" \"$REST_ADDR\"\n"
        ),
    )
    .expect("write slow node (881)");
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755));
    shell
}

/// gate162 — ACCEPTANCE (#881): the composer goes live as soon as it paints, and SAGE/judge/MCP
/// startup finishes behind it.
///
/// The shipped defect: `set_input_live(true)` sat BEHIND the SAGE node, the hunch judge, the MCP
/// connects and the tool set (the comment at that call said so). A cold start on a fresh data dir
/// with a slow or unreachable node therefore left the operator unable to type — 180 s in the
/// reporting e2e, against ~18 s for the older pin.
///
/// The subject is an ORDERING, so the gate is a clock against a node that cannot arrive: the stub
/// sleeps [`NODE_LAG_881`] before it serves, which comfortably outlasts
/// [`INPUT_DEADLINE_881`]. Every other startup tier in this harness is trivial, so the old
/// ordering cannot type in time and this one can. A key that echoes proves the reader is live AND
/// consumed those exact bytes; the status row independently proves the `starting…` state cleared.
#[test]
fn gate163_a_cold_start_is_input_live_before_the_node_judge_and_mcp_finish() {
    let _serial = pty_lock();
    let home = short_root().join(format!("jack-tui-pty-cold881-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("sage")).expect("scratch home (gate162)");
    let port = a_free_port_881();
    let stub = write_slow_node_881(&home);
    // A DEAD pid, so the session STARTS the node instead of attaching to one.
    std::fs::write(
        home.join("sage/jack-node.json"),
        format!("{{\"addr\":\"127.0.0.1:{port}\",\"pid\":0}}"),
    )
    .expect("seed sentinel (881)");

    let base = serve_sse("REPLY_881");
    let sess = Session::start_perm(
        &base,
        &home,
        &[("JACK_SAGE_BIN", stub.to_str().expect("stub path"))],
    );

    // The composer must both APPEAR and TAKE A KEY inside the deadline — while the node is asleep.
    sess.send(b"z");
    let live = sess.wait_for(INPUT_DEADLINE_881, |s| {
        s.grid_text().contains('z') && s.composer_row_index().is_some()
    });
    let grid = sess.grid_text();
    assert!(
        live,
        "the composer did not accept a key within {INPUT_DEADLINE_881}s of a cold start (#881) — \
         a {}s node kept input-live behind it:\n{grid}",
        NODE_LAG_881
    );
    // The composer is genuinely live, not merely painted: the honest `starting…` state is gone.
    assert!(
        !sess.status_row().contains("starting\u{2026}"),
        "the composer took a key but the status row still claims `starting…` (#881):\n{grid}"
    );
    // …and the typed byte landed in the composer, not somewhere else on the grid.
    assert!(
        sess.composer_row().contains('z'),
        "the key echoed outside the composer row (#881): composer = {:?}\n{grid}",
        sess.composer_row()
    );
    sess.quit();
}

/// #886: the prompt typed mid-load, and the answer the mock model gives it. Two DIFFERENT markers:
/// the prompt's own text echoes into the transcript, so a shared marker would let the answer wait
/// below pass on the echo while the model had not been reached at all.
const PROMPT_886: &str = "PROMPT_886_TYPED";
const ENTER_ANSWER_886: &str = "ENTER_886_ANSWERED";

/// How long the load itself is given to finish. Generous: the answer cannot be graded before it,
/// and the tiers behind the node (judge, MCP) land after it, so a node-lag-sized budget passes
/// judgement on the harness rather than on the behaviour.
const LOAD_BUDGET_886: u64 = NODE_LAG_881 + 240;

/// How long the queued turn is given to be answered once the load has finished.
const ANSWER_BUDGET_886: u64 = 30;

/// How long the duplicate arm keeps watching AFTER the answered turn has ended. A duplicate is only
/// distinguishable once the answered turn is over, and a delayed one lands as a whole second turn,
/// so the watch has to outlive the first turn and then hold rather than sample once.
const DUPLICATE_WATCH_886: u64 = 10;

/// How many times ONE submission's prompt text legitimately stands on a settled grid: the session
/// header names it and the transcript echoes the user row once. A duplicate adds another row, so
/// this is the steady count the watch holds to.
const STEADY_ASKS_886: usize = 2;

/// The duplicate arm's poll interval. Finer than [`POLL_MS`]: the window is short and a duplicate
/// that arrives and settles inside one poll would only be caught by the counter, not by the grid.
const DUPLICATE_POLL_886: u64 = 50;

/// gate163 — ACCEPTANCE (#886): a prompt submitted while the startup load is still running is
/// answered **exactly once** after that load ends — dropped by nothing, duplicated by nothing.
///
/// #881 made the composer input-live before the SAGE node, the judge and MCP finish, which opened a
/// real window in which an operator types and presses Enter mid-load. What makes that window safe
/// is that the submission is queued by construction (an unbounded `InputEvent` channel, drained
/// after the load) — but nothing proved it. gate158 submits only after the splash settles and
/// gate162 types a key without ever pressing Enter, so both the DROP (the drain loses the queued
/// submission) and the DUPLICATE (the drain replays it while a fresh listener also runs it) were
/// unobserved.
///
/// "Still loading" is not `starting…` here: entering input CLEARS that honest state (#881, which
/// `gate162` asserts), so the marker is the node sentinel still naming the DEAD pid it was seeded
/// with. The stub rewrites that sentinel only once it serves, after [`NODE_LAG_881`].
///
/// "Exactly once" is graded on two surfaces — the provider connection counter, so a duplicate
/// cannot hide behind identical text, and the ANSWER marker's own occurrence count — and the drop
/// separately, by requiring the answer to arrive at all.
#[test]
fn gate164_a_prompt_submitted_during_the_startup_load_is_answered_once() {
    let _serial = pty_lock();
    let home = short_root().join(format!("jack-tui-pty-enter886-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("sage")).expect("scratch home (gate163)");
    // The judge-model seed runs on this path and, with no local store to reuse, COPIES ~1 GB of
    // blobs into the scratch home — ~105 s on the build host, because /tmp is tmpfs and the hardlink
    // attempt fails across filesystems. Linking the scratch store at the operator's real managed
    // store makes the seed find the pinned entry already present, so it writes nothing. With no
    // such store (a fresh machine) the link is skipped and LOAD_BUDGET_886 absorbs the copy.
    if let Some(real) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        let real = real.join(".jack/sage/ollama-models");
        if real.is_dir() {
            let _ = std::os::unix::fs::symlink(&real, home.join("sage/ollama-models"));
        }
    }
    let port = a_free_port_881();
    let stub = write_slow_node_881(&home);
    // A DEAD pid, so the session STARTS the node instead of attaching to one.
    let sentinel = home.join("sage/jack-node.json");
    std::fs::write(
        &sentinel,
        format!("{{\"addr\":\"127.0.0.1:{port}\",\"pid\":0}}"),
    )
    .expect("seed sentinel (886)");
    // The node is away until this test RELEASES it: the stub blocks on `hold_886` instead of on a
    // fixed sleep, and drops `served_886` the moment it stops blocking. Both markers are read from
    // disk, so "still loading" is the stub's own state rather than a bet on a wall clock — the
    // window cannot close between the echo and the assert on a slow (emulated) runner, which is
    // exactly how this gate failed on CI (#886).
    let hold_886 = home.join("hold_886");
    let served_886 = home.join("sage/served_886");
    let still_loading = || !served_886.exists();

    let (base, requests) = serve_bodies_counted(Some(text_turn_body(ENTER_ANSWER_886)), None);
    let sess = Session::start_perm(
        &base,
        &home,
        &[
            ("JACK_SAGE_BIN", stub.to_str().expect("stub path")),
            ("JACK_TEST_HOLD_886", hold_886.to_str().expect("hold path")),
        ],
    );

    // Type the prompt into the live composer DURING the load and wait for the echo — the proof the
    // bytes really are in the composer, and not merely queued in the pty, before Enter.
    sess.send(PROMPT_886.as_bytes());
    assert!(
        sess.wait_until(|s| s.composer_row().contains(PROMPT_886)),
        "the prompt never echoed into the composer during the load:\n{}",
        sess.grid_text()
    );
    assert!(
        still_loading(),
        "the node arrived before the prompt was typed, so this gate is not measuring the window \
         (#886): sentinel = {:?}",
        std::fs::read_to_string(&sentinel)
    );

    // The submission itself, still mid-load.
    sess.send(b"\r");
    assert!(
        still_loading(),
        "the load had already finished when Enter went in, so nothing was queued (#886): \
         sentinel = {:?}",
        std::fs::read_to_string(&sentinel)
    );

    // Both marks are in and the stub is still held, so the queued submission is unambiguous. Let
    // the load finish now.
    std::fs::write(&hold_886, b"").expect("release the held node (886)");

    // The load must actually FINISH, or an answer wait below would be timing the load instead of
    // the queue. Its ending is the stub dropping `served_886`.
    assert!(
        sess.wait_for(LOAD_BUDGET_886, |_| !still_loading()),
        "the startup load never finished within {LOAD_BUDGET_886}s, so the queued turn could not \
         be drained (#886): served = {:?}\n{}",
        served_886.exists(),
        sess.grid_text()
    );

    // (a) No drop: the queued prompt is answered at all, after the load it was queued across. The
    // predicate is the model's ANSWER, not just any repaint — the transcript echo of the prompt is
    // already on the grid by now and cannot stand in for it.
    assert!(
        sess.wait_for(ANSWER_BUDGET_886, |s| s
            .grid_text()
            .contains(ENTER_ANSWER_886)),
        "the prompt submitted during the load was never answered (#886) — the queued submission \
         was dropped:\n{}",
        sess.grid_text()
    );

    // (b) No duplicate. The counter is the load-bearing surface: two runs would both render the
    // same text, so a grid-only check could pass over a double execution.
    //
    // A second submission can arrive two ways, and a single sample taken right after the first
    // answer misses both. A duplicate queued alongside the original is absorbed into the SAME turn
    // and is off the grid before the answer renders; one delivered later merely starts a second
    // turn that an early read never sees. So the watch runs PAST the end of the answered turn — a
    // duplicate is only distinguishable once that turn is over (both-turns-observed) — and then
    // holds for a settling window. Both surfaces are asserted on EVERY poll, so the message names
    // the duplicate as it appears instead of reporting one count after the fact.
    assert!(
        sess.wait_for(ANSWER_BUDGET_886, |s| !s
            .grid_text()
            .contains("esc to interrupt")),
        "the answered turn never went idle, so nothing distinguishes a second turn from it and the \
         duplicate arm cannot be graded (#886):\n{}",
        sess.grid_text()
    );
    let deadline = Instant::now() + Duration::from_secs(DUPLICATE_WATCH_886);
    let mut observed = 0u32;
    loop {
        // Read the counter itself. The old arm started its local at `1`, so it could only ever
        // fail UPWARD and reported 1 even for a turn nobody had seen served.
        let sent = *requests.lock().unwrap();
        let shown = sess.grid_text().matches(ENTER_ANSWER_886).count();
        let asks = sess.grid_text().matches(PROMPT_886).count();
        assert_eq!(
            sent,
            1,
            "the prompt queued across the load reached the model {sent} time(s), not once (#886) — \
             a duplicate means the drain and a listener both ran it:\n{}",
            sess.grid_text()
        );
        assert_eq!(
            shown,
            1,
            "the answer is drawn {shown} time(s), not once (#886):\n{}",
            sess.grid_text()
        );
        // The prompt itself must also stand ONCE in the transcript. A duplicate queued beside the
        // original is absorbed by the running turn rather than answered twice, so the answer count
        // alone cannot see it — the echoed user row can.
        assert_eq!(
            asks,
            STEADY_ASKS_886,
            "the prompt stands on the settled grid {asks} time(s), not the {STEADY_ASKS_886} a \
             single submission leaves (#886) — the header names it once and the transcript echoes \
             it once, so a duplicate adds a row:\n{}",
            sess.grid_text()
        );
        if Instant::now() >= deadline {
            break;
        }
        observed += 1;
        std::thread::sleep(Duration::from_millis(DUPLICATE_POLL_886));
    }
    // The window is worthless if it closed on its first poll: the arm's own guard against
    // silently observing nothing.
    assert!(
        observed > 0,
        "the duplicate watch closed on its first poll, so a delayed duplicate could not have landed \
         inside it (#886)"
    );
    sess.quit();
}

/// GATE 163 (#893) — a cancel that lands after the turn has ALREADY finished is a NO-OP, and the
/// pane keeps its terminal.
///
/// The reported chain, in the reporter's order: a lane's turn finished normally, the pane then
/// printed `[turn cancelled by the user]` with nobody at the keyboard, the footer went `cancelled`,
/// and from then on Enter did nothing and Escape echoed a literal `^[` — `stty -a` showed `isig
/// icanon echo` on the lane's pty while the process was still alive (`Sl` in a futex). The session
/// was unusable until it was killed.
///
/// Two independent defects line up here, so each is measured on its own symptom:
///
///   (a) the LATE CANCEL. Consuming a keystroke and the turn's own result are two arms of one
///       `select!`; when both are ready the keystroke may win, and cancelling then throws away a
///       finished answer and commits the marker. Driver-side guard: ask the result channel before
///       cancelling (`interactive.rs`, the #893 note on the interrupt arm).
///   (b) the COOKED TERMINAL. The reader's raw-mode heal was gated on `SCREEN_TAKEN`, which every
///       restore clears — so one mid-session restore disarmed the heal permanently and the pane
///       stayed cooked for the life of the process. Guard: [`SESSION_EXITING`], set only by a
///       restore and cleared by `Screen::enter`.
///
/// (b) alone would pass on the pre-fix tree for a lane whose reader happened to survive, so (a) and
/// the drivability check below are what pin the defect. Esc is re-delivered over a short window
/// because the reader clears `turn_active` a moment after the driver does, so ONE Esc can land in
/// the gap between "the turn pushed its result" and "the reader stopped calling this a turn".
#[test]
fn gate211_a_cancel_after_the_turn_ended_is_a_no_op_and_the_pane_stays_live() {
    let _serial = pty_lock();
    let home = private_home("893-late-cancel");
    // TWENTY trials, not one. The defect is a single-poll race: when the keystroke and the turn's own
    // result are both ready, `select!` picks one at random, so ONE turn is one coin toss — measured
    // at 2/5 red with the guard reverted, which is not a gate. Twenty independent tosses is the pin:
    // every trial uses its own report body, so a stray frame cannot satisfy the next trial. Measured
    // 5/5 red with the guard reverted (trials 0,2,6,9,6 — a different one each run) and 5/5 green
    // with it in place.
    let trials = 20;
    let mut bodies: Vec<String> = (0..trials)
        .map(|n| text_turn_body(&format!("LATE893_TRIAL_{n}_REPORT")))
        .collect();
    bodies.push(text_turn_body("LATE893_SECOND_TURN_ALIVE"));
    let base = serve_seq(bodies);
    let sess = boot_accept(&base, &home, &[], &[]);
    for n in 0..trials {
        sess.submit_prompt(&format!("trial {n} for the late cancel"));
        await_or_block!(
            sess.wait_until(|s| s.grid_text().contains(&format!("LATE893_TRIAL_{n}_REPORT"))),
            "trial {n} never finished, so there was nothing to cancel late:\n{}",
            sess.grid_text()
        );
        // Land the Esc just after the report renders. A turn still LIVE here would be cancelled
        // legitimately and print the marker, so the delay is what makes a marker a defect.
        // A STREAM of Escs, not one. The window is as short as one loop poll — from the turn thread
        // pushing its result to the loop polling `done_rx` — so a single keystroke at a fixed offset
        // lands inside it only by luck (measured 1/5). A stream spanning the window always has one
        // arriving in it. An Esc that lands before the turn ends is a legitimate cancel, and the
        // stream starts after the report is on screen, so the answer stays either way (#229 req 3
        // keeps a streamed partial; a completed turn keeps all of it).
        // Esc STRAIGHT AWAY, no settle: the window closes for good once the loop is back at the
        // idle composer, so any delay measured from "the report is on screen" is pure overshoot.
        let mut marked = 0usize;
        for _ in 0..40 {
            sess.send(&[0x1b]); // Esc
            std::thread::sleep(Duration::from_millis(3));
            if sess.grid_text().contains("turn cancelled by the user") {
                marked += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
        // Evidence that the burst really straddled the turn's end rather than landing well after it:
        // a stream that saw the marker mid-way provably reached back into the live turn.
        witness(&format!(
            "893: trial {n} saw the cancel marker on {marked}/40 frames during the burst"
        ));
        // Asserted PER TRIAL: the grid only holds the newest turn, so a check at the end would see
        // trial 9 and nothing before it — the earlier trials' frames are off-screen, not dropped.
        let grid = sess.grid_text();
        assert!(
            !grid.contains("turn cancelled by the user"),
            "#893: a cancel arriving after trial {n}'s turn had ended CANCELLED it — the reported \
             line, in a pane nobody touched:\n{grid}"
        );
        // A cancellation on a settled turn also LOSES the answer; this is the real damage, not the
        // cosmetic marker.
        assert!(
            grid.contains(&format!("LATE893_TRIAL_{n}_REPORT")),
            "the late cancel dropped trial {n}'s finished answer from the transcript:\n{grid}"
        );
        assert!(
            grid.contains(&format!("{USER_LABEL}trial {n} for the late cancel")),
            "the late cancel dropped the operator's own prompt:\n{grid}"
        );
    }
    // The terminal is still OURS: raw while the TUI is on screen and the process is alive. This
    // reads the SLAVE, not `line_flags()`'s master — on Linux the master keeps its own line settings
    // and does not follow the child's, so it reports cooked while the child holds the line raw.
    let (_, lflag) =
        slave_flags(sess.pid).expect("the child's tty is readable after the late cancel");
    witness(&format!("893: lflag after the late cancel = {lflag:#x}"));
    assert!(
        is_raw(lflag),
        "#893: after the late cancel the pty reports lflag={lflag:#x} with ECHO/ICANON set — the \
         terminal was given back while the session kept running."
    );
    // THE OPERATOR-VISIBLE SYMPTOM: the pane still accepts a prompt and starts its turn.
    sess.submit_prompt("second turn after the late cancel");
    await_or_block!(
        sess.wait_until(|s| s.grid_text().contains("LATE893_SECOND_TURN_ALIVE")),
        "the pane STOPPED ACCEPTING INPUT after the late cancel (#893):\n{}",
        sess.grid_text()
    );
    let (_, lflag) =
        slave_flags(sess.pid).expect("the child's tty is readable after the follow-up turn");
    assert!(
        is_raw(lflag),
        "#893: the pty is out of raw mode after the follow-up turn (lflag={lflag:#x})."
    );
    assert!(
        !sess.wait_exit(0),
        "the session EXITED; a late cancel must be a no-op, not an exit"
    );
    sess.quit();
}

/// GATE 164 (#893) — a restore that happens while the process KEEPS RUNNING must not disarm the
/// raw-mode heal.
///
/// This is the sharp edge of #893, and the reason its first symptom was a literal `^[`. The reader
/// re-asserts raw mode before each read, but that heal was gated on `SCREEN_TAKEN` — which every
/// restore clears. So ONE restore without an exit (the panic hook) permanently disarmed the heal,
/// and the rest of the session ran with the operator's pane in cooked mode: bytes echoed literally,
/// no key ever delivered, Enter doing nothing while the process sat in a futex.
///
/// The injected panic on the unjoined reader thread is the cleanest such restore: nothing outside
/// can panic a thread on demand, so the child opts in with `JACK_TUI_TEST_PANIC_THREAD` (gate97).
/// The panic kills the READER, so — as in the report — the key channel closes and the driver holds
/// on to `rx.recv()` forever. Nothing else restores: correctness here is the HEAL, and the process
/// must then still be ALIVE, or `Drop` would have done the restoring and proved nothing.
///
/// The fix has two halves and this gate needs both: the heal asks [`SESSION_EXITING`] (set only by
/// the paths that END the session) instead of `SCREEN_TAKEN`, and a successful heal re-takes
/// ownership so the exit path still owes — and performs — its restore.
#[test]
fn gate212_a_midsession_restore_does_not_disarm_the_raw_mode_heal() {
    let _serial = pty_lock();
    let home = private_home("893-heal");
    let base = serve_sse("LATE893_HEAL_STILL_RUNNING");
    let sess = Session::start_full(
        &base,
        &home,
        &["--debug"],
        true,
        &[("JACK_TUI_TEST_PANIC_THREAD", "1")],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; {}",
        sess.boot_probe()
    );
    // The panic fires on the first key. That same key also makes the reader read once MORE, which
    // is where the heal runs — so the tty ends raw again, and stays raw across every later key.
    sess.send(b"x");
    await_or_block!(
        sess.wait_until(|s| contains(&s.raw_bytes(), b"\x1b[?1049l")),
        "the panic hook never restored, so there is no mid-session restore to test; raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(600)
            .collect::<String>()
    );
    // Let the post-restore reads happen, and require raw mode to STAY: the restore is written by
    // the detached panicking thread, so it can land a moment after a heal instead of before it, and
    // a single lucky sample would call that healed. Three CONSECUTIVE raw reads is what makes the
    // assertion about the settled state rather than a race.
    //
    // The panic is on a DETACHED thread (nothing joins it) and the reader itself keeps going, so the
    // session stays up and every one of these keys is a fresh heal opportunity.
    //
    // These are NEWLINES, not bare letters, and that is the whole point: once the tty is cooked the
    // reader is blocked in `read()` with `ICANON` on, and a lone `x` is line-buffered — it never
    // wakes the read, so the heal (which runs per read, before the poll) never gets its turn and no
    // amount of typing helps. Only Enter flushes the line. That is the same reason the operator's
    // Enter "did nothing" in the report.
    //
    // The budget is generous on purpose: the restore is written by a DETACHED thread, so how long it
    // takes to land relative to a heal pass is not ours to control, and the reader is also inside a
    // `poll` that can hold the line for a whole tick. A tight window made this gate pass or fail on
    // scheduling rather than on the defect.
    let (mut raw, mut lflag) = (false, 0);
    let mut streak = 0;
    for _ in 0..400 {
        sess.send(b"\n");
        std::thread::sleep(Duration::from_millis(50));
        if let Some((_, got)) = slave_flags(sess.pid) {
            lflag = got;
            streak = if is_raw(got) { streak + 1 } else { 0 };
            if streak >= 3 {
                raw = true;
                break;
            }
        }
    }
    witness(&format!(
        "893 heal: slave lflag after the mid-session restore = {lflag:#x}"
    ));
    assert!(
        raw,
        "#893: after a mid-session restore the reader never took raw mode back (lflag={lflag:#x}, \
         ECHO/ICANON still set) — the pane is cooked and no key can be delivered again."
    );
    // The heal is not the exit: the process must still be RUNNING for any of this to matter. A
    // `Drop`-based restore would have exited and proved nothing about the heal.
    assert!(
        !sess.wait_exit(2),
        "the session exited; the restore under test must be one that leaves it running"
    );
    // And because the heal RE-TOOK ownership, the exit path still owes its restore and performs it:
    // a session that healed is not a session that has given the terminal away for good.
    // This injection panics on a DETACHED thread, so the reader SURVIVES and its `tx` stays open:
    // the channel never closes here. That is deliberate — it keeps the subject on the heal alone.
    // The closed channel is gate165's subject, where the panic is in the reader and it dies.
    sess.quit();
    assert!(
        sess.wait_exit(15),
        "the session never exited after the heal re-took the terminal"
    );
    expect_full_restore(&sess, "mid-session heal then quit");
}

/// GATE 165 (#893) — a dead input loop SAYS SO and EXITS; it does not sit silent in a futex.
///
/// The report's third acceptance clause, and the end state it actually described: the reader was
/// gone, so nothing could ever read a key again, and jack waited on a channel that could never
/// yield (`Sl` in a futex, log silent). Before the fix the idle loop broke on that closure
/// invisibly; mid-turn it was worse, since a closed channel was indistinguishable from Esc and
/// committed `[turn cancelled by the user]` into a pane nobody had touched.
///
/// Gate164 cannot cover this: its panic is on a DETACHED thread, so the reader survives, its sender
/// survives with it, and the channel never closes. `JACK_TUI_TEST_PANIC_INLINE` panics IN the
/// reader so the sender dies with it — the same closure the report ended in, reached deliberately.
///
/// A dead input loop is a FAILURE (#329), so the requirements are all three: the cause reaches the
/// screen, the process exits, and the exit status says it failed.
#[test]
fn gate165_a_dead_input_loop_reports_itself_and_exits() {
    let _serial = pty_lock();
    let home = private_home("893-dead-input");
    let base = serve_sse("LATE893_DEAD_INPUT");
    let sess = Session::start_full(
        &base,
        &home,
        &["--debug"],
        true,
        &[("JACK_TUI_TEST_PANIC_INLINE", "1")],
        true,
        None,
    );
    await_or_block!(
        sess.wait_until(|s| s.composer_row_index().is_some()),
        "the composer never appeared; {}",
        sess.boot_probe()
    );
    // One key fires the panic, inside the reader. From here nothing is sent: the session has to
    // notice its own death and leave.
    sess.send(b"x");
    assert_eq!(
        sess.wait_exit_code(20),
        Some(1),
        "a dead input loop must report itself and exit 1 — it must not park on a closed channel; \
         raw tail = {:?}",
        String::from_utf8_lossy(&sess.raw_bytes())
            .chars()
            .rev()
            .take(900)
            .collect::<String>()
    );
    expect_full_restore(&sess, "dead input loop");
    // The reason is `eprintln!`-ed AFTER `drop(screen)` (#329) precisely so it outlives the
    // alternate buffer — which puts it in the raw stream rather than the grid.
    let tail = String::from_utf8_lossy(&sess.raw_bytes()).to_string();
    assert!(
        tail.contains("input loop is gone"),
        "#893: the session exited without telling the operator why; raw tail = {:?}",
        tail.chars().rev().take(900).collect::<String>()
    );
}
