//! #301 (PR3) — the `plugin-builder` agent is registered, fenced and REACHABLE end to end.
//!
//! The issue asks for the agent itself plus a scripted end-to-end test. The end-to-end half drives
//! the SHIPPED BINARY through one scripted turn against a loopback gateway: the stub calls the
//! `Agent` tool with `subagent_type="plugin-builder"`, and the assertions are on what the run did
//! about that call. A refusal would be visible as the general-purpose fallback running instead, so
//! the case fails if the type is not registered rather than passing on a well-formed sentence.
//!
//! `live-transport` is required for the turn, so it is injected PER TEST; the registration and
//! `/plugin-builder` door cases above it need no feature and run in a default build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A scratch directory removed on drop, so a failing assertion does not leak a tree.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-301-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Run `jack` with a scratch config home; `cwd` is the scratch root, never the checkout.
fn jack(home: &Path, args: &[String]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(home);
    cmd.output().expect("run jack")
}

/// The same, but run FROM the checkout — `--dump-self-map` scans `crates/` off the current directory,
/// so from a scratch cwd it fails with "cannot read …/crates". Trust is pre-recorded for that tree
/// because a dump in an untrusted workspace is refused.
fn jack_in_checkout(home: &Path, args: &[String]) -> Output {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the checkout root resolves");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(&root);
    cmd.output().expect("run jack")
}

/// One `--dump-agents --json` row by type, or `None`.
fn dumped_agent(home: &Path, name: &str) -> Option<serde_json::Value> {
    let out = jack(
        home,
        &["--dump-agents".to_string(), "--json".to_string()],
    );
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("dump-agents is JSON");
    parsed
        .as_array()
        .expect("the dump is an array")
        .iter()
        .find(|row| row["agent_type"] == name)
        .cloned()
}

/// The type is in the shipped roster under its own prompt — the fact everything else rests on.
///
/// `own_prompt` is the discriminating field: an unregistered name still appears in a dump, resolved
/// down to `general-purpose`, so asserting only on presence would pass on the fallback. The fence
/// (it must WRITE, unlike the guides beside it) is asserted in `jack-core`'s own test, where
/// `is_read_only_subagent` is reachable.
#[test]
fn the_plugin_builder_is_a_registered_agent_with_its_own_prompt() {
    let home = Scratch::new("registered");
    let row = dumped_agent(&home.path, "plugin-builder")
        .expect("plugin-builder must be in the dumped roster");
    assert_eq!(
        row["own_prompt"], true,
        "plugin-builder must carry its own prompt, not fall back: {row}"
    );
    let prompt = row["system"].as_str().unwrap_or_default();
    assert!(
        prompt.contains("You are a plugin builder"),
        "the dumped prompt must be the builder's own: {prompt}"
    );
    let when = row["when_to_use"].as_str().unwrap_or_default();
    assert!(
        when.contains("plugin"),
        "the when-to-use line must carry the vocabulary a user's ask shares: {when}"
    );
}

/// `/plugin-builder` is in the command registry, so it is offered in the menu and `/help`.
///
/// The registry lives in `jack_tui`, whose only visible-to-binary form is the generated self-map
/// (`--dump-commands` lists *plugin* commands, a different surface). This reads the map the binary
/// embeds, so it is the same bytes the `/help` reply is built from.
#[test]
fn the_plugin_builder_is_offered_as_a_slash_command() {
    let home = Scratch::new("menu");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the checkout root resolves");
    let trust = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        .current_dir(&root)
        .status()
        .expect("trust step");
    assert!(trust.success(), "recording trust must succeed");
    let out = jack_in_checkout(&home.path, &["--dump-self-map".to_string()]);
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let map: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("the self-map is JSON");
    let builtins = map["static"]["commands"]["interactive_builtins"]
        .as_array()
        .expect("the map carries the builtin table");
    assert!(
        builtins.iter().any(|name| name == "plugin-builder"),
        "the registry must carry the door: {builtins:?}"
    );
}

#[cfg(feature = "live-transport")]
mod end_to_end {
    use super::*;
    use std::io::Write;

