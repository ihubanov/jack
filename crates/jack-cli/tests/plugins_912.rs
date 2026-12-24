//! #912 — a plugin root named more than once loads ONCE.
//!
//! A launch wrapper appends the standard plugin dirs (the user's personal and guard plugins, and
//! the project's own), so anyone who also passes them explicitly — relaunching a session from a
//! copied `/proc/<pid>/cmdline`, say — lists every directory twice. Nothing downstream collapsed
//! that, so every hook in a duplicated plugin fired twice per tool call, its agents/skills/commands
//! registered twice, and its `.mcp.json` servers could start twice.
//!
//! The rule the fix implements: canonicalise each `--plugin-dir` (a realpath, so a trailing slash
//! or a symlink names the same root) and keep the FIRST sighting, order untouched.
//!
//! Every case drives the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) with `JACK_CONFIG_DIR`/`HOME` on a
//! scratch home, like `plugins_741.rs`.
//!
//! **Why `--dump-skills --json` is the surface.** `dump_hooks` keys its `plugins` member by plugin
//! NAME in a `BTreeMap`, so a duplicated root declaring hooks collapses on its own and would pass
//! either way. `--dump-skills`' `plugin` member is an ARRAY built by pushing one `<plugin>:<skill>`
//! per root, so a repeated root shows up as a repeated element — it is the surface on which the
//! duplicate is actually visible. Each case also compares against a control launch with the single
//! directory, so the assertion is "the duplicate changed nothing", not "the count is 1".
//!
//! The hook case at the end is the consequence the issue names: a duplicated guard runs twice per
//! tool call. It drives a scripted `-p` turn, so it needs `live-transport`; it is gated PER TEST
//! rather than at file level, leaving the three dump cases running in a default (feature-less)
//! build instead of going vacuously green with the whole file.

mod common;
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
            std::env::temp_dir().join(format!("jack-912-{tag}-{}-{nanos}", std::process::id()));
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

/// One plugin root carrying a manifest and a single skill — enough for `--dump-skills` to have a
/// `<plugin>:<skill>` element to repeat.
fn plugin_root(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join(".claude-plugin")).expect("manifest dir");
    fs::write(
        dir.join(".claude-plugin").join("plugin.json"),
        format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
    )
    .expect("manifest");
    fs::create_dir_all(dir.join("skills").join("probe")).expect("skill dir");
    fs::write(
        dir.join("skills").join("probe").join("SKILL.md"),
        "# probe\n",
    )
    .expect("skill");
}

