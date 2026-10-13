//! The beast/SAGE surface in `jack-cli` (issue #103, extended by #140): the observed
//! `remember_fact` record tool, a recall surface, and the **kanban** tools
//! (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) — all driving `jack-beast`'s client
//! seam (#93).
//!
//! ## What is reproduced (and from where)
//!
//! - **`remember_fact`** — the model-facing **record** tool. Its name, description and
//!   `input_schema` are taken verbatim from the reference tool list
//!   (`conformance/fixtures/tools/tools.json`; observed, `remember_fact`, required `fact`).
//!   Calling it stages a fact and returns the observed **staging** result
//!   (`conformance/fixtures/beast/remember-fact.json`): the model-facing note plus the
//!   record-level `{staged, grounding, note}` payload. Backed by
//!   [`jack_beast`]'s [`RememberRequest`]/[`StagedRecord`] (`docs/spec/beast/sage-client.md`
//!   §3). **Unchanged by #140** — its name/description/schema are byte-identical.
//! - **Recall** — the observed `sage_recall` envelope/outcome
//!   (`docs/spec/beast/sage-client.md` §2.2/§2.3) through [`BeastSage::mid_turn_recall`].
//!   Recall is **not** a model-facing tool: the reference tool list has no recall tool, so
//!   `jack-cli` exposes recall as its own hidden `--sage-recall` surface rather than inventing a
//!   tool name.
//! - **Kanban** (#140) — the SAGE board client (`sage_backlog`/`sage_task`/`sage_reflect`/
//!   `sage_turn`, spec §5/§1) is wired through this transport and **advertised to the model** as
//!   the tools `sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`. Per the operator's ruling
//!   (`docs/operator-decisions.md`, commit `758b236`) beast/beast-sage is **CORE/original** — plan
//!   §2 does not apply and "not observed" is **not** a reason to leave it unwired (there is no
//!   reference to observe). The node's kanban **write** RPC is not part of the captured wire, so
//!   the kanban client state is process-local ([`KanbanStore`]); the curator *decision logic*
//!   (`jack-beast`'s `hooks.rs` reconcile pass) and the node's assignment semantics remain
//!   **OPEN** — declared as non-coverage, not silently satisfied.
//!
//! ## Empty vs broken — preserved end to end
//!
//! The M7 gate once scored parity against a zero-byte capture, so a recall that returns nothing
//! must never be confused with a recall that could not be asked. That distinction lives in
//! `jack-beast`'s types (`Err(SageError::Transport)` vs `Ok(RecallOutcome::Empty)`) and this
//! module does **not** collapse it: [`SageSurface::recall`] returns the `Result` unchanged, and
//! `main` renders a **broken** recall as an error (exit 1) and an **empty** recall as a distinct
//! `Ok` (exit 0, no sentinel). See `docs/provenance/core/103-beast-cli.md`.
//!
//! ## The wire to the SAGE node
//!
//! Spec §7 is now **(captured)** (fixture `beast/sage-recall-wire.json`): a recall is the live
//! two-step embed→query path, signed. [`SageSurface::from_env`] uses `jack-beast`'s
//! [`HttpSageTransport`] when `SAGE_API_URL` is configured; otherwise the offline
//! [`StagingTransport`] reproduces only the **observed, client-side record staging** (the M0
//! capture shows the staging result with **no wired SAGE node** — `docs/spec/beast/
//! beast-sage-bridges.md` §2) and reports recall as **BROKEN** (the node cannot be asked). The
//! empty-vs-broken discriminator therefore survives both the live and offline paths, and a
//! missing/broken **embedding** dependency (#109) is named distinctly from the node.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use jack_beast::{
    BacklogRequest, BeastSage, HttpSageTransport, RecallOutcome, RecallStatus, ReflectRequest,
    RememberRequest, SageError, SageTransport, StagedRecord, TaskRequest, TaskStatus, TurnRequest,
};
use jack_tools::{Outcome, Tool, ToolContext, ToolSet};
use serde_json::{json, Value};

/// The model-facing record tool name, verbatim from `conformance/fixtures/tools/tools.json`.
pub(crate) const REMEMBER_FACT_NAME: &str = "remember_fact";

/// The `remember_fact` description, verbatim from `conformance/fixtures/tools/tools.json`.
pub(crate) const REMEMBER_FACT_DESCRIPTION: &str = concat!(
    "Stage a durable project fact for persistent memory. Its SPECIFICS (names, numbers, ",
    "versions, identifiers) are checked automatically against what this turn actually read and ",
    "ran — you do not need to quote a source. A fact you established from real output ranks; ",
    "one you only asserted is still stored, but will not outrank checked knowledge. It is NOT ",
    "written immediately: it is committed at the end of this turn, and only if the turn ",
    "verifiably succeeds — so state facts you have actually established, not intentions or ",
    "guesses. Use it for things a future session could not re-derive from the code alone ",
    "(decisions and their rationale, non-obvious config values, entity relations, constraints). ",
    "One fact per call. Do not use it for chatter, restating the task, or anything the ",
    "repository already records."
);

