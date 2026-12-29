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
//! `status ∈ {pending, in_progress, completed}` and `additionalProperties: false`. Each item may
//! also carry an OPTIONAL `files` array (#609) naming the repo-relative paths it will write; it is
//! additive — `required` is unchanged, so a caller sending only the captured three fields still
//! validates.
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

use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState, SubtaskKind};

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
    /// #609: the files this item will write, already normalised by code.
    ///
    /// `None` is "the model did not say", which the width reads as serialise; `Some(empty)` is a
    /// positive claim that the item writes nothing, which is independent of every peer. The
    /// distinction is the whole basis of the dynamic width, so it is preserved here rather than
    /// flattened.
    files: Option<Vec<String>>,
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
    /// #609: whether this surface may write at all.
    ///
    /// When set, CODE supplies the empty write set for every item and the model's `files` is never
    /// consulted. That is the "the model judges, code counts" rule applied to a read-only surface:
    /// an investigation item cannot talk itself into being a writer, because on this path the
    /// writer claim is not the model's to make.
    read_only: bool,
    /// #932: whether THIS list is the lead's own plan, and so may lift an operator stop once the
    /// lead has read a later operator message. False for a child's surface: a child re-planning does
    /// not restart the operator's helpers.
    lifts_stop: bool,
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

    /// #609: a `TodoWrite` on a surface that cannot write, so every item's write set is the empty
    /// set supplied by code.
    #[must_use]
    pub fn with_read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// #932: mark this as the LEAD's planning surface, so a non-empty list written here is the plan
    /// act that lifts an operator stop (once the lead has read a later operator message). A child's
    /// surface is left unmarked: a child re-planning must not restart the operator's helpers.
    #[must_use]
    pub fn with_lead_plan(mut self) -> Self {
        self.lifts_stop = true;
        self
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
        // The ids the current list owns, so the loop below can tell a live subtask from one the
        // model has dropped from its plan.
        let mut live_ids: Vec<String> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let occurrence = seen.entry(item.content.as_str()).or_insert(0);
            let id = todo_id(&item.content, *occurrence);
            *occurrence += 1;
            live_ids.push(id.clone());
            let state = state_for(&item.status);

            if graph.node(&id).is_none() {
                // #609: the declared write set rides the node the FIRST time it is written,
                // because `Graph::apply` refuses a duplicate id — "amend it later" is not a thing
                // the journal supports, so the claim has to be on the creating record. An item
                // that declared nothing omits the key entirely, which is what makes it serialise;
                // a declared empty array is persisted as such, which is what makes a read-only
                // item independent of every peer.
                let mut fields = json!({
                    "priority": index,
                    "content": item.content,
                    "active_form": item.active_form,
                });
                if let Some(files) = &item.files {
                    fields["write_set"] = json!(files);
                }
                // #641: the work kind, derived by code from THIS item's own wording and its
                // declared surface — never asked of the model, because #640 validates a
                // directive's kind against it and a model-assigned kind would make that check
                // circular. `assign` is pure and total, so the field is never left unset.
                let declared = item.files.as_deref().unwrap_or(&[]);
                let kind = SubtaskKind::assign(&item.content, declared);
                fields["kind"] = json!(kind.as_str());
                // #120 F1: the typed flag the end-of-subtask verdict reads, stamped where the node
                // is created so the decision path never scans the brief's prose (#702).
                //
                // #837: the kind alone cannot answer it. Rule 2 claims `check` on "test" before
                // rule 3 ever sees "fix", so "prove it and fix it" — a row that plainly owes a diff —
                // stamped `false` and a child that wrote nothing was read as normal. The wording is
                // asked too, through the same rule-3 predicate `assign` used, so the two answers
                // cannot disagree. The kind itself is left alone: proving is what such a row is for.
                let owes_change =
                    kind.asks_for_change() || SubtaskKind::puts_right_in(&item.content);
                fields["asks_for_change"] = json!(owes_change);
                // #924 (5): the request this row was PLANNED UNDER rides on the row.
                //
                // The brief reads the live cell otherwise, so a row from a finished plan, resumed
                // after the operator asked something else, was told it was "one part of" the new
                // request and read as if it served it. Stamped once here, at creation, because that
                // is the only moment the ask and the row are both in hand; `Graph::apply` refuses a
                // duplicate id, so a later row RESEND cannot change it.
                if let Some((ask, source)) = jack_graph::workers::current_ask() {
                    fields["request"] = json!(ask);
                    fields["request_source"] = json!(source);
                }
                // A set that cannot contain the owed work is worse than none: dispatched final, the
                // guards refuse every real `Edit` and the child spends its budget grepping. So a
                // docs-only declaration on a row that owes a change is held back, and the lead's own
                // scope applies (no key ⇒ no `WriteSetRunner`). Nothing is invented; a set the change
                // can fit, a read-only claim, or a row owing nothing is untouched.
                // **Only when rule 2 claimed the row (`check`).** There the declared doc is the
                // *evidence* and the diff lands somewhere the declaration never named — the #837
                // shape. An `edit` row that declares docs is a different thing: "fix the typo in
                // README.md, files [README.md]" fits its set exactly, so dropping it would widen a
                // correct declaration to the lead's whole scope. Under `check`, `owes_change` can
                // only come from rule 3 (rule 2 alone does not set it), so this is the prove-and-fix
                // brief and never a pure check or an edit row.
                if kind == SubtaskKind::Check
                    && owes_change
                    && !declared.is_empty()
                    && declares_no_code(declared)
                {
                    if let Some(map) = fields.as_object_mut() {
                        map.remove("write_set");
                    }
                }
                journal.append(&GraphEvent::Node {
                    id: id.clone(),
                    kind: NodeKind::Subtask,
                    ts,
                    fields,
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

        // A call sends the FULL list (the pinned schema says "The updated todo list"), so a
        // subtask this call omits is a subtask the model has taken out of its plan. The journal is
        // append-only and has no "removed" state, so the retirement is recorded as the one
        // terminal state the frontier already excludes. Without this the item stays `open` and a
        // kill + resume resurrects work the model had deliberately dropped — the one regression
        // the in-memory list never had, because a wholesale replace simply forgot it.
        //
        // Known imprecision, deliberately not hidden: `done` also means "completed", so a dropped
        // subtask still RENDERS as completed rather than as withdrawn — the pinned `TodoWrite`
        // vocabulary has no third word for it. #276 gave the journal a distinct `Dropped` state, so
        // the record now says exactly what happened even though the rendered word cannot.
        for node in graph.nodes() {
            // Only subtasks THIS tool wrote. A journal can be shared with another writer (the
            // Stage 3 pool writes `Subtask` nodes too), and a full-list call says nothing about
            // work it never knew about — retiring those would silently cancel another writer's
            // task. `todo_id` is the only prefix this tool mints, so it is the only one it owns.
            if node.kind != NodeKind::Subtask
                || !node.id.starts_with("todo-")
                || live_ids.iter().any(|id| id == &node.id)
            {
                continue;
            }
            if !matches!(
                graph.state(&node.id),
                Some(NodeState::Done) | Some(NodeState::Dropped)
            ) {
                journal.append(&GraphEvent::State {
                    id: node.id.clone(),
                    state: NodeState::Dropped,
                    ts,
                })?;
            }
        }
        Ok(())
    }

    /// The current list — for tests and for callers that want to render it.
    ///
    /// #610 MR 5, the flip: with a [`Journal`] installed **the graph is the record**. This folds
    /// the journal instead of reading the `items` cache, so the plan comes from disk and not from
    /// one process's memory. A second tool instance on the same journal — what a restarted process
    /// builds — therefore reports the same list; under MR 4's mirror that held only for a replay,
    /// because memory was authoritative and the graph was a copy of it.
    ///
    /// Ordering is the `priority` field MR 3 recorded, so the plan returns in its own order.
    ///
    /// Without a journal there is no graph, so the in-memory list stays the record for that case
    /// and every pre-#610 embedder and test keeps its exact behaviour. A journal that cannot be
    /// folded also falls back to the cache: a resume over a torn journal must degrade to "what
    /// this process knew", never to "you have no tasks".
    #[must_use]
    pub fn snapshot(&self) -> Vec<Value> {
        if let Some(journal) = &self.journal {
            if let Ok(graph) = journal.replay() {
                let mut rows: Vec<(u64, Value)> = graph
                    .nodes()
                    .filter(|node| node.kind == NodeKind::Subtask)
                    .map(|node| {
                        // A subtask written by something that omitted `priority` sorts last
                        // rather than being dropped.
                        let priority = node.fields["priority"].as_u64().unwrap_or(u64::MAX);
                        let state = graph.state(&node.id).unwrap_or(NodeState::Open);
                        let content = node.fields["content"].as_str().unwrap_or(&node.id);
                        let active_form = node
                            .fields
                            .get("active_form")
                            .and_then(Value::as_str)
                            .unwrap_or(content);
                        (
                            priority,
                            json!({
                                "content": content,
                                "status": status_for(state),
                                "activeForm": active_form,
                            }),
                        )
                    })
                    .collect();
                rows.sort_by_key(|(priority, _)| *priority);
                return rows.into_iter().map(|(_, row)| row).collect();
            }
        }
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
                            "activeForm": { "type": "string", "minLength": 1 },
                            // #609: OPTIONAL, and the only divergence from the captured item
                            // schema. Additive by construction: `required` is unchanged and
                            // `additionalProperties: false` still holds, so a caller that sends
                            // only the captured three fields validates exactly as before. It is
                            // declared here because the width needs every subtask to be able to
                            // state what it will write — an unadvertised input the model cannot
                            // validly send would leave the mechanism inert (the defect #1637
                            // found).
                            "files": {
                                "type": "array",
                                "items": { "type": "string", "minLength": 1 },
                                "description": "Repo-relative paths this item will write. Omit if \
                                                unknown (it will run alone); send an empty array to \
                                                state that it writes nothing."
                            }
                        }
                    }
                }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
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
            // #609: the declared write set. Absent means the model did not say, which the width
            // reads as "serialise"; a present, empty array is the model's claim that the item
            // writes nothing. A read-only surface never consults the model at all — code supplies
            // the empty set — so an item cannot talk its way into being a writer.
            let files = if self.read_only {
                Some(Vec::new())
            } else {
                match item.get("files") {
                    None | Some(Value::Null) => None,
                    Some(raw) => {
                        let Some(list) = raw.as_array() else {
                            return Outcome::error(format!(
                                "TodoWrite: todos[{i}].files must be an array of repo-relative paths"
                            ));
                        };
                        match normalise_files(list, &ctx.workspace_root) {
                            Ok(files) => Some(files),
                            Err(err) => {
                                return Outcome::error(format!(
                                    "TodoWrite: todos[{i}].files: {err}"
                                ));
                            }
                        }
                    }
                }
            };
            parsed.push(TodoItem {
                content: content.to_string(),
                status: status.to_string(),
                active_form: active_form.to_string(),
                files,
            });
        }

        // #924 (5): an empty list clears the plan and must clear it AT ONCE — the rows a running
        // pool was built from no longer exist, so the pool is retired rather than left to claim
        // into the next plan. Set before the write below, so the release is never behind a disk
        // failure: the list is the authority for the claim, not the persisted copy.
        if parsed.is_empty() {
            jack_graph::workers::clear_pool();
        } else if self.lifts_stop && jack_graph::workers::pool_may_lift_stop() {
            // #932: the LEAD's own plan, written after it READ the operator's message, is what
            // lifts a stop — the seam only asked whether one was in force. An empty list does NOT
            // lift (a clear re-sends nothing), a plan written before the read does not lift, and a
            // child's surface is not `lifts_stop` because a child re-planning is not the operator.
            jack_graph::workers::resume_pool();
        }

        // A call replaces the plan wholesale (the model always sends the full list).
        let rendered = render(&parsed);
        // #610 MR 5: kept as the fallback `snapshot` uses when there is no journal, and when a
        // journal cannot be folded. It is no longer the record — `write_through` below is.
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

