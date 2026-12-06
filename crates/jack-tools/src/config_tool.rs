//! The `Config` tool — read one settings layer as raw JSON (#572 §1, #579).
//!
//! ## Why read-only
//!
//! `jack-config` has no writer: the four layers are read (`read_layer`) and never written, so a
//! `set` mode would have to invent an atomic-write path and a redaction story that do not exist.
//! More binding than scope: `RulesEngine` matches by **tool name** (`jack-perm/src/rules.rs`), so
//! one `Config` entry in a ruleset governs every mode of one tool. A `get` and a `set` in one tool
//! would mean that allowing the model to *read* a layer silently allowed it to *write* one. This
//! tool therefore only ever reads, and a write is its own issue with its own permission question.
//!
//! ## Why no merged view
//!
//! [`jack_config::LayerValues`] states plainly that precedence between the four layers is **not
//! established** (§2.1). A tool that merged them would be inventing precedence and presenting a
//! guess as the setting. This tool reads **one named file** and says which. When precedence is
//! ruled, an `effective` mode is additive.
//!
//! ## Secrets
//!
//! The layers are raw JSON, so a successful read would hand the model an API key verbatim. Every
//! value whose **key name** looks like a credential is replaced with `<redacted>` before it leaves
//! the tool. This is a name-based heuristic, not proof: a secret under an unexpected key name is
//! not caught. The redaction is deliberately **fail-closed** — it redacts on a substring match, so
//! a benign key such as `keybindings` is redacted too rather than risk leaking one that is not.
//!
//! ## Config home
//!
//! Resolved the same way every other consumer resolves it (`jack_config::resolve_config_home` over
//! `$JACK_CONFIG_DIR`/`$HOME`), never re-implemented — the #504 debug-sink and #544 spill both take
//! this route. When the home cannot be resolved the tool **refuses** with the reason instead of
//! silently reading `~/.jack`.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::{Outcome, Tool, ToolContext};

/// The pinned one-line description. Its **first line** is what the generated self-map records as
/// this tool's `summary` (`jack_cli::selfmap::tool_row`), so keep it a single line.
///
/// It must not contain the standalone words `Read`, `Write` or `Bash`: `--dump-tools` is replayed
/// against fixtures that assert a *removed* tool's name appears on NO line
/// (`conformance/fixtures/harness/jack-disallowed-tools-*.meta.json`, regex
/// `(?s)\A(?!.*\bRead\b)(?!.*\bWrite\b)`). A description beginning "Read one settings layer…"
/// would satisfy that negative lookahead for every line at once and red conformance — so the verb
/// here is `Show`, deliberately.
const DESCRIPTION: &str = "Show one settings layer (managed, user, project or local) as raw JSON, optionally one dotted key. No merged view: layer precedence is not established. Credential-looking values are redacted.";

/// What a redacted value is replaced with. A literal the model can recognise, never a plausible
/// empty string: an empty secret and an absent one must not look the same.
const REDACTED: &str = "<redacted>";

/// The layers this tool can name. Order is the schema enum's order.
const LAYERS: [&str; 4] = ["managed", "user", "project", "local"];

/// The `Config` tool: read one settings layer.
#[derive(Debug, Clone, Default)]
pub struct ConfigTool {
    /// An explicit set of layer paths — the **test/embed seam**. `None` resolves the real home from
    /// the process environment and the call's `cwd` at call time (the project layer is cwd-relative,
    /// so it cannot be resolved at construction).
    layers: Option<jack_config::SettingsLayers>,
}

impl ConfigTool {
    /// The production form: layers resolve at call time from `$JACK_CONFIG_DIR`/`$HOME` and `cwd`.
    #[must_use]
    pub fn new() -> Self {
        Self { layers: None }
    }

    /// Layers pinned by the caller — unit tests, so no test needs `std::env::set_var` (which races
    /// every other test in the same process).
    #[must_use]
    pub fn with_layers(layers: jack_config::SettingsLayers) -> Self {
        Self {
            layers: Some(layers),
        }
    }

    /// The layer paths for this call: the pinned set, or the real home resolved now.
    fn resolve(&self, cwd: &Path) -> Result<jack_config::SettingsLayers, String> {
        if let Some(layers) = &self.layers {
            return Ok(layers.clone());
        }
        // `JACK_CONFIG_DIR` alone is enough: `resolve_config_home` ignores `home` when the dir is
        // set. Requiring `HOME` first would refuse a launch that is fully configured — and a blank
        // `JACK_CONFIG_DIR` is not "set", so it must not stand in for one.
        let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS)
            .filter(|dir| !dir.trim().is_empty());
        let home =
            match std::env::var_os("HOME").map(PathBuf::from) {
                Some(home) => home,
                // The dir wins and `home` is never read, so an unused empty path is not a lie.
                None if config_dir.is_some() => PathBuf::new(),
                None => return Err(
                    "cannot resolve the config home: neither `JACK_CONFIG_DIR` nor `HOME` is set, \
                     so no settings layer has a path"
                        .to_string(),
                ),
            };
        Ok(jack_config::SettingsLayers::resolve(
            cwd,
            &jack_config::resolve_config_home(config_dir.as_deref(), &home),
        ))
    }
}