/// The `remember_fact` input schema, verbatim from `conformance/fixtures/tools/tools.json`
/// (`fact` required; `evidence`/`source` optional). Kept as the captured JSON so the model sees
/// the observed schema byte for byte.
const REMEMBER_FACT_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "evidence": {
      "description": "How you established it (the check that passed). Stored as provenance.",
      "type": "string"
    },
    "fact": {
      "description": "One durable, self-contained statement worth recalling in a LATER session — a decision, a config value with its meaning, an entity relation, a constraint you established. Write it so it still makes sense with no memory of this conversation.",
      "type": "string"
    },
    "source": {
      "description": "Optional. A file path whose contents should back this fact. Usually unnecessary: the fact is checked automatically against what this turn actually read and ran.",
      "type": "string"
    }
  },
  "required": [
    "fact"
  ],
  "type": "object"
}"#;

/// The `sage_backlog` description (SAGE kanban, #140; the request fields are spec §5's).
pub(crate) const SAGE_BACKLOG_DESCRIPTION: &str = "List the SAGE kanban board: the OPEN tasks assigned to \
your agent. Only the calling agent's tasks are returned — unassigned and other agents' work is never \
shown.";

/// The `sage_backlog` input schema (spec §5: `domain`/`limit`/`offset`, all optional).
const SAGE_BACKLOG_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "domain": { "description": "Restrict to one domain tag.", "type": "string" },
    "limit": { "description": "Page size.", "type": "integer" },
    "offset": { "description": "Page offset.", "type": "integer" }
  },
  "type": "object"
}"#;

/// The `sage_task` description (SAGE kanban, #140).
pub(crate) const SAGE_TASK_DESCRIPTION: &str = "Create or update a SAGE kanban task. Omit `memory_id` to \
create (give an `idempotency_key` to make creation permanent-idempotent); pass `memory_id` to advance \
an existing task's `status`. Move work planned -> in_progress -> done.";

/// The `sage_task` input schema (spec §1/§5).
const SAGE_TASK_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "content": { "description": "Task content (create).", "type": "string" },
    "domain": { "description": "Domain tag.", "type": "string" },
    "memory_id": { "description": "Target task id (update).", "type": "string" },
    "status": {
      "description": "New status (update).",
      "enum": ["planned", "in_progress", "done", "dropped"],
      "type": "string"
    },
    "idempotency_key": { "description": "Makes creation permanent-idempotent.", "type": "string" },
    "link_to": { "description": "Links to other memories.", "items": { "type": "string" }, "type": "array" }
  },
  "type": "object"
}"#;

/// The `sage_reflect` description (SAGE fitness feedback, #140).
pub(crate) const SAGE_REFLECT_DESCRIPTION: &str =
    "Record a per-task fitness reflection after a task: what \
went right (`dos`) and wrong (`donts`). One task_summary per call.";

/// The `sage_reflect` input schema (spec §4; `dos`/`donts` type is OPEN — unconstrained).
const SAGE_REFLECT_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "task_summary": { "description": "Summary of the task just completed.", "type": "string" },
    "dos": { "description": "What went right." },
    "donts": { "description": "What went wrong." },
    "domain": { "description": "Domain tag.", "type": "string" }
  },
  "required": ["task_summary"],
  "type": "object"
}"#;

/// The `sage_turn` description (SAGE mid-turn recall+store, #140).
pub(crate) const SAGE_TURN_DESCRIPTION: &str =
    "Run the SAGE mid-turn cycle for a topic: recall what is \
known and, when an `observation` is given, store it. One topic per call.";

/// The `sage_turn` input schema (spec §1/§6).
const SAGE_TURN_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "topic": { "description": "The turn topic.", "type": "string" },
    "observation": { "description": "An observation to store alongside the recall.", "type": "string" },
    "domain": { "description": "Domain tag.", "type": "string" }
  },
  "required": ["topic"],
  "type": "object"
}"#;

/// The **offline** transport: the beast layer's client-side behaviour only, with no wired node.
///
/// - `sage_remember` → the observed staging shape. Spec §3.2: `sage_remember` does not write
///   immediately; the M0 capture observed this staging result with **no wired SAGE node**, so it
///   is the client's turn-scoped buffer, not a node round-trip.
/// - `sage_recall` → the caller-supplied canned envelope when one was given (Jack's test seam,
///   `--sage-response`), otherwise [`SageError::Transport`] because no node is configured to ask.
///   An absent node is **BROKEN**, never a silent empty store.
/// - anything else → **BROKEN**: that tool is not wired on the offline path.
#[derive(Debug, Clone, Default)]
pub(crate) struct StagingTransport {
    recall_response: Option<Value>,
}