/// #837: whether a declared set names **no code at all** — only documentation.
///
/// Deliberately a narrow, unguessable rule: a path is documentation when a component is `docs` or
/// the file ends `.md`. Anything else counts as code, so prose in the brief and an odd filename both
/// err towards keeping the set, and the fix only fires on the shape that actually hurt — a prove-and-
/// fix row declaring one provenance fragment while every `Edit` it needs lives under `crates/`.
///
/// Used only to decide whether the claim is worth dispatching final; it never rewrites the paths.
fn declares_no_code(files: &[String]) -> bool {
    files.iter().all(|path| {
        path.ends_with(".md")
            || std::path::Path::new(path)
                .components()
                .any(|component| component.as_os_str() == "docs")
    })
}

/// #609: normalise the `files` a model declared for one todo item.
///
/// "The model judges, code counts" — so the model may name paths and this decides what the claim
/// means. Three rules, all enforced here rather than in a prompt:
///
/// * **Repo-relative.** An absolute path, a `~`, or a `..` that climbs out is refused: the width
///   compares these strings to decide what may run together, and two spellings of one file that do
///   not compare equal is exactly the collision the guard exists to prevent.
/// * **Inside the project.** A normalised path is joined onto the workspace root and refused if it
///   leaves it, so the same string can never mean two different files in two sessions.
/// * **No globs wider than a directory.** `src/*.rs` names no discoverable set, and a wildcard that
///   could match anything serialises the plan for free; a trailing `/**` under a named directory is
///   accepted because it does denote one subtree. Anything else containing a glob is refused.
///
/// Duplicates are collapsed so one file named twice cannot look like a wider claim than it is.
fn normalise_files(
    list: &[Value],
    workspace_root: &std::path::Path,
) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for raw in list {
        let Some(path) = raw.as_str() else {
            return Err("every entry must be a string path".to_string());
        };
        let path = path.trim();
        if path.is_empty() {
            return Err("an entry is empty".to_string());
        }
        if std::path::Path::new(path).is_absolute() || path.starts_with('~') {
            return Err(format!(
                "`{path}` must be relative to the project root, not absolute"
            ));
        }
        let normalised = std::path::Path::new(path)
            .components()
            .try_fold(
                std::path::PathBuf::new(),
                |acc, component| match component {
                    std::path::Component::Normal(part) => Ok(acc.join(part)),
                    _ => Err(()),
                },
            )
            .map_err(|()| format!("`{path}` must not contain `..` or `.` components"))?;
        // Joined onto the root and checked back: a path that normalises outside the project is
        // refused even though every component was `Normal` (e.g. on a symlinked root).
        let joined = workspace_root.join(&normalised);
        if !joined.starts_with(workspace_root) {
            return Err(format!("`{path}` escapes the project root"));
        }
        let key = normalised.to_string_lossy().to_string();
        // A trailing `/**` (or `/*`) directly under a NAMED directory is a subtree claim and is
        // accepted; anything else carrying a glob names no discoverable set, and accepting it would
        // serialise the plan for free. Checked by suffix, not by slicing at the first wildcard:
        // `crates/core/**` must be read as the directory `crates/core`.
        let subtree = key
            .strip_suffix("/**")
            .or_else(|| key.strip_suffix("/*"))
            .filter(|dir| !dir.is_empty() && !dir.contains(['*', '?', '[', ']', '{', '}']));
        if subtree.is_none() && key.contains(['*', '?', '[', ']', '{', '}']) {
            return Err(format!(
                "`{path}` is a glob wider than a directory; name a directory and use `dir/**` \
                 or name the files exactly"
            ));
        }
        if !out.contains(&key) {
            out.push(key);
        }
    }
    Ok(out)
}

