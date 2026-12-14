//! #431 acceptance: the built-in Squire roster is ADVERTISED and CALLABLE — offline.
//!
//! Squire was UNMEASURED. `crates/jack-cli/builtin/squire-tools.json` ships 34 browser-driving
//! descriptors and `builtin_mcp.rs` launches them with `npx -y @sniffski/squire@1.31.2`, but no CI
//! job ever started that launch and nothing asserted that a session offers one of those tools or
//! can call one. A manifest in the tree proves only that a file exists. This test is the missing
//! observation, and it is built so that it can FAIL:
//!
//! * `the_shipped_roster_is_advertised_and_nothing_is_spawned` — the shipped `Setting::Default`
//!   path. Every manifest tool reaches the request (a full definition in `tools` or a one-line stub
//!   in `<available-deferred-tools>`; either is "offered", and which half is §7's business). A fake
//!   `npx` sits first on `PATH` and writes a marker, so "the descriptors cost no child process"
//!   (#315) is observed rather than assumed.
//! * `a_call_reaches_a_local_stub_and_its_answer_reaches_the_model` — a `mcpServers.squire`
//!   override points the same built-in name at `conformance/tools/squire_stub_server.py`. The model
//!   calls `mcp__squire__select_platform`; the first attempt is answered by the deferred-layer hint
//!   (promising a retry), the retry dispatches to the stub, and the stub's sentinel comes back in
//!   the next request's `tool_result`. That chain — model → dispatch → JSON-RPC `tools/call` →
//!   the server's answer → back to the model — is what "callable" means here. No browser, no Node,
//!   no network.
//!
//! An override REPLACES the manifest roster with whatever the server advertises
//! (`builtin_mcp.rs`: `Setting::Overridden` connects eagerly as an ordinary configured server), so
//! the roster arm and the call arm are separate tests over separate runs. A single turn cannot
//! assert both, and pretending otherwise would have made this gate measure the stub against
//! itself.
//!
//! Two negative controls run in the same suite: a stub that advertises nothing must yield no
//! squire tool, and a stub that answers `isError` must not yield the sentinel. Without them a
//! green would mean "the strings are in a file", which is exactly the claim #431 says is not
//! evidence.
//!
//! A default build has no live provider transport, so the shipped binary refuses before it can
//! reach a turn; the behaviour under test exists only in a live build. Gated the same way its
//! siblings (`background_shell_431.rs`, `background_relay_306.rs`) are, and CI runs it both in
//! `feature-live-transport` and in the named `squire-stub-gate` job.
#![cfg(feature = "live-transport")]

mod common;

use common::write_executable;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

/// The sentinel the stub answers with. Only the server can produce it, so finding it in a request
/// proves the call travelled there and back — not that the model's own `tool_use` was echoed.
const SENTINEL: &str = "SQUIRE-STUB-431";

/// The tool the callable arm drives. It browses nothing; the stub answers it.
const TOOL: &str = "select_platform";
const WIRE_TOOL: &str = "mcp__squire__select_platform";

/// `npx` as this test's PATH finds it: it records that it was asked for rather than installing
/// anything. A built-in that starts when the session opens would run this.
const FAKE_NPX: &str = "#!/bin/sh\necho ran >> \"$NPX_MARKER\"\nexit 1\n";

fn manifest_tools() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("builtin/squire-tools.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("#431: cannot read {}: {err}", path.display()));
    let doc: serde_json::Value =
        serde_json::from_str(&raw).expect("the checked-in manifest is valid JSON");
    let tools = doc
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .expect("#431: the manifest carries a `tools` array")
        .iter()
        .filter_map(|tool| tool.get("name").and_then(serde_json::Value::as_str))
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(
        tools.len() >= 30,
        "#431: the manifest roster is {} tools — a roster this small would make the gate \
         measure next to nothing",
        tools.len()
    );
    tools
}

/// #897: `None` when the stub is absent — a publish-export tree prunes `conformance/`, so absence
/// is an export, not only a broken checkout. The caller reports the SKIP and returns.
fn stub_server() -> Option<PathBuf> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/tools/squire_stub_server.py");
    if !path.is_file() {
        eprintln!(
            "SKIP (#897): stub server absent at {} (a publish-export tree prunes conformance/), so \
             the callable arm would measure nothing; it did NOT pass vacuously",
            path.display()
        );
        return None;
    }
    Some(path)
}

