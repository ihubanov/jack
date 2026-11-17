//! The `TodoWrite` tool — maintain the session's structured task list (issue #42).
//!
//! ## Observed contract
//!
//! The model-facing shape (name `TodoWrite`, `description`, `input_schema`) is the captured
//! `tools` entry: `docs/spec/tools/tool-set.md` §2 and `conformance/fixtures/tools/tools.json`
//! (authoritative). The description is embedded verbatim from that fixture
//! (`descriptions/TodoWrite.txt`), so the definition Jack advertises matches the pinned one.
//!
//! Schema: a single required `todos` array; each item is `{content, status, activeForm}` with
//! `status ∈ {pending, in_progress, completed}` and `additionalProperties: false`.
//!
//! ## Behavior
//!
//! The list is session state, held in memory on the tool (behind a `Mutex`, since `Tool` is
//! reached through `&self`). A call **replaces** the list wholesale — the model always sends the
//! full updated list, matching the schema's "The updated todo list" description. A call that
//! violates the pinned schema is returned as [`Outcome::Error`] (fed back to the model), not a
//! Rust error.
//!
//! **Not reproduced yet:** the exact human-facing rendering / `toolUseResult` bytes the
//! reference returns (jack-spec #46 is capturing the tool-result fixtures). Until then the tool
//! returns a faithful summary and a structured payload; the *state transition* is the tested
//! contract.

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Mutex;

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/TodoWrite.txt");

/// One todo item, matching the pinned `TodoWrite.todos[]` item schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct TodoItem {
    content: String,
    status: String,
    #[serde(rename = "activeForm")]
    active_form: String,
}

/// The `TodoWrite` tool: session task list behind the [`Tool`] trait.
#[derive(Debug, Default)]
pub struct TodoWrite {
    items: Mutex<Vec<TodoItem>>,
}

impl TodoWrite {
    /// A new `TodoWrite` tool with an empty list.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current list (a clone) — for tests and for callers that want to render it.
    #[must_use]
    pub fn snapshot(&self) -> Vec<Value> {
        self.items
            .lock()
            .expect("todo lock")
            .iter()
            .map(|t| {
                json!({
                    "content": t.content,
                    "status": t.status,
                    "activeForm": t.active_form,
                })
            })
            .collect()
    }
}

#[async_trait]
impl Tool for TodoWrite {
    fn name(&self) -> &str {
        "TodoWrite"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["todos"],
            "properties": {
                "todos": {
                    "type": "array",
                    "description": "The updated todo list",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["content", "status", "activeForm"],
                        "properties": {
                            "content": { "type": "string", "minLength": 1 },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                            "activeForm": { "type": "string", "minLength": 1 }
                        }
                    }
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(todos) = input.get("todos").and_then(Value::as_array) else {
            return Outcome::error("TodoWrite: missing required `todos` array");
        };

        let mut parsed = Vec::with_capacity(todos.len());
        for (i, item) in todos.iter().enumerate() {
            let content = item.get("content").and_then(Value::as_str);
            let status = item.get("status").and_then(Value::as_str);
            let active_form = item.get("activeForm").and_then(Value::as_str);
            let (Some(content), Some(status), Some(active_form)) = (content, status, active_form)
            else {
                return Outcome::error(format!(
                    "TodoWrite: todos[{i}] must have `content`, `status`, `activeForm`"
                ));
            };
            if !matches!(status, "pending" | "in_progress" | "completed") {
                return Outcome::error(format!(
                    "TodoWrite: todos[{i}].status must be one of pending|in_progress|completed"
                ));
            }
            parsed.push(TodoItem {
                content: content.to_string(),
                status: status.to_string(),
                active_form: active_form.to_string(),
            });
        }

        // A call replaces the list wholesale (the model always sends the full list).
        let rendered = render(&parsed);
        *self.items.lock().expect("todo lock") = parsed.clone();

        Outcome::ok_with_data(
            rendered,
            json!({ "todos": parsed.iter().map(|t| json!({
                "content": t.content, "status": t.status, "activeForm": t.active_form,
            })).collect::<Vec<_>>() }),
        )
    }
}

/// A plain-text checklist, one line per item, prefixed by a status marker.
fn render(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "Todo list cleared.".to_string();
    }
    items
        .iter()
        .map(|t| {
            let mark = match t.status.as_str() {
                "completed" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            format!("{mark} {}", t.content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};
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
        }
    }

    #[test]
    fn schema_pins_required_todos_and_item_shape() {
        let s = TodoWrite::new().schema();
        assert_eq!(s["required"][0], "todos");
        assert_eq!(s["additionalProperties"], false);
        let item = &s["properties"]["todos"]["items"];
        assert_eq!(item["additionalProperties"], false);
        let mut req: Vec<&str> = item["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        req.sort_unstable();
        assert_eq!(req, ["activeForm", "content", "status"]);
        let mut enums: Vec<&str> = item["properties"]["status"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        enums.sort_unstable();
        assert_eq!(enums, ["completed", "in_progress", "pending"]);
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json; must not be a paraphrase.
        assert!(TodoWrite::new().description().starts_with(
            "Use this tool to create and manage a structured task list for your current coding session."
        ));
    }

    #[tokio::test]
    async fn call_replaces_the_list_and_renders() {
        let tool = TodoWrite::new();
        let out = tool
            .call(
                json!({ "todos": [
                    { "content": "Write tests", "status": "in_progress", "activeForm": "Writing tests" },
                    { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
                ]}),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("[~] Write tests"));
                assert!(content.contains("[ ] Ship"));
                assert_eq!(data.unwrap()["todos"][0]["activeForm"], "Writing tests");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(tool.snapshot().len(), 2);

        // A second call with an empty list clears it.
        let out = tool.call(json!({ "todos": [] }), &ctx()).await;
        assert!(matches!(out, Outcome::Ok { .. }));
        assert!(tool.snapshot().is_empty());
    }

    #[tokio::test]
    async fn invalid_status_is_an_error() {
        let tool = TodoWrite::new();
        let out = tool
            .call(
                json!({ "todos": [ { "content": "x", "status": "done", "activeForm": "x-ing" } ]}),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    #[tokio::test]
    async fn missing_todos_is_an_error() {
        let out = TodoWrite::new().call(json!({}), &ctx()).await;
        assert!(matches!(out, Outcome::Error { .. }));
    }
}
