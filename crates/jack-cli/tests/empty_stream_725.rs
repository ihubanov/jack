//! #725 acceptance, driven through the SHIPPED binary (`CARGO_BIN_EXE_jack`) over a recorded
//! provider: an empty stream — no content blocks and **no stop reason** — is discarded and the same
//! request retried; once the bounded ladder is spent, the turn ends with the visible error.
//!
//! Two arms over one scripted gateway, as the issue's acceptance names them:
//!
//! * **arm `recovered`** — first call returns the recorded empty-no-stop-reason stream, second
//!   returns a normal text answer. The turn must COMPLETE, exit 0, and the exit summary must report
//!   `retries=1 stranded=0`. (The ladder is longer than one try, but the retry recovers, so only one
//!   of its tries is spent.)
//! * **arm `stranded`** — every call returns the empty stream. The WHOLE ladder is spent, the turn
//!   ends non-zero with the visible error, and the exit summary reports `retries=6 stranded=1`.
//!
//! The call COUNT is the primary discriminator: the retry is a budget, not a loop, so a call beyond
//! the ladder would mean the rung regressed into an unbounded re-ask. `#813` made that budget a
//! ladder of [`TRIES`] rather than a single try — the observed shape is a gateway blip
//! (`input_tokens=0`) that stayed live through one retry — so the stranded arm spends three.
//!
//! `#169` adds a SECOND, slower ladder behind that one for runs with no reader: once the fast tries
//! are spent, a headless (`-p`, `dispatch.headless`) or [`unattended`] run backs off and re-fires the
//! task itself rather than ending a turn nobody will prompt — [`ESCAPES`] bounded rounds of it, so
//! the stranded arm spends `TRIES` fast retries and then `ESCAPES` escape rounds. This is `-p`, so
//! the escape applies here and the whole budget is `TRIES + ESCAPES` retries on top of the first
//! ask. The ending is unchanged in KIND — still non-zero, still the visible error — only reached
//! after the slower ladder, which is exactly what #169 is for: an attended session would have been
//! prompted long before. `retries=` counts BOTH ladders (the escape `note_retry()`s too, so the
//! number keeps telling the same story whichever ladder served the try).
//!
//! `#700` adds ONE automatic continue BEHIND both: once the fast and the escape ladders are spent,
//! a run with no reader waits `EMPTY_TRANSPORT_RECOVER_MS` and asks once more, because a gateway
//! blip that outlasted the seven steps was measured to clear within 5-35 s. It cannot know in
//! advance that the next call will answer, so it fires on a PERMANENTLY silent gateway too — that
//! is what [`RECOVERIES`] bounds (one), and the ending after it is the SAME visible error. The
//! stranded arm therefore spends `TRIES + ESCAPES + RECOVERIES` retries on top of the first ask.
//! The ending this file asserts — a non-zero exit, the visible "model produced no content",
//! `stranded=1` — is unchanged in KIND by the extra rung, which is the whole point: a dead gateway
//! still ends the turn.
//!
//! [`unattended`]: jack_core::agent::AgentConfig
//! The gateway answers with the recorded empty-no-stop-reason shape: `message_start` then
//! `message_stop`, no `message_delta`, so no stop reason ever arrives. Both bodies are INLINE
//! rather than `include_str!` of the fixtures under `conformance/`: that tree is pruned from the
//! publish export (#242), so a product test embedding it cannot compile there (publish-surface
//! gate). `live-transport` is required for a real provider; without it the whole file compiles out
//! (where `-p` has no transport at all).

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// The empty stream exactly as the wire delivers it: healthy `message_start`, then `message_stop`,
/// with no content block and no stop reason in between.
const EMPTY_NOREASON: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-empty-725\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":26850,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A normal text answer: what the retry must recover to in arm `recovered`.
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-725\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":24290,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n",
    "\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\
     \"usage\":{\"input_tokens\":24290,\"output_tokens\":3,\"cache_creation_input_tokens\":0,\
     \"cache_read_input_tokens\":2560}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// The prompt every arm sends.
const PROMPT: &str = "say something";