/// The path for a layer name, or `None` when the name is not one of [`LAYERS`].
fn layer_path<'a>(layers: &'a jack_config::SettingsLayers, layer: &str) -> Option<&'a Path> {
    match layer {
        "managed" => Some(layers.managed.as_path()),
        "user" => Some(layers.user.as_path()),
        "project" => Some(layers.project.as_path()),
        "local" => Some(layers.local.as_path()),
        _ => None,
    }
}

/// Whether a key name looks like it carries a credential — fail-closed, so a superset.
fn looks_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    ["key", "token", "secret", "password"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Replace every credential-looking value with [`REDACTED`], in place, at any depth.
fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if looks_secret(key) {
                    *inner = Value::String(REDACTED.to_string());
                } else {
                    redact(inner);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact(item);
            }
        }
        _ => {}
    }
}

/// Walk a dotted path (`hooks.SessionStart`) through the layer's JSON.
fn select<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in key.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

#[async_trait]
impl Tool for ConfigTool {
    fn name(&self) -> &str {
        "Config"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["layer"],
            "properties": {
                "layer": {
                    "type": "string",
                    "enum": LAYERS,
                    "description": "Which settings layer to read. No merged view: precedence between layers is not established, so this reads one file."
                },
                "key": {
                    "type": "string",
                    "description": "Optional dotted JSON path (e.g. 'model', 'hooks.SessionStart') selecting one value instead of the whole layer."
                }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(layer) = input.get("layer").and_then(Value::as_str) else {
            return Outcome::error(format!(
                "`layer` is required and must be one of {}",
                LAYERS.join(", ")
            ));
        };
        let layers = match self.resolve(&ctx.cwd) {
            Ok(layers) => layers,
            Err(reason) => return Outcome::error(reason),
        };
        let Some(path) = layer_path(&layers, layer) else {
            return Outcome::error(format!(
                "unknown layer '{layer}' — expected one of {}",
                LAYERS.join(", ")
            ));
        };

        let raw = match jack_config::read_layer(path) {
            Ok(Some(value)) => value,
            // An absent file is NOT an empty layer: reporting `{}` would tell the model the layer
            // exists and holds nothing, which is the failure mode that makes a config tool lie.
            Ok(None) => {
                let msg = format!(
                    "layer '{layer}' has no settings file at {} — absent is not empty",
                    path.display()
                );
                return Outcome::error(msg);
            }
            Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                return Outcome::error(format!(
                    "layer '{layer}' at {} is not valid JSON: {err}",
                    path.display()
                ))
            }
            Err(err) => {
                return Outcome::error(format!(
                    "could not read layer '{layer}' at {}: {err}",
                    path.display()
                ))
            }
        };

        let mut selected = match input.get("key").and_then(Value::as_str) {
            None => raw,
            Some(key) => match select(&raw, key) {
                Some(value) => value.clone(),
                None => {
                    return Outcome::error(format!(
                        "key '{key}' is not present in layer '{layer}' ({})",
                        path.display()
                    ))
                }
            },
        };
        redact(&mut selected);
        let content = serde_json::to_string_pretty(&selected)
            .unwrap_or_else(|err| format!("<selected value could not be rendered: {err}>"));
        Outcome::ok_with_data(content, selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A unique directory per test. No `tempfile` dev-dependency in this crate, and a shared name
    /// would let two `cargo test` processes collide.
    fn scratch(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("jack-config-579-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Layers pinned to scratch paths, with `files` written under the user layer only.
    fn tool_with(tag: &str, user_contents: Option<&str>) -> (ConfigTool, PathBuf) {
        let dir = scratch(tag);
        let user = dir.join("settings.json");
        if let Some(text) = user_contents {
            std::fs::write(&user, text).expect("write settings");
        }
        let layers = jack_config::SettingsLayers {
            managed: dir.join("managed-settings.json"),
            user: user.clone(),
            project: dir.join("project-settings.json"),
            local: dir.join("local-settings.json"),
        };
        (ConfigTool::with_layers(layers), dir)
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/tmp"),
            cwd: PathBuf::from("/tmp"),
            call_id: "config-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn data(out: &Outcome) -> &Value {
        match out {
            Outcome::Ok {
                data: Some(data), ..
            } => data,
            other => panic!("expected Ok with data, got {other:?}"),
        }
    }

    fn message(out: &Outcome) -> &str {
        match out {
            Outcome::Error { message } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    /// #579 test 1: a present layer is delivered as structured **data**, not text that happens to
    /// parse. The assertion reads the field, so a prose report cannot satisfy it.
    #[tokio::test]
    async fn config_reads_a_present_layer_as_data() {
        let (tool, _dir) = tool_with("present", Some(r#"{"model":"m","verbose":true}"#));
        let out = tool.call(json!({"layer": "user"}), &ctx()).await;
        assert_eq!(data(&out)["model"], "m");
        assert_eq!(data(&out)["verbose"].as_bool(), Some(true));
    }

    /// #579 test 2: the `jack-config` failure mode — an absent file must not look like `{}`.
    #[tokio::test]
    async fn config_names_an_absent_layer_file_instead_of_returning_empty() {
        let (tool, _dir) = tool_with("absent", None);
        let out = tool.call(json!({"layer": "user"}), &ctx()).await;
        let msg = message(&out);
        assert!(
            msg.contains("has no settings file") && msg.contains("settings.json"),
            "the absence must be named, and the path shown: {msg}"
        );
        assert!(
            !matches!(&out, Outcome::Ok { .. }),
            "an absent layer is never a successful empty read"
        );
    }

    /// #579 test 3: `key` selects one value; a missing key is named rather than reported empty.
    #[tokio::test]
    async fn config_selects_one_key_and_names_a_missing_one() {
        let (tool, _dir) = tool_with(
            "key",
            Some(r#"{"model":"m","hooks":{"SessionStart":"echo hi"}}"#),
        );
        let hit = json!({"layer": "user", "key": "hooks.SessionStart"});
        let found = tool.call(hit, &ctx()).await;
        assert_eq!(data(&found), &json!("echo hi"));

        let miss = json!({"layer": "user", "key": "hooks.Nope"});
        let missing = tool.call(miss, &ctx()).await;
        let msg = message(&missing);
        assert!(
            msg.contains("hooks.Nope") && msg.contains("user"),
            "the error names both the key and the layer: {msg}"
        );
    }

    /// #579 test 4: the test that makes the redaction claim real — the secret appears NOWHERE in
    /// either half of the outcome.
    #[tokio::test]
    async fn config_redacts_a_secret_value() {
        let secret = "sk-live-DO-NOT-LEAK-579";
        let nested = json!({"auth_token": secret});
        let raw = json!({"model": "m", "api_key": secret, "nested": nested}).to_string();
        let (tool, _dir) = tool_with("secret", Some(&raw));
        let out = tool.call(json!({"layer": "user"}), &ctx()).await;
        let Outcome::Ok {
            content,
            data: Some(data),
        } = &out
        else {
            panic!("expected Ok, got {out:?}");
        };
        assert!(
            !content.contains(secret),
            "the secret leaked into the human-readable half: {content}"
        );
        assert!(
            !data.to_string().contains(secret),
            "the secret leaked into the structured half: {data}"
        );
        assert_eq!(data["api_key"], REDACTED);
        assert_eq!(data["nested"]["auth_token"], REDACTED);
        // A non-secret key beside it is untouched: redaction is not a blanket wipe.
        assert_eq!(data["model"], "m");
    }

    /// #579 test 5: malformed JSON is an error, never a partial success.
    #[tokio::test]
    async fn config_errors_on_invalid_json_rather_than_returning_partial() {
        let (tool, _dir) = tool_with("invalid", Some(r#"{"model": "m""#));
        let out = tool.call(json!({"layer": "user"}), &ctx()).await;
        let msg = message(&out);
        assert!(
            msg.contains("not valid JSON"),
            "the error says the JSON is invalid, not that the layer is missing: {msg}"
        );
    }

    /// #579 test 6: `Config` is gated by name like every other tool — a `Deny` for it stops the
    /// call, so nothing about this tool is a permission bypass.
    #[tokio::test]
    async fn config_is_denied_by_a_ruleset_deny() {
        use crate::{ToolRuntime, ToolSet};
        use jack_perm::{Decision, PermissionRule, RulesEngine, Ruleset, WorkspaceTrust};
        use std::sync::Arc;

        let (tool, _dir) = tool_with("deny", Some(r#"{"model":"m"}"#));
        let mut set = ToolSet::new();
        set.register(Arc::new(tool));
        let engine = RulesEngine::new(Ruleset {
            rules: vec![PermissionRule {
                tool: "Config".into(),
                action: Decision::Deny {
                    reason: "settings are not for the model".into(),
                },
                note: None,
            }],
        });
        let runtime = ToolRuntime::new(set, Arc::new(engine), "/tmp", WorkspaceTrust::Trusted);
        let ask = json!({"layer": "user"});
        let out = runtime.invoke("Config", ask, &ctx()).await;
        match out {
            Outcome::Denied { reason } => assert!(
                reason.contains("settings are not for the model"),
                "the deny reason reaches the model: {reason}"
            ),
            other => panic!("expected a denial by the ruleset, got {other:?}"),
        }
    }
}