impl SageTransport for StagingTransport {
    fn call(&self, tool: &str, _input: &Value) -> Result<Value, SageError> {
        match tool {
            "sage_remember" => {
                serde_json::to_value(StagedRecord::ungrounded()).map_err(|e| SageError::Malformed {
                    tool: tool.to_string(),
                    detail: e.to_string(),
                })
            }
            "sage_recall" => match &self.recall_response {
                Some(response) => Ok(response.clone()),
                None => Err(SageError::Transport(
                    "SAGE node not configured: set SAGE_API_URL (and an agent key) to use the \
                     captured recall wire, or pass --sage-response for an offline envelope"
                        .into(),
                )),
            },
            other => Err(SageError::Transport(format!(
                "SAGE tool `{other}` is not wired on the offline staging transport"
            ))),
        }
    }
}

/// One task on the client-side kanban (spec §5). Field names mirror the shape the live node's
/// `GET /v1/memory/tasks` returns (`memory_id`, `content`, `domain_tag`, `task_status`, `assignee`,
/// `created_at`), so a caller sees one board shape regardless of backend; the per-task shape is
/// **OPEN** in the spec.
#[derive(Debug, Clone, PartialEq)]
struct KanbanTask {
    memory_id: String,
    content: String,
    domain: Option<String>,
    status: String,
    assignee: Option<String>,
    idempotency_key: Option<String>,
    created_at: String,
}

impl KanbanTask {
    fn to_json(&self) -> Value {
        json!({
            "memory_id": self.memory_id,
            "content": self.content,
            "domain_tag": self.domain,
            "task_status": self.status,
            "assignee": self.assignee,
            "idempotency_key": self.idempotency_key,
            "created_at": self.created_at,
        })
    }
}

/// The **client-side** SAGE kanban (spec §5; issue #140).
///
/// `sage_task` creates/updates a task and `sage_backlog` returns the open tasks, idempotent on
/// `idempotency_key`. The node's kanban **write** RPC is not part of the captured wire, and
/// beast/beast-sage is CORE/original (operator ruling `758b236`) — there is no reference to
/// observe — so the client state is process-local rather than an invented REST path. Cloning the
/// store (the [`SageSurface`] is cloned into each tool) shares the same state via `Arc`, so a
/// create in one tool is visible to a backlog read in another within the same process.
#[derive(Debug, Clone, Default)]
pub(crate) struct KanbanStore {
    tasks: Arc<Mutex<Vec<KanbanTask>>>,
    counter: Arc<AtomicU64>,
}

fn status_str(status: TaskStatus) -> String {
    match status {
        TaskStatus::Planned => "planned",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Done => "done",
        TaskStatus::Dropped => "dropped",
    }
    .to_string()
}

impl KanbanStore {
    fn next_id(&self) -> String {
        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("sage-task-{secs:x}-{:x}-{seq:x}", std::process::id())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Vec<KanbanTask>>, SageError> {
        self.tasks
            .lock()
            .map_err(|_| SageError::Transport("kanban store lock poisoned".into()))
    }

    fn task(&self, request: TaskRequest) -> Result<Value, SageError> {
        let mut tasks = self.lock()?;
        // Update path: a `memory_id` names the task to mutate.
        if let Some(id) = &request.memory_id {
            let Some(task) = tasks.iter_mut().find(|t| &t.memory_id == id) else {
                return Err(SageError::Rejected {
                    tool: "sage_task".into(),
                    detail: format!("no task with memory_id `{id}` on the board"),
                });
            };
            if let Some(status) = request.status {
                task.status = status_str(status);
            }
            if let Some(content) = request.content {
                task.content = content;
            }
            if request.domain.is_some() {
                task.domain = request.domain;
            }
            return Ok(task.to_json());
        }
        // Create path: idempotent on `idempotency_key` (a repeat returns the existing task, so a
        // retried create cannot duplicate the board).
        if let Some(key) = &request.idempotency_key {
            if let Some(existing) = tasks
                .iter()
                .find(|t| t.idempotency_key.as_deref() == Some(key.as_str()))
            {
                return Ok(existing.to_json());
            }
        }
        let task = KanbanTask {
            memory_id: self.next_id(),
            content: request.content.unwrap_or_default(),
            domain: request.domain,
            status: request
                .status
                .map(status_str)
                .unwrap_or_else(|| "planned".to_string()),
            assignee: None,
            idempotency_key: request.idempotency_key,
            created_at: now_rfc3339(),
        };
        let value = task.to_json();
        tasks.push(task);
        Ok(value)
    }

    fn backlog(&self, request: BacklogRequest) -> Result<Value, SageError> {
        let tasks = self.lock()?;
        let mut rows: Vec<Value> = tasks
            .iter()
            .filter(|t| match (&request.domain, &t.domain) {
                (Some(want), Some(have)) => want == have,
                (Some(_), None) => false,
                (None, _) => true,
            })
            .map(KanbanTask::to_json)
            .collect();
        let offset = request.offset.unwrap_or(0) as usize;
        if offset >= rows.len() {
            rows.clear();
        } else {
            rows.drain(0..offset);
        }
        if let Some(limit) = request.limit {
            rows.truncate(limit as usize);
        }
        Ok(Value::Array(rows))
    }

    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        match tool {
            "sage_backlog" => {
                let request: BacklogRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                self.backlog(request)
            }
            "sage_task" => {
                let request: TaskRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                self.task(request)
            }
            "sage_reflect" => {
                let request: ReflectRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                // The reflection response shape is OPEN (spec §4): acknowledge the submission.
                Ok(json!({
                    "reflected": true,
                    "task_summary": request.task_summary,
                    "dos": request.dos,
                    "donts": request.donts,
                    "domain": request.domain,
                }))
            }
            "sage_turn" => {
                let request: TurnRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                // The turn response shape is OPEN (spec §6): acknowledge the recall+store cycle.
                Ok(json!({
                    "topic": request.topic,
                    "observation": request.observation,
                    "domain": request.domain,
                    "stored": request.observation.is_some(),
                }))
            }
            other => Err(SageError::Transport(format!(
                "SAGE tool `{other}` is not a wired kanban tool"
            ))),
        }
    }
}

