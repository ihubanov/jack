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

use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};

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
///
/// $journal — the write-through of MR 3
///
/// When a [`Journal`] is installed the tool also mirrors the list into the persisted graph, so a
/// kill no longer costs the plan (RFC #609 §2). The mirror is deliberately **derived from the
/// journal on every call** rather than tracked in memory: a replay says what has already been
/// written, which makes a re-sent identical list append nothing, and makes a restart resuming the
/// same journal behave exactly like a process that never died.
///
/// The advertised definition — name, description, `input_schema` — is untouched by any of this.
/// The schema is pinned byte-for-byte by `conformance/fixtures/tools/tools.json`, and a durability
/// concern must not leak into what the model sees.
#[derive(Debug, Default)]
pub struct TodoWrite {
    items: Mutex<Vec<TodoItem>>,
    /// Where the list is mirrored, or `None` for the in-memory tool every existing caller gets.
    /// `None` keeps every pre-#610 path byte-identical (an embedder, a test, a session that never
    /// resolved a journal).
    journal: Option<Journal>,
}

impl TodoWrite {
    /// A new `TodoWrite` tool with an empty list.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A `TodoWrite` that also mirrors its list into `journal` as it goes.
    #[must_use]
    pub fn with_journal(journal: Journal) -> Self {
        Self {
            journal: Some(journal),
            ..Self::default()
        }
    }

    /// Mirror `items` into the journal, appending only what the journal does not already say.
    ///
    /// A subtask's id is derived from its content (plus an occurrence suffix for duplicate
    /// content), so the same list re-sent — which is what the schema's "The updated todo list"
    /// asks for — adds no records. A `spawns` edge is written only when the journal already holds
    /// a `goal`, because §2 forbids spawning off anything imagined and this tool does not know the
    /// task prompt; without a goal the nodes are still recorded and MR 4 writes the edge when the
    /// session establishes one.
    fn write_through(&self, items: &[TodoItem]) -> Result<(), jack_graph::GraphError> {
        let Some(journal) = &self.journal else {
            return Ok(());
        };
        // The journal is the source of truth for "already written", so replay it rather than
        // trusting a counter that a kill would lose.
        let graph = journal.replay()?;
        let goal = graph
            .nodes()
            .find(|node| node.kind == NodeKind::Goal)
            .map(|node| node.id.clone());
        let ts = now_ms();

        let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for (index, item) in items.iter().enumerate() {
            let occurrence = seen.entry(item.content.as_str()).or_insert(0);
            let id = todo_id(&item.content, *occurrence);
            *occurrence += 1;
            let state = state_for(&item.status);

            if graph.node(&id).is_none() {
                journal.append(&GraphEvent::Node {
                    id: id.clone(),
                    kind: NodeKind::Subtask,
                    ts,
                    fields: json!({
                        "priority": index,
                        "content": item.content,
                        "active_form": item.active_form,
                    }),
                })?;
                if let Some(goal) = &goal {
                    journal.append(&GraphEvent::Edge {
                        from: goal.clone(),
                        to: id.clone(),
                        kind: EdgeKind::Spawns,
                    })?;
                }
                // `open` is the implicit state of a fresh subtask, so only a non-open one needs
                // saying; writing `open` would be a no-op record on every replay.
                if state != NodeState::Open {
                    journal.append(&GraphEvent::State {
                        id: id.clone(),
                        state,
                        ts,
                    })?;
                }
            } else if graph.state(&id).unwrap_or(NodeState::Open) != state {
                journal.append(&GraphEvent::State { id, state, ts })?;
            }
        }
        Ok(())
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

        // $journal: mirror into the persisted graph. A write failure is reported as a tool error
        // rather than swallowed — a durability claim that silently fails on a full disk is the
        // same shape of green as a check that matches nothing. The in-memory list is kept either
        // way, so the model's next call still sees its own state.
        if let Err(err) = self.write_through(&parsed) {
            return Outcome::error(format!("TodoWrite: could not persist the list: {err}"));
        }

        Outcome::ok_with_data(
            rendered,
            json!({ "todos": parsed.iter().map(|t| json!({
                "content": t.content, "status": t.status, "activeForm": t.active_form,
            })).collect::<Vec<_>>() }),
        )
    }
}

/// A stable subtask id for a todo item's content.
///
/// Derived from the content rather than a counter so the same list re-sent — which is what the
/// schema's "The updated todo list" asks for — maps to the same ids and appends nothing. Two items
/// with identical content stay distinct through the occurrence index, which is the only case where
/// content alone is not a key.
fn todo_id(content: &str, occurrence: usize) -> String {
    // FNV-1a over the content: short, stable across processes, and dependency-free. It is an id,
    // not a MAC — collisions only merge two rows the model wrote with identical content anyway,
    // and the occurrence suffix separates even those.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("todo-{hash:016x}-{occurrence}")
}

/// The graph state a pinned `TodoWrite` status maps onto.
fn state_for(status: &str) -> NodeState {
    match status {
        "completed" => NodeState::Done,
        "in_progress" => NodeState::Running,
        _ => NodeState::Open,
    }
}

