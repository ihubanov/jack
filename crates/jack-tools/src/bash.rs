//! The `Bash` tool — run one shell command (issue #30).
//!
//! The single built-in the M1 walking skeleton needs. It runs `$SHELL -c <command>`, captures
//! stdout/stderr and the exit code, and returns an [`Outcome`].
//!
//! ## Observed contract
//!
//! Behavior is pinned by `docs/spec/tools/bash-tool.md` §2 (issue #35): the command runs via
//! the **user's profile shell** (`$SHELL`, default `/bin/bash`; `/bin/zsh` was observed on the
//! reference host), and a successful call returns the structured `toolUseResult`
//! `{stdout, stderr, interrupted, isImage, noOutputExpected}`. The model-facing shape (name,
//! `command` required, `additionalProperties: false`) is from the captured `tools` array
//! (`conformance/fixtures/tools/tools.json`, `docs/spec/tools/tool-set.md` §2).
//!
//! ## M1 scope / not yet reproduced
//!
//! - **Shell selection** is faithful (`$SHELL -c`, default `/bin/bash`); the fuller
//!   **login-profile sourcing** ("environment initialized from the user's profile") is not yet
//!   reproduced — noted, not silently dropped.
//! - **stdout/stderr interleave** (§3.1): the combined capture is reproduced by concatenation
//!   (stdout then stderr); the exact `2>&1` ordering is not guaranteed.
//! - `run_in_background` and `dangerouslyDisableSandbox` are **accepted** (they are in the
//!   schema) but not yet acted on — background execution lands with the task system, and the
//!   sandbox is not in the tool path yet (see `jack-sandbox`). Documented, not silently wrong.
//! - A non-zero exit is returned as [`Outcome::Error`] (fed back to the model as a failed tool
//!   call), which matches the observed `is_error: true` on a failed call; the exact failure
//!   message shape is not byte-pinned here.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// Default command timeout (matches the observed help text: `timeout` "up to 600000ms \
/// (10 minutes). By default, your command will timeout after 120000ms (2 minutes).").
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// Maximum command timeout accepted.
const MAX_TIMEOUT_MS: u64 = 600_000;

/// The `Bash` tool: executes one shell command and returns its output.
///
/// The description is **built** from the session environment (#304) — the profile shell, the
/// dedicated tools this session advertises, and whether the working directory is a git repository
/// — and then kept for the whole session (see [`crate::description`]).
#[derive(Debug, Clone)]
pub struct Bash {
    description: String,
}

impl Bash {
    /// A `Bash` tool described for the captured reference environment.
    ///
    /// Session code builds the tool with [`Self::with_env`] so the guidance matches the tools it
    /// actually advertises.
    #[must_use]
    pub fn new() -> Self {
        Self::with_env(&crate::description::DescriptionEnv::captured())
    }

    /// A `Bash` tool whose description is rendered for `env`.
    #[must_use]
    pub fn with_env(env: &crate::description::DescriptionEnv) -> Self {
        Self {
            description: crate::description::bash(env),
        }
    }
}

impl Default for Bash {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for Bash {
    fn name(&self) -> &str {
        "Bash"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["command"],
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command to execute"
                },
                "description": {
                    "type": "string",
                    "description": "Clear, concise description of what this command does in active voice."
                },
                "timeout": {
                    "type": "number",
                    "description": "Optional timeout in milliseconds (max 600000)"
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Set to true to run this command in the background."
                },
                "dangerouslyDisableSandbox": {
                    "type": "boolean",
                    "description": "Set to true to dangerously override sandbox mode and run commands without sandboxing."
                }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(command) = input.get("command").and_then(Value::as_str) else {
            return Outcome::error("Bash: missing required `command`");
        };
        let timeout_ms = input
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS);
        // `run_in_background` / `dangerouslyDisableSandbox`: accepted, not yet acted on (see
        // the module note).
        run(
            command,
            &ctx.cwd,
            Duration::from_millis(timeout_ms),
            &profile_shell(),
            ctx.output.clone(),
        )
    }
}

/// The shell Jack runs commands with: the user's profile shell — `$SHELL`, defaulting
/// to `/bin/bash` (`docs/spec/tools/bash-tool.md` §2, issue #35; `/bin/zsh` observed).
fn profile_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string())
}