/// Whether `tool` is one of the kanban tools the CLI transport routes to [`KanbanStore`].
fn is_kanban_tool(tool: &str) -> bool {
    matches!(
        tool,
        "sage_backlog" | "sage_task" | "sage_reflect" | "sage_turn"
    )
}

/// `YYYY-MM-DDThh:mm:ssZ` from the wall clock (a compact RFC3339, UTC).
fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    // Howard Hinnant's civil-from-days (days since 1970-01-01 → y/m/d), no external dep.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// The transport selected for a CLI run: the offline staging surface, the live SAGE wire, or a
/// loud configuration failure (the node is configured but no agent key is readable — #106), each
/// carrying the process-local kanban store (#140).
#[derive(Debug, Clone)]
struct CliTransport {
    mode: TransportMode,
    kanban: KanbanStore,
}

/// The node-facing mode of a [`CliTransport`]; the kanban tools bypass it (client-side, #140).
#[derive(Debug, Clone)]
enum TransportMode {
    /// Offline: record stages locally; recall is broken unless a canned response was supplied.
    Staging(StagingTransport),
    /// The live, signed SAGE recall wire (`sage-recall-wire.json`).
    Live(HttpSageTransport),
    /// Configuration failed before any call could succeed; every recall carries the reason.
    Broken(SageError),
}

impl CliTransport {
    fn new(mode: TransportMode) -> Self {
        Self {
            mode,
            kanban: KanbanStore::default(),
        }
    }
}

impl SageTransport for CliTransport {
    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        // The kanban is client-side (#140) and independent of the node mode: a session with no
        // (or a broken) SAGE node can still track work, exactly as `sage_remember` stages locally.
        if is_kanban_tool(tool) {
            return self.kanban.call(tool, input);
        }
        match &self.mode {
            TransportMode::Staging(t) => t.call(tool, input),
            TransportMode::Live(t) => t.call(tool, input),
            TransportMode::Broken(err) => {
                // Record staging is client-side and node-independent (M0 capture): a missing key
                // must not turn a stage into an error. Recall, however, must name the failure.
                if tool == "sage_remember" {
                    StagingTransport::default().call(tool, input)
                } else {
                    Err(err.clone())
                }
            }
        }
    }
}

/// The beast/SAGE surface: one [`BeastSage`] client over a [`CliTransport`].
#[derive(Debug, Clone)]
pub(crate) struct SageSurface {
    beast: BeastSage<CliTransport>,
}

impl SageSurface {
    /// Build the surface over the **offline** staging transport. `recall_response` is the optional
    /// canned `sage_recall` node response (`--sage-response`), used only to make the
    /// empty-vs-broken distinction caller-observable without a live node.
    pub(crate) fn new(recall_response: Option<Value>) -> Self {
        let mut beast = BeastSage::new(CliTransport::new(TransportMode::Staging(
            StagingTransport { recall_response },
        )));
        // The observed role wiring (`BEAST_SAGE_ROLE`, spec §6) is applied to outgoing requests.
        if let Ok(role) = std::env::var("BEAST_SAGE_ROLE") {
            if !role.is_empty() {
                beast = beast.with_domain(role);
            }
        }
        Self { beast }
    }

