//! The SAGE client **request** shapes (spec `docs/spec/sage/sage-client.md` §1–§5).
//!
//! Every field here is one the spec tables for the corresponding `sage_*` tool; a field the
//! spec marks optional serializes only when the caller set it (`skip_serializing_if`), so a
//! request never carries an invented default. Where the spec does **not** pin a field's type,
//! the field is typed [`serde_json::Value`] and marked **OPEN** rather than guessed.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Recall scope (spec §1/§2.1): `local` (default) | `auto` | `federated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecallScope {
    /// Local node only (the spec's stated default).
    Local,
    /// Node chooses whether to federate.
    Auto,
    /// Federated recall across connected SAGEs.
    Federated,
}

/// A memory tier (spec §1–§3): `fact` | `observation` | `inference` | `task`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryType {
    /// A checked fact.
    Fact,
    /// An observation.
    Observation,
    /// An inference.
    Inference,
    /// A task record.
    Task,
}

/// A kanban task status (spec §1/§5): `planned` → `in_progress` → `done` (or `dropped`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Not yet started.
    Planned,
    /// Being worked.
    InProgress,
    /// Complete.
    Done,
    /// Abandoned.
    Dropped,
}

/// `sage_recall` request (spec §2.1): semantic recall. `query` is required.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecallRequest {
    /// The semantic query (**required**).
    pub query: String,
    /// Max results to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    /// Caller-side confidence floor (the node also applies its own, §2.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
    /// Restrict to one domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Recall scope (default `local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RecallScope>,
    /// Also query connected SAGEs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federated: Option<bool>,
    /// Exact remote chain ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federate_chains: Option<Vec<String>>,
}

impl RecallRequest {
    /// A required-`query` recall with every optional field unset.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            top_k: None,
            min_confidence: None,
            domain: None,
            scope: None,
            federated: None,
            federate_chains: None,
        }
    }
}

/// `sage_remember` request (spec §3.1): record a fact. `content` is required.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RememberRequest {
    /// The fact/text to record (**required**).
    pub content: String,
    /// Memory tier.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub memory_type: Option<MemoryType>,
    /// Confidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Correction: challenge the named memory instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_memory_id: Option<String>,
    /// Audit note recorded on a replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_reason: Option<String>,
    /// The source text backing this record (#457), carried **client-side only**.
    ///
    /// It must survive serialisation through `call_typed` to reach the staged buffer, so it is not
    /// `skip_serializing`. It still never reaches the node: the submit body is built field by
    /// field and never includes it, so the source cannot be smuggled into the memory itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_source: Option<String>,
    /// The node-assigned evidence id (#457), carried onto `POST /v1/memory/submit`.
    ///
    /// Unlike #456's replacement fields, this one **exists** on the node's `SubmitMemoryRequest`
    /// and is consumed by the handler: an unknown or expired id is a `400` that aborts the submit
    /// ("evidence is refused, never silently dropped"). With the arm off it is never forwarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    /// #919: whether this record was **grounded in something the turn itself read or ran** — the
    /// model cited the evidence (the `source` path it read, or the `evidence` describing the call
    /// that passed) — as opposed to a claim the model simply asserted.
    ///
    /// Like `evidence_source`, this is **client-side only**: the submit body is built field by
    /// field and never includes it, so it cannot be smuggled into the memory. It exists so a turn
    /// that does not verify can still **keep** what was grounded instead of dropping the whole
    /// buffer — measured on the issue, eight grounded findings died with one failed verify.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grounded: bool,
}

impl RememberRequest {
    /// A required-`content` record with every optional field unset.
    #[must_use]
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            memory_type: None,
            confidence: None,
            domain: None,
            tags: None,
            replaces_memory_id: None,
            replacement_reason: None,
            evidence_source: None,
            evidence_id: None,
            grounded: false,
        }
    }
}

/// `sage_reflect` request (spec §4): per-task fitness feedback. `task_summary` is required.
///
/// `dos`/`donts` are held as raw [`Value`]. The node's **own** client, observed (#461), takes only
/// a JSON **string** for either half and builds one memory per half: `dos` → a `fact`
/// `"[DO] <text>"`, `donts` → an `observation` `"[DON'T] <text>"`, plus an `observation`
/// `"[Task Reflection] <task_summary>"`. A non-string half is **dropped in silence** — an array of
/// two strings, an object and a number each emitted only the `[Task Reflection]` write and no
/// `[DO]`/`[DON'T]` request at all (observed), so the caller could not tell a stored half from an
/// ignored one. Jack therefore refuses a non-string half loudly instead of serialising a shape the
/// node throws away.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReflectRequest {
    /// Summary of the task just completed (**required**).
    pub task_summary: String,
    /// What went right: one string (see the type-level doc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dos: Option<Value>,
    /// What went wrong: one string (see the type-level doc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub donts: Option<Value>,
    /// Domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

impl ReflectRequest {
    /// A required-`task_summary` reflection with every optional field unset.
    #[must_use]
    pub fn new(task_summary: impl Into<String>) -> Self {
        Self {
            task_summary: task_summary.into(),
            dos: None,
            donts: None,
            domain: None,
        }
    }
}

/// `sage_turn` request (spec §1/§6): the mid-turn recall+store cycle. `topic` is required.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnRequest {
    /// The turn topic (**required**).
    pub topic: String,
    /// An observation to store alongside the recall.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<String>,
    /// Domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

impl TurnRequest {
    /// A required-`topic` turn with every optional field unset.
    #[must_use]
    pub fn new(topic: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            observation: None,
            domain: None,
        }
    }
}

/// `sage_backlog` request (spec §5): open tasks. All fields optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BacklogRequest {
    /// Restrict to one domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Page size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Page offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
}

/// `sage_task` request (spec §1/§5): create/update a kanban task. All fields optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskRequest {
    /// Task content (create).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Domain tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Target memory id (update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    /// New status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// Makes creation permanent-idempotent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Links to other memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_to: Option<Vec<String>>,
}

impl TaskRequest {
    /// An empty create/update request (set only what the caller means to change).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}