/// Record `home` as a TRUSTED workspace — a JSON array of canonical paths under the config home,
/// the shape a real operator's record has.
///
/// Needed since #866 gated the cwd's own plugin stores on workspace trust: the fixture that installs
/// into `<cwd>/.jack/plugin` expects it to load, which only happens once the tree is trusted.
fn trust_workspace(home: &Path) {
    let canonical = fs::canonicalize(home).expect("canonicalise the scratch cwd");
    let body = serde_json::to_string(&vec![canonical.to_string_lossy().into_owned()])
        .expect("trust record is JSON");
    fs::write(home.join(jack_config::TRUST_RECORD_NAME), body).expect("write trust record");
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

/// The `plugin` array from one `--dump-skills --json` launch — the surface the duplicate shows on.
fn dumped_plugin_skills(home: &Path, dirs: &[&Path]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    for dir in dirs {
        args.push("--plugin-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    args.push("--dump-skills".to_string());
    args.push("--json".to_string());
    let out = jack(home, &args);
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("dump-skills is JSON");
    parsed["plugin"]
        .as_array()
        .expect("`plugin` is an array")
        .iter()
        .map(|v| v.as_str().expect("skill names are strings").to_string())
        .collect()
}

/// A trailing separator names the same directory, so the repeat is dropped and the one surviving
/// root is reported exactly as the single-dir control reports it.
#[test]
fn a_repeated_plugin_dir_with_a_trailing_slash_loads_once() {
    let home = Scratch::new("slash");
    let plugin = home.path.join("plug");
    plugin_root(&plugin, "dup");
    let with_slash = PathBuf::from(format!("{}/", plugin.display()));

    let control = dumped_plugin_skills(&home.path, &[plugin.as_path()]);
    assert_eq!(
        control,
        vec!["dup:probe".to_string()],
        "the control: one root, one skill"
    );

    let repeated = dumped_plugin_skills(&home.path, &[plugin.as_path(), with_slash.as_path()]);
    assert_eq!(
        repeated, control,
        "the trailing-slash repeat must load once: {repeated:?}"
    );
}

/// A symlink to a root names the same directory once canonicalised, so passing both must not load
/// the plugin twice.
#[cfg(unix)]
#[test]
fn a_symlink_to_a_plugin_dir_loads_once_alongside_it() {
    let home = Scratch::new("symlink");
    let plugin = home.path.join("plug");
    plugin_root(&plugin, "dup");
    let link = home.path.join("plug-link");
    std::os::unix::fs::symlink(&plugin, &link).expect("symlink");

    let control = dumped_plugin_skills(&home.path, &[plugin.as_path()]);
    let repeated = dumped_plugin_skills(&home.path, &[plugin.as_path(), link.as_path()]);
    assert_eq!(
        repeated, control,
        "a symlinked repeat must load once: {repeated:?}"
    );
}

/// The discovery case from the issue: the project plugin is added by the launch wrapper as an
/// ABSOLUTE `$PWD/.jack/plugin`, and a relaunch from a copied `/proc/<pid>/cmdline` spells the same
/// directory a second way. `realpath` is what collapses the two spellings; matching the raw text
/// would not. `cwd` is the scratch root, so `./.jack/plugin` reaches the very same directory.
#[test]
fn a_project_plugin_also_passed_relative_loads_once() {
    let home = Scratch::new("discovery");
    trust_workspace(&home.path);
    let project = home.path.join(".jack").join("plugin");
    plugin_root(&project, "dup");

    let control = dumped_plugin_skills(&home.path, &[project.as_path()]);
    assert_eq!(control, vec!["dup:probe".to_string()], "the control");

    let repeated = dumped_plugin_skills(
        &home.path,
        &[project.as_path(), Path::new("./.jack/plugin")],
    );
    assert_eq!(
        repeated, control,
        "the same directory by an absolute and a relative spelling must load once: {repeated:?}"
    );
}

/// First sighting wins: three distinct roots with the middle one repeated keep their ARGUMENT
/// order, and the repeat contributes nothing. Sorting, or moving the survivor to the end, would
/// reorder a roster and break a dispatch that resolves by declaration order.
#[test]
fn first_seen_order_is_preserved_when_a_middle_root_repeats() {
    let home = Scratch::new("order");
    let (a, b, c) = (
        home.path.join("a"),
        home.path.join("b"),
        home.path.join("c"),
    );
    plugin_root(&a, "ap");
    plugin_root(&b, "bp");
    plugin_root(&c, "cp");
    let b_again = PathBuf::from(format!("{}/", b.display()));

    let got = dumped_plugin_skills(
        &home.path,
        &[a.as_path(), b.as_path(), b_again.as_path(), c.as_path()],
    );
    assert_eq!(
        got,
        vec![
            "ap:probe".to_string(),
            "bp:probe".to_string(),
            "cp:probe".to_string()
        ],
        "the three distinct roots, in argument order, each once: {got:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The debug line.
// ---------------------------------------------------------------------------------------------

/// One debug line names the dropped duplicate AND the sighting that kept it, so an operator can
/// tell which of their two arguments was discarded. `--debug-file` is the sink; the dedupe happens
/// long before the sink exists, so this also pins that the buffered line is actually flushed.
#[test]
fn one_debug_line_names_the_dropped_duplicate_and_the_kept_one() {
    let home = Scratch::new("debug-line");
    let plugin = home.path.join("plug");
    plugin_root(&plugin, "dup");
    let with_slash = PathBuf::from(format!("{}/", plugin.display()));
    let log = home.path.join("debug.txt");

    let out = jack(
        &home.path,
        &[
            "--plugin-dir".to_string(),
            plugin.to_string_lossy().into_owned(),
            "--plugin-dir".to_string(),
            with_slash.to_string_lossy().into_owned(),
            "--debug-file".to_string(),
            log.to_string_lossy().into_owned(),
            "--dump-skills".to_string(),
        ],
    );
    assert!(
        out.status.success(),
        "the run must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let text = fs::read_to_string(&log).expect("the debug log must exist");
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("dropped duplicate"))
        .collect();
    assert_eq!(lines.len(), 1, "exactly one duplicate line: {text}");
    // Both spellings are named, and BOTH are the spellings the operator wrote: the survivor keeps
    // its own spelling (the canonical form is only the comparison key), so an operator's paths are
    // never rewritten by a dedupe they did not trigger.
    assert!(
        lines[0].contains(&*with_slash.to_string_lossy()),
        "the line must name the dropped spelling: {lines:?}"
    );
    assert!(
        lines[0].contains(&*plugin.to_string_lossy()),
        "the line must name the kept root, in its written spelling: {lines:?}"
    );
    assert!(
        !lines[0].contains("canonicalize") && lines[0].contains("already loaded as"),
        "the line states which sighting won: {lines:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The consequence: a duplicated guard must fire ONCE per tool call.
//
// Scripted `-p` turn against a loopback gateway. The `live-transport` requirement is stated here
// and injected per test, so without the feature the three cases above still run.
// ---------------------------------------------------------------------------------------------

#[cfg(feature = "live-transport")]
mod hook_fires_once {
    use super::*;

    const ONE_CALL: &str = include_str!("fixtures/715/one-bash-call.sse");
    const DONE: &str = include_str!("fixtures/715/done.sse");

    fn respond(sock: &mut std::net::TcpStream, body: &str) {
        use std::io::Write;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(response.as_bytes());
        let _ = sock.flush();
    }

    /// A loopback gateway answering the first request with the `Bash` call and the rest with the
    /// closing turn. A judge request is answered as JSON so it cannot consume the call.
    fn serve() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind gateway");
        let addr = listener.local_addr().expect("gateway addr");
        std::thread::spawn(move || {
            let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { break };
                let served = std::sync::Arc::clone(&served);
                std::thread::spawn(move || {
                    // Read the request head and body so the client is not left mid-write.
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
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
                    if common::is_judge_request(&text) {
                        respond(&mut sock, "{}");
                        return;
                    }
                    let n = served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    respond(&mut sock, if n == 0 { ONE_CALL } else { DONE });
                });
            }
        });
        format!("http://{addr}")
    }

    /// A plugin whose `PreToolUse` hook on `Bash` appends one line to `counter` every time it runs.
    fn plugin_with_counting_hook(root: &Path, counter: &Path) {
        fs::create_dir_all(root.join(".claude-plugin")).expect("manifest dir");
        fs::write(
            root.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"guard","version":"1.0.0"}"#,
        )
        .expect("manifest");
        let hooks = root.join("hooks");
        fs::create_dir_all(&hooks).expect("hooks dir");
        let script = hooks.join("count.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf 'fired\\n' >> {}\nexit 0\n",
                counter.display()
            ),
        )
        .expect("hook script");
        let config = serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{ "type": "command", "command": format!("sh {}", script.display()) }]
                }]
            }
        });
        fs::write(
            hooks.join("hooks.json"),
            serde_json::to_string(&config).expect("serialize"),
        )
        .expect("hooks.json");
    }

    /// Record workspace trust, then run one scripted turn. Trust is recorded through the binary
    /// because the turn below is non-interactive and an untrusted cwd stops it before any hook.
    fn trust_then_drive(home: &Path, plugin: &Path, plugin_again: &Path) -> String {
        let status = Command::new(env!("CARGO_BIN_EXE_jack"))
            .arg("--trust-workspace")
            .env("JACK_CONFIG_DIR", home)
            .env("HOME", home)
            .current_dir(home)
            .status()
            .expect("trust step");
        assert!(status.success(), "recording trust must succeed");

        let base_url = serve();
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args([
                "--print",
                "run the probe",
                "--output-format",
                "stream-json",
                "--session-id",
                "91291291-2912-4912-8912-912912912912",
                "--permission-mode",
                "bypassPermissions",
                "--model",
                "stub-912",
                "--max-turns",
                "4",
                "--plugin-dir",
            ])
            .arg(plugin)
            .arg("--plugin-dir")
            .arg(plugin_again)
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

    #[test]
    fn a_doubled_guard_plugin_fires_its_hook_once() {
        let home = Scratch::new("hook-once");
        let plugin = home.path.join("guard");
        let counter = home.path.join("fired.log");
        plugin_with_counting_hook(&plugin, &counter);
        let slash = PathBuf::from(format!("{}/", plugin.display()));

        trust_then_drive(&home.path, &plugin, &slash);

        let fired = fs::read_to_string(&counter).unwrap_or_default();
        assert_eq!(
            fired.lines().count(),
            1,
            "the duplicated guard must fire once for one tool call: {fired:?}"
        );
    }
}