    /// Build the surface over the **live** SAGE wire when `SAGE_API_URL` is configured; otherwise
    /// use **Jack's own** SAGE node — attach if it is listening, else start it (#147) — and fall
    /// back to a loud broken surface when even that is unavailable.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] when the node is configured but the agent key is missing/invalid.
    pub(crate) fn from_env() -> Result<Self, SageError> {
        let transport = match HttpSageTransport::from_env()? {
            Some(live) => CliTransport::new(TransportMode::Live(live)),
            None => {
                // No explicit `SAGE_API_URL`: use Jack's OWN node. This can never attach to
                // another project's brain — `sage_node` probes only Jack's own address and
                // requires Jack's own sentinel (see `sage_node`).
                match crate::sage_node::ensure() {
                    Ok(url) => {
                        // Point the existing transport at Jack's own node (and key) for this
                        // process only; no global config is written.
                        std::env::set_var("SAGE_API_URL", &url);
                        let key_unset = std::env::var("SAGE_AGENT_KEY")
                            .map(|s| s.trim().is_empty())
                            .unwrap_or(true);
                        if key_unset {
                            if let Some(key) = crate::sage_node::agent_key_path() {
                                std::env::set_var("SAGE_AGENT_KEY", key);
                            }
                        }
                        match HttpSageTransport::from_env()? {
                            Some(live) => CliTransport::new(TransportMode::Live(live)),
                            None => CliTransport::new(TransportMode::Staging(
                                StagingTransport::default(),
                            )),
                        }
                    }
                    // Node unreachable/unstartable: keep the **loud** broken signal — an absent
                    // brain must never read as a silent empty store.
                    Err(reason) => {
                        CliTransport::new(TransportMode::Broken(SageError::Transport(reason)))
                    }
                }
            }
        };
        Ok(Self::wrap(transport))
    }

    /// A surface whose recall reports `err` (used when a live transport could not be built).
    pub(crate) fn broken(err: SageError) -> Self {
        Self::wrap(CliTransport::new(TransportMode::Broken(err)))
    }

    /// The surface used for a live session / the record tool: live when configured, staging
    /// otherwise, and a loud broken surface when the configuration is invalid.
    pub(crate) fn for_session() -> Self {
        match Self::from_env() {
            Ok(surface) => surface,
            Err(err) => Self::broken(err),
        }
    }

    fn wrap(transport: CliTransport) -> Self {
        Self {
            beast: BeastSage::new(transport),
        }
    }

    /// Record a fact through `jack-beast`, returning the observed staging result.
    ///
    /// Only the `fact` field maps onto the client request: `docs/spec/beast/sage-client.md`
    /// §3.1 pins `sage_remember` as `content`/`type`/`confidence`/…, with no `evidence`/`source`
    /// — those model-facing fields are **held** (advertised, not forwarded) rather than guessed
    /// onto the client request.
    pub(crate) fn remember(&self, input: &Value) -> Outcome {
        let Some(fact) = input.get("fact").and_then(Value::as_str) else {
            return Outcome::error(
                "<tool_use_error>missing required parameter `fact`</tool_use_error>",
            );
        };
        let request = RememberRequest::new(fact);
        match self.beast.client().remember(&request) {
            Ok(staged) => {
                let data = serde_json::to_value(&staged).unwrap_or(Value::Null);
                Outcome::ok_with_data(staged.note.clone(), data)
            }
            Err(err) => Outcome::error(format!("remember_fact failed: {err}")),
        }
    }

    /// Recall through `jack-beast`, preserving the empty-vs-broken discriminator.
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the recall is **broken**; an empty store is `Ok(RecallOutcome::Empty)`
    /// and is never collapsed into an error.
    pub(crate) fn recall(&self, query: &str) -> Result<RecallOutcome, SageError> {
        self.beast.mid_turn_recall(query)
    }

    /// `sage_backlog` (spec §5): the calling agent's open tasks, through `jack-beast`.
    ///
    /// `BEAST_SAGE_ROLE` is **not** applied as a `domain` filter: it is the signing *principal*,
    /// not a query filter (spec §7; `jack-beast`'s `wire.rs` makes the same distinction), and the
    /// node already scopes `sage_backlog` to the calling agent.
    pub(crate) fn backlog(&self, input: &Value) -> Outcome {
        let request: BacklogRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_backlog: invalid input: {err}")),
        };
        match self.beast.client().backlog(&request) {
            Ok(tasks) => {
                let data = serde_json::to_value(&tasks).unwrap_or(Value::Null);
                Outcome::ok_with_data(render_backlog(&tasks), data)
            }
            Err(err) => Outcome::error(format!("sage_backlog failed: {err}")),
        }
    }

    /// `sage_task` (spec §5): create (or update) a kanban task, through `jack-beast`. Idempotent
    /// on `idempotency_key`.
    pub(crate) fn task(&self, input: &Value) -> Outcome {
        let request: TaskRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_task: invalid input: {err}")),
        };
        match self.beast.client().task(&request) {
            Ok(value) => {
                let id = value
                    .get("memory_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let status = value
                    .get("task_status")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                Outcome::ok_with_data(format!("SAGE task {id}: {status}"), value)
            }
            Err(err) => Outcome::error(format!("sage_task failed: {err}")),
        }
    }

    /// `sage_reflect` (spec §4): submit a per-task fitness reflection.
    pub(crate) fn reflect(&self, input: &Value) -> Outcome {
        let request: ReflectRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_reflect: invalid input: {err}")),
        };
        match self.beast.client().reflect(&request) {
            Ok(value) => Outcome::ok_with_data(
                format!("SAGE reflection recorded for: {}", request.task_summary),
                value,
            ),
            Err(err) => Outcome::error(format!("sage_reflect failed: {err}")),
        }
    }

    /// `sage_turn` (spec §1/§6): the mid-turn recall+store cycle.
    pub(crate) fn turn(&self, input: &Value) -> Outcome {
        let request: TurnRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_turn: invalid input: {err}")),
        };
        match self.beast.client().turn(&request) {
            Ok(value) => Outcome::ok_with_data(
                format!("SAGE turn recorded for topic: {}", request.topic),
                value,
            ),
            Err(err) => Outcome::error(format!("sage_turn failed: {err}")),
        }
    }
}

