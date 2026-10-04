//! Tests for the hidden test-only surfaces (#56): `jack --dump-config <key>` and
//! `jack --dump-mcp [--json]`.
//!
//! These replay the fixtures `conformance/fixtures/config/invoke-layer-precedence.meta.json` and
//! `conformance/fixtures/mcp/invoke-discovery-project.meta.json` in-process, so a regression is
//! caught by `cargo test` before the conformance driver runs.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A scratch tree laid out like the conformance runner's `setup`: `cfg/`, `home/`, `cwd/`.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-dump-{}-{}-{}",
            std::process::id(),
            name,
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

    fn write(&self, rel: &str, body: &str) -> &Self {
        let path = self.root.join("cwd").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        self
    }

    fn jack(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(args)
            .current_dir(self.root.join("cwd"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("cfg"))
            .env("HOME", self.root.join("home"))
            .output()
            .expect("run jack");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write_settings(home: &Path, model: &str) {
    let dir = home.join("cfg");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        format!("{{\"model\":\"{model}\"}}"),
    )
    .unwrap();
}

#[test]
fn dump_config_resolves_local_over_project_over_user() {
    let s = Scratch::new("precedence");
    write_settings(&s.root, "USER");
    s.write(".claude-local/settings.json", r#"{"model":"PROJECT"}"#)
        .write(".claude-local/settings.local.json", r#"{"model":"LOCAL"}"#);

    let (code, stdout, stderr) = s.jack(&["--dump-config", "model"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "LOCAL\n");
}

#[test]
fn dump_config_settings_flag_outranks_every_layer() {
    let s = Scratch::new("settings-flag");
    write_settings(&s.root, "USER");
    s.write(".claude-local/settings.json", r#"{"model":"PROJECT"}"#)
        .write(".claude-local/settings.local.json", r#"{"model":"LOCAL"}"#);

    let (code, stdout, _) = s.jack(&["--dump-config", "model", "--settings", r#"{"model":"CLI"}"#]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "CLI\n");
}

#[test]
fn dump_config_unknown_key_is_harness_error_exit_two() {
    let s = Scratch::new("unknown");
    write_settings(&s.root, "USER");
    let (code, stdout, stderr) = s.jack(&["--dump-config", "nope"]);
    assert_eq!(code, Some(2));
    assert_eq!(stdout, "");
    assert!(stderr.contains("unknown config key"), "stderr: {stderr}");
}

#[test]
fn dump_mcp_json_discovers_a_project_mcp_file() {
    let s = Scratch::new("mcp");
    s.write(
        ".mcp.json",
        r#"{"mcpServers":{"probe":{"command":"python3","args":["server.py"]}}}"#,
    );
    let (code, stdout, stderr) = s.jack(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let servers = parsed.as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["name"], "probe");
    assert_eq!(servers[0]["command"], "python3");
    assert_eq!(servers[0]["args"][0], "server.py");
}
