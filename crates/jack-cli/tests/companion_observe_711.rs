//! #711 S1 acceptance: the companion observes a **sub-agent's failed tool call** and a **memory
//! write**, each attributed to the agent that produced it — and observes nothing when it is off.
//!
//! This is the witness `docs/spec/dynmem/companion.md` §9 names as S1's acceptance criterion, and
//! §7 names as S1's *only* read-out. S1 acts on nothing, so it cannot move a pass or a timing
//! figure; an A/B on it would measure noise. Its claim is **coverage**, and coverage is asserted
//! here from the companion's own log lines rather than inferred from a diff.
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary (`CARGO_BIN_EXE_jack`), the `--print` driver, the turn loop, the
//! sub-agent spawn path and the `remember_fact` tool. Stub: the model gateway (a scripted SSE
//! server on loopback) and the failing read target (a path that does not exist). No egress.
//!
//! ## Why the shipped binary
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS (#292), so a second install in a
//! `lib` test binary would fail and the reader would see another test's lines. Driving the binary
//! with `--debug-file` gives this test its OWN process and its own file — and it is the surface the
//! operator grades.
//!
//! ## The four claims, each of which can fail
//!
//! 1. with `JACK_COMPANION` **on**, the log carries the **sub-agent's** failed call: a `tool_call`
//!    line naming `Read` and a `tool_result` line with `is_error=true`, **both** attributed to the
//!    same agent and that agent is **not** the lead's `turn` — so the failure reached the bus from
//!    the child, which is the load-bearing half (§2);
//! 2. with it on, the log carries the **memory write**, attributed to `turn` (the lead called
//!    `remember_fact`), with a non-empty `seam=`;
//! 3. with it **off**, neither appears — so the test proves the switch, not merely the code path;
//! 4. the turn's own output is **unchanged** with the switch on — the answer the model produced is
//!    present in both arms, so S1 is provably off the critical path.
//!
//! ## The child is FOREGROUND on purpose, and that is a finding
//!
//! §9 installs the child tap at `crates/jack-cli/src/subagents.rs:160-190`, which is the
//! **background** dispatcher. A foreground `Agent` call goes through `jack-core`'s
//! `SubagentRunner` (`crates/jack-core/src/agents.rs:2302`), a *different* `ChildToolObserver`
//! construction. A background child finishes after the lead's dispatch turn, so its failure would
//! race this process's exit; a foreground child runs inline and is therefore deterministic. The
//! consequence is deliberate and is reported with this test: **the wiring must reach the foreground
//! child observer too**, or "sees every agent" is false for the case the operator named.
//!
//! The `live-transport` feature is required for a real provider; the whole file compiles out of the
//! default build.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The lead's model, and the child's. Distinct so the gateway can route the child's own turn.
const LEAD_MODEL: &str = "stub-lead-711";
const CHILD_MODEL: &str = "stub-child-711";

/// The memory the lead records. Distinctive so a log hit is unambiguous.
const FACT: &str = "711 S1 coverage probe fact";

/// A path that cannot exist, so the child's `Read` fails for a real reason and the loop reports a
/// genuine `is_error=true` rather than a stub's opinion.
const MISSING: &str = "/nonexistent-711-s1/witness.txt";

/// The final answer, present in BOTH arms so "the turn's output is unchanged" is a real comparison.
const ANSWER: &str = "ANSWER-711: the report is done.";

/// How long any single `jack` run may take before the test fails loudly.
const RUN_DEADLINE: Duration = Duration::from_secs(120);

// --------------------------------------------------------------------------------------------
// The scripted model gateway
// --------------------------------------------------------------------------------------------

/// One text-only SSE turn.
fn text_turn(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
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

/// One SSE turn that calls `name` with `input`. `stop_reason: tool_use`, as the wire requires.
fn tool_use_turn(name: &str, input: &serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"toolu-711\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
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

/// Read one whole HTTP request (headers + `Content-Length` body) off `sock`.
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

/// Serve the scripted gateway on loopback.
///
/// The lead's turns, in order: **0** dispatches a FOREGROUND `Agent` child; **1** calls
/// `remember_fact`; **2 and later** answer plainly. A `GET /v1/models` is answered as the JSON list
/// it asks for and does not consume a lead turn (#674: a spawn that names a model primes the
/// catalogue first).
///
/// The child's turns: **0** calls `Read` on [`MISSING`] (which fails, so the loop emits
/// `is_error=true`); **1 and later** answer its report.
fn serve_gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let lead_n = Arc::new(AtomicUsize::new(0));
    let child_n = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let lead_n = Arc::clone(&lead_n);
            let child_n = Arc::clone(&child_n);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
                // here too. It carries a `model`, so without this check it would be counted as a
                // LEAD turn and consumed the script's turn 0 — the subagent spawn — leaving the
                // real lead to get turn 1's reply. No spawn meant no child, no child `Read`, and
                // coverage zero. Answer it as JSON and consume nothing.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list = serde_json::json!({
                        "data": [{ "id": LEAD_MODEL }, { "id": CHILD_MODEL }]
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        list.len(),
                        list
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                let body = text
                    .find("\r\n\r\n")
                    .map(|i| text[i + 4..].to_string())
                    .unwrap_or_default();
                let model = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or_default();
                let sse = if model == CHILD_MODEL {
                    let n = child_n.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        tool_use_turn("Read", &serde_json::json!({ "file_path": MISSING }))
                    } else {
                        text_turn("CHILD-711: I could not read that file.")
                    }
                } else {
                    let n = lead_n.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => tool_use_turn(
                            "Agent",
                            &serde_json::json!({
                                "description": "read the witness file",
                                "prompt": format!("Read {MISSING} and report what it contains."),
                                "model": CHILD_MODEL,
                            }),
                        ),
                        1 => tool_use_turn("remember_fact", &serde_json::json!({ "fact": FACT })),
                        _ => text_turn(ANSWER),
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    format!("http://{addr}")
}

// --------------------------------------------------------------------------------------------
// The scratch home and the arm runner
// --------------------------------------------------------------------------------------------

/// A per-test scratch config home, distinct by pid so the trust recording cannot race a sibling.
fn scratch_home(label: &str) -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-711-{}-{label}", std::process::id()));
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

/// Run the same scripted turn once, under `JACK_COMPANION = value` (`None` removes it), and return
/// `(stdout, debug log)`. The only difference between the two arms is that one variable, so a
/// difference in the log is attributable to the switch and nothing else.
fn run_arm(home: &std::path::PathBuf, base_url: &str, companion: Option<&str>) -> (String, String) {
    // A plain label, not `{companion:?}`: `Some("1")` would put quotes and parens in a filename.
    let arm = if companion.is_some() { "on" } else { "off" };
    let debug_path = home.join(format!("debug-{arm}.txt"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_jack"));
    command
        .args([
            "--print",
            "have the reader inspect the file, then record what you learned",
            "--permission-mode",
            "bypassPermissions",
            "--model",
            LEAD_MODEL,
            "--max-turns",
            "8",
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ])
        .env("JACK_BASE_URL", base_url)
        // A scripted stub has no judge; the verify gate is default-on and would fail closed.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        // Neither gate belongs to this experiment: the recovery arm would add its own choices and
        // the reasoning agent its own consults, either of which could add companion events.
        .env_remove("JACK_SAGE_ROLE")
        .env_remove("JACK_REASONING_AGENT")
        // The tap is gated on the armed bus alone, and since #76 EVERY companion switch is promoted
        // — so an absent sibling is an ON sibling and would arm the bus behind this arm's back.
        // S1's own switch (`JACK_COMPANION`) is set by the caller below; the other three are pinned
        // off here so the off arm can actually reach the pre-#711 path.
        .env("JACK_COMPANION_MEMORY", "0")
        .env("JACK_COMPANION_STEER", "0")
        .env("JACK_COMPANION_INTERRUPT", "0")
        .current_dir(home);
    match companion {
        Some(value) => {
            command.env("JACK_COMPANION", value);
        }
        None => {
            command.env_remove("JACK_COMPANION");
        }
    }
    let mut child = command
        // Piped stdout is what makes claim 4 assertable at all: `wait_with_output` returns empty
        // buffers for inherit, so an inherited stdout would read as "the model never answered".
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jack");
    let deadline = std::time::Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the jack run exceeded {RUN_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = child.wait_with_output().expect("collect jack output");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?} (companion={companion:?})\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    let log = std::fs::read_to_string(&debug_path).expect("--debug-file wrote a log");
    (stdout, log)
}

/// The value of `key` on a log line, up to the next space. Empty when the key is absent.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|token| token.strip_prefix(key))
        .unwrap_or("")
}

/// Every `jack-companion:` line in `log`.
fn companion_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| l.contains("jack-companion:"))
        .collect()
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

#[test]
fn a_subagent_failure_and_a_memory_write_are_observed_and_silent_when_off() {
    // A FRESH gateway per arm. The scripted turn order is per-connection-counter state, so sharing
    // one across both arms would let the off-arm resume at the answer turn — it would then never
    // spawn the child or call `remember_fact`, and "silent when off" would be vacuously true
    // because nothing happened. Each arm must be handed the same script from the start.
    let on_base = serve_gateway();
    let off_base = serve_gateway();
    let on_home = scratch_home("on");
    let off_home = scratch_home("off");

    let (on_stdout, on_log) = run_arm(&on_home, &on_base, Some("1"));
    // #76: the switch is on by default, so the off arm spells the opt-out rather than omitting it.
    let (off_stdout, off_log) = run_arm(&off_home, &off_base, Some("0"));

    // --- claim 4, first: the turn ran and produced the model's answer in BOTH arms. Without this
    // there is no "output unchanged" to compare, and a silent failure would read as coverage zero.
    assert!(
        on_stdout.contains(ANSWER),
        "the companion-on arm never produced the model's answer, so the turn did not run to its \
         end.\nstdout:\n{on_stdout}"
    );
    assert!(
        off_stdout.contains(ANSWER),
        "the companion-off arm never produced the model's answer.\nstdout:\n{off_stdout}"
    );

    let lines = companion_lines(&on_log);
    let off_lines = companion_lines(&off_log);

    // --- claim 3: OFF is silent. This is what makes the test prove the switch, not the code path.
    assert!(
        off_lines.is_empty(),
        "with JACK_COMPANION unset the companion emitted {} line(s); off must be byte-identical \
         to the pre-#711 chain. Lines:\n{:#?}",
        off_lines.len(),
        off_lines
    );

    // --- claim 1: the SUB-AGENT's failed call was observed, and attributed to the child.
    //
    // The `Read` on a missing path is the child's call, not the lead's, so its attribution is the
    // load-bearing fact: an unattributed failure cannot be told from the lead's own.
    let child_read_call = lines
        .iter()
        .find(|l| l.contains("event=tool_call") && l.contains("name=Read"))
        .copied();
    let child_read_call = child_read_call.unwrap_or_else(|| {
        panic!(
            "the companion never observed the child's `Read` call (JACK_COMPANION=1). Coverage is \
             zero, which §7 says is a finding, not a neutral result. Lines:\n{lines:#?}\nlog:\n{on_log}"
        )
    });
    let failed_result = lines
        .iter()
        .find(|l| l.contains("event=tool_result") && l.contains("is_error=true"))
        .copied()
        .unwrap_or_else(|| {
            panic!(
                "the companion never observed the child's FAILED tool result (is_error=true). This \
                 is the exact fact S1 exists to prove it can see. Lines:\n{lines:#?}\nlog:\n{on_log}"
            )
        });

    let call_agent = field(child_read_call, "agent=");
    let result_agent = field(failed_result, "agent=");
    assert!(
        !call_agent.is_empty(),
        "the child's tool_call line names no agent, so it is unattributable: {child_read_call}"
    );
    assert_eq!(
        call_agent, result_agent,
        "the child's call and its failed result are attributed to DIFFERENT agents, so the pair \
         does not prove a sub-agent's failure was seen.\ncall:   {child_read_call}\nresult: \
         {failed_result}"
    );
    assert_ne!(
        call_agent, "turn",
        "the failed `Read` is attributed to the LEAD (`agent=turn`), but it was the child's call — \
         the child path is not contributing to the bus. The design's §2 says a tap only at the main \
         tee is false for exactly this case.\ncall: {child_read_call}"
    );

    // --- claim 2: the memory write was observed, attributed to the lead that wrote it.
    let write = lines
        .iter()
        .find(|l| l.contains("event=memory_write"))
        .copied()
        .unwrap_or_else(|| {
            panic!(
                "the companion never observed the `remember_fact` write (JACK_COMPANION=1). A hot \
                 set that cannot learn of a write is the staleness §4 forbids. Lines:\n{lines:#?}"
            )
        });
    assert_eq!(
        field(write, "agent="),
        "turn",
        "the memory write must be attributed to the lead that wrote it: {write}"
    );
    // The seam is a named write site, not a free-form note: an empty `seam=` proves nothing.
    assert!(
        !field(write, "seam=").is_empty(),
        "the memory_write line names no seam, so it cannot be traced to a write site: {write}"
    );

    // --- claim 4, second: the companion's own lines never alter the answer. Asserted by the
    // presence of the same final text in both arms above; here we additionally require that no
    // companion line was written INTO the turn's stdout (it is a log sink, not a transcript).
    assert!(
        !on_stdout.contains("jack-companion:"),
        "a companion line leaked into the turn's stdout; S1 observes, it does not speak:\n{on_stdout}"
    );

    let _ = std::fs::remove_dir_all(&on_home);
    let _ = std::fs::remove_dir_all(&off_home);
}