/// The model-facing text for a `sage_backlog` result: one line per task.
fn render_backlog(tasks: &[Value]) -> String {
    if tasks.is_empty() {
        return "SAGE board: no open tasks (only the calling agent's tasks are returned)"
            .to_string();
    }
    let mut out = format!("SAGE board: {} open task(s):\n", tasks.len());
    for task in tasks {
        out.push_str(&format!(
            "- [{}] {} ({})\n",
            task.get("task_status")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            task.get("content").and_then(Value::as_str).unwrap_or(""),
            task.get("memory_id").and_then(Value::as_str).unwrap_or("?"),
        ));
    }
    out
}

/// The model-facing status word for one successful recall, for machine-readable output.
pub(crate) fn status_word(status: RecallStatus) -> &'static str {
    match status {
        RecallStatus::Records => "records",
        RecallStatus::Withheld => "withheld",
        RecallStatus::Empty => "empty",
    }
}

/// The `remember_fact` model tool (observed name/description/schema), backed by [`SageSurface`].
pub(crate) struct RememberFactTool {
    surface: SageSurface,
}

impl RememberFactTool {
    /// Build the record tool over a shared surface, so it shares the process-local kanban state
    /// with the kanban tools (#140).
    fn new_with(surface: SageSurface) -> Self {
        Self { surface }
    }
}

#[async_trait]
impl Tool for RememberFactTool {
    fn name(&self) -> &str {
        REMEMBER_FACT_NAME
    }

    fn description(&self) -> &str {
        REMEMBER_FACT_DESCRIPTION
    }

    fn schema(&self) -> Value {
        serde_json::from_str(REMEMBER_FACT_SCHEMA).expect("remember_fact schema is valid JSON")
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        self.surface.remember(&input)
    }
}

/// A model-facing SAGE kanban tool (#140), backed by a shared [`SageSurface`].
///
/// The four tools (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) are the client surface
/// of spec §5/§1, advertised to the model so the SAGE board is reachable from a session. They
/// carry the same `sage_*` names as the underlying [`SageTransport`] calls.
macro_rules! sage_kanban_tool {
    ($struct_name:ident, $name:expr, $description:expr, $schema:expr, $method:ident) => {
        #[doc = concat!("The `", $name, "` model tool (SAGE kanban, #140).")]
        pub(crate) struct $struct_name {
            surface: SageSurface,
        }

        impl $struct_name {
            fn new(surface: SageSurface) -> Self {
                Self { surface }
            }
        }

        #[async_trait]
        impl Tool for $struct_name {
            fn name(&self) -> &str {
                $name
            }

            fn description(&self) -> &str {
                $description
            }

            fn schema(&self) -> Value {
                serde_json::from_str($schema).expect(concat!($name, " schema is valid JSON"))
            }

            async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
                self.surface.$method(&input)
            }
        }
    };
}

sage_kanban_tool!(
    SageBacklogTool,
    "sage_backlog",
    SAGE_BACKLOG_DESCRIPTION,
    SAGE_BACKLOG_SCHEMA,
    backlog
);
sage_kanban_tool!(
    SageTaskTool,
    "sage_task",
    SAGE_TASK_DESCRIPTION,
    SAGE_TASK_SCHEMA,
    task
);
sage_kanban_tool!(
    SageReflectTool,
    "sage_reflect",
    SAGE_REFLECT_DESCRIPTION,
    SAGE_REFLECT_SCHEMA,
    reflect
);
sage_kanban_tool!(
    SageTurnTool,
    "sage_turn",
    SAGE_TURN_DESCRIPTION,
    SAGE_TURN_SCHEMA,
    turn
);

/// Register the SAGE model tools into a tool set (used by both the live turn's tool list and
/// Jack's `--invoke-tool` test surface). All five tools share **one** [`SageSurface`], so a task
/// created through `sage_task` is visible to a later `sage_backlog` in the same process (#140).
pub(crate) fn register(set: &mut ToolSet) {
    let surface = SageSurface::for_session();
    set.register(Arc::new(RememberFactTool::new_with(surface.clone())));
    set.register(Arc::new(SageBacklogTool::new(surface.clone())));
    set.register(Arc::new(SageTaskTool::new(surface.clone())));
    set.register(Arc::new(SageReflectTool::new(surface.clone())));
    set.register(Arc::new(SageTurnTool::new(surface)));
}

