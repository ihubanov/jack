//! The `ExitPlanMode` tool — the plan-approval **producer** (#263, T-43).
//!
//! ## Observed contract
//!
//! The model-facing shape (name `ExitPlanMode`, `description`, `input_schema`) is the captured
//! `tools` entry in `conformance/fixtures/tools/tools.json` (authoritative) and
//! `docs/spec/tools/tool-set.md` §2. The description is embedded verbatim from that fixture
//! (`descriptions/ExitPlanMode.txt`), so the definition Jack advertises matches the pinned one.
//! The schema has **no required property**: only an optional `allowedPrompts` array of
//! `{tool: "Bash", prompt: string}` entries.
//!
//! ## Behavior
//!
//! The tool itself is a **no-op**: it reports that the call was allowed and echoes the declared
//! `allowedPrompts`, and it deliberately mutates no session state. The plan-approval latch is
//! owned by `jack-cli`'s `ModeEngine` (`turn.rs`: `EXIT_PLAN_TOOL`, the `Plan` arm that returns
//! `Ask`, and `note_permission_answer`), keyed on the **registered tool identity plus an approved
//! ask** — never on model output or a tool merely named `ExitPlanMode`.
//!
//! That is why this file exists: `jack_tools::runtime::invoke` resolves the name in the registry
//! *before* it builds a `PermissionRequest` and refuses an unknown name as `No such tool
//! available`. Registering the tool (this module + [`crate::default_set_with_history`]) is what
//! makes the identity reachable at all; a name emitted only by the model cannot reach the engine.
//!
//! ## Declared divergence
//!
//! The pinned description tells the model that the plan has already been written to a plan file
//! named by the plan-mode system message. Jack has neither a plan file nor that system message
//! yet, so the tool is a pure signal here; the plan body the interactive dialog previews is the
//! call's own `input` (the dialog sees the `PermissionRequest` directly). The pinned schema's
//! top-level `additionalProperties: {}` permits an extra `plan` property, which this tool echoes
//! back unchanged and otherwise ignores.
//!
//! ## Not reachable non-interactively
//!
//! `-p` has no approver, and `ToolRuntime::invoke` maps `Decision::Ask` to `Denied`, so under
//! `PermissionMode::Plan` the approval path exists only through the interactive surface.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/ExitPlanMode.txt");

/// The `ExitPlanMode` tool: the registered identity the plan-approval latch keys on.
#[derive(Debug, Default, Clone, Copy)]
pub struct ExitPlanMode;