/// An SSE text turn.
fn text_turn(reply: &str) -> String {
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

/// An SSE turn carrying one `tool_use` block (`stop_reason: tool_use`).
fn tool_turn(tool_id: &str, tool_name: &str, input: &str) -> String {
    let input_json = serde_json::to_string(input).expect("input is JSON-encodable");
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
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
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

/// Serve the scripted turns on loopback and record every LEAD request body in arrival order. The
/// last scripted turn repeats, so an extra request gets a valid answer instead of hanging the run.
fn serve_gateway(turns: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    assert!(!turns.is_empty(), "serve_gateway needs at least one turn");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request(&mut sock);
            let text = String::from_utf8_lossy(&raw).to_string();
            // #838: the judge rides the session's own base URL, so its `POST /v1/judge` arrives
            // here too. The script is indexed by the recorded body count (`rows.len() - 1`), so a
            // judge row would advance the script AND be read as the request under test — which is
            // how "the request carries no deferred-tool block" happened with no model turn at all.
            if common::is_judge_request(&text) {
                let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                continue;
            }
            let body = text
                .find("\r\n\r\n")
                .map(|i| text[i + 4..].to_string())
                .unwrap_or_default();
            let index = {
                let mut rows = log.lock().unwrap();
                rows.push(body);
                rows.len() - 1
            };
            let sse = turns[index.min(turns.len() - 1)].clone();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), bodies)
}

fn scratch_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("jack-squire-431-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(
        status.success(),
        "#431: recording workspace trust must succeed"
    );
    home
}

/// Write `<home>/.jack/settings.local.json` — the layer that decides the built-in's setting.
fn write_settings(home: &Path, doc: &serde_json::Value) {
    let dir = home.join(".jack");
    std::fs::create_dir_all(&dir).expect("settings dir");
    std::fs::write(
        dir.join("settings.local.json"),
        serde_json::to_string_pretty(doc).expect("settings JSON"),
    )
    .expect("write settings.local.json");
}

/// A settings override pointing the built-in squire at the local stub with `extra` stub flags.
fn stub_settings(extra: &[&str]) -> Option<serde_json::Value> {
    let stub = stub_server()?;
    let mut args = vec![stub.display().to_string()];
    args.extend(extra.iter().map(|flag| (*flag).to_string()));
    Some(serde_json::json!({
        "mcpServers": {
            "squire": { "command": "python3", "args": args }
        }
    }))
}

/// Put a recording `npx` first on `PATH`, plus the real PATH behind it.
fn fake_npx_dir(home: &Path) -> PathBuf {
    let dir = home.join("fake-bin");
    write_executable(&dir.join("npx"), FAKE_NPX);
    dir
}

/// One headless turn through the shipped binary against the scripted gateway.
fn run_turn(home: &Path, base_url: &str, prompt: &str, path_prefix: Option<&Path>) -> Output {
    let path = match path_prefix {
        Some(dir) => {
            let base = std::env::var("PATH").unwrap_or_default();
            format!("{}:{base}", dir.display())
        }
        None => std::env::var("PATH").unwrap_or_default(),
    };
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "--print",
            prompt,
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "stub-squire-431",
        ])
        .env("JACK_BASE_URL", base_url)
        // #445: this scripted stub has no judge; the gate's default-on would fail closed here.
        .env("JACK_VERIFY_GATE", "0")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env("MCP_PROBE_LOG", home.join("stub.log"))
        .env("NPX_MARKER", home.join("npx-ran"))
        .env("PATH", path)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run jack --print")
}

fn tool_names_in(body: &str) -> Vec<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|doc| {
            doc.get("tools")
                .and_then(|tools| tools.as_array())
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|tool| tool.get("name").and_then(|n| n.as_str()))
                        // ONLY the built-in's names. `tools` also carries the whole eager core
                        // (Bash, Read, Agent, …), so an unfiltered list would make this gate
                        // count core tools as Squire roster entries and pass on a session that
                        // advertised no squire tool at all.
                        .filter(|name| name.starts_with("mcp__squire__"))
                        .map(str::to_string)
                        .collect()
                })
        })
        .unwrap_or_default()
}