/// A provider that answers by call index: `first` on the first request, `later` on every request
/// after it, and counts the calls so the retry BUDGET can be measured rather than assumed.
fn scripted_provider(first: String, later: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted provider");
    let addr = listener.local_addr().expect("scripted provider addr");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let got = sock.read(&mut request).unwrap_or(0);
            // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
            // here too. The script is keyed on CALL INDEX — `first` on 0, `later` after — so a
            // judge request must not consume index 0: it would hand the one-shot `first` turn to
            // the judge and the real first model call would get `later`, so the case under test
            // would never be exercised. Answer it as JSON and take no index.
            if common::is_judge_request(String::from_utf8_lossy(&request[..got])) {
                let judge = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(judge.as_bytes());
                let _ = sock.flush();
                continue;
            }
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let sse: &str = if n == 0 { &first } else { &later };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), calls)
}

/// A judge stub that answers NOTHING (an empty object), so no check is ever answered.
///
/// Load-bearing: the shipped judge default is the operator's LIVE `127.0.0.1:8791` service, so an
/// unpinned spawned-binary test could POST there. The pin makes that impossible.
fn deaf_judge() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind judge stub");
    let addr = listener.local_addr().expect("judge stub addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A scratch config home + cwd, unique per call, TRUSTED exactly as a user records it (#188).
fn scratch(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jack-725-{label}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    dir
}

/// What one `-p` run produced: exit code, both streams, the debug file, and the model call count.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    debug: String,
    calls: usize,
}

/// Run one `-p` turn over a scripted gateway with the debug sink aimed at a file we can read, so
/// the exit summary (which is a debug line) is observable.
fn run_once(first: String, later: String, label: &str) -> Run {
    let (base_url, calls) = scripted_provider(first, later);
    let judge_url = deaf_judge();
    let home = scratch(label);
    let debug_file = home.join("debug-jack.txt");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["-p", PROMPT, "--model", "witness-725"])
        .arg("--debug-file")
        .arg(&debug_file)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_MODEL", "witness-725")
        // A scripted gateway needs a credential-shaped value but never checks it.
        .env("JACK_API_KEY", "sk-725-witness")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_JUDGE_URL", &judge_url)
        .env("JACK_JUDGE_MODE", "http")
        // Keep the call count attributable to the empty-stream rung alone.
        .env("JACK_GRAPH", "0")
        .env("JACK_VERIFY_GATE", "0")
        // #169: the escape rung's real wait is 8 s doubling (~56 s for three), which is right on a
        // live lane and pure dead time in a test. Shortened here to 1 ms so the escapes are free;
        // the COUNT is what this file asserts, not the wall clock. Read at use, so it applies.
        .env("JACK_EMPTY_ESCAPE_BASE_MS", "1")
        // #621: the fast ladder now spans 110 s (5/15/30/60 s). `JACK_RETRY_WAIT_CAP_MS` caps each
        // `retry_sleep_default` wait (#297), so the stranded arm stays millisecond-scale; the
        // schedule itself is pinned by the unit test in `jack-core`, not by this file.
        .env("JACK_RETRY_WAIT_CAP_MS", "1")
        .current_dir(&home)
        .output()
        .expect("run jack -p");

    let debug = std::fs::read_to_string(&debug_file).unwrap_or_default();
    let run = Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        debug,
        calls: calls.load(Ordering::SeqCst),
    };
    let _ = std::fs::remove_dir_all(&home);
    run
}

/// How many retries the ladder spends before the turn strands (`EMPTY_REPLY_RETRY_MAX` on the
/// product side). The asserts derive every call count from it, so a budget change moved in one
/// place here cannot leave an arm pinning the old number.
const TRIES: usize = jack_core::EMPTY_REPLY_RETRY_MAX as usize;

/// How many SLOWER escape rounds a run with no reader spends after the fast tries (`#169`,
/// `EMPTY_ESCAPE_ROUNDS` on the product side). Summed with [`TRIES`] rather than pinned, for the
/// same reason: the two ladders are separate budgets and either may be retuned.
const ESCAPES: usize = 3;

