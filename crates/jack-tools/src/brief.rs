//! The `Brief` tool — a worker's result as a **typed value** rather than prose (#577).
//!
//! ## The gap this closes
//!
//! A sub-agent's report is currently the model's final assistant text, verbatim
//! (`subagents.rs::Completion::report` -> `turn::final_text`). Everything downstream is therefore
//! string surgery, and the motivating failure is first-hand: a `Plan` worker with no edit tools
//! could not do part of its assignment and said so **in a paragraph**, which the lead learned only
//! by reading the prose. A required `status` makes that a value the lead branches on.
//!
//! ## What this tool is, and is not
//!
//! It executes **no effect**. Its whole job is to validate the worker's structured result and hand
//! it back as `Outcome::Ok { data }`. The child's run records that value (see
//! `jack_core::agent::BRIEF_TOOL_NAME`), so a lead receives `status` and `unable_reason` as data
//! rather than as text it has to parse.
//!
//! ## Why the values are checked here and not by the schema
//!
//! The shared `--json-schema` validator implements exactly `type` and `required`
//! (`jack-cli/src/turn.rs::check_schema`), and spec §6.5 requires that behaviour to stay
//! byte-identical. `enum` is not part of that subset, so `status` is declared as a bare `string`
//! and its **values** are enforced in [`Brief::call`]. This is the deliberate choice spec §2(c)/D4
//! names, not an omission: growing the shared validator would silently change what an existing
//! `--json-schema` invocation accepts.
//!
//! ## Why it is not in `default_set`
//!
//! The registered name set is pinned against the recorded capture, which has no `Brief`
//! (`description::tests::every_advertised_tool_description_matches_the_capture`). Registering it in
//! `default_set` would fail that pin for a tool the capture never had, so it is registered on the
//! **child** path only — the one surface that needs it.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The status a worker reports when it completed its assignment.
pub const STATUS_DONE: &str = "done";
/// The status a worker reports when it could not do the work; `unable_reason` says why.
///
/// `Unable` is a first-class outcome, not a failure: the spawn succeeded and the worker's finding
/// is real. The lead must be able to tell a deliberate refusal apart from a crash.
pub const STATUS_UNABLE: &str = "unable";

/// The tool's stable name, as the model sees it and as the child's run records it.
pub const BRIEF_TOOL_NAME: &str = "Brief";

/// The description shown to the model alongside the schema.
const DESCRIPTION: &str = "Report your result as structured data instead of prose. Call this once, \
at the end of your work. Use status \"done\" when you completed the assignment, or status \"unable\" \
with `unable_reason` when you could not — for example because you have no tool that can perform it. \
Reporting `unable` is correct and useful: it tells the lead what to reassign. Do not describe an \
inability only in your final message.";

/// The `Brief` tool: validates a worker's structured result and returns it unchanged.
#[derive(Debug, Clone)]
pub struct Brief {
    schema: Value,
}

impl Default for Brief {
    fn default() -> Self {
        Self::new()
    }
}

impl Brief {
    /// A `Brief` with the default contract: `status` and `summary` required, plus the optional
    /// fields a lead actually branches on.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema: json!({
                "type": "object",
                "required": ["status", "summary"],
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "`done` when the assignment is complete, `unable` when it \
                                        could not be done"
                    },
                    "summary": {
                        "type": "string",
                        "description": "One or two sentences: what you did, or what blocked you"
                    },
                    "unable_reason": {
                        "type": "string",
                        "description": "Required when status is `unable`: what capability was missing"
                    },
                    "findings": {
                        "type": "array",
                        "description": "The substantive results, one entry per finding"
                    },
                    "files_changed": {
                        "type": "array",
                        "description": "Repository-relative paths you created or modified"
                    }
                }
            }),
        }
    }

    /// The JSON type of `value`, named the way a JSON Schema `type` keyword spells it, so a
    /// validation error can say what was received rather than only what was wanted.
    fn type_of(value: &Value) -> &'static str {
        match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    /// A required property as a non-empty string, or the error naming it.
    ///
    /// `field` is the property name; the message names both it and what was actually received, so
    /// the model can correct the call rather than guess (spec §6.2).
    fn require_string(object: &serde_json::Map<String, Value>, field: &str) -> Result<(), String> {
        match object.get(field) {
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(()),
            Some(Value::String(_)) => Err(format!("Brief: `{field}` must not be empty")),
            Some(other) => Err(format!(
                "Brief: `{field}` must be a string, got `{}`",
                Self::type_of(other)
            )),
            None => Err(format!("Brief: `{field}` is required")),
        }
    }
}