/// Run a command through the profile shell (`$SHELL -c`), capturing output, with a wall-clock
/// timeout.
fn run(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    shell: &str,
    output: Option<crate::OutputSink>,
) -> Outcome {
    let mut child = match Command::new(shell)
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return Outcome::error(format!("Bash: failed to spawn `sh`: {err}")),
    };

    // Drain both pipes on their own threads so a full pipe buffer can never deadlock the wait.
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    // #319: each pipe is drained in chunks so a live renderer sees output while the command runs.
    // The same bytes are still accumulated for the final result, so the display seam never changes
    // what the model receives. Chunk boundaries are transport, not content: stdout and stderr are
    // drained on separate threads, so their interleaving is approximate (the final result keeps the
    // stdout-then-stderr order the spec pins).
    let sink_out = output.clone();
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match out.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(sink) = &sink_out {
                        sink(&String::from_utf8_lossy(&chunk[..n]));
                    }
                }
                Err(_) => break,
            }
        }
        let _ = out_tx.send(buf);
    });
    let sink_err = output;
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match err.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(sink) = &sink_err {
                        sink(&String::from_utf8_lossy(&chunk[..n]));
                    }
                }
                Err(_) => break,
            }
        }
        let _ = err_tx.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let mut interrupted = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    interrupted = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => return Outcome::error(format!("Bash: wait failed: {err}")),
        }
    };

    let stdout = String::from_utf8_lossy(&out_rx.recv().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_rx.recv().unwrap_or_default()).into_owned();
    let _ = (t_out.join(), t_err.join());

    if interrupted {
        return Outcome::error(format!(
            "Bash: command timed out after {}ms\n{stdout}{stderr}",
            timeout.as_millis()
        ));
    }

    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    // Spec §3.1: the observed contract folds stderr into the single captured output and leaves the
    // `stderr` field empty. We concatenate stdout then stderr; a true `2>&1` interleave is not
    // guaranteed (documented nuance, not silently assumed).
    let merged = format!("{stdout}{stderr}");
    if code == 0 {
        Outcome::Ok {
            content: merged.clone(),
            data: Some(json!({
                "stdout": merged,
                "stderr": "",
                "interrupted": false,
                "isImage": false,
                "noOutputExpected": false
            })),
        }
    } else {
        // #389: a failed command's captured output must reach the model, as the success path's
        // does. `merged` is the very buffer the success path returns, so this branch inherits
        // that path's size handling and adds no bytes beyond it. A silent failure keeps the
        // observed `Exit code <N>` shape (conformance `invoke-bash-nonzero`).
        if merged.is_empty() {
            Outcome::error(format!("Exit code {code}"))
        } else {
            Outcome::error(format!(
                "Exit code {code}\n\n--- command output (stdout+stderr) ---\n{merged}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "bash-test".into(),
            allowed_roots: Vec::new(),
            output: None,
        }
    }

    #[tokio::test]
    async fn runs_a_command_and_returns_stdout() {
        let out = Bash::new()
            .call(json!({ "command": "printf 'hello-jack'" }), &ctx())
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("hello-jack"), "content={content:?}");
                let data = data.expect("structured data");
                assert_eq!(data["stdout"], "hello-jack");
                assert_eq!(data["stderr"], "");
                assert_eq!(data["interrupted"], false);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stderr_is_merged_into_stdout() {
        // Spec §3.1: both streams appear in the captured stdout; the `stderr` field is empty.
        let out = Bash::new()
            .call(
                json!({ "command": "printf 'o-line\\n'; printf 'e-line\\n' 1>&2" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let data = data.expect("structured data");
                let stdout = data["stdout"].as_str().unwrap_or_default();
                assert!(stdout.contains("o-line"), "stdout={stdout:?}");
                assert!(stdout.contains("e-line"), "stdout={stdout:?}");
                assert_eq!(data["stderr"], "");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_zero_exit_is_an_error() {
        let out = Bash::new()
            .call(json!({ "command": "printf out-line-389; exit 3" }), &ctx())
            .await;
        match out {
            Outcome::Error { message } => {
                // #389: the exit code still labels the failure, and the captured output rides
                // along instead of being dropped. The marker is distinctive on purpose: a bare
                // `contains("out")` would also match the `--- command output ---` label.
                assert!(message.starts_with("Exit code 3"), "message={message:?}");
                assert!(message.contains("out-line-389"), "message={message:?}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn nonzero_exit_reports_stderr_and_stdout() {
        // #389: a failing command's stderr must reach the caller, clearly labelled, exactly as
        // the success path surfaces the combined capture. Before the fix the error text was a
        // bare `Exit code 7`, so the marker assertions below fail.
        let out = Bash::new()
            .call(
                json!({ "command": "printf 'out-marker-389\\n'; printf 'err-marker-389\\n' 1>&2; exit 7" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message } => {
                assert!(message.contains("Exit code 7"), "message={message:?}");
                assert!(
                    message.contains("err-marker-389"),
                    "stderr lost: {message:?}"
                );
                assert!(
                    message.contains("out-marker-389"),
                    "stdout lost: {message:?}"
                );
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_command_is_an_error() {
        let out = Bash::new().call(json!({}), &ctx()).await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    #[tokio::test]
    async fn schema_pins_the_required_command_property() {
        let schema = Bash::new().schema();
        assert_eq!(schema["required"][0], "command");
        assert_eq!(schema["additionalProperties"], false);
        let props = schema["properties"].as_object().unwrap();
        for key in [
            "command",
            "description",
            "timeout",
            "run_in_background",
            "dangerouslyDisableSandbox",
        ] {
            assert!(props.contains_key(key), "missing property {key}");
        }
    }

    #[tokio::test]
    async fn runs_in_the_context_cwd() {
        let dir = std::env::temp_dir();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "cwd".into(),
            allowed_roots: Vec::new(),
            output: None,
        };
        let out = Bash::new().call(json!({ "command": "pwd" }), &ctx).await;
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                // `/tmp` may be a symlink (e.g. /private/tmp); assert the resolved dir matches.
                let want = std::fs::canonicalize(&dir).unwrap_or(PathBuf::from(&dir));
                let got = std::fs::canonicalize(stdout.trim()).unwrap_or_default();
                assert_eq!(got, want);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte; an edit or re-wrap moves the count.
        assert_eq!(Bash::new().description().len(), 10_067);
        assert!(Bash::new()
            .description()
            .starts_with("Executes a given bash command and returns its output."));
    }

    #[test]
    fn description_is_rendered_from_the_session_environment() {
        // #304: the description is BUILT per session. The captured environment renders the
        // pinned reference bytes; a session outside a git repository must not be told to
        // commit, and a session with no `Grep` must not be told to prefer it.
        let captured = crate::description::DescriptionEnv::captured();
        let reference = Bash::with_env(&captured);
        assert!(reference
            .description()
            .contains("# Committing changes with git"));

        let no_git = crate::description::DescriptionEnv {
            git: false,
            ..crate::description::DescriptionEnv::captured()
        };
        let rendered = Bash::with_env(&no_git);
        assert!(!rendered
            .description()
            .contains("# Committing changes with git"));
        assert!(rendered.description().contains("# Other common operations"));
        assert!(!rendered.description().contains("{{"));
    }
}