/// Store-side millis; the journal's clock, never the worker's being trusted for expiry.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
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

    /// A private directory for one test. Unique per process AND per call, so tests running in
    /// parallel never share a journal.
    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("jack-todo-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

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

    /// $journal: the schema and description the model sees are UNCHANGED by durability. A
    /// write-through that altered the advertised definition would break the pinned fixture.
    #[test]
    fn journal_wiring_does_not_change_the_advertised_definition() {
        let plain = TodoWrite::new();
        let wired = TodoWrite::with_journal(Journal::new(scratch("schema").join("g.jsonl")));
        assert_eq!(plain.schema(), wired.schema());
        assert_eq!(plain.description(), wired.description());
    }

    /// The core promise: a killed session loses nothing, because the list is on disk.
    #[tokio::test]
    async fn journal_persists_the_list_so_a_restart_can_read_it() {
        let journal = Journal::new(scratch("persist").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "Write tests", "status": "in_progress", "activeForm": "Writing tests" },
                { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
            ]}),
            &ctx(),
        )
        .await;

        // A FRESH replay from the file — exactly what a restart does.
        let graph = journal.replay().expect("replay");
        let contents: Vec<String> = graph
            .nodes()
            .filter(|n| n.kind == jack_graph::NodeKind::Subtask)
            .map(|n| n.fields["content"].as_str().unwrap().to_string())
            .collect();
        assert!(
            contents.contains(&"Write tests".to_string()),
            "{contents:?}"
        );
        assert!(contents.contains(&"Ship".to_string()), "{contents:?}");
    }

    /// The schema says a call sends the FULL list, so an unchanged list must not grow the journal:
    /// otherwise every turn appends a duplicate record and the file becomes a log of noise.
    #[tokio::test]
    async fn resending_an_identical_list_appends_nothing() {
        let journal = Journal::new(scratch("idempotent").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        let list = json!({ "todos": [
            { "content": "Write tests", "status": "in_progress", "activeForm": "Writing tests" }
        ]});

        tool.call(list.clone(), &ctx()).await;
        let after_first = std::fs::read_to_string(journal.path())
            .expect("read")
            .lines()
            .count();

        tool.call(list, &ctx()).await;
        let after_second = std::fs::read_to_string(journal.path())
            .expect("read")
            .lines()
            .count();
        assert_eq!(
            after_first, after_second,
            "a re-sent list must add no records"
        );
    }

    /// A status change is a STATE record, not a second node for the same item.
    #[tokio::test]
    async fn a_status_change_updates_the_state_without_duplicating_the_node() {
        let journal = Journal::new(scratch("state").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());

        tool.call(
            json!({ "todos": [
                { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
            ]}),
            &ctx(),
        )
        .await;
        tool.call(
            json!({ "todos": [
                { "content": "Ship", "status": "completed", "activeForm": "Shipping" }
            ]}),
            &ctx(),
        )
        .await;

        let graph = journal.replay().expect("replay");
        let subtasks: Vec<_> = graph
            .nodes()
            .filter(|n| n.kind == jack_graph::NodeKind::Subtask)
            .collect();
        assert_eq!(subtasks.len(), 1, "one node per item, not one per call");
        assert_eq!(
            graph.state(&subtasks[0].id),
            Some(jack_graph::NodeState::Done)
        );
    }

    /// §2: a subtask may only be spawned off a real goal — never off nothing. With no goal in the
    /// journal the nodes are still recorded, but no `spawns` edge is invented.
    #[tokio::test]
    async fn no_spawns_edge_is_written_without_a_goal() {
        let journal = Journal::new(scratch("nogoal").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
            ]}),
            &ctx(),
        )
        .await;
        let graph = journal.replay().expect("replay");
        assert!(
            graph.edges().is_empty(),
            "no goal in the journal, so no spawn edge is legal: {:?}",
            graph.edges()
        );
    }

    /// With a goal present the edge IS written, so the tree stays anchored.
    #[tokio::test]
    async fn a_spawns_edge_is_written_when_a_goal_exists() {
        let journal = Journal::new(scratch("goal").join("g.jsonl"));
        journal
            .append(&jack_graph::GraphEvent::Node {
                id: "goal".into(),
                kind: jack_graph::NodeKind::Goal,
                ts: 1,
                fields: json!({ "acceptance": "the list survives a kill" }),
            })
            .expect("goal");

        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
            ]}),
            &ctx(),
        )
        .await;

        let graph = journal.replay().expect("replay");
        let edges = graph.edges();
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].from, "goal");
        assert_eq!(edges[0].kind, jack_graph::EdgeKind::Spawns);
    }

    /// An unwritable journal must surface as a tool error, not as a silent success — a durability
    /// claim that fails quietly is the same shape of green as a check that matches nothing.
    #[tokio::test]
    async fn a_write_failure_is_reported_not_swallowed() {
        let blocked = scratch("blocked");
        // A DIRECTORY where the journal file must be: opening it for append fails for certain.
        let journal = Journal::new(blocked.join("g.jsonl"));
        std::fs::create_dir_all(journal.path()).expect("blocking dir");

        let tool = TodoWrite::with_journal(journal);
        let out = tool
            .call(
                json!({ "todos": [
                    { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
                ]}),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Error { .. }), "got {out:?}");
    }

    /// The default constructor keeps the tool purely in-memory: no journal, no file, no change.
    #[tokio::test]
    async fn without_a_journal_nothing_is_written() {
        let tool = TodoWrite::new();
        let out = tool
            .call(
                json!({ "todos": [
                    { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
                ]}),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }));
        assert_eq!(tool.snapshot().len(), 1);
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