impl ExitPlanMode {
    /// A new `ExitPlanMode` tool. It holds no state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ExitPlanMode {
    fn name(&self) -> &str {
        "ExitPlanMode"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": {},
            "properties": {
                "allowedPrompts": {
                    "type": "array",
                    "description": "Prompt-based permissions needed to implement the plan. These describe categories of actions rather than specific commands.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["tool", "prompt"],
                        "properties": {
                            "tool": {
                                "type": "string",
                                "enum": ["Bash"],
                                "description": "The tool this prompt applies to"
                            },
                            "prompt": {
                                "type": "string",
                                "description": "Semantic description of the action, e.g. \"run tests\", \"install dependencies\""
                            }
                        }
                    }
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        // `allowedPrompts` is the observed optional parameter. Validate it against the pinned
        // schema and feed a bad shape back to the model as a tool error (never a Rust error).
        let allowed = match input.get("allowedPrompts") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => {
                for (i, item) in items.iter().enumerate() {
                    let tool = item.get("tool").and_then(Value::as_str);
                    let prompt = item.get("prompt").and_then(Value::as_str);
                    let (Some(tool), Some(prompt)) = (tool, prompt) else {
                        return Outcome::error(format!(
                            "ExitPlanMode: allowedPrompts[{i}] must have string `tool` and `prompt`"
                        ));
                    };
                    if tool != "Bash" {
                        return Outcome::error(format!(
                            "ExitPlanMode: allowedPrompts[{i}].tool must be \"Bash\""
                        ));
                    }
                    if prompt.trim().is_empty() {
                        return Outcome::error(format!(
                            "ExitPlanMode: allowedPrompts[{i}].prompt must not be empty"
                        ));
                    }
                }
                Some(items.clone())
            }
            Some(_) => {
                return Outcome::error("ExitPlanMode: allowedPrompts must be an array");
            }
        };

        // No session mutation: the engine owns the latch, and reaching `call` at all already means
        // the engine allowed this request (an approved plan-exit ask, or a non-plan mode).
        let mut data = json!({ "exitPlanMode": true });
        if let Some(allowed) = allowed {
            data["allowedPrompts"] = Value::Array(allowed);
        }
        Outcome::ok_with_data(
            "ExitPlanMode: allowed. Plan mode no longer blocks edits.",
            data,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolContext;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "t1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[test]
    fn name_is_the_identity_the_engine_keys_on() {
        // `jack-cli`'s `EXIT_PLAN_TOOL` compares against this exact string; a rename here would
        // silently disable the plan-approval path.
        assert_eq!(ExitPlanMode::new().name(), "ExitPlanMode");
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte: 1849 bytes, ending in exactly one newline.
        let tool = ExitPlanMode::new();
        let d = tool.description();
        assert!(d.starts_with(
            "Use this tool when you are in plan mode and have finished writing your plan"
        ));
        assert!(d.ends_with('\n') && !d.ends_with("\n\n"));
        assert_eq!(d.len(), 1849);
    }

    #[test]
    fn schema_pins_the_optional_allowed_prompts_parameter() {
        let s = ExitPlanMode::new().schema();
        assert_eq!(s["type"], "object");
        // Nothing is required: the observed call carries no mandatory parameter.
        assert!(s.get("required").is_none());
        let item = &s["properties"]["allowedPrompts"]["items"];
        assert_eq!(item["additionalProperties"], false);
        assert_eq!(item["properties"]["tool"]["enum"][0], "Bash");
        let mut req: Vec<&str> = item["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|v| v.as_str().expect("str"))
            .collect();
        req.sort_unstable();
        assert_eq!(req, ["prompt", "tool"]);
    }

    #[tokio::test]
    async fn call_is_a_noop_that_reports_the_allow() {
        let out = ExitPlanMode::new().call(json!({}), &ctx()).await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("allowed"));
                assert_eq!(data.unwrap()["exitPlanMode"], true);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn allowed_prompts_are_echoed() {
        let input = json!({ "allowedPrompts": [ { "tool": "Bash", "prompt": "run tests" } ] });
        let out = ExitPlanMode::new().call(input, &ctx()).await;
        match out {
            Outcome::Ok { data, .. } => {
                assert_eq!(data.unwrap()["allowedPrompts"][0]["prompt"], "run tests");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_malformed_allowed_prompts_is_a_tool_error() {
        for bad in [
            json!({ "allowedPrompts": "run tests" }),
            json!({ "allowedPrompts": [ { "tool": "Edit", "prompt": "x" } ] }),
            json!({ "allowedPrompts": [ { "prompt": "x" } ] }),
            json!({ "allowedPrompts": [ { "tool": "Bash", "prompt": "   " } ] }),
        ] {
            let out = ExitPlanMode::new().call(bad.clone(), &ctx()).await;
            assert!(
                matches!(out, Outcome::Error { .. }),
                "expected an error for {bad}"
            );
        }
    }

    #[test]
    fn the_default_set_registers_the_identity() {
        // The engine's name check is only reachable because the name resolves in the registry
        // (`runtime::invoke` refuses an unknown name before building a request). This is the
        // producer half of #263: drop the registration and plan mode becomes a one-way door.
        assert!(crate::default_set().get("ExitPlanMode").is_some());
    }
}