#[async_trait]
impl Tool for Brief {
    fn name(&self) -> &str {
        BRIEF_TOOL_NAME
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        // No harness code validates tool input against `Tool::schema` (spec §3.3), so the tool is
        // its own guard — exactly what the `Tool` trait's comment allows.
        let Some(object) = input.as_object() else {
            return Outcome::error(format!(
                "Brief: expected a JSON object with `status` and `summary`, got `{}`",
                Self::type_of(&input)
            ));
        };

        for field in ["status", "summary"] {
            if let Err(reason) = Self::require_string(object, field) {
                return Outcome::error(reason);
            }
        }

        // `status` membership is enforced here because the shared subset has no `enum` (§2c).
        let status = object
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if status != STATUS_DONE && status != STATUS_UNABLE {
            return Outcome::error(format!(
                "Brief: `status` must be \"{STATUS_DONE}\" or \"{STATUS_UNABLE}\", got \"{status}\""
            ));
        }

        // A worker that says it could not do the work must say what was missing, or the lead gains
        // nothing over the prose this tool replaces.
        if status == STATUS_UNABLE {
            if let Err(reason) = Self::require_string(object, "unable_reason") {
                return Outcome::error(format!(
                    "{reason} — status \"{STATUS_UNABLE}\" needs a non-empty `unable_reason` \
                     naming what capability was missing"
                ));
            }
        }

        // The value is returned **unchanged**: it is the lead's data, so this tool must not
        // reshape it. A wrapper would push the same `["brief"]` hop onto every lead that reads it.
        Outcome::ok_with_data(format!("Brief recorded: status={status}"), input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/tmp"),
            cwd: PathBuf::from("/tmp"),
            call_id: "brief-test".into(),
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
            Outcome::Error { message, .. } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    /// Acceptance item 1: a valid value is delivered as **data**, not as text that happens to
    /// parse. The assertion reads the field, so a prose report cannot satisfy it.
    #[tokio::test]
    async fn a_valid_brief_is_returned_unchanged_as_data() {
        let input = json!({
            "status": "done",
            "summary": "read the spec",
            "files_changed": ["docs/spec/core/subagent-brief.md"]
        });
        let out = Brief::new().call(input.clone(), &ctx()).await;
        assert_eq!(data(&out), &input);
    }

    /// Acceptance item 3: the motivating regression — a worker with no way to do the work says so
    /// as a field, not in a paragraph.
    #[tokio::test]
    async fn unable_is_a_readable_field_not_prose() {
        let out = Brief::new()
            .call(
                json!({
                    "status": "unable",
                    "summary": "cannot edit files",
                    "unable_reason": "no Edit tool available"
                }),
                &ctx(),
            )
            .await;
        assert_eq!(data(&out)["status"], STATUS_UNABLE);
        assert_eq!(data(&out)["unable_reason"], "no Edit tool available");
    }

    /// Acceptance item 2: the error names the offending value so the model can correct it.
    #[tokio::test]
    async fn a_status_outside_the_two_values_is_refused_naming_the_value() {
        let out = Brief::new()
            .call(json!({ "status": "maybe", "summary": "x" }), &ctx())
            .await;
        let msg = message(&out);
        assert!(msg.contains("maybe"), "{msg}");
        assert!(
            msg.contains(STATUS_DONE) && msg.contains(STATUS_UNABLE),
            "{msg}"
        );
    }

    #[tokio::test]
    async fn unable_without_a_reason_is_refused() {
        let out = Brief::new()
            .call(
                json!({ "status": "unable", "summary": "no edit tools" }),
                &ctx(),
            )
            .await;
        assert!(message(&out).contains("unable_reason"), "{out:?}");
    }

    #[tokio::test]
    async fn an_empty_unable_reason_is_refused() {
        let out = Brief::new()
            .call(
                json!({ "status": "unable", "summary": "x", "unable_reason": "   " }),
                &ctx(),
            )
            .await;
        assert!(message(&out).contains("unable_reason"), "{out:?}");
    }

    #[tokio::test]
    async fn a_missing_required_property_names_it() {
        let out = Brief::new().call(json!({ "status": "done" }), &ctx()).await;
        assert!(message(&out).contains("summary"), "{out:?}");
    }

    #[tokio::test]
    async fn a_non_object_is_refused_with_its_type_named() {
        let out = Brief::new().call(json!("just prose"), &ctx()).await;
        assert!(message(&out).contains("string"), "{out:?}");
    }

    #[tokio::test]
    async fn a_wrongly_typed_field_names_what_was_received() {
        let out = Brief::new()
            .call(json!({ "status": "done", "summary": 7 }), &ctx())
            .await;
        assert!(message(&out).contains("number"), "{out:?}");
    }
}