/// How many automatic CONTINUES a run with no reader gets after BOTH ladders are spent (`#700`,
/// `EMPTY_TRANSPORT_RECOVERIES_MAX` on the product side). Derived the same way as [`TRIES`] and
/// [`ESCAPES`]: the bound is the product's, not a number pinned here.
const RECOVERIES: usize = jack_core::EMPTY_TRANSPORT_RECOVERIES_MAX as usize;

/// Acceptance (a): empty stream then a normal reply ⇒ the turn COMPLETES on the first retry.
#[test]
fn an_empty_stream_is_retried_and_the_turn_completes() {
    let run = run_once(
        EMPTY_NOREASON.to_string(),
        TEXT_TURN.to_string(),
        "recovered",
    );

    assert_eq!(
        run.calls, 2,
        "the SECOND call answered, so exactly one retry was spent — the ladder must not be walked \
         to its end when a try recovers. stderr={}\n{}",
        run.stderr, run.debug
    );
    assert_eq!(
        run.code,
        Some(0),
        "the retry answered, so the run is a success; stderr={}\n{}",
        run.stderr,
        run.debug
    );
    assert!(
        run.stdout.contains("ok"),
        "the retry's answer must reach stdout: {}",
        run.stdout
    );
    // The exit summary is the counted half: one retry spent, nothing stranded.
    assert!(
        run.debug.contains("empty-stream retries=1 stranded=0"),
        "the exit summary must count the retry and the recovery: {}",
        run.debug
    );
}

/// Acceptance (b): every stream empty ⇒ the visible error once BOTH ladders are spent.
#[test]
fn a_second_empty_stream_ends_with_the_visible_error() {
    let run = run_once(
        EMPTY_NOREASON.to_string(),
        EMPTY_NOREASON.to_string(),
        "stranded",
    );

    assert_eq!(
        run.calls,
        TRIES + ESCAPES + RECOVERIES + 1,
        "every call is empty, so the WHOLE budget is spent — {TRIES} fast retries, then the \
         {ESCAPES} backed-off escape rounds #169 gives a run with no reader, then the {RECOVERIES} \
         automatic continue #700 adds behind both, all on top of the first ask — and the turn ends \
         with the visible error rather than re-asking forever. stderr={}\n{}",
        run.stderr,
        run.debug
    );
    assert_ne!(
        run.code,
        Some(0),
        "an empty final reply is never a success: {}",
        run.stdout
    );
    assert!(
        run.stderr.contains("model produced no content"),
        "the visible error must name the empty reply on stderr: {}",
        run.stderr
    );
    // The loop's own account names the wire's silence — the whole diagnosis for this shape.
    assert!(
        run.debug.contains("before a stop reason"),
        "the trace must say the stream ended before a stop reason: {}",
        run.debug
    );
    // Both ladders are walked, and BOTH are visible in the trace: the fast tries, then the escape
    // rounds. Pinning `TRIES` alone would also pass on a run that never escaped — the #169 bug.
    assert!(
        run.debug.contains(&format!("escape={ESCAPES}/{ESCAPES}")),
        "the trace must show the escape ladder fully spent, not just the fast one: {}",
        run.debug
    );
    // All three rungs are walked and the count spans ALL of them: the escape and the recovery both
    // `note_retry()` too, so the number still equals the calls made minus the first ask. Pinning
    // `TRIES` alone would also pass on a run that never escaped, which is the #169 bug itself.
    assert!(
        run.debug.contains(&format!(
            "empty-stream retries={} stranded=1",
            TRIES + ESCAPES + RECOVERIES
        )),
        "the exit summary must count every spent try on every rung, and the stranding: {}",
        run.debug
    );
    // The recovery rung must be visible in the trace, so a silent gateway's ending is countable
    // and says which bound it hit (#700).
    assert!(
        run.debug
            .contains(&format!("recoveries={RECOVERIES}/{RECOVERIES}")),
        "the trace must show the automatic continue spent, not just the two ladders: {}",
        run.debug
    );
}