/// One `--sage-board` step record: `{tool, status, content, data}` (the same shape
/// `--invoke-tool` prints), so the round trip's raw output is machine-readable.
async fn board_step(set: &ToolSet, tool: &str, input: Value) -> Value {
    let ctx = ToolContext {
        workspace_root: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        call_id: "sage-board".into(),
        allowed_roots: Vec::new(),
    };
    let Some(handle) = set.get(tool) else {
        return json!({
            "tool": tool, "status": "error",
            "content": format!("No such tool available: {tool}"), "data": Value::Null
        });
    };
    match handle.call(input, &ctx).await {
        Outcome::Ok { content, data } => {
            json!({ "tool": tool, "status": "ok", "content": content, "data": data })
        }
        Outcome::Error { message } => {
            json!({ "tool": tool, "status": "error", "content": message, "data": Value::Null })
        }
        Outcome::Denied { reason } => {
            json!({ "tool": tool, "status": "denied", "content": reason, "data": Value::Null })
        }
    }
}

/// The `--sage-board` round trip (#140): create a task through the registered `sage_task` tool,
/// read it back through `sage_backlog`, then advance it `planned → in_progress → done` and read
/// the board again. Returns the raw per-step records and whether every transition took. This
/// drives the **same** `Tool` surface the live turn advertises and dispatches, so it proves the
/// kanban tools are wired end to end, not merely present.
pub(crate) async fn board_roundtrip() -> (Vec<Value>, bool) {
    let mut set = ToolSet::new();
    register(&mut set);

    let mut steps: Vec<Value> = Vec::new();
    let content = "[TASK] jack #140 kanban round trip";
    let key = "jack-140-roundtrip";

    let created = board_step(
        &set,
        "sage_task",
        json!({ "content": content, "idempotency_key": key, "domain": "beast-sage.v2.agents" }),
    )
    .await;
    let memory_id = created
        .get("data")
        .and_then(|d| d.get("memory_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    steps.push(created);

    steps.push(board_step(&set, "sage_backlog", json!({})).await);

    let in_progress = match &memory_id {
        Some(id) => {
            board_step(
                &set,
                "sage_task",
                json!({ "memory_id": id, "status": "in_progress" }),
            )
            .await
        }
        None => json!({ "tool": "sage_task", "status": "error", "content": "no memory_id" }),
    };
    let done = match &memory_id {
        Some(id) => {
            board_step(
                &set,
                "sage_task",
                json!({ "memory_id": id, "status": "done" }),
            )
            .await
        }
        None => json!({ "tool": "sage_task", "status": "error", "content": "no memory_id" }),
    };
    steps.push(in_progress.clone());
    steps.push(done.clone());
    steps.push(board_step(&set, "sage_backlog", json!({})).await);

    // Every transition must have taken: created planned, advanced in_progress, then done, and the
    // final board must show the task as `done`.
    let status_of = |step: &Value| {
        step.get("data")
            .and_then(|d| d.get("task_status"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let final_done = steps.last().and_then(|board| {
        board.get("data").and_then(Value::as_array).map(|tasks| {
            tasks.iter().any(|t| {
                t.get("memory_id").and_then(Value::as_str) == memory_id.as_deref()
                    && t.get("task_status").and_then(Value::as_str) == Some("done")
            })
        })
    });
    let ok = status_of(&steps[0]).as_deref() == Some("planned")
        && status_of(&in_progress).as_deref() == Some("in_progress")
        && status_of(&done).as_deref() == Some("done")
        && final_done == Some(true);
    (steps, ok)
}

/// The JSON shape `--sage-recall --json` prints: the classified outcome, never collapsing
/// **broken** into **empty**.
pub(crate) fn recall_json(result: &Result<RecallOutcome, SageError>) -> Value {
    match result {
        Ok(outcome) => json!({
            "status": status_word(outcome.status()),
            "sentinel": outcome.sentinel(),
            "content": outcome.render(),
        }),
        Err(err) => json!({
            "status": "broken",
            "broken": err.is_transport(),
            "error": err.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_and_description_match_the_observed_fixture_shape() {
        let tool = RememberFactTool::new_with(SageSurface::new(None));
        assert_eq!(tool.name(), "remember_fact");
        let schema = tool.schema();
        assert_eq!(schema["required"][0], "fact");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["fact"]["type"], "string");
        assert!(tool
            .description()
            .starts_with("Stage a durable project fact"));
    }

    #[test]
    fn record_stages_with_the_observed_shape() {
        let surface = SageSurface::new(None);
        let outcome = surface.remember(&json!({ "fact": "a durable fact" }));
        match outcome {
            Outcome::Ok { content, data } => {
                assert!(content.contains("Staged (grounding: none)"));
                let data = data.expect("record data");
                assert_eq!(data["staged"], true);
                assert_eq!(data["grounding"], "none");
            }
            other => panic!("expected staging ok, got {other:?}"),
        }
    }

    #[test]
    fn recall_without_a_node_is_broken_not_empty() {
        let surface = SageSurface::new(None);
        let err = surface.recall("anything").unwrap_err();
        assert!(
            err.is_transport(),
            "an unasked recall must be the BROKEN signal"
        );
    }

    #[test]
    fn recall_empty_store_is_ok_empty_not_broken() {
        let surface = SageSurface::new(Some(json!({
            "memories": [], "total_count": 0, "confidence_floor": 0.7
        })));
        let outcome = surface.recall("anything").unwrap();
        assert_eq!(outcome.status(), RecallStatus::Empty);
        assert!(outcome.sentinel().is_none());
        assert!(!outcome.render().contains(jack_beast::MEMORY_SENTINEL));
    }

    /// #140: the kanban tools are wired through the transport — a create is readable from a later
    /// backlog call on the SAME surface, and `planned → in_progress → done` takes.
    #[test]
    fn kanban_task_round_trips_planned_to_done() {
        let surface = SageSurface::new(None);
        let created = surface.task(&json!({ "content": "wire the kanban" }));
        let data = match created {
            Outcome::Ok { data, .. } => data.expect("task data"),
            other => panic!("create failed: {other:?}"),
        };
        let id = data["memory_id"].as_str().unwrap().to_string();
        assert_eq!(data["task_status"], "planned");

        // Read it back through sage_backlog on the same surface.
        let board = surface.backlog(&json!({}));
        let tasks = match board {
            Outcome::Ok { data, .. } => data.expect("board data"),
            other => panic!("backlog failed: {other:?}"),
        };
        assert_eq!(tasks.as_array().unwrap().len(), 1);
        assert_eq!(tasks[0]["memory_id"], id);

        for (status, expect) in [("in_progress", "in_progress"), ("done", "done")] {
            let updated = match surface.task(&json!({ "memory_id": id, "status": status })) {
                Outcome::Ok { data, .. } => data.expect("update data"),
                other => panic!("update to {status} failed: {other:?}"),
            };
            assert_eq!(updated["task_status"], expect);
        }
        let board = surface.backlog(&json!({}));
        let tasks = match board {
            Outcome::Ok { data, .. } => data.expect("board data"),
            other => panic!("final backlog failed: {other:?}"),
        };
        assert_eq!(tasks[0]["task_status"], "done");
    }

    /// #140: creation is idempotent on `idempotency_key` — a repeat create returns the same task,
    /// it does not duplicate the board.
    #[test]
    fn kanban_create_is_idempotent_on_the_key() {
        let surface = SageSurface::new(None);
        let first = surface.task(&json!({ "content": "once", "idempotency_key": "k1" }));
        let second = surface.task(&json!({ "content": "again", "idempotency_key": "k1" }));
        let id_of = |outcome: Outcome| match outcome {
            Outcome::Ok { data, .. } => data.expect("data")["memory_id"]
                .as_str()
                .unwrap()
                .to_string(),
            other => panic!("create failed: {other:?}"),
        };
        assert_eq!(
            id_of(first),
            id_of(second),
            "the same key must not re-create"
        );
        let board = surface.backlog(&json!({}));
        let tasks = match board {
            Outcome::Ok { data, .. } => data.expect("board data"),
            other => panic!("{other:?}"),
        };
        assert_eq!(tasks.as_array().unwrap().len(), 1, "no duplicate task");
    }

    /// #140: `sage_backlog` filters by `domain` and pages by offset/limit.
    #[test]
    fn kanban_backlog_filters_and_pages() {
        let surface = SageSurface::new(None);
        let _ = surface.task(&json!({ "content": "a", "domain": "d1" }));
        let _ = surface.task(&json!({ "content": "b", "domain": "d2" }));
        let _ = surface.task(&json!({ "content": "c", "domain": "d1" }));
        let of = |input: Value| match surface.backlog(&input) {
            Outcome::Ok { data, .. } => data.expect("data").as_array().unwrap().len(),
            other => panic!("{other:?}"),
        };
        assert_eq!(of(json!({})), 3, "no filter returns all");
        assert_eq!(of(json!({ "domain": "d1" })), 2, "domain filter");
        assert_eq!(of(json!({ "limit": 1 })), 1, "limit");
        assert_eq!(of(json!({ "offset": 2 })), 1, "offset");
    }

    /// #140: an update against an unknown `memory_id` is an error, not a silent no-op.
    #[test]
    fn kanban_update_unknown_id_errors() {
        let surface = SageSurface::new(None);
        let outcome = surface.task(&json!({ "memory_id": "nope", "status": "done" }));
        assert!(
            matches!(outcome, Outcome::Error { .. }),
            "expected an error"
        );
    }

    /// #140: `sage_reflect`/`sage_turn` are wired (acknowledged), not refused.
    #[test]
    fn reflect_and_turn_are_wired() {
        let surface = SageSurface::new(None);
        assert!(matches!(
            surface.reflect(&json!({ "task_summary": "did it" })),
            Outcome::Ok { .. }
        ));
        assert!(matches!(
            surface.turn(&json!({ "topic": "the task" })),
            Outcome::Ok { .. }
        ));
    }
}