/// The graph state a pinned `TodoWrite` status maps onto.
fn state_for(status: &str) -> NodeState {
    match status {
        "completed" => NodeState::Done,
        "in_progress" => NodeState::Running,
        _ => NodeState::Open,
    }
}

/// The pinned `TodoWrite` status word for a graph state — the inverse of [`state_for`].
///
/// A list read back from the graph must speak the schema the model reads, not the graph's own
/// vocabulary, so every state outside the two near-matches reports as `pending`. `Dropped` is the
/// one deliberate stretch: the schema has no "withdrawn", and the nearest true thing it can say
/// about a retired row is that it is not pending work (#276).
fn status_for(state: NodeState) -> &'static str {
    match state {
        NodeState::Done | NodeState::Dropped => "completed",
        NodeState::Running => "in_progress",
        _ => "pending",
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

    /// The process pool cell is process-wide, so a row that asserts on it must not interleave with
    /// another that writes it — every empty-list call elsewhere in this file does. Taken by the rows
    /// below and by any row that sends an empty list.
    ///
    /// A hand-rolled flag rather than a `std::sync::Mutex`: these rows hold the guard across
    /// `.await` (the tool call itself), which clippy's `await_holding_lock` rejects for a `MutexGuard`
    /// and which a `tokio::sync::Mutex` would only fix by adding a runtime dependency here for a
    /// test-only need. The flag is released by `Drop`, so a panicking row cannot wedge the rest.
    static POOL_CELL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    struct PoolCell;

    impl Drop for PoolCell {
        fn drop(&mut self) {
            POOL_CELL.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    async fn pool_cell() -> PoolCell {
        while POOL_CELL.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // Someone else is mid-row; yield rather than spin the executor thread.
            tokio::task::yield_now().await;
        }
        PoolCell
    }

    /// A private directory for one test, removed when the guard drops (#900). Unique per process
    /// AND per call, so tests running in parallel never share a journal.
    fn scratch(name: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-todo-{name}"))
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
            shim_path: None,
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

    /// #641: the model-facing creation path writes a kind on the creating record, derived from the
    /// item's own wording and declared surface — never asked of the model.
    ///
    /// The three items are chosen so a rule, the declared-surface rule and the residual each fire:
    /// if any arm of `assign` were skipped on this path, one of these asserts fails.
    #[tokio::test]
    async fn every_written_subtask_carries_a_code_assigned_kind() {
        let journal = Journal::new(scratch("kinds").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "Run the acceptance script", "status": "pending",
                  "activeForm": "Running the acceptance script" },
                { "content": "Tidy the module", "status": "pending",
                  "activeForm": "Tidying the module", "files": ["src/lib.rs"] },
                { "content": "Tidy it again", "status": "pending",
                  "activeForm": "Tidying it again" },
                // #837 control: an `edit` row whose docs-only declaration is CORRECT.
                { "content": "Fix the typo in README.md", "status": "pending",
                  "activeForm": "Fixing the typo in README.md", "files": ["README.md"] },
            ]}),
            &ctx(),
        )
        .await;

        let graph = journal.replay().expect("replay");
        let mut kinds: Vec<String> = graph
            .nodes()
            .filter(|n| n.kind == jack_graph::NodeKind::Subtask)
            .map(|n| {
                n.fields["kind"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{} has no kind: {:?}", n.id, n.fields))
                    .to_string()
            })
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            vec![
                "check".to_string(),
                "edit".into(),
                "edit".into(),
                "investigate".into()
            ],
            "criterion, declared surface and residual each assign their own kind"
        );

        // #837 control: an `edit` row whose docs-only declaration is CORRECT keeps it. Only the
        // prove-and-fix case loses the set — there the doc is the evidence, not the target. Widening
        // here would hand "fix the typo in README.md" the lead's whole scope instead of one file.
        let typo = graph
            .nodes()
            .find(|n| {
                n.kind == jack_graph::NodeKind::Subtask
                    && n.fields["content"]
                        .as_str()
                        .is_some_and(|c| c.starts_with("Fix the typo"))
            })
            .expect("the typo row");
        assert_eq!(typo.fields["kind"], "edit");
        assert_eq!(
            typo.fields["asks_for_change"],
            json!(true),
            "an edit row owes a change by its kind alone"
        );
        assert_eq!(
            typo.fields["write_set"],
            json!(["README.md"]),
            "the declaration fits the work exactly, so dropping it would widen authority — got {:?}",
            typo.fields.get("write_set")
        );
    }

    /// #837: a brief that says **prove and fix** owes a diff, and a docs-only set cannot hold it.
    ///
    /// Both halves are the same planner defect seen in one node: `todo-33e0548a418ab940-0` was
    /// dispatched as `kind: "check"`, `asks_for_change: false`, `write_set:
    /// ["docs/provenance/peer/775-fragment.md"]` while its text said "prove the peer-send timeout at
    /// the sender and fix it with a RED test". Rule 2 claims `check` on "test" before rule 3 ever
    /// sees "fix", so the accept-time flag said the child owed nothing — and the set named one doc
    /// for a fix that has to land in `crates/jack-peer/src/inbox.rs`. Every `Edit` was then refused
    /// on a set that could not contain the work (11 in the log) and the subtask burned its read
    /// budget grepping Jack's source for the rule.
    ///
    /// The kind stays `check` — proving is what the row is *for*, and that verdict is the spec's own
    /// worked example. What must change is the flag beside it and whether the set is dispatched as
    /// final. Judged off the typed fields and the wording `assign` already classifies; never off a
    /// fresh keyword list here.
    #[tokio::test]
    async fn a_prove_and_fix_brief_that_declares_only_docs_owes_a_change_and_is_not_dispatched_final(
    ) {
        let journal = Journal::new(scratch("prove-fix").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "#775: prove the peer-send timeout at the sender and fix it with a \
                              RED test, one PR, one push",
                  "status": "pending",
                  "activeForm": "Proving and fixing the peer-send timeout",
                  "files": ["docs/provenance/peer/775-fragment.md"] },
                // The control that must NOT change: proving against an existing script owes no
                // diff, so it is still a flag-false reader. Without it a fix that simply stamped
                // `asks_for_change: true` everywhere would pass.
                { "content": "Prove the timeout with the existing acceptance script",
                  "status": "pending",
                  "activeForm": "Proving the timeout" },
                // And the set that is already wide enough must be KEPT as declared: without this,
                // a fix that simply dropped every set on a change-owing row would also pass.
                { "content": "Fix the sender timeout",
                  "status": "pending",
                  "activeForm": "Fixing the sender timeout",
                  "files": ["crates/jack-peer/src/inbox.rs"] },
            ]}),
            &ctx(),
        )
        .await;

        let graph = journal.replay().expect("replay");
        let find = |prefix: &str| {
            graph
                .nodes()
                .find(|n| {
                    n.kind == jack_graph::NodeKind::Subtask
                        && n.fields["content"]
                            .as_str()
                            .is_some_and(|c| c.starts_with(prefix))
                })
                .unwrap_or_else(|| panic!("no subtask starting {prefix:?}"))
        };

        let fixing = find("#775");
        assert_eq!(
            fixing.fields["kind"], "check",
            "proving is what the row is for, so the kind stays: the flag is the defect"
        );
        assert_eq!(
            fixing.fields["asks_for_change"],
            json!(true),
            "the brief says fix, so a change is owed even though rule 2 claimed `check` first — \
             stamped false, the end-of-subtask verdict reads a written-nothing child as normal"
        );
        assert!(
            fixing.fields.get("write_set").is_none(),
            "a docs-only set cannot contain a code fix, so it must not be dispatched final; an \
             absent key is the lead's own scope (`subagents.rs`: no set, no WriteSetRunner) and \
             invents no path of its own — got {:?}",
            fixing.fields.get("write_set")
        );

        let proving = find("Prove the timeout");
        assert_eq!(
            proving.fields["asks_for_change"],
            json!(false),
            "a prove-only brief against existing work owes nothing"
        );
        assert!(
            proving.fields.get("write_set").is_none(),
            "with no declaration of its own it keeps today's serialising shape, and the fix must \
             not invent one for a brief that declares nothing: {:?}",
            proving.fields.get("write_set")
        );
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

    /// The flip: the GRAPH is the record, so a second tool instance on the same journal reports
    /// the same plan. Under MR 4's mirror this could not hold — memory was authoritative, so a
    /// fresh instance started empty and only a restart's replay ever saw the list.
    #[tokio::test]
    async fn the_graph_is_the_record_so_a_second_instance_sees_the_plan() {
        let journal = Journal::new(scratch("record").join("g.jsonl"));
        let first = TodoWrite::with_journal(journal.clone());
        first
            .call(
                json!({ "todos": [
                    { "content": "Write tests", "status": "in_progress", "activeForm": "Writing tests" },
                    { "content": "Ship", "status": "pending", "activeForm": "Shipping" }
                ]}),
                &ctx(),
            )
            .await;

        // A DIFFERENT instance, as a restarted process builds. Nothing is shared in memory.
        let second = TodoWrite::with_journal(journal.clone());
        let rows = second.snapshot();
        let contents: Vec<&str> = rows
            .iter()
            .map(|r| r["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            contents,
            ["Write tests", "Ship"],
            "the plan comes back in its recorded order: {rows:?}"
        );
        assert_eq!(rows[0]["status"], "in_progress");
        assert_eq!(rows[1]["status"], "pending");
    }

    /// A dropped subtask must not be resurrected by a resume. The journal cannot delete a record,
    /// so the retirement is a terminal state; without it the item stays `open` and a kill + resume
    /// brings back work the model had removed.
    ///
    /// #276: and it is `Dropped`, not `Done`, so "the model took this out" and "this finished" are
    /// distinguishable in the record, and an arrival's stale sweep does not offer it back.
    #[tokio::test]
    async fn a_dropped_item_is_retired_so_a_resume_does_not_resurrect_it() {
        let journal = Journal::new(scratch("drop").join("g.jsonl"));
        let tool = TodoWrite::with_journal(journal.clone());
        tool.call(
            json!({ "todos": [
                { "content": "Keep", "status": "pending", "activeForm": "Keeping" },
                { "content": "Drop", "status": "pending", "activeForm": "Dropping" }
            ]}),
            &ctx(),
        )
        .await;
        // The full list again, now without "Drop".
        tool.call(
            json!({ "todos": [
                { "content": "Keep", "status": "pending", "activeForm": "Keeping" }
            ]}),
            &ctx(),
        )
        .await;

        let graph = journal.replay().expect("replay");
        let dropped = graph
            .nodes()
            .find(|n| n.kind == jack_graph::NodeKind::Subtask && n.fields["content"] == "Drop")
            .expect("the dropped subtask stays in the append-only journal");
        assert_eq!(
            graph.state(&dropped.id),
            Some(jack_graph::NodeState::Dropped),
            "a dropped subtask is retired, not delivered — and `Dropped` is out of the frontier"
        );
        // The property that matters: it is no longer pending work. It still renders — the journal
        // cannot remove a record — but never as something to do. The pinned `TodoWrite` vocabulary
        // has no word for "withdrawn", so the rendering is `completed`; the record above is the
        // exact answer.
        let rows = tool.snapshot();
        let drop_row = rows
            .iter()
            .find(|r| r["content"] == "Drop")
            .expect("still listed");
        assert_eq!(
            drop_row["status"], "completed",
            "not resurrected as pending work"
        );
        let keep_row = rows.iter().find(|r| r["content"] == "Keep").expect("kept");
        assert_eq!(keep_row["status"], "pending");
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
        // Its last call is an empty list, so it clears the process pool (#924 (5)).
        let _cell = pool_cell().await;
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

    /// #924 (5): an empty list reaches the POOL, not just this tool's own snapshot.
    ///
    /// The snapshot half is covered below by `clears_on_empty_list`; the half #924 reported is
    /// that a running pool kept claiming rows from a plan the operator had just emptied. So this
    /// asserts the retirement counter advanced (a clear). Tolerant of a parallel test doing the
    /// same — only a clear can move it, and only in this direction.
    ///
    /// #932: and it must NOT lift the operator's stop. A model call may retire a pool; only the
    /// lead READING a later operator message resumes one the operator stopped.
    #[tokio::test]
    async fn an_empty_list_clears_the_pool_as_well_as_the_snapshot() {
        let _cell = pool_cell().await;
        // An operator stop in force, so "the clear left it alone" is observable.
        let _ = jack_graph::workers::stop_pool(1);
        let before = jack_graph::workers::pool_generation();

        let out = TodoWrite::new().call(json!({ "todos": [] }), &ctx()).await;
        assert!(matches!(out, Outcome::Ok { .. }), "an empty list is valid");

        assert_eq!(
            jack_graph::workers::pool_generation(),
            before + 1,
            "the empty list must retire the running pass, once"
        );
        assert!(
            jack_graph::workers::pool_is_stopped(),
            "but must NOT lift the operator's stop: nothing starts until the lead reads an \
             operator message that came after the key"
        );
        // Leave the cell as the other rows expect it.
        jack_graph::workers::resume_pool();
    }

    /// A NON-empty list is not a clear: it must not retire the running pass, or every ordinary
    /// progress update would restart the pool mid-round.
    #[tokio::test]
    async fn a_non_empty_list_leaves_the_pool_generation_alone() {
        let _cell = pool_cell().await;
        let before = jack_graph::workers::pool_generation();
        // A hold in force, so "no clear happened" is observable twice over: the counter does not
        // move AND the hold is still up (only a clear releases it).
        let _ = jack_graph::workers::stop_pool(1);
        let out = TodoWrite::new()
            .call(
                json!({ "todos": [
                    { "content": "still going", "status": "in_progress", "activeForm": "going" }
                ]}),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }));
        assert_eq!(
            jack_graph::workers::pool_generation(),
            before,
            "a normal progress update must not retire the pass"
        );
        assert!(
            jack_graph::workers::pool_is_stopped(),
            "and must not release the hold either"
        );
        // Leave the cell as the other rows expect it, so a stray hold cannot park a later test.
        jack_graph::workers::resume_pool();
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