/// Every `mcp__squire__<name>` the request offers — in the tool array OR as a deferred stub line.
/// The union is deliberate: §7 decides which half a name lands in, and a gate that insisted on one
/// half would red on a correct product.
fn offered_squire_names(body: &str) -> Vec<String> {
    let mut names = tool_names_in(body);
    for line in body.split('\n') {
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
            if token.starts_with("mcp__squire__") {
                names.push(token.trim_end_matches('-').to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The body of a `tool_result` for `tool_use_id`, as the model receives it. The request carries it
/// inside `messages[]`, so this reads the wire rather than trusting the transcript's own render.
///
/// The wire shape is `provider::wire::block_json`'s: a FLAT block
/// `{"type":"tool_result","tool_use_id":…,"content":…,"is_error":…}` — the discriminator is the
/// `type` field, not a nesting key. Reading `part["tool_result"]` finds nothing on every correct
/// request and silently reports "" for a result that is present.
fn tool_result_text(body: &str, tool_use_id: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(body).ok()?;
    let messages = doc.get("messages")?.as_array()?;
    for message in messages {
        let Some(parts) = message.get("content").and_then(|c| c.as_array()) else {
            continue;
        };
        for part in parts {
            // `continue`, NOT `?`: a message's content mixes text blocks with tool_result blocks,
            // and `?` here would abandon the whole search at the first text part.
            if part.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                continue;
            }
            if part.get("tool_use_id").and_then(|id| id.as_str()) != Some(tool_use_id) {
                continue;
            }
            return Some(match part.get("content") {
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(serde_json::Value::Array(blocks)) => blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => part.to_string(),
            });
        }
    }
    None
}

#[test]
fn the_shipped_roster_is_advertised_and_nothing_is_spawned() {
    let home = scratch_home("default");
    let fake = fake_npx_dir(&home);
    let (url, bodies) = serve_gateway(vec![text_turn("SQUIRE_431_DEFAULT_OK")]);

    let out = run_turn(
        &home,
        &url,
        "which squire tools do you have available?",
        Some(&fake),
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );

    let first = bodies.lock().unwrap().first().cloned().unwrap_or_default();
    assert!(
        !first.is_empty(),
        "the session sent no model request at all; stderr:\n{stderr}"
    );
    assert!(
        first.contains("<available-deferred-tools>"),
        "#431: the request carries no deferred-tool block, so nothing is offerable at all. \
         request:\n{first}"
    );

    // (a) The whole roster is offered: every manifest name, and nothing invented.
    let offered = offered_squire_names(&first);
    let expected = manifest_tools();
    let missing: Vec<String> = expected
        .iter()
        .map(|name| format!("mcp__squire__{name}"))
        .filter(|wire| !offered.iter().any(|seen| seen == wire))
        .collect();
    assert!(
        missing.is_empty(),
        "#431: {} of {} manifest tool(s) are not offered to the model: {:?}. offered={offered:?}",
        missing.len(),
        expected.len(),
        missing
    );
    assert_eq!(
        offered.len(),
        expected.len(),
        "#431: the request offers {} squire tool(s) but the manifest holds {}: {offered:?}",
        offered.len(),
        expected.len()
    );

    // (b) #315's other half: offering them must not have started the server.
    assert!(
        !home.join("npx-ran").exists(),
        "#431: `npx` was asked to run during a session that only asked which tools exist — the \
         built-in starts on the FIRST CALL ONLY (#315), so every squire tool must be advertised \
         without a child process."
    );
}

#[test]
fn a_call_reaches_a_local_stub_and_its_answer_reaches_the_model() {
    let home = scratch_home("callable");
    let Some(settings) = stub_settings(&["--tool", TOOL]) else {
        return;
    };
    write_settings(&home, &settings);
    let input = serde_json::json!({ "platform": "web" }).to_string();
    let (url, bodies) = serve_gateway(vec![
        tool_turn("sq-a", WIRE_TOOL, &input),
        text_turn("SQUIRE_431_CALLED_OK"),
    ]);

    let out = run_turn(&home, &url, "open a web session for platform web", None);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "jack exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );

    let rows = bodies.lock().unwrap().clone();
    assert!(
        rows.len() >= 2,
        "#431: expected at least two lead requests (call, answer), saw {}. stderr:\n{stderr}",
        rows.len()
    );

    // (a) The overridden built-in offers what the STUB advertises. An override replaces the
    // manifest roster rather than merging it, so the server is the source of truth on this path.
    let offered = offered_squire_names(&rows[0]);
    assert!(
        offered.iter().any(|name| name == WIRE_TOOL),
        "#431: the request does not offer {WIRE_TOOL}, so it cannot be called. offered={offered:?}"
    );

    // (b) The call travelled to the server and its answer came back to the model in the SAME
    // round. `Setting::Overridden` connects eagerly as an ordinary configured server
    // (`turn.rs`: `Setting::Overridden(entry)` -> `connect_all` -> `mcp_defs.extend`), so the
    // tool is a FULL definition, not a pooled stub — an earlier version of this arm asserted a
    // deferred "was not loaded in this turn" hint first and measured `SQUIRE-STUB-431` instead,
    // i.e. the call had already completed. The hint belongs to the `Default` (lazy) path, which
    // is the roster arm above, not here.
    let answer = tool_result_text(&rows[1], "sq-a").unwrap_or_default();
    assert!(
        answer.contains(&format!("{SENTINEL}:{TOOL}")),
        "#431: the stub's answer never reached the model, so `tools/call` did not complete a round \
         trip. its tool_result was: {answer:?}\nstderr:\n{stderr}"
    );

    // (c) The turn finished: no round stalled it.
    assert!(
        stdout.contains("SQUIRE_431_CALLED_OK"),
        "the turn never reported its final answer. stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Negative control (i): a server that advertises NOTHING must yield no roster. Without this arm,
/// "the manifest names are in the request" could be satisfied by a compiled-in constant regardless
/// of what the server said.
#[test]
fn a_server_that_advertises_nothing_offers_no_squire_tools() {
    let home = scratch_home("no-tools");
    let Some(settings) = stub_settings(&["--no-tools"]) else {
        return;
    };
    write_settings(&home, &settings);
    let (url, bodies) = serve_gateway(vec![text_turn("SQUIRE_431_EMPTY_OK")]);

    let out = run_turn(&home, &url, "which squire tools do you have?", None);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let first = bodies.lock().unwrap().first().cloned().unwrap_or_default();
    assert!(
        !first.is_empty(),
        "the session sent no model request at all; stderr:\n{stderr}"
    );
    let offered = offered_squire_names(&first);
    assert!(
        offered.is_empty(),
        "#431: a server that advertised no tools still produced squire tools in the request: \
         {offered:?}. The advertisement assertion is not reading the server's answer."
    );
}

/// Negative control (ii): a server whose call FAILS must not yield the sentinel. This is what stops
/// "callable" from being satisfied by a successful-looking string.
#[test]
fn a_failing_stub_call_does_not_produce_the_sentinel() {
    let home = scratch_home("error-on-call");
    let Some(settings) = stub_settings(&["--tool", TOOL, "--error-on-call"]) else {
        return;
    };
    write_settings(&home, &settings);
    let input = serde_json::json!({ "platform": "web" }).to_string();
    let (url, bodies) = serve_gateway(vec![
        tool_turn("sq-e1", WIRE_TOOL, &input),
        tool_turn("sq-e2", WIRE_TOOL, &input),
        text_turn("SQUIRE_431_ERROR_OK"),
    ]);

    let out = run_turn(&home, &url, "open a web session for platform web", None);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let rows = bodies.lock().unwrap().clone();
    assert!(
        rows.len() >= 3,
        "#431: the failing-stub arm did not reach a third request ({} seen); stderr:\n{stderr}",
        rows.len()
    );
    let answer = tool_result_text(&rows[2], "sq-e2").unwrap_or_default();
    assert!(
        answer.contains("stub refused"),
        "#431: the stub's refusal did not reach the model, so this arm measured nothing. its \
         tool_result was: {answer:?}"
    );
    assert!(
        !answer.contains(SENTINEL),
        "#431: the sentinel appeared even though the server answered `isError` — the callable \
         assertion cannot tell success from failure. its tool_result was: {answer:?}"
    );
}

/// #315 (c): a failed `@latest` falls back to the last version that worked, and the server still
/// comes up — so a broken tag or an offline `npm` costs one retry, not the whole built-in.
///
/// The fake `npx` fails for `latest` and serves the LOCAL STUB for the recorded version, which is
/// exactly what a working cached install looks like to Jack.
#[test]
fn a_failed_latest_falls_back_to_the_last_version_that_worked() {
    let home = scratch_home("fallback");
    let Some(stub) = stub_server() else {
        return;
    };
    // Stand-in for what a previous start recorded. `JACK_CONFIG_DIR` is the scratch home, so the
    // config home IS `home` here (not `home/.jack`) — see `resolve_config_home`.
    let last_good = "1.31.2";
    std::fs::write(home.join("squire-last-good.txt"), format!("{last_good}\n"))
        .expect("write last-good");

    // `npx -y @sniffski/squire@latest` fails; `npx -y @sniffski/squire@1.31.2` execs the stub.
    //
    // Two binaries are faked, not one. `Lazy::tool` runs the Node floor BEFORE it spawns `npx`
    // (`builtin_mcp.rs`: `launches_through_npx` → `ensure_node_floor`), so a `node` that answers
    // `--version` has to be on the same PATH or the launch is refused with a floor error and
    // `npx` is never reached — which is indistinguishable, from inside this test, from the
    // fallback not being attempted at all.
    let dir = home.join("fake-bin");
    write_executable(
        &dir.join("npx"),
        &format!(
            "#!/bin/sh\n\
             echo \"$@\" >> \"$NPX_MARKER\"\n\
             case \"$2\" in\n\
               *@latest) echo 'npm error 404' >&2; exit 1 ;;\n\
               *@{last_good}) shift 2; exec python3 {} \"$@\" ;;\n\
               *) exec python3 {} \"$@\" ;;\n\
             esac\n",
            stub.display(),
            stub.display()
        ),
    );
    write_executable(&dir.join("node"), "#!/bin/sh\necho v22.12.0\n");

    // THREE turns, not two. On the shipped `Setting::Default` path the roster is deferred, so the
    // model's first call to a squire tool is answered by `direct_call_hint` — "it has been loaded
    // now … retry with the same arguments" (`jack-tools/src/deferred.rs`) — and nothing is
    // spawned. Only the RETRY reaches `McpRunner` → `Lazy::tool`, which is where the launch and
    // this fallback live. A two-turn script ends the run on the hint, so the marker stays empty
    // for a reason that has nothing to do with `@latest`.
    let input = serde_json::json!({ "platform": "web" }).to_string();
    let (url, bodies) = serve_gateway(vec![
        tool_turn("sq-f1", WIRE_TOOL, &input),
        tool_turn("sq-f2", WIRE_TOOL, &input),
        text_turn("SQUIRE_315_FALLBACK_OK"),
    ]);

    let out = run_turn(&home, &url, "open a web session", Some(&dir));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let attempts = std::fs::read_to_string(home.join("npx-ran")).unwrap_or_default();

    // (a) Both specs were tried, `latest` first, so the fallback is what produced the server.
    let tried: Vec<&str> = attempts.lines().collect();
    assert!(
        tried.iter().any(|line| line.contains("@latest")),
        "#315: `@latest` was never attempted; marker:\n{attempts}\nstderr:\n{stderr}"
    );
    assert!(
        tried.iter().any(|line| line.contains(last_good)),
        "#315: no retry against last-known-good {last_good}; marker:\n{attempts}\nstderr:\n{stderr}"
    );

    // (b) The server came up on the fallback and answered the call, so the session was not lost.
    //
    // This reads the RETRY's result (`sq-f2`), not the first attempt's: on the lazy path the
    // first call is answered by the deferred hint, so `sq-f1`'s result is the load-and-retry
    // message. Asserting on it would report the hint as the server's answer.
    let rows = bodies.lock().unwrap().clone();
    let answer = rows
        .iter()
        .find_map(|row| tool_result_text(row, "sq-f2"))
        .unwrap_or_default();
    assert!(
        answer.contains(&format!("{SENTINEL}:{TOOL}")),
        "#315: the fallback server never answered the call. retry tool_result: {answer:?}\n\
         npx marker:\n{attempts}\nstderr:\n{stderr}"
    );
    // (c) The user was told, rather than the retry happening invisibly.
    assert!(
        stderr.contains("last version that worked"),
        "#315: the fallback happened silently; stderr:\n{stderr}"
    );
}