    const CALL: &str = include_str!("fixtures/301/agent-call.sse");
    const DONE: &str = include_str!("fixtures/301/done.sse");

    fn respond(sock: &mut std::net::TcpStream, body: &str) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(response.as_bytes());
        let _ = sock.flush();
    }

    /// A loopback gateway that answers the first request with the `Agent` call and the rest with
    /// the closing turn, recording every request body so the test can read back what the child was
    /// sent. A judge request is answered as JSON so it cannot consume the call.
    fn serve(bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind gateway");
        let addr = listener.local_addr().expect("gateway addr");
        std::thread::spawn(move || {
            let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { break };
                let served = std::sync::Arc::clone(&served);
                let bodies = std::sync::Arc::clone(&bodies);
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    use std::io::Read;
                    loop {
                        match sock.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        let text = String::from_utf8_lossy(&buf);
                        match text.find("\r\n\r\n") {
                            Some(sep) => {
                                let head = text[..sep].to_lowercase();
                                let need = head
                                    .lines()
                                    .find_map(|l| l.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                                if buf.len() >= sep + 4 + need {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if text.contains("/v1/judge") {
                        respond(&mut sock, "{}");
                        return;
                    }
                    bodies.lock().expect("bodies").push(text);
                    let n = served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    respond(&mut sock, if n == 0 { CALL } else { DONE });
                });
            }
        });
        format!("http://{addr}")
    }

    /// Record workspace trust, then run one scripted turn that asks for the builder.
    fn trust_then_drive(home: &Path, bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
        let status = Command::new(env!("CARGO_BIN_EXE_jack"))
            .arg("--trust-workspace")
            .env("JACK_CONFIG_DIR", home)
            .env("HOME", home)
            .current_dir(home)
            .status()
            .expect("trust step");
        assert!(status.success(), "recording trust must succeed");

        let base_url = serve(bodies);
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args([
                "--print",
                "build me a plugin for the deploy notes",
                "--output-format",
                "stream-json",
                "--session-id",
                "30130130-1301-4130-8130-130130130130",
                "--permission-mode",
                "bypassPermissions",
                "--model",
                "stub-301",
                "--max-turns",
                "4",
            ])
            .env("JACK_BASE_URL", &base_url)
            .env("JACK_CONFIG_DIR", home)
            .env("HOME", home)
            // The scripted stub has no judge, so the shipped default would fail closed.
            .env("JACK_VERIFY_GATE", "0")
            .current_dir(home)
            .output()
            .expect("run the scripted session");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            !stdout.trim().is_empty(),
            "the run streamed nothing. stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    /// The whole point: the `Agent` call with `subagent_type="plugin-builder"` is RUN, and the
    /// child is sent the builder's own prompt rather than the general fallback.
    ///
    /// The parent's transcript is not enough — a refused spawn also streams a turn. The proof is on
    /// the wire: a later request whose body carries the builder's prompt text. Its absence would
    /// mean the fallback answered, which is exactly the regression this case exists for.
    #[test]
    fn a_plugin_builder_agent_call_runs_the_builder() {
        let home = Scratch::new("e2e");
        let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stdout = trust_then_drive(&home.path, std::sync::Arc::clone(&bodies));

        assert!(
            !stdout.contains("is not an agent type Jack registers"),
            "the type must resolve, not be refused: {stdout}"
        );

        // One parent request, then the child's own — the second is the spawn.
        let bodies = bodies.lock().expect("bodies");
        assert!(
            bodies.len() >= 2,
            "the Agent call was not spawned ({} request(s) seen): {stdout}",
            bodies.len()
        );
        // The builder's prompt opens with this sentence and the fallback's does not.
        let child = bodies
            .iter()
            .skip(1)
            .find(|body| body.contains("You are a plugin builder"))
            .unwrap_or_else(|| {
                panic!(
                    "the child was sent neither the builder prompt nor anything distinct; \
                     bodies: {:?}",
                    bodies.iter().map(|b| b.len()).collect::<Vec<_>>()
                )
            });
        // And the ask survived the spawn verbatim.
        assert!(
            child.contains("packages the deploy notes workflow"),
            "the child must receive the ask, not a generic brief"
        );
    }
}
