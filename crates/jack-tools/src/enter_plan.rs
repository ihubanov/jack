//! The `EnterPlanMode` tool — the plan-mode **entry** signal (#431).
//!
//! ## Observed contract
//!
//! The model-facing shape (name `EnterPlanMode`, `description`, `input_schema`) is the captured
//! `tools` entry in `conformance/fixtures/tools/tools.json` (authoritative) and
//! `docs/spec/tools/tool-set.md` §2. The description is embedded verbatim from that fixture
//! (`descriptions/EnterPlanMode.txt`), so the definition Jack advertises matches the pinned one.
//! The schema is an **empty object with `additionalProperties: false`**: the tool takes no
//! parameters at all.
//!
//! ## Behavior
//!
//! The tool itself is a **no-op**, exactly like [`crate::ExitPlanMode`]: it reports that the call
//! was allowed and mutates no session state. The plan gate belongs to `jack-cli`'s `ModeEngine`
//! (`turn.rs`: `ENTER_PLAN_TOOL`, the arm that returns `Ask` while the gate is un-entered, and
//! `note_permission_answer`), keyed on the **registered tool identity plus an approved ask** —
//! never on model output or a tool merely named `EnterPlanMode`.
//!
//! Registering the tool (this module + [`crate::default_set_with_history`]) is what makes the
//! identity reachable: `jack_tools::runtime::invoke` resolves the name in the registry *before* it
//! builds a `PermissionRequest` and refuses an unknown name as `No such tool available`, so a name
//! emitted only by the model can never reach the engine.
//!
//! ## Declared non-coverage
//!
//! The pinned description describes a session that changes mode and gains a plan file named by a
//! plan-mode system message. Jack keeps `PermissionMode` fixed at launch and has neither a plan
//! file nor that system message, so this tool is a pure **signal**: the engine's approval of the
//! request is the whole effect (see `docs/spec/perm/permission-model.md` §8 — the pinned CLI's own
//! plan-mode effects remain unobserved, so the entry→read-only mapping is Jack's own design).
//!
//! ## Not reachable non-interactively
//!
//! `-p` has no approver, and `ToolRuntime::invoke` maps `Decision::Ask` to `Denied`, so the
//! approval path exists only through the interactive surface.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/EnterPlanMode.txt");

/// The `EnterPlanMode` tool: the registered identity the plan-mode entry latch keys on.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnterPlanMode;

impl EnterPlanMode {
    /// A new `EnterPlanMode` tool. It holds no state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for EnterPlanMode {
    fn name(&self) -> &str {
        "EnterPlanMode"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        // The captured schema verbatim: an object with NO properties and
        // `additionalProperties: false` — this tool takes no arguments.
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        })
    }

    async fn call(&self, _input: Value, _ctx: &ToolContext) -> Outcome {
        // No session mutation: the engine owns the plan gate, and reaching `call` at all already
        // means the engine allowed this request (an approved entry ask, or a bypass mode).
        Outcome::ok_with_data(
            "EnterPlanMode: allowed. Read-only until the plan is approved.",
            json!({ "enterPlanMode": true }),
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
        // `jack-cli`'s `ENTER_PLAN_TOOL` compares against this exact string; a rename here would
        // silently disable the plan-entry path.
        assert_eq!(EnterPlanMode::new().name(), "EnterPlanMode");
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte: 4022 bytes, ending in exactly one newline.
        let tool = EnterPlanMode::new();
        let d = tool.description();
        assert!(d.starts_with(
            "Use this tool proactively when you're about to start a non-trivial implementation task"
        ));
        assert!(d.ends_with('\n') && !d.ends_with("\n\n"));
        assert_eq!(d.len(), 4022);
    }

    #[test]
    fn schema_takes_no_parameters() {
        // The captured schema: an empty `properties` with `additionalProperties: false`.
        let s = EnterPlanMode::new().schema();
        assert_eq!(s["type"], "object");
        assert_eq!(s["additionalProperties"], false);
        assert_eq!(
            s["properties"].as_object().map(serde_json::Map::len),
            Some(0),
            "EnterPlanMode takes no arguments"
        );
        assert!(s.get("required").is_none());
    }

    #[tokio::test]
    async fn call_is_a_noop_that_reports_the_allow() {
        let out = EnterPlanMode::new().call(json!({}), &ctx()).await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("allowed"));
                assert_eq!(data.unwrap()["enterPlanMode"], true);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[test]
    fn the_default_set_registers_the_identity() {
        // The engine's name check is only reachable because the name resolves in the registry
        // (`runtime::invoke` refuses an unknown name before building a request).
        assert!(crate::default_set().get("EnterPlanMode").is_some());
    }
}
