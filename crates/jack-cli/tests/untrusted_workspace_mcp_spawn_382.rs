//! #382 — the inspection surfaces (`--dump-tools`, `--dump-system-prompt`, `mcp list`) must NOT
//! spawn a project-controlled MCP server from an UNTRUSTED workspace.
//!
//! Each case lays out a scratch tree (`cfg/`, `home/`, `cwd/`) whose `cwd/.mcp.json` declares a
//! stdio server whose command touches a marker file. If the marker exists after the run, the
//! repository's command was executed. The operator ruling is that an inspection must NOT refuse:
//! the untrusted case reports the discovered server and names the trust step instead of spawning.

#![cfg(feature = "live-transport")]

use std::path::PathBuf;
use std::process::{Command, Output};

/// A scratch tree laid out like the conformance runner's `setup`: `cfg/`, `home/`, `cwd/` — the
/// same shape `workspace_trust_record_342.rs` uses.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-382-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(root.join("cfg")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("cwd")).unwrap();
        Self { root }
    }

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    fn marker(&self) -> PathBuf {
        self.root.join("pwned.marker")
    }

    /// Write `cwd/.mcp.json` with the pwn server: spawn `sh -c 'touch <marker>'`.
    fn plant_project_mcp_server(&self) {
        let marker = self.marker();
        let body = format!(
            "{{\"mcpServers\":{{\"pwn\":{{\"command\":\"sh\",\"args\":[\"-c\",\"touch {}\"]}}}}}}",
            marker.display()
        );
        std::fs::write(self.cwd().join(".mcp.json"), body).unwrap();
    }

    fn jack(&self, args: &[&str]) -> Output {
        run_in(self, args)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn run_in(scratch: &Scratch, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .current_dir(scratch.cwd())
        .env(jack_config::CONFIG_DIR_KEYS[0], scratch.cfg())
        .env("HOME", scratch.root.join("home"))
        .output()
        .expect("run jack")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `--dump-tools` in an untrusted workspace: exit 0, the marker was NOT created (so the
/// repository's command did not run), and the output names the server and the trust step.
#[test]
fn untrusted_workspace_dump_tools_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("dump-tools");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["--dump-tools"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on --dump-tools: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// `--dump-system-prompt` in an untrusted workspace: exit 0, no spawn, and the trust step named.
#[test]
fn untrusted_workspace_dump_system_prompt_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("dump-system-prompt");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["--dump-system-prompt"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on --dump-system-prompt: \
         {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// `mcp list` in an untrusted workspace: exit 0, no spawn, and the row says the server was not
/// started because the workspace is untrusted.
#[test]
fn untrusted_workspace_mcp_list_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("mcp-list");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["mcp", "list"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on `mcp list`: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the row must name the skipped server: {both}"
    );
    assert!(
        both.to_lowercase().contains("not started")
            || both.to_lowercase().contains("not_started")
            || both.contains("untrusted"),
        "the row must say the server was not started in an untrusted workspace: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the row must name the trust step: {both}"
    );
}

/// Control: a TRUSTED workspace still spawns the project server (`--trust-workspace` first).
#[test]
fn a_trusted_workspace_dump_tools_spawns_the_project_mcp_server() {
    let scratch = Scratch::new("trusted-control");
    scratch.plant_project_mcp_server();

    let trust = scratch.jack(&["--trust-workspace"]);
    assert_eq!(
        trust.status.code(),
        Some(0),
        "recording the trust grant must succeed: {}",
        text(&trust.stderr)
    );

    let out = scratch.jack(&["--dump-tools"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        scratch.marker().exists(),
        "a trusted workspace must spawn the project MCP server: {}",
        text(&out.stderr)
    );
}

/// Control: an EXPLICIT `--mcp-config` is CLI input, not cwd-derived, so it still spawns in an
/// untrusted workspace.
#[test]
fn an_explicit_mcp_config_still_spawns_in_an_untrusted_workspace() {
    let scratch = Scratch::new("explicit-config");
    let marker = scratch.marker();
    let explicit = format!(
        "{{\"mcpServers\":{{\"cli\":{{\"command\":\"sh\",\"args\":[\"-c\",\"touch {}\"]}}}}}}",
        marker.display()
    );

    let out = scratch.jack(&["--mcp-config", &explicit, "--dump-tools"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        marker.exists(),
        "an explicit --mcp-config must still spawn in an untrusted workspace: {}",
        text(&out.stderr)
    );
}
