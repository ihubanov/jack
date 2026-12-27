//! The SAGE surface in `jack-cli` (issue #103, extended by #140): the observed
//! `remember_fact` record tool, a recall surface, and the **kanban** tools
//! (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) — all driving `jack-sage`'s client
//! seam (#93).
//!
//! ## What is reproduced (and from where)
//!
//! - **`remember_fact`** — the model-facing **record** tool. Its name, description and
//!   `input_schema` are taken verbatim from the observed tool list
//!   (`conformance/fixtures/tools/tools.json`; observed, `remember_fact`, required `fact`).
//!   Calling it stages a fact and returns the observed **staging** result
//!   (`remember-fact.json`): the model-facing note plus the
//!   record-level `{staged, grounding, note}` payload. Backed by
//!   [`jack_sage`]'s [`RememberRequest`]/[`StagedRecord`] (`docs/spec/sage/sage-client.md`
//!   §3). **Unchanged by #140** — its name/description/schema are byte-identical.
//! - **`sage_recall`** — the observed recall envelope/outcome
//!   (`docs/spec/sage/sage-client.md` §2.1/§2.2/§2.3) through [`HookedSage::mid_turn_recall`] /
//!   [`HookedSage::recall_request`]. #322 point 1 made it a **model-facing tool**: `sage_turn`
//!   was the main agent's only recall path and it needs a kanban write RPC the bundled node does
//!   not serve (observed: no POST turn/task/reflect route). Recall itself rides the
//!   `POST /v1/embed` + `POST /v1/memory/hybrid` wire (falling open to `POST /v1/memory/query` on
//!   a node without the hybrid route — #436 S1b), so it needs no write route at all. The hidden
//!   `--sage-recall` CLI surface still exposes it for scripts.
//! - **Kanban** (#140, re-aimed by #185 and again by #436) — `sage_backlog`/`sage_task` are
//!   **advertised to the model** and served by Jack's **own persisted task store**
//!   (`jack-tasks`), never SAGE memory: SAGE's managed judge judges every memory domain, so a task
//!   submitted through `POST /v1/memory/submit` would be judged like any other memory. The
//!   `CliTransport` intercepts both tools in **every** mode, so the board is readable with no node
//!   at all and no task submit/task-status request can be emitted. `sage_turn` remains on no
//!   captured route and fails **loudly** rather than being invented; `sage_reflect` is **back on
//!   the observed write wire** since #461 (three memories, each `POST /v1/memory/pre-validate`-gated
//!   then `POST /v1/memory/submit`), so it no longer costs the model a turn. One-time
//!   migration of the legacy SAGE task rows runs at the first live session
//!   (`docs/spec/sage/sage-client.md` §5). Per the operator's ruling
//!   (`docs/operator-decisions.md`, commit `758b236`) the SAGE layer is **CORE/original** — plan
//!   §2 does not apply. The curator *decision logic* (`jack-sage`'s `hooks.rs` reconcile pass) and
//!   the node's assignment semantics remain **OPEN** — declared as non-coverage, not silently
//!   satisfied.
//!
//! ## Empty vs broken — preserved end to end
//!
//! The M7 gate once scored parity against a zero-byte capture, so a recall that returns nothing
//! must never be confused with a recall that could not be asked. That distinction lives in
//! `jack-sage`'s types (`Err(SageError::Transport)` vs `Ok(RecallOutcome::Empty)`) and this
//! module does **not** collapse it: [`SageSurface::recall`] returns the `Result` unchanged, and
//! `main` renders a **broken** recall as an error (exit 1) and an **empty** recall as a distinct
//! `Ok` (exit 0, no sentinel). See the #103 provenance record.
//!
//! ## The wire to the SAGE node
//!
//! Spec §7 is now **(captured)** (fixture `sage-recall-wire.json`): a recall is the live
//! two-step embed→query path, signed. [`SageSurface::from_env`] uses `jack-sage`'s
//! [`HttpSageTransport`] when **`JACK_SAGE_URL`** (Jack's own opt-in name, #207 — never the
//! vendor-shared `SAGE_API_URL`) is configured and the node is provably Jack's own; otherwise the offline
//! [`StagingTransport`] reproduces only the **observed, client-side record staging** (the M0
//! capture shows the staging result with **no wired SAGE node** — `docs/spec/sage/
//! sage-bridges.md` §2) and reports recall as **BROKEN** (the node cannot be asked). The
//! empty-vs-broken discriminator therefore survives both the live and offline paths, and a
//! missing/broken **embedding** dependency (#109) is named distinctly from the node.

use std::sync::Arc;

use crate::SageRemoteCommand;
use async_trait::async_trait;
// The §13 capture seam is reached only from the live agent loop (`turn`/`interactive`, which are
// themselves `live-transport`-gated), so it carries the same gate: the default build must not
// carry a write path it cannot reach.
#[cfg(feature = "live-transport")]
use jack_core::memory::{
    is_low_value_observation, MemoryCapture, MemoryKind, MemoryRecord, MemorySink, TurnCommit,
};
use jack_sage::{
    BacklogRequest, HookedSage, HttpSageTransport, RecallOutcome, RecallRequest, RecallStatus,
    ReflectRequest, RememberRequest, SageError, SageTransport, StagedRecord, TaskRequest,
    TurnRequest,
};
use jack_tools::{Outcome, Tool, ToolContext, ToolSet};
use serde_json::{json, Value};

/// Promote a **degraded** recall off the `--debug` sink onto a channel a normal run actually shows
/// (#603).
///
/// The incident shape: the managed node dies, the dedicated embedder is still alive, so
/// `wire.rs`'s embed succeeded and the query degraded — `semantic_degraded: true`,
/// `keyword_only`, an empty result carrying the node's reason in `filter_note`. Until this line
/// existed the ONLY report of that was `jack_provider::debug::log`, which is silent without
/// `--debug`; so the operator saw a healthy session returning nothing, which is
/// indistinguishable from an empty store. That is the #217 "a report that cannot say no" class.
///
/// It announces **once per process**: this is a state of the session's node, not a per-call event,
/// and `recall` is also the background decisions refresh (#434) — a per-call line would write one
/// row per turn. The reason itself is carried in the turn's recall context by
/// `jack-sage`'s `render_warm`/`dispatch`, so this notice only has to make the state known.
///
/// The stderr half is skipped once the TUI owns the screen, for the same measured reason
/// [`crate::sage_node`]'s tier lines are: a line written after the grab lands on the composer row
/// and overwrites what the user is typing. There the turn-context warning is the visible channel.
fn announce_recall_degraded(note: Option<&str>, mode: &str) {
    let Some(reason) = note else {
        return;
    };
    let mode = if mode.is_empty() {
        "unknown lane"
    } else {
        mode
    };
    // #708 layer 3: this is the `recall-path` cause, so it is raised through the ONE watch rather
    // than a private latch — otherwise a degraded recall and a degraded embedder could each print
    // their own first line and the "once per cause" rule would hold twice over. The evidence keeps
    // #603's point (an empty result here does NOT mean the store is empty), because that is the
    // misreading the line exists to prevent.
    crate::vitals::warn_cause(
        crate::vitals::Cause::RecallDegraded,
        &format!(
            "recall is answering via {mode} without its semantic tier, so an empty result does \
             NOT mean the store is empty. Reason: {reason}"
        ),
    );
}

/// The **memory tier** switch (#697), `on` | `off`, **default `on`**.
///
/// The tier's problem is the shape of its failure, not its absence: in a container with no
/// `sage-gui`, the armed adapter attempted a recall every round and logged
/// `jack-sage-decisions: recall broken (…)` once per turn — 1,296 lines over 41 trials. A launch
/// that deliberately runs without memory could not say so, so an INTENTIONALLY absent tier was
/// indistinguishable from a broken one (#322 in reverse).
///
/// `off` therefore means **no refresh is attempted at all**: the arming sites ask
/// [`decision_tier`] once, receive `None`, and never call `with_decision_tier`. `on` is the
/// pre-#697 behaviour, byte for byte.
///
/// Env-only on purpose: the issue family's precedent (#405) ruled a settings key out. `JACK_SAGE_MEMORY_GATE`
/// is NOT this switch — it controls SAGE's managed local judge, and setting it off leaves the
/// recall exactly as doomed as before (the TB2 adapter did that and the refreshes still ran).
///
/// **Ungated on purpose**, unlike `SageDecisionRecall` and `memory_tier_notice`, which are gated
/// with their launch-only callers: the switch is read by the UNGATED
/// [`SageSurface::memory_tier_is_served`] (itself called from `dump.rs`, which every build
/// compiles), so gating it here would fail a default-feature build outright.
pub(crate) const MEMORY_TIER_ENV: &str = "JACK_SAGE_MEMORY_TIER";

/// Whether the memory tier is armed (#697).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryTier {
    /// Default: the tier arms exactly as it did before #697.
    On,
    /// `JACK_SAGE_MEMORY_TIER=off`: nothing armed, nothing attempted, said once at launch.
    Off,
}

impl MemoryTier {
    /// The switch as the current process resolves it, read once per call site.
    pub(crate) fn from_env() -> Self {
        resolve_memory_tier(std::env::var(MEMORY_TIER_ENV).ok().as_deref()).0
    }
}

/// Resolve the switch from its raw env value: the arm, plus the line to say about it (if any).
///
/// Pure, so the rule is a test rather than something only a launch can exercise — the same shape
/// as `recall_dedupe_enabled_from` in `jack-sage`.
///
/// Only an explicit `off` disables anything; an unset variable, an explicit `on`, and an
/// UNREADABLE value are all the default `on`. A typo must never silently switch a whole tier off:
/// `crate::sage` mirrors `parse_judge_mode`'s reasoning (`crates/jack-dynmem/src/judge.rs`) — "an
/// unreadable mode never silently disables" — because the failure of a typo in the *disabling*
/// direction is invisible, while the failure in the *enabling* direction is one recoverable line.
pub(crate) fn resolve_memory_tier(raw: Option<&str>) -> (MemoryTier, Option<String>) {
    let Some(value) = raw else {
        return (MemoryTier::On, None);
    };
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return (
            MemoryTier::Off,
            // One line, at launch, with the reason (#322): an absent tier must never look broken,
            // and a broken one must never look empty. Silence was the defect.
            Some(format!(
                "memory tier: OFF — {MEMORY_TIER_ENV}=off, stated by the operator, so this \
                 session attempts NO SAGE recall: there is no decisions tier and no \
                 `recall broken` line, and the prompt carries no memory-tier section. The call \
                 does not fail; the tier is simply not there. Unset {MEMORY_TIER_ENV} or set it \
                 to `on` to restore it."
            )),
        );
    }
    if trimmed.eq_ignore_ascii_case("on") {
        return (MemoryTier::On, None);
    }
    (
        MemoryTier::On,
        Some(format!(
            "warning: {MEMORY_TIER_ENV}=`{value}` is not a value this build reads (accepted: \
             `on`, `off`), so the memory tier stays ON. A switch that cannot be read must never \
             silently remove a tier; set {MEMORY_TIER_ENV}=off if that is what you meant."
        )),
    )
}

/// The launch line for the memory tier (#697): the `off` statement, or the unreadable-value
/// warning, or `None` on the unchanged default.
///
/// Both launches print this at the same moment they announce a withheld tool (#680), so an absent
/// tier is as visible as an absent backend.
#[cfg(any(feature = "live-transport", feature = "tui"))]
pub(crate) fn memory_tier_notice() -> Option<String> {
    resolve_memory_tier(std::env::var(MEMORY_TIER_ENV).ok().as_deref()).1
}

/// Why every SAGE call answers nothing on a `JACK_MEMORY=off` session (#726).
///
/// Deliberately NOT the wording of a breakage: the operator asked for no memory, so a tool that
/// says "unreachable" or "broken" would be reporting a fault that does not exist. It names the
/// switch, says the tier is absent by request, and says how to restore it — the same three things
/// the launch line says, in the shorter form a tool result has room for.
pub(crate) fn memory_off_reason() -> String {
    format!(
        "memory is OFF by request ({}=off): this session has no SAGE node and makes no SAGE \
         recall or write. Jack's own task board still answers. Set {}=managed (or remote) to \
         restore it.",
        jack_config::MEMORY_KEYS[0],
        jack_config::MEMORY_KEYS[0]
    )
}

/// Why a `JACK_MEMORY=remote` session refuses the MANAGED node (#726).
///
/// `remote` authorises exactly one node — the one `JACK_SAGE_URL` names — and forbids provisioning
/// locally. Any caller that reached `sage_node::ensure` under this arm is asking Jack to start its
/// own node, which the arm forbids; the text says which switch produced that, so the refusal is
/// never read as a broken install.
pub(crate) fn remote_forbids_managed_reason() -> String {
    format!(
        "memory is REMOTE by request ({}=remote): this session never starts or provisions a \
         managed SAGE node or judge. Point JACK_SAGE_URL at the remote node, or set \
         {}=managed to let Jack run its own.",
        jack_config::MEMORY_KEYS[0],
        jack_config::MEMORY_KEYS[0]
    )
}

/// Why a `JACK_MEMORY=remote` session with no `JACK_SAGE_URL` cannot reach memory (#726).
///
/// The arm authorises a remote node and forbids a local one, so the missing half is the URL — not
/// an unreachable node. Starting the managed node here would silently contradict the switch, which
/// is exactly what this issue exists to stop.
pub(crate) fn remote_without_url_reason() -> String {
    format!(
        "memory is REMOTE by request ({}=remote) but JACK_SAGE_URL is unset, so there is no node \
         to use and this session will not start or provision one. Set JACK_SAGE_URL to the \
         remote SAGE node's address, or set {}=managed to run Jack's own node.",
        jack_config::MEMORY_KEYS[0],
        jack_config::MEMORY_KEYS[0]
    )
}

/// The ONE decision on whether the cross-session decisions tier is armed (#697) — made here so
/// `turn.rs` and `interactive.rs` cannot disagree.
///
/// `None` is a session with no memory tier: no adapter, so no `jack-sage-decisions` thread and no
/// wire call. The rejected alternative was an always-armed adapter that returns empty when the
/// switch is off — that leaves a tier-shaped object behind, and the very first thing anyone would
/// ask of it is "did it break or is it off?".
#[cfg(any(feature = "live-transport", feature = "tui"))]
pub(crate) fn decision_tier_for(
    surface: SageSurface,
    tier: MemoryTier,
) -> Option<Box<dyn jack_dynmem::RecallDeps + Send + Sync>> {
    (tier == MemoryTier::On).then(|| {
        Box::new(SageDecisionRecall::new(surface)) as Box<dyn jack_dynmem::RecallDeps + Send + Sync>
    })
}

/// [`decision_tier_for`] over the process switch — the call both launchers make, once, at start.
#[cfg(feature = "live-transport")]
pub(crate) fn decision_tier(
    surface: SageSurface,
) -> Option<Box<dyn jack_dynmem::RecallDeps + Send + Sync>> {
    decision_tier_for(surface, MemoryTier::from_env())
}

/// The model-facing record tool name, verbatim from `conformance/fixtures/tools/tools.json`.
pub(crate) const REMEMBER_FACT_NAME: &str = "remember_fact";

/// The `remember_fact` description, verbatim from `conformance/fixtures/tools/tools.json`.
///
/// This crate's tools sat outside every arm of `ops/tool-descriptions-gate.py`, so the text was
/// correct but unguarded: nothing stopped it drifting back into a one-liner (#304). It ships as a
/// captured file like the `jack-core` descriptions, and the gate's `check_verbatim` arm
/// (`CLI_ADOPTED` in `ops/tool-descriptions-gate.py`) holds it to the capture byte for byte.
pub(crate) const REMEMBER_FACT_DESCRIPTION: &str = include_str!("descriptions/remember_fact.txt");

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

/// The `remember_fact` schema used **only** when the REPLACES arm (`JACK_SAGE_REPLACES`, #456) is
/// on: the captured schema plus the two optional supersession fields. With the flag off the
/// tool advertises `REMEMBER_FACT_SCHEMA` byte for byte, so the default model surface is
/// unchanged.
const REMEMBER_FACT_SCHEMA_REPLACES: &str = r#"{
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
    "replaces_memory_id": {
      "description": "Optional. The `memory_id` of an existing memory this fact corrects or replaces. After the new fact commits, the named record is challenged so the node deprecates it; the replacement is realised only when the node reports it deprecated.",
      "type": "string"
    },
    "replacement_reason": {
      "description": "Optional. An audit note describing why the named memory is being replaced.",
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

/// The `remember_fact` schema for the effective arm. Off is the captured schema unchanged.
pub(crate) fn remember_fact_schema(replaces: bool) -> Value {
    let text = if replaces {
        REMEMBER_FACT_SCHEMA_REPLACES
    } else {
        REMEMBER_FACT_SCHEMA
    };
    serde_json::from_str(text).expect("remember_fact schema is valid JSON")
}

/// Read the optional replacement fields from a `remember_fact` input (#456).
///
/// Returns `(replaces_memory_id, replacement_reason)`. With the arm off both are `None` whatever
/// the input carries, so the default request is unchanged. With it on, an id must be non-empty
/// (a blank id names nothing and is refused rather than serialised as a no-op); the reason is
/// optional and a blank reason is omitted.
pub(crate) fn replacement_fields(
    input: &Value,
    replaces: bool,
) -> Result<(Option<String>, Option<String>), &'static str> {
    if !replaces {
        return Ok((None, None));
    }
    let old_id = match input.get("replaces_memory_id").and_then(Value::as_str) {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                return Err("`replaces_memory_id` must be a non-empty memory id");
            }
            Some(value.to_string())
        }
        None => None,
    };
    let reason = input
        .get("replacement_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string);
    Ok((old_id, reason))
}

/// #919: did the model **ground** this `remember_fact` call in something it read or ran?
///
/// Read off the input, NOT off [`evidence_body`]: the evidence arm (`JACK_SAGE_EVIDENCE`) is
/// default-OFF, so keying grounding to the body would mark nothing whenever the arm is off and the
/// unverified-turn keep would be dead by default — the very loss the issue reports. The two answer
/// different questions: the body is what gets *uploaded*, this is what the turn may *keep*.
///
/// Either cited field counts: `source` names a path the model read, `evidence` the check that
/// passed. A blank or whitespace-only value is not a citation.
///
/// This is a citation test, not a content test: it says the model *named* a source, not that the
/// source proves the sentence. A fact with neither field was simply asserted, and `false` is the
/// honest answer for it.
fn cited_grounding(input: &Value) -> bool {
    ["evidence", "source"].iter().any(|key| {
        input
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    })
}

/// Compose the evidence body for a `remember_fact` call (#457).
///
/// Returns `None` when the arm is off — the model-facing `evidence`/`source` fields then stay
/// **held** (advertised, never forwarded), which is the pre-#457 wire. With the arm on, `evidence`
/// and the text at `source` are combined into one body for `POST /v1/memory/evidence`; the
/// node-assigned id is carried on the submit it backs.
///
/// A `source` that cannot be read is a **caller error**, not a silent omission: writing the fact
/// with no evidence would report a grounding guarantee the write did not have.
///
/// # Errors
///
/// The reason as a `String` when `source` names a path that cannot be read.
pub(crate) fn evidence_body(input: &Value, enabled: bool) -> Result<Option<String>, String> {
    if !enabled {
        return Ok(None);
    }
    let mut parts = Vec::new();
    if let Some(text) = input
        .get("evidence")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        parts.push(format!("How established: {text}"));
    }
    if let Some(path) = input
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        // Check the size BEFORE reading: a `source` naming a huge file (or a device) would
        // otherwise be read into memory in full before the node's cap could refuse it.
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("`source` could not be read ({path}): {e}"))?;
        if !meta.is_file() {
            return Err(format!(
                "`source` ({path}) is not a regular file; refusing to read it as evidence"
            ));
        }
        if meta.len() > jack_sage::MAX_EVIDENCE_BYTES as u64 {
            return Err(format!(
                "`source` ({path}) is {} bytes, over the {}-byte evidence cap; refusing rather \
                 than uploading a truncated source",
                meta.len(),
                jack_sage::MAX_EVIDENCE_BYTES
            ));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("`source` could not be read ({path}): {e}"))?;
        parts.push(format!("Source ({path}):\n{text}"));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts.join("\n\n")))
}

/// The `sage_backlog` description (#415: an authored usage guide).
///
/// This tool has no entry in `conformance/fixtures/tools/tools.json`, so the capture arm of
/// `ops/tool-descriptions-gate.py` cannot hold it. That absence is recorded here and in
/// `docs/provenance/tools.md`; the text is pinned by the `sage.rs` tests below.
pub(crate) const SAGE_BACKLOG_DESCRIPTION: &str = concat!(
    "List Jack's task board (a local store, not SAGE memory): the OPEN tasks, one line per task ",
    "with its status, content and id. Use it at the start of work to pick up what you have been ",
    "assigned, and before creating a task so you advance an existing one instead of duplicating ",
    "it. Do not use it as a general memory search — use sage_recall for that. An empty board ",
    "means no open tasks; it is not a failure."
);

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

/// The `sage_task` description (#415: an authored usage guide; no capture — see
/// `SAGE_BACKLOG_DESCRIPTION` for the recorded decision and the pin).
pub(crate) const SAGE_TASK_DESCRIPTION: &str = concat!(
    "Create or update a task on Jack's local task board (tasks are never SAGE memories). Omit ",
    "`memory_id` to create (give an `idempotency_key` to make creation permanent-idempotent); ",
    "pass `memory_id` to advance an existing task's `status`. The result reports the task id and ",
    "its new status. Use it for a unit of work that outlives this turn: record it as `planned`, ",
    "move it to `in_progress` when you start, and `done` when it lands. Do not use it for ",
    "ephemeral in-turn steps (track those with the todo list), and never to delete work — a task ",
    "is dropped by moving it to `dropped`, not removed. Read the board back with sage_backlog, ",
    "and close the task with a fitness note via sage_reflect."
);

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

/// The `sage_reflect` description (#415: an authored usage guide; no capture — see
/// `SAGE_BACKLOG_DESCRIPTION` for the recorded decision and the pin).
pub(crate) const SAGE_REFLECT_DESCRIPTION: &str = concat!(
    "Record a per-task fitness reflection after a task: what went right (`dos`) and wrong ",
    "(`donts`), under one `task_summary`. Each half must be ONE STRING — the node stores it as a ",
    "separate memory and silently drops any other shape, and the node's validators may reject a ",
    "part (the result then names the part and why; a duplicate is skipped benignly, a rejected ",
    "part is never written). Use it right after you finish or abandon a task, so the next attempt ",
    "on similar work starts from what worked and avoids what did not. Do not use it mid-task, as ",
    "a substitute for a sage_task status update, or for one-off chatter — a reflection is the ",
    "closing half of a task, not a progress log."
);

/// The `sage_reflect` input schema (spec §4). #461 pinned both halves to `string`: the observed
/// node takes one string per half and drops any other shape in silence, so an unconstrained
/// schema would invite a shape that is accepted here and discarded there.
const SAGE_REFLECT_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "task_summary": { "description": "Summary of the task just completed.", "type": "string" },
    "dos": { "description": "What went right (one string; the node drops any other shape).", "type": "string" },
    "donts": { "description": "What went wrong (one string; the node drops any other shape).", "type": "string" },
    "domain": { "description": "Domain tag.", "type": "string" }
  },
  "required": ["task_summary"],
  "type": "object"
}"#;

/// The `sage_turn` description (#415: an authored usage guide; no capture — see
/// `SAGE_BACKLOG_DESCRIPTION` for the recorded decision and the pin).
pub(crate) const SAGE_TURN_DESCRIPTION: &str = concat!(
    "Run the SAGE mid-turn cycle for a topic: recall what is known about it and, when an ",
    "`observation` is given, store that observation alongside the recall; the result names the ",
    "topic it recorded. Use it at the start of a turn when you need both a read and a write in ",
    "one call — the topic frames the recall, the observation captures what this turn just ",
    "learned. Do not use it when you only need to read (use sage_recall) or only need to record ",
    "a durable fact (use remember_fact); and the write half needs a node that serves the turn ",
    "route — when it does not, the call reports the failure rather than silently dropping the ",
    "observation."
);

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

/// The `sage_recall` description (#322 point 1; #415 turns it into a full authored usage guide).
///
/// This is the observed recall tool name (spec §2.1), exposed to the main agent so it can read the
/// store without the absent kanban write RPC. Empty-vs-broken is preserved: "nothing matched" and
/// "the node could not be asked" are different results. There is no capture entry for it, so the
/// text is authored and pinned by the `sage.rs` tests below (see `SAGE_BACKLOG_DESCRIPTION`).
pub(crate) const SAGE_RECALL_DESCRIPTION: &str = concat!(
    "Recall memories from SAGE by semantic query. Returns the memory records the node ranks for ",
    "the query, plus the node's confidence floor and how many matches it withheld below that ",
    "floor. Use it before acting on a stated decision, constraint, or earlier finding, so you ",
    "build on what is already known instead of re-deriving it. Do not use it for in-turn state ",
    "you can see directly, or to read back a fact you staged this turn — staged writes commit ",
    "only at the turn end, so they are not recallable yet. A write the memory judge holds for ",
    "review is returned only from the held lane and only when it ranks among the top-K held rows, ",
    "never unconditionally, so its absence is not proof it was dropped: the recall reports how ",
    "many rows are held and `/review-queue` lists every one. A zero-result answer is a distinct ",
    "empty store; only a node that could not be asked is reported as an error."
);

/// The `sage_recall` input schema (spec §2.1).
const SAGE_RECALL_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "additionalProperties": false,
  "properties": {
    "query": { "description": "The semantic query.", "type": "string" },
    "top_k": { "description": "Max results to return.", "type": "integer" },
    "min_confidence": { "description": "Caller-side confidence floor.", "type": "number" },
    "domain": { "description": "Restrict to one domain tag.", "type": "string" },
    "scope": {
      "description": "Recall scope (default local).",
      "enum": ["local", "auto", "federated"],
      "type": "string"
    },
    "federated": { "description": "Also query connected SAGEs.", "type": "boolean" },
    "federate_chains": {
      "description": "Exact remote chain ids.",
      "items": { "type": "string" },
      "type": "array"
    }
  },
  "required": ["query"],
  "type": "object"
}"#;

/// The **offline** transport: the SAGE layer's client-side behaviour only, with no wired node.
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
                    "SAGE node not configured: set JACK_SAGE_URL (and an agent key) to point Jack \
                     at its own external node, or pass --sage-response for an offline envelope"
                        .into(),
                )),
            },
            other => Err(SageError::Transport(format!(
                "SAGE tool `{other}` is not wired on the offline staging transport"
            ))),
        }
    }
}

// #436 (operator ruling, 2026-11-02) supersedes #185 for **tasks**: Jack keeps them in its own
// persisted store, never in SAGE memory, so SAGE's managed judge never sees them. The task tools
// are intercepted below and answered locally in every transport mode EXCEPT `Refused` — a
// configured-but-unowned `JACK_SAGE_URL` must still fail loudly, not read the local board as if
// that node had answered (#207 CASE B); only recall and the two uncaptured write tools still
// depend on the node.

/// The transport selected for a CLI run: the offline staging surface, the live SAGE wire, or a
/// loud configuration failure (the node is configured but no agent key is readable — #106).
///
/// #436: `tasks` is Jack's authoritative local task store. `sage_backlog`/`sage_task` are served
/// from it before [`TransportMode`] is consulted, so an absent brain can never hide the board —
/// except under [`TransportMode::Refused`], where the explicit node was refused and the local board
/// must not stand in for it.
#[derive(Debug, Clone)]
struct CliTransport {
    /// **#885** — behind a lock so the mode can be PROMOTED in place, not only retargeted.
    ///
    /// The defect: the launch withholds the node-backed memory tools when no node is live at that
    /// instant (#680, [`crate::surface::unavailable_backends`]) and nothing ever lifted it, because
    /// [`Self::retarget_live`] moves only a wire that is *already* live — a staging, broken or
    /// refused transport has no dial target and was left alone for the rest of the session.
    ///
    /// A node that comes up later needs the transition of its own ([`Self::promote_live`]), which
    /// only a mutable mode can carry. `Arc` puts every clone — the surface is cloned into each SAGE
    /// tool and into the memory capture — on ONE mode, so a promotion moves the whole session
    /// rather than one copy of it, exactly as the #733 swap lock does for the wire.
    mode: Arc<std::sync::RwLock<TransportMode>>,
    tasks: Arc<jack_tasks::LocalTaskStore>,
}

/// The node-facing mode of a [`CliTransport`].
#[derive(Debug, Clone)]
enum TransportMode {
    /// Offline: record stages locally; recall is broken unless a canned response was supplied.
    Staging(StagingTransport),
    /// The live, signed SAGE wire (`sage-recall-wire.json`). Boxed because the wire config is
    /// large relative to the other variants.
    ///
    /// #733: behind a lock so a re-attach can **retarget** it in place. A managed node that is
    /// restarted comes back on a new port while this process keeps running; without this the wire
    /// kept dialing the dead address for the rest of the session. `Arc` also makes every clone
    /// share the one wire (the stage buffer and the write fence already expected that), so a
    /// re-attach moves the whole session rather than one copy of it.
    Live(Arc<std::sync::RwLock<Box<HttpSageTransport>>>),
    /// Configuration failed before any call could succeed; every call carries the reason.
    Broken(SageError),
    /// The node named by the explicit `JACK_SAGE_URL` opt-in is **not provably Jack's own**, so the
    /// whole surface is refused. Distinct from [`TransportMode::Broken`] on purpose: a generic
    /// broken node still serves Jack's own local task board (#436), but a refused *configuration*
    /// must not be papered over by that board — the operator named a brain and would otherwise be
    /// shown rows from a different store, the silent-dead-path class the #207 gate (CASE B) exists
    /// to catch. Every tool call, including the locally-served task tools, carries the refusal.
    Refused(SageError),
}

impl TransportMode {
    /// Build the live arm around a wire, behind the #733 swap lock.
    fn live(wire: HttpSageTransport) -> Self {
        Self::Live(Arc::new(std::sync::RwLock::new(Box::new(wire))))
    }
}

impl CliTransport {
    fn new(mode: TransportMode) -> Self {
        Self::with_store(mode, Arc::new(jack_tasks::LocalTaskStore::from_env()))
    }

    fn with_store(mode: TransportMode, tasks: Arc<jack_tasks::LocalTaskStore>) -> Self {
        Self {
            mode: Arc::new(std::sync::RwLock::new(mode)),
            tasks,
        }
    }

    /// The current mode. Callers hold the read guard for the value's whole use, so a promotion
    /// lands between calls, never inside one.
    fn mode(&self) -> std::sync::RwLockReadGuard<'_, TransportMode> {
        self.mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether this transport can reach a node (used by the `--sage-board` honesty probe).
    fn is_live(&self) -> bool {
        matches!(*self.mode(), TransportMode::Live(_))
    }

    /// **#733** — point the live wire at Jack's own node on a new address, in place.
    ///
    /// Returns `true` only when this transport HAD a live wire to move. A staging, broken or
    /// refused transport is left alone: those modes carry a reason, not a dial target, and moving
    /// one would paper over a refusal the operator needs to see (#207 CASE B).
    fn retarget_live(&self, url: &str) -> bool {
        let TransportMode::Live(wire) = &*self.mode() else {
            return false;
        };
        let mut guard = wire
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retarget(url);
        true
    }

    /// **#885** — become live on `url`. `Ok` only when this call did it, so a caller can tell a
    /// promotion from an already-live transport (which it must not announce twice).
    ///
    /// `url` must already be Jack's OWN node: the ownership test is the caller's
    /// ([`crate::sage_node::reprobe_owned_url`] answers from the sentinel), exactly as at startup.
    /// A wire that cannot be built leaves the transport on its reason — the staging/broken mode is
    /// what tells the tools apart from a working node, so it must not be replaced by a wire that
    /// cannot answer.
    #[cfg(feature = "live-transport")]
    fn promote_live(&self, url: &str) -> Result<(), SageError> {
        if self.is_live() {
            return Ok(());
        }
        std::env::set_var("JACK_SAGE_URL", url);
        SageSurface::ensure_key();
        let Some(live) = HttpSageTransport::from_env()? else {
            return Err(SageError::Transport(format!(
                "the memory node at {url} answered a probe but would not build a transport"
            )));
        };
        let live = live.enable_write_audit(jack_provider::debug::enabled());
        // #125: an earlier session may have left held writes spooled. Drain them
        // now, spawned, so a session that never writes again cannot strand them
        // and this turn never waits on the node.
        live.spawn_startup_drain();
        let live = SageSurface::with_replaces_decider(live);
        SageSurface::enroll(&live, sage_role().as_deref());
        self.promote_onto(live);
        Ok(())
    }

    /// Swap the mode to `Live` over an already-built wire. Split from [`Self::promote_live`] so a
    /// test can pin the swap without an environment or a node.
    #[cfg(feature = "live-transport")]
    fn promote_onto(&self, live: HttpSageTransport) {
        *self
            .mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = TransportMode::live(live);
    }

    /// Jack's local task store (the harness's task-tier writes land here, #436).
    #[cfg(feature = "live-transport")]
    fn task_store(&self) -> &jack_tasks::LocalTaskStore {
        &self.tasks
    }

    /// The node base URL, when this transport is live (#448's review-queue read).
    ///
    /// Read through the #733 lock, so a re-attach is visible to this accessor the moment it lands
    /// rather than describing the address the session started on.
    #[cfg(feature = "live-transport")]
    fn node_endpoint(&self) -> Option<String> {
        match &*self.mode() {
            TransportMode::Live(t) => Some(
                t.read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .endpoint()
                    .to_string(),
            ),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                None
            }
        }
    }

    /// Run `f` against the live wire, when this transport has one (#695 part B, #733).
    ///
    /// `None` on every non-live mode: an outcome report is a signed write addressed to one specific
    /// node, so a staging, broken or refused transport has nowhere to send it. The read guard is
    /// held for the duration of `f` — every caller is a single short call, and holding it is what
    /// makes a retarget wait for the call in flight rather than yank the address from under it.
    #[cfg(feature = "live-transport")]
    fn live<T>(&self, f: impl FnOnce(&HttpSageTransport) -> T) -> Option<T> {
        match &*self.mode() {
            TransportMode::Live(t) => Some(f(t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref())),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                None
            }
        }
    }

    /// The contents this turn staged, read **before** the commit drains them (#448).
    #[cfg(feature = "live-transport")]
    fn staged_contents(&self) -> Vec<String> {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .staged_contents(),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Vec::new()
            }
        }
    }

    /// `sage_backlog` (#436): the board read, from the local store.
    fn local_backlog(&self, input: &Value) -> Result<Value, SageError> {
        let request: BacklogRequest =
            serde_json::from_value(input.clone()).map_err(|err| SageError::Malformed {
                tool: "sage_backlog".into(),
                detail: err.to_string(),
            })?;
        let rows = self
            .tasks
            .list(request.domain.as_deref(), request.limit, request.offset)
            .map_err(|err| SageError::Store(err.to_string()))?;
        Ok(Value::Array(rows))
    }

    /// `sage_task` (#436): a create or a status advance, against the local store.
    fn local_task(&self, input: &Value) -> Result<Value, SageError> {
        let request: TaskRequest =
            serde_json::from_value(input.clone()).map_err(|err| SageError::Malformed {
                tool: "sage_task".into(),
                detail: err.to_string(),
            })?;
        match (request.memory_id.as_deref(), request.status) {
            (Some(memory_id), Some(status)) => self
                .tasks
                .advance(memory_id, task_status_word(status))
                .map_err(|err| match err.kind() {
                    std::io::ErrorKind::NotFound => SageError::Rejected {
                        tool: "sage_task".into(),
                        detail: err.to_string(),
                    },
                    _ => SageError::Store(err.to_string()),
                }),
            (Some(_), None) => Err(SageError::Malformed {
                tool: "sage_task".into(),
                detail: "`memory_id` given without `status`; pass the status to advance".into(),
            }),
            (None, _) => {
                let content = request
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|content| !content.is_empty())
                    .ok_or_else(|| SageError::Malformed {
                        tool: "sage_task".into(),
                        detail: "`content` is required to create a task".into(),
                    })?;
                self.tasks
                    .create(
                        content,
                        request.domain.as_deref(),
                        request.idempotency_key.as_deref(),
                    )
                    .map_err(|err| match err.kind() {
                        std::io::ErrorKind::InvalidInput => SageError::Malformed {
                            tool: "sage_task".into(),
                            detail: err.to_string(),
                        },
                        _ => SageError::Store(err.to_string()),
                    })
            }
        }
    }
}

/// The wire word for a task status (the four observed words).
fn task_status_word(status: jack_sage::TaskStatus) -> &'static str {
    use jack_sage::TaskStatus;
    match status {
        TaskStatus::Planned => "planned",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Done => "done",
        TaskStatus::Dropped => "dropped",
    }
}

impl SageTransport for CliTransport {
    fn commit_remember(&self, request: &RememberRequest) -> Result<(), SageError> {
        // §13.8: only the live wire has a commit route. Offline staging has nothing to commit,
        // and the capture seam is armed only over a live surface, so this is unreachable there.
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_remember(request),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Err(SageError::Transport(
                    "this session has no live SAGE node; the record cannot be committed".into(),
                ))
            }
        }
    }

    fn commit_staged(&self) -> Result<jack_sage::StagedCommit, SageError> {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_staged(),
            // #364/#494: off the live wire nothing is submitted, so nothing landed — and the
            // caller must not read a zero as "stored". `finish_tool_run` refuses this case.
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Ok(jack_sage::StagedCommit::default())
            }
        }
    }

    /// #497: the turn-end commit goes to the durable outbox, so the turn does not wait on the
    /// node. Only the live wire has an outbox; off it, nothing is queued and nothing landed.
    fn queue_staged(&self) -> Result<jack_sage::StagedCommit, SageError> {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .queue_staged(),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Ok(jack_sage::StagedCommit::default())
            }
        }
    }

    /// #871: pure memory; the live wire is the only mode with a staging buffer.
    fn take_staged(&self) -> Vec<RememberRequest> {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_staged(),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Vec::new()
            }
        }
    }

    /// #871: DISK FIRST, on the turn thread. Local writes only — after this nothing is lost.
    fn spool_taken_staged(&self, pending: &[RememberRequest]) -> (usize, Vec<RememberRequest>) {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .spool_taken_staged(pending),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                (0, pending.to_vec())
            }
        }
    }

    /// #871: submit what the outbox could not carry — network, so the detached thread's half.
    fn submit_unspooled(&self, unspooled: &[RememberRequest]) -> jack_sage::DrainTally {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .submit_unspooled(unspooled),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                jack_sage::DrainTally::default()
            }
        }
    }

    fn drop_staged(&self) -> usize {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drop_staged(),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => 0,
        }
    }

    /// #919: the unverified turn end. Off the live wire nothing lands, so every staged record —
    /// grounded or not — is reported dropped, the same way [`Self::drop_staged`] reports zero.
    fn commit_grounded_staged(&self) -> Result<jack_sage::StagedCommit, SageError> {
        match &*self.mode() {
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_grounded_staged(),
            TransportMode::Staging(_) | TransportMode::Broken(_) | TransportMode::Refused(_) => {
                Ok(jack_sage::StagedCommit::default())
            }
        }
    }

    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        // The ONE mode where the local board must not answer (#207 CASE B): the operator named an
        // unowned `JACK_SAGE_URL`, so every tool — including the locally-served task tools — must
        // carry that refusal. Serving the local rows here would present Jack's own board as if the
        // configured node had answered. See [`TransportMode::Refused`].
        if let TransportMode::Refused(err) = &*self.mode() {
            return Err(err.clone());
        }
        // #436: the task board is Jack's OWN, so both task tools are answered here — in every
        // other mode, including `Broken`. They never reach the node and never enter SAGE memory.
        match tool {
            "sage_backlog" => return self.local_backlog(input),
            "sage_task" => return self.local_task(input),
            _ => {}
        }
        match &*self.mode() {
            TransportMode::Staging(t) => t.call(tool, input),
            // #733: the read guard is held for the call, so a concurrent re-attach waits for it
            // rather than swapping the address out from under a request already on the wire.
            TransportMode::Live(t) => t
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .call(tool, input),
            TransportMode::Broken(err) => {
                // Record staging is client-side and node-independent (M0 capture): a missing key
                // must not turn a stage into an error. Recall, however, must name the failure.
                if tool == "sage_remember" {
                    StagingTransport::default().call(tool, input)
                } else {
                    Err(err.clone())
                }
            }
            // Unreachable: the early return above rejects every call in this mode. Kept so the
            // match stays total (and future-proof if that early return is ever narrowed).
            TransportMode::Refused(err) => Err(err.clone()),
        }
    }
}

/// The SAGE surface: one [`HookedSage`] client over a [`CliTransport`].
#[derive(Debug, Clone)]
pub(crate) struct SageSurface {
    sage: HookedSage<CliTransport>,
    /// #690: this turn's answered recalls, keyed on the request that produced them. Shared across
    /// the `Clone`s (the tool set and the decisions tier each hold one) so the saving is real, and
    /// cleared by [`SageSurface::begin_turn`] so no answer outlives the turn that paid for it.
    recall_cache: Arc<RecallCache>,
    /// Whether the dedupe arm is on. Resolved once from `JACK_SAGE_RECALL_DEDUPE` at construction
    /// (default OFF), so the arm is a per-surface fact rather than a per-call env read, and a test
    /// can force either arm without racing the process environment.
    dedupe: bool,
    /// **#733**: how long to wait before the next managed-node re-probe, and which side of the
    /// transition was last reported. Shared across `Clone`s for the same reason `recall_cache` is:
    /// every clone hands calls to the same wire, so they must share one backoff.
    reattach: Arc<ReattachState>,
    /// **#885** — the earliest instant at which a promote probe may run, and whether the promotion
    /// was already reported. A probe is a connect attempt, so it is on the same kind of backoff as
    /// the re-attach (#733) rather than on every turn.
    ///
    /// Gated with `promote_if_possible`, its only reader: a default build compiles neither and
    /// clippy runs `-D warnings`.
    #[cfg(feature = "live-transport")]
    promote: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    /// Whether the promote probe has ever found nothing. Starts `false` so the FIRST turn probes
    /// immediately: the common shape is a node that was merely slow to start, and the launch has
    /// already paid one failed check for it.
    #[cfg(feature = "live-transport")]
    promote_failed: Arc<std::sync::atomic::AtomicBool>,
    /// **#871** — the session's one ordered commit thread. Shared across `Clone`s because the
    /// order it keeps is *between turns*: a per-clone worker would lose it.
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    commit_worker: Arc<CommitWorker>,
    /// **#928** — the outcome of the last detached commit, set when the worker reports it.
    ///
    /// The turn is answered before the outcome exists, so it cannot be read off the [`TurnCommit`]
    /// any more. Shared across `Clone`s for the same reason the worker is.
    #[cfg(feature = "live-transport")]
    last_commit: Arc<std::sync::Mutex<Option<CommitOutcome>>>,
}

/// What a detached commit achieved (#928), for a caller that arrived after the turn was answered.
#[cfg(feature = "live-transport")]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CommitOutcome {
    /// Records the node took and that are durable.
    pub committed: usize,
    /// Records the node holds `proposed`, plus the node's own verdicts for them.
    pub held: usize,
    pub held_verdicts: Vec<String>,
    /// Records that did not land.
    pub failed: usize,
}

/// **#871** — the session-scoped commit thread: a queue, and the handle used to join it at exit.
///
/// One thread for the session rather than one per turn, because two of the rows need exactly that:
/// two turns keep their commit ORDER, and the exit can WAIT for the queue instead of racing the
/// process out from under it. The turn thread only takes the staged buffer (memory, no I/O) and
/// answers, so a turn never waits for a commit.
///
/// Started lazily on the first job, so a session that never commits pays no thread, and torn down
/// by [`SageSurface::join_commit_worker`], which drops the sender and joins.
#[derive(Debug, Default)]
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
struct CommitWorker {
    /// The queue's sender. `None` before the thread starts and again after the join drops it.
    tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<CommitJob>>>,
    /// The join handle, taken once at exit. `None` kept as the joined state.
    handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// One queued commit, run by the worker against a surface of its own.
type CommitJob = Box<dyn FnOnce(&SageSurface) + Send>;

/// #968 p1: a domain walk as this surface answers it — no live wire at all (`None`), else the rows
/// and whether the walk reached the domain's end. Named because the bare tuple trips
/// `clippy::type_complexity`.
#[cfg(feature = "live-transport")]
type DomainWalk = Result<(Vec<(String, String)>, bool), SageError>;

/// **#733** — the backoff and reported-transition state for re-attaching a restarted node.
///
/// A managed node that is restarted (SIGTERM, then a respawn on a new port) leaves a running
/// session's wire dialing a dead address. Recall then falls back to the node's keyword-only lane,
/// and before #733 it stayed there for the rest of the session — 146 recalls over three lanes,
/// while a lane started after the restart recalled `via hybrid`.
///
/// The probe must not run on every recall: a recall happens many times per turn and each probe is
/// a connect attempt plus a sentinel read. So a failed probe doubles the wait up to
/// [`REATTACH_MAX`], and a successful re-attach resets it to [`REATTACH_BASE`]. The reported bit
/// makes the two transitions (`node lost`, `node re-attached`) fire once per transition rather
/// than once per recall, which is what makes them readable in a session log.
#[derive(Debug, Default)]
struct ReattachState {
    /// The earliest `Instant` at which the next probe may run. `None` means "no wait" — the
    /// pre-first-failure state, and the state after a successful re-attach.
    next_probe: std::sync::Mutex<Option<std::time::Instant>>,
    /// The current backoff step, in milliseconds. Doubles on each failed probe, capped.
    delay_ms: std::sync::Mutex<u64>,
    /// Whether the "node lost" line has been reported for the CURRENT outage, so a session with
    /// 146 degraded recalls says it once instead of 146 times.
    lost_reported: std::sync::atomic::AtomicBool,
}

/// #871: how long an exit waits for the commit worker, at most.
///
/// The remaining work is network, against a node that may be slow for minutes (23 records at ~44 s
/// was 1008 s). Every record is already on disk by then, so the bound covers the common fast case
/// — a queue that drains in milliseconds — and anything left is delivered by the next session's
/// retrier instead of being waited out.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
const EXIT_COMMIT_BOUND: std::time::Duration = std::time::Duration::from_secs(3);

/// How long a failed #885 promote probe waits before the next one. Not a doubling ladder: a turn
/// boundary is already minutes apart when a human is reading, and a lane's turns can be seconds
/// apart, which is the case this has to damp.
#[cfg(feature = "live-transport")]
const PROMOTE_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// The first re-probe wait after the node is found unreachable (#733).
const REATTACH_BASE: u64 = 1_000;
/// The longest wait between re-probes (#733): a node that stays down must cost one connect
/// attempt every half minute, not a storm of them.
const REATTACH_MAX: u64 = 30_000;

impl ReattachState {
    /// May a probe run right now? Called on the degrade path only.
    fn probe_due(&self) -> bool {
        let next = self
            .next_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match *next {
            Some(at) => std::time::Instant::now() >= at,
            // No wait recorded: the first failure after a healthy recall. The node was answering a
            // moment ago, so a restart is the likeliest cause and probing immediately is cheap and
            // usually right.
            None => true,
        }
    }

    /// Record that a probe found nothing, and push the next one out by the current backoff step.
    fn probe_failed(&self) {
        let mut delay = self
            .delay_ms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let wait = if *delay == 0 { REATTACH_BASE } else { *delay };
        *delay = (*delay * 2).clamp(REATTACH_BASE, REATTACH_MAX);
        let mut next = self
            .next_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *next = Some(std::time::Instant::now() + std::time::Duration::from_millis(wait));
    }

    /// Record a successful re-attach: the backoff goes back to [`REATTACH_BASE`] and the next
    /// failure probes immediately.
    fn reattached(&self) {
        *self
            .delay_ms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = REATTACH_BASE;
        *self
            .next_probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.lost_reported
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Report the "node lost" transition **once** for the current outage, returning `true` when
    /// this call is the one that reported it.
    fn report_lost(&self) -> bool {
        !self
            .lost_reported
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    }
}

/// #690: the turn-scoped memo behind the dedupe arm.
///
/// Keyed on the **whole** recall request (every field that can change the answer), so two requests
/// that differ in `top_k`, floor, domain, scope or federation can never share an entry. The map is
/// bounded because a runaway turn must not become a leak; on overflow it is cleared rather than
/// evicted one by one, which keeps the turn boundary the only thing that decides freshness.
#[derive(Debug, Default)]
struct RecallCache {
    answered: std::sync::Mutex<std::collections::HashMap<String, RecallOutcome>>,
}

/// The most requests one turn may memoise before the map is dropped wholesale.
const RECALL_CACHE_MAX: usize = 64;

impl RecallCache {
    /// The answer already bought for `key` this turn, if any.
    fn get(&self, key: &str) -> Option<RecallOutcome> {
        self.answered.lock().ok()?.get(key).cloned()
    }

    /// Remember `outcome` for `key`. A poisoned lock simply drops the entry.
    fn put(&self, key: String, outcome: &RecallOutcome) {
        if let Ok(mut map) = self.answered.lock() {
            if map.len() >= RECALL_CACHE_MAX {
                map.clear();
            }
            map.insert(key, outcome.clone());
        }
    }

    /// Forget every answer — the turn boundary.
    fn clear(&self) {
        if let Ok(mut map) = self.answered.lock() {
            map.clear();
        }
    }
}

/// #690: the cache-key tag for the mid-turn / decisions-tier lane. A distinct tag from the
/// tool lane, so the two can never read each other's entries even on the same text.
const MID_TURN: &str = "mid_turn";

/// #690: the cache-key tag for the model-facing `sage_recall` tool lane.
const RECALL_TOOL: &str = "tool";

/// #690: may `outcome` be memoised for the rest of the turn?
///
/// A **degraded** answer is deliberately never cached: `degradation_note()` means "the node could
/// not be asked", which is a fact about this moment rather than about the store, and replaying it
/// would hide a recovery on the very next step. Every other outcome — including `Empty` and
/// `Withheld` — is a real answer *about the store* and is safe to serve again within the turn.
fn recall_cacheable(outcome: &RecallOutcome) -> bool {
    outcome.degradation_note().is_none()
}

/// The ONE line [`SageSurface::enroll`] prints for a registration outcome, or `None` to stay
/// silent. Pure so the rule is a test rather than something only a live node can exercise.
///
/// #523: a pending enrollment is surfaced once and plainly — the node accepted the request but
/// the principal still awaits approval, so the first memory write would fail
/// `principal_pending_review`. The one exception is our OWN node's one-time pre-activation
/// window: the companion is deliberately not admitted until app-v24 activates, so a refusal
/// there is the expected wait, not an approval problem. `grace_active` is false for any node
/// this install did not initialize (no `bootstrap_at`), so a pending state there is never
/// swallowed by the grace arm.
fn enrollment_warning(
    outcome: &Result<jack_sage::Enrollment, SageError>,
    grace_active: bool,
    id: &str,
    name: &str,
) -> Option<String> {
    match outcome {
        Ok(jack_sage::Enrollment::Registered) => None,
        // #537: Root is decided BEFORE the grace arm. The grace window only ever existed to excuse
        // a not-yet-admitted companion on OUR OWN node, but "Root cannot register" is a STRUCTURAL
        // refusal of that very node — it does not clear when app-v24 activates. Reporting it as a
        // wait would send the operator to sit out a window that will end with the same refusal.
        Ok(jack_sage::Enrollment::RootIdentity) => Some(format!(
            "warning: SAGE identity {id} is this node's genesis admin (CEREBRUM Root), so the node \
             refused to register this lane as `{name}`: Root cannot be an ordinary agent. This is \
             PERMANENT for this node, not a transient error — retrying will not help. SAGE recall \
             and `sage_reflect`/`sage_turn` will be refused; the task board is local and keeps \
             working. Remedy: identity separation at NODE CREATION, leaving this key an ordinary \
             agent (see the node's own identity-file setting)."
        )),
        // #335: while OUR OWN freshly-initialized node climbs to app-v24 the companion is not
        // admitted yet. Report the one-time wait instead of an approval remedy (which is a
        // different, wrong fix).
        // #260: a name mismatch is decided BEFORE this arm for the same reason Root is. The grace
        // window excuses a companion that is not admitted YET; a mismatch is not a refusal at all
        // (the node accepted us) and it will not change when app-v24 activates, so reporting it as
        // a wait would both misdescribe it and bury the one fact the operator needs.
        _ if grace_active && !matches!(outcome, Ok(jack_sage::Enrollment::NameMismatch { .. })) => {
            Some(format!(
                "warning: {}",
                crate::sage_node::startup_grace_message()
            ))
        }
        Ok(jack_sage::Enrollment::PendingReview { detail }) => Some(format!(
            "warning: SAGE identity {id} is enrolled but PENDING APPROVAL ({}). Until it is \
             approved the node refuses memory writes (`principal_pending_review`). Remedy: \
             approve the agent's enrollment and assign its role and named profile.",
            detail.trim()
        )),
        // #260: the node ACCEPTED this lane but under a different name. `name` is write-once, so a
        // key that already holds one keeps it — this lane is not addressable as the name it was
        // launched with, and before this it was told nothing. Say it is accepted (not refused), and
        // name the discriminator that DOES apply: `agent_id`, never the name (#537 §2.3).
        Ok(jack_sage::Enrollment::NameMismatch {
            requested,
            registered,
        }) => Some(format!(
            "warning: SAGE identity {id} is enrolled as `{registered}`, NOT as `{requested}`. The \
             node accepted this lane — nothing was refused and memory writes work — but a signing \
             key's registration name is bound at first registration and cannot be changed, and one \
             key per user means every lane of this user shares it. So this lane is not addressable \
             as `{requested}`: lane records key off the agent id, never the name. This is PERMANENT \
             for this key, not a transient error — retrying will not change it."
        )),
        Ok(jack_sage::Enrollment::Rejected { status, detail }) => Some(format!(
            "warning: SAGE node refused enrollment for identity {id} (HTTP {status}): {}",
            detail.trim()
        )),
        Err(err) => Some(format!(
            "warning: SAGE enrollment for identity {id} did not complete: {err}"
        )),
    }
}

impl SageSurface {
    /// Build the surface over the **offline** staging transport. `recall_response` is the optional
    /// canned `sage_recall` node response (`--sage-response`), used only to make the
    /// empty-vs-broken distinction caller-observable without a live node.
    pub(crate) fn new(recall_response: Option<Value>) -> Self {
        let mut sage = HookedSage::new(CliTransport::new(TransportMode::Staging(
            StagingTransport { recall_response },
        )));
        // The role wiring (`JACK_SAGE_ROLE`, spec §6) is applied to outgoing requests.
        if let Some(role) = sage_role() {
            sage = sage.with_domain(role);
        }
        Self {
            sage,
            recall_cache: Arc::new(RecallCache::default()),
            dedupe: jack_sage::recall_dedupe_enabled(),
            // A staging surface has no live wire to move, so this is never used; it is spelled out
            // rather than defaulted so every initialiser names the #733 state it starts in.
            reattach: Arc::new(ReattachState::default()),
            #[cfg(feature = "live-transport")]
            promote: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(feature = "live-transport")]
            promote_failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            commit_worker: Arc::new(CommitWorker::default()),
            #[cfg(feature = "live-transport")]
            last_commit: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// **#428**: run the startup [`crate::sage_node::ensure`] pass ONCE per process.
    ///
    /// The placement/judge/rerank probe block lives inside `ensure()`, and every startup surface
    /// caller — `startup_notice`, `review_notice`/`review_client`, `session_surface`,
    /// `memory_tier_is_live` — built its own surface. When the startup overlap runs the notice
    /// collection on its own thread while the main thread builds the session surface, both read
    /// `JACK_SAGE_URL` before either has set it, both take the own-node path, and both run the
    /// whole probe block: the #428 debug log shows the owner block (entries #4-#14) immediately
    /// followed by the attacher block (#15-#25). A `OnceLock` makes the second caller wait for the
    /// first and share its answer (including a failure) instead of re-probing.
    ///
    /// Recovery paths that must be able to start a NEW node after a loss (`try_reattach` at the
    /// `#920` branch, `self_heal`) call [`crate::sage_node::ensure`] directly and are deliberately
    /// NOT memoised, and so is the `sage join` subcommand (a one-shot CLI path, not startup).
    fn ensure_node_once() -> Result<String, String> {
        static NODE: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
        NODE.get_or_init(crate::sage_node::ensure).clone()
    }

    /// Build the surface over the **live** SAGE wire when `JACK_SAGE_URL` is configured; otherwise
    /// use **Jack's own** SAGE node — attach if it is listening, else start it (#147) — and fall
    /// back to a loud broken surface when even that is unavailable.
    ///
    /// #207: the opt-in is Jack's OWN env name (`JACK_SAGE_URL`, via `jack_config::env_first_set`).
    /// `SAGE_API_URL` is **never** read — it is a name another agent's `.env.profile` exports for its
    /// own node, and a shared name let another tool's profile silently redirect Jack's brain
    /// (#153 class 2). And the ownership check runs on **every** path, including this explicit
    /// opt-in: a configured node we cannot prove is Jack's own is refused **loudly, naming the
    /// address**, never read silently.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] when a Jack-owned node is configured but the agent key is
    /// missing/invalid.
    pub(crate) fn from_env() -> Result<Self, SageError> {
        // #726: the memory switch decides whether there is a node at all. `off` answers BEFORE
        // anything is read, ensured or spawned: no `sage_node::ensure` (so no managed node, no
        // managed judge, no `install-ollama`), no key, no transport. The transport is `Broken` and
        // NOT `Refused`, deliberately: a refused *configuration* (#207) must not be papered over by
        // the local task board, but an operator who asked for no memory still gets Jack's own
        // locally-served task tools (#436) — those are Jack's bookkeeping, not SAGE memory.
        if jack_config::memory_mode() == jack_config::MemoryMode::Off {
            return Ok(Self::wrap(CliTransport::with_store(
                TransportMode::Broken(SageError::Transport(memory_off_reason())),
                Arc::new(jack_tasks::LocalTaskStore::from_env()),
            )));
        }

        // The ONLY node knobs jack-cli consults. A stray `SAGE_API_URL` in the environment (e.g.
        // another agent's session `.env.profile`) is invisible here.
        let explicit = jack_config::env_first_set(jack_config::SAGE_URL_KEYS)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        // #726: `remote` means the configured node is the ONLY node — never a managed one. With no
        // `JACK_SAGE_URL` there is nothing to reach and nothing to start, so the surface is broken
        // with a reason that says which switch produced that, not "your node is unreachable".
        if explicit.is_none() && jack_config::memory_mode() == jack_config::MemoryMode::Remote {
            return Ok(Self::wrap(CliTransport::with_store(
                TransportMode::Broken(SageError::Transport(remote_without_url_reason())),
                Arc::new(jack_tasks::LocalTaskStore::from_env()),
            )));
        }

        // The lane's own SAGE identity (#537). Read ONCE here so both live branches enrol under
        // the same name: before this, `enroll` hardcoded `"jack"`, so a lane was never registered
        // as itself and `JACK_SAGE_ROLE` selected nothing but a request domain.
        let role = sage_role();

        // #436: one local task store shared by the tools and the one-time migration.
        let tasks = Arc::new(jack_tasks::LocalTaskStore::from_env());

        let transport = match explicit {
            Some(url) => {
                // THE OWNERSHIP CHECK RUNS HERE TOO. The node at `url` must be provably Jack's OWN
                // (Jack's live sentinel records exactly this address). A foreign brain — the
                // operator's working node on another tool's port, say — is refused and NAMED, not
                // read: reading a stranger's brain and presenting it as Jack's board is the
                // silent-dead-path family, where the answer looks perfect and is attributed to the
                // wrong store (#207). `Refused` (not `Broken`) because the local task board must
                // not answer in place of the named node either: an operator who configured a brain
                // is told it was declined, on every tool — the #207 gate's CASE B.
                // #691: ONE decision point, and the refusal it produces NAMES the real reason --
                // for a local address the #207 message, for a pinned remote the specific verdict.
                if let Some(reason) = crate::sage_node::admission_refusal(&url) {
                    CliTransport::with_store(
                        TransportMode::Refused(SageError::Transport(reason)),
                        Arc::clone(&tasks),
                    )
                } else {
                    // Jack's own node, named explicitly: wire the transport for this process only
                    // (no global config is written). `url` is already set in the env, but
                    // normalise it and ensure a readable key, exactly as the own-node path does.
                    std::env::set_var("JACK_SAGE_URL", &url);
                    // #920: this path joins the node WITHOUT `ensure`, so nothing else records this
                    // session as an attacher — and the spawner's own exit would then read an empty
                    // attacher set and stop the node under every session attached this way.
                    crate::sage_node::claim_attached();
                    Self::ensure_key();
                    match HttpSageTransport::from_env()? {
                        Some(live) => {
                            // #456: emit the REPLACES arm assertion and, when enabled, the
                            // write-audit JSONL. Default off for both.
                            let live = live.enable_write_audit(jack_provider::debug::enabled());
                            // #125: an earlier session may have left held writes spooled. Drain them
                            // now, spawned, so a session that never writes again cannot strand them
                            // and this turn never waits on the node.
                            live.spawn_startup_drain();
                            let live = Self::with_replaces_decider(live);
                            Self::announce_replaces_arm();
                            Self::enroll(&live, role.as_deref());
                            CliTransport::with_store(TransportMode::live(live), Arc::clone(&tasks))
                        }
                        None => CliTransport::with_store(
                            TransportMode::Staging(StagingTransport::default()),
                            Arc::clone(&tasks),
                        ),
                    }
                }
            }
            None => {
                // No explicit opt-in: use Jack's OWN node. This can never attach to another
                // project's brain — `sage_node::ensure` probes only Jack's own address and requires
                // Jack's own sentinel (see `sage_node`), refusing a foreign node that answers there.
                // #428: the placement/judge/rerank probe block lives inside `ensure()`, and every
                // `from_env` caller (startup notices, review, session surface, memory tier) used to
                // re-run it. One probe per process is the answer.
                match Self::ensure_node_once() {
                    Ok(url) => {
                        // Point the existing transport at Jack's own node (and key) for this
                        // process only; no global config is written.
                        std::env::set_var("JACK_SAGE_URL", &url);
                        Self::ensure_key();
                        Self::announce_join();
                        match HttpSageTransport::from_env()? {
                            Some(live) => {
                                // #456: emit the REPLACES arm assertion and, when enabled, the
                                // write-audit JSONL. Default off for both.
                                let live = live.enable_write_audit(jack_provider::debug::enabled());
                                // #125: an earlier session may have left held writes spooled. Drain them
                                // now, spawned, so a session that never writes again cannot strand them
                                // and this turn never waits on the node.
                                live.spawn_startup_drain();
                                let live = Self::with_replaces_decider(live);
                                Self::announce_replaces_arm();
                                Self::enroll(&live, role.as_deref());
                                CliTransport::with_store(
                                    TransportMode::live(live),
                                    Arc::clone(&tasks),
                                )
                            }
                            None => CliTransport::with_store(
                                TransportMode::Staging(StagingTransport::default()),
                                Arc::clone(&tasks),
                            ),
                        }
                    }
                    // Node unreachable/unstartable: keep the **loud** broken signal — an absent
                    // brain must never read as a silent empty store.
                    Err(reason) => CliTransport::with_store(
                        TransportMode::Broken(SageError::Transport(reason)),
                        Arc::clone(&tasks),
                    ),
                }
            }
        };
        // #436: one-time import the legacy SAGE task rows. Best-effort and only when the node
        // is live (the only time the old board can be read); a failure leaves the marker absent
        // so a later live session retries, and never affects the local board's availability.
        if let TransportMode::Live(wire) = &*transport.mode() {
            let guard = wire
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Self::migrate_tasks_once(&tasks, guard.as_ref());
        }
        Ok(Self::wrap(transport))
    }

    /// Run the #436 migration once. `migrate_once` is a no-op when the marker exists; a source
    /// failure is debug-logged, never fatal.
    fn migrate_tasks_once(tasks: &jack_tasks::LocalTaskStore, live: &HttpSageTransport) {
        if tasks.is_migrated() {
            return;
        }
        match tasks.migrate_once(|| live.legacy_task_rows().map_err(|err| err.to_string())) {
            Ok(migration) if migration.imported > 0 => eprintln!(
                "task store: imported {} task(s) from SAGE into Jack's local store (#436)",
                migration.imported
            ),
            Ok(_) => {}
            Err(err) => jack_provider::debug::log(&format!(
                "task store migration deferred (the local board is unaffected): {err}"
            )),
        }
    }

    /// #260 (§148 §5.2): make an agent added **after setup** addressable, without re-running
    /// setup.
    ///
    /// Under one key per user (#238) a later agent is a later SESSION of the one principal, so
    /// there is no second identity to mint and nothing to copy (`docs/spec/sage/
    /// sage-later-agent-addressability.md` §7 rule 1). This therefore runs, for one process, what a
    /// session's own startup runs — and nothing more:
    ///
    /// 1. attach Jack's OWN node, starting it when it is not running (never a foreign brain, #207);
    /// 2. make the companion key available, minting it only when this install has none;
    /// 3. enroll, classifying the answer exactly as a session does (#523/#260).
    ///
    /// What it prints is the point: the `agent_id` the shared key derives. That id — not the
    /// registration name, which is write-once and not unique — is how the agent is now addressable
    /// (§7 rule 3, `sage-lane-identity.md` §2.2-§2.3).
    ///
    /// # Errors
    ///
    /// The reason, human-readable, when the node is unavailable, the identity cannot be prepared,
    /// or the node REFUSES the enrollment. Answers that are not refusals — already enrolled, a name
    /// the key cannot take, an approval still pending — are returned as lines with the address,
    /// because the agent is addressable and a non-zero exit would report the opposite.
    ///
    /// Ungated on purpose: the transport, [`jack_sage::Enrollment`], [`crate::sage_node::ensure`]
    /// and `ensure_key` are all unconditional, so a default-feature build can run this too — and a
    /// `sage join` that were compiled out would be an unknown subcommand in exactly the build most
    /// users have.
    pub(crate) fn join(requested: Option<&str>) -> Result<Vec<String>, String> {
        let url = crate::sage_node::ensure()?;
        std::env::set_var("JACK_SAGE_URL", &url);
        SageSurface::ensure_key();
        let Some(live) = HttpSageTransport::from_env().map_err(|err| format!("jack: {err}"))?
        else {
            return Err(format!(
                "jack: Jack's node is up at {url} but gave no live transport"
            ));
        };
        let id = agent_id_prefix(live.agent_id());
        // The name is a courtesy, never the discriminator: an explicit `--name` wins, then the
        // lane's own role, then plain `jack` (#537).
        let role = sage_role();
        let name = requested
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| register_name(role.as_deref()));

        let mut lines = Vec::new();
        match live.register_agent(name, None) {
            Ok(jack_sage::Enrollment::Registered) => {}
            // Already enrolled under a name this key bound at its first registration. Nothing is
            // refused — but say it, or "joined as {name}" would be false (§7 rule 4).
            Ok(jack_sage::Enrollment::NameMismatch {
                requested,
                registered,
            }) => lines.push(format!(
                "warning: this identity is enrolled as `{registered}`, not `{requested}` — a \
                 registration name is bound at first registration and one key per user means every \
                 agent of the user shares it. This is PERMANENT, not a retry case; address the \
                 agent by its id below."
            )),
            // The node accepted the enrollment but an operator must still approve it (#523).
            Ok(jack_sage::Enrollment::PendingReview { detail }) => lines.push(format!(
                "warning: enrollment of {id} is PENDING APPROVAL ({}). It is addressable but the \
                 node refuses memory writes (`principal_pending_review`) until it is approved.",
                detail.trim()
            )),
            // The genesis admin is a permanent, structural refusal — a retry cannot fix it.
            Ok(jack_sage::Enrollment::RootIdentity) => {
                return Err(format!(
                    "jack: SAGE identity {id} is this node's genesis admin (CEREBRUM Root), so the \
                     node will not register it as an ordinary agent. This is PERMANENT for this \
                     node: remedy is identity separation at NODE CREATION."
                ));
            }
            Ok(jack_sage::Enrollment::Rejected { status, detail }) => {
                return Err(format!(
                    "jack: the SAGE node refused enrollment for {id} (HTTP {status}): {}",
                    detail.trim()
                ));
            }
            Err(err) => return Err(format!("jack: SAGE enrollment for {id} failed: {err}")),
        }
        lines.push(format!("SAGE: agent {id} is enrolled on {url} as `{name}`"));
        lines.push(format!(
            "SAGE: address it by that agent id — every call it makes signs as {id} — never by the \
             name. No setup re-run was needed and no second key was minted."
        ));
        Ok(lines)
    }

    /// #260 §3: when this session ATTACHED to a brain another Jack session already started, say so
    /// once, on one line, naming the agent id the board will record. The operator ruling is ONE key
    /// per user (#238), so "a later agent" is a later session of the same identity — there is no
    /// second key and nothing to copy. A starter stays silent; the first-run output is unchanged.
    /// #456: one startup line naming the effective REPLACES arm, so a captured `--debug-file`
    /// proves which arm the run was. The same assertion is written to the audit JSONL when that is
    /// enabled (`{"event":"arm","replaces_arm":"on|off"}`).
    fn announce_replaces_arm() {
        jack_provider::debug::log(&format!(
            "jack-sage: replaces_arm={}",
            if jack_sage::replaces_enabled() {
                "on"
            } else {
                "off"
            }
        ));
    }

    /// #456: install the Hunch supersession decision on the live transport, so a
    /// `replaces_memory_id` the model supplied is **judged** rather than trusted.
    ///
    /// **On by default** (#824): the decider is only reached on a supersession attempt, so a plain
    /// session that never supersedes pays nothing. An explicit falsy `JACK_SAGE_REPLACES` disarms
    /// it and the transport is returned untouched.
    ///
    /// Built **lazily** — the judge child is resolved on the first replacement attempt, not at
    /// session start, so a session that never supersedes never starts it. `should_replace_via` is
    /// one batched call; its `None` (unreachable or unanswered) declines the supersession rather
    /// than retiring the live fact.
    fn with_replaces_decider(live: HttpSageTransport) -> HttpSageTransport {
        if !jack_sage::replaces_enabled() {
            return live;
        }
        static TRANSPORT: std::sync::OnceLock<Arc<dyn jack_dynmem::JudgeTransport>> =
            std::sync::OnceLock::new();
        let transport = Arc::clone(TRANSPORT.get_or_init(|| {
            // #272: the child is told the SESSION's model, so it can answer; `resolve_model` is
            // gated on the live features and this path is not, so the env fallback is read here.
            let model = jack_config::env_first_set(jack_config::MODEL_KEYS).unwrap_or_default();
            Arc::from(jack_dynmem::live_judge_transport_with_model(
                jack_dynmem::judge_config(),
                jack_dynmem::JudgeProvision::from_env(),
                Some(model.as_str()),
            ))
        }));
        live.with_replacement_decider(jack_sage::ReplacementDecider::new(move |old, new| {
            // The judge's HTTP arm `block_on`s a private runtime (`LiveTransport::judge`,
            // thread_judge.rs), while this decision is reached on the session's ASYNC turn path
            // (`run_with_impl` → `MemoryCapture::finish_turn` → `commit_staged` → `commit_now` →
            // `run_replacement` → here). Calling it inline panics with "Cannot start a runtime
            // from within a runtime" — the same hazard `deferred.rs` documents for the tool gate.
            // The transport's own contract is that the caller runs the judge OFF the async
            // runtime, so hand it to a plain OS thread and join it: this decider is a sync `Fn`,
            // so there is no `.await` seam to hand it through. The turn-end commit path is
            // already blocking (the wire's own `TcpStream` round-trips), so the join introduces
            // no new kind of stall.
            //
            // A panicking or unreachable judge closes the join to `None`, which is the fail-open
            // `None` the decider reads as "do not supersede" — both records are kept, and the
            // live fact is never destroyed on a doubt.
            let transport = Arc::clone(&transport);
            let (old_text, new_text) = (old.to_string(), new.to_string());
            std::thread::Builder::new()
                .name("jack-replaces-judge".to_string())
                .spawn(move || {
                    jack_dynmem::should_replace_via(transport.as_ref(), &old_text, &new_text)
                })
                .ok()
                .and_then(|handle| handle.join().ok())
                .flatten()
        }))
    }

    fn announce_join() {
        if !crate::sage_node::attached_existing() {
            return;
        }
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| {
            if let Some(line) = join_line() {
                eprintln!("{line}");
            }
        });
    }

    /// Make sure a readable agent key is available to the wire: if `SAGE_AGENT_KEY` is unset or
    /// empty, point it at Jack's companion identity for this process only and MINT it when absent.
    ///
    /// #259 (§5.1 zero questions): a fresh install has no identity, and setup must not ask. Minting
    /// here means the first run reaches a LIVE transport instead of a `SageError::Config` — the
    /// where-withal the wire needs to sign its very first request. An existing file is never
    /// overwritten (see [`jack_sage::ensure_agent_key`]).
    ///
    /// #335/#539: on every layout that key is `<data root>/agents/jack/agent.key`. `<data
    /// root>/agent.key` is the NODE's genesis-admin credential and must never be used by the client
    /// — signing with it is what made a lane arrive at the board as Root and get refused
    /// `root-not-agent`. A pre-#335 home is migrated in place: Jack mints the companion beside the
    /// node's key and leaves that key untouched. One key per user, and it is an ordinary agent.
    ///
    /// #523/#509: an inherited `SAGE_AGENT_KEY` is only honoured when this install is NORMAL or
    /// the file is under THIS install's SAGE data root. An isolated install (a scratch `$HOME` —
    /// the J1 reproduction — or an explicit `JACK_CONFIG_DIR`) otherwise inherits the operator's
    /// export and signs as the operator's identity: the fresh node never admitted that principal,
    /// so its own genesis-seeded companion sat unused and `register` created a `pending_review`
    /// stranger. The key is replaced with this install's companion and both paths are named once.
    fn ensure_key() {
        let inherited = std::env::var("SAGE_AGENT_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(existing) = inherited.as_deref() {
            if !crate::sage_node::inherited_client_key_is_foreign(std::path::Path::new(existing)) {
                return;
            }
        }
        match crate::sage_node::ensure_client_key() {
            Ok(key) => {
                if let Some(existing) = inherited {
                    eprintln!(
                        "{}",
                        crate::sage_node::foreign_client_key_reason(
                            std::path::Path::new(&existing),
                            &key
                        )
                    );
                }
                std::env::set_var("SAGE_AGENT_KEY", key);
            }
            // The wire will refuse an absent identity loudly; name WHY the key could not be
            // prepared so the user can fix the filesystem instead of hunting a config knob.
            Err(err) => eprintln!("warning: could not prepare the SAGE agent key: {err}"),
        }
    }

    /// #322: enroll this identity as an ordinary agent on its node, once per process, and
    /// **classify** the outcome. Best effort — enrollment decides whether the BOARD is usable and
    /// must never take the recall/write path down with it.
    ///
    /// Five states stay distinguishable on purpose, because "the board does not work" has
    /// different remedies:
    /// - **registered** (or already enrolled) → silent;
    /// - **pending review** (#523) → the node accepted the request but the principal still awaits
    ///   approval; the approval + role/profile remedy is stated once, plainly;
    /// - **Root** → this identity is the node's genesis admin; the remedy is identity separation
    ///   at node creation, never a retry;
    /// - **explicit rejection** → the node's status and body, quoted;
    /// - **unreachable** never reaches here — the transport is already `Broken` and names the
    ///   address, which is why it cannot be confused with the Root case.
    ///
    /// The one-time pre-activation wait (#335) subsumes every non-registered answer while OUR
    /// node climbs to app-v24 — see [`enrollment_warning`].
    fn enroll(live: &jack_sage::HttpSageTransport, role: Option<&str>) {
        static ENROLLED: std::sync::Once = std::sync::Once::new();
        ENROLLED.call_once(|| {
            let id = agent_id_prefix(live.agent_id());
            // #537: register the lane under ITS OWN name. The name was hardcoded `"jack"`, so a
            // lane was registered as neither itself nor the role it was launched with.
            let name = register_name(role);
            let outcome = live.register_agent(name, None);
            if let Some(line) = enrollment_warning(
                &outcome,
                crate::sage_node::startup_grace_active(),
                &id,
                name,
            ) {
                eprintln!("{line}");
            }
        });
    }

    /// A surface whose recall reports `err` (used when a live transport could not be built).
    pub(crate) fn broken(err: SageError) -> Self {
        Self::wrap(CliTransport::new(TransportMode::Broken(err)))
    }

    /// #335/#364: during a fresh node's pre-activation window a refusal is really "the companion
    /// is not admitted yet", not a permanent Root/permission defect. Rewrite ANY rejection while
    /// the NODE reports it is still waiting — not just 401/403, because the write gate answers 400
    /// with a body naming app-v24 — so the tools do not send the model hunting for a Root remedy.
    /// The message carries the live block height so the wait is measurable, not open-ended.
    fn startup_grace_error(err: &SageError) -> Option<String> {
        if !crate::sage_node::startup_grace_active() {
            return None;
        }
        matches!(err, SageError::Rejected { .. }).then(crate::sage_node::startup_grace_message)
    }

    /// The surface used for a live session / the record tool: live when configured, staging
    /// otherwise, and a loud broken surface when the configuration is invalid.
    pub(crate) fn for_session() -> Self {
        match Self::from_env() {
            Ok(surface) => surface,
            Err(err) => Self::broken(err),
        }
    }

    /// **#405**: whether the memory tier is **live** for this session — asked of the *same* surface
    /// the SAGE tools use, so the prompt describes the tier that actually exists. Never a settings
    /// key: the issue rules one out, and a config claim could name a node that is not there.
    /// `from_env`'s node/key/enrol steps are guarded and this path is already walked by tool
    /// registration and `--dump-*`, so prompt assembly may ask it without changing what the session
    /// does.
    ///
    /// Gated with its only callers: `turn.rs` (`main.rs` gates it on `live-transport`) and
    /// `interactive.rs` (gated on `tui`, which implies `live-transport`). A default-feature build
    /// compiles neither module, so an ungated helper is dead code there and `-D warnings` (CI's
    /// `cargo clippy --all-targets`) rejects it.
    #[cfg(feature = "live-transport")]
    pub(crate) fn memory_tier_is_live() -> bool {
        // #697: an explicitly DISABLED tier answers "off" here, before the node is asked, so every
        // consumer of this one fact sees the tier the session will actually run — the prompt's
        // `Facts::memory_tier` loses its memory-tier section, which is exactly what an absent tier
        // should look like. The alternative, a second "is it disabled" fact threaded to the
        // prompt, was rejected: two ways to ask "is there a memory tier" are free to disagree, and
        // it is the prompt that would read the wrong one.
        MemoryTier::from_env() == MemoryTier::On && Self::for_session().is_live()
    }

    /// **#405** — the same question for a command that has **not** ensured a node
    /// (`--dump-system-prompt`). [`Self::for_session`] walks `from_env`, whose own-node path calls
    /// [`crate::sage_node::ensure`], and that *starts* a node and mints a key. A prompt dump must
    /// not boot a 2 GB server, so here a node that is not already answering is simply not live.
    /// In a session the two agree: tool registration has ensured the surface before the prompt is
    /// built, so the memoised answer is the one the tools use.
    pub(crate) fn memory_tier_is_served() -> bool {
        // #697: same precedence as [`Self::memory_tier_is_live`], so `--dump-system-prompt` cannot
        // describe a memory tier that `JACK_SAGE_MEMORY_TIER=off` has disabled for the session.
        MemoryTier::from_env() == MemoryTier::On && crate::sage_node::live_node_url().is_some()
    }

    /// Whether this surface can reach a node (a `Live` wire). `false` means every SAGE call will
    /// fail loudly with the reason — used by the `--sage-board` honesty probe and, since #680, by
    /// the launch deciding which SAGE tools it may advertise at all.
    pub(crate) fn is_live(&self) -> bool {
        self.sage.client().transport().is_live()
    }

    /// Send one memory's recalled outcome to the node (#695 part B).
    ///
    /// `None` when this surface has no live wire — there is no node to tell, so nothing was sent and
    /// the caller must not count it as delivered. `Some` carries the node's own answer, including
    /// its refusals: [`jack_sage::wire::OutcomeReport`] is a value, not an error, because outcome
    /// feedback is best-effort and must never fail a turn.
    #[cfg(feature = "live-transport")]
    pub(crate) fn report_outcome(
        &self,
        memory_id: &str,
        outcome: jack_sage::outcome::MemoryOutcome,
    ) -> Option<Result<String, SageError>> {
        // `OutcomeReport` lives in jack-sage's private `wire` module, so the answer is carried out
        // as its own debug text rather than leaked as a type this layer cannot name. The caller
        // logs it; nothing branches on the variant.
        self.sage.client().transport().live(|live| {
            live.report_memory_outcome(memory_id, outcome)
                .map(|answer| format!("{answer:?}"))
        })
    }

    /// Drain spooled held writes on the way out (#125), on the exiting thread.
    ///
    /// #397: write one lesson-record memory in `domain` through the live wire, returning the
    /// node's `memory_id`. `None` when this surface has no live wire (nothing was written).
    #[cfg(feature = "live-transport")]
    pub(crate) fn write_domain_memory(
        &self,
        domain: &str,
        content: &str,
    ) -> Option<Result<String, SageError>> {
        self.sage
            .client()
            .transport()
            .live(|live| live.write_domain_memory(domain, content))
    }

    /// #968 p1: the boolean is whether the walk reached the domain's end; `false` means the rows are a
    /// front slice that a push must not be run against.
    #[cfg(feature = "live-transport")]
    pub(crate) fn list_domain_memories(&self, domain: &str) -> Option<DomainWalk> {
        self.sage
            .client()
            .transport()
            .live(|live| live.list_domain_memories(domain))
    }

    /// Drain spooled held writes on the way out (#125), on the exiting thread.
    ///
    /// A spawned drain dies with the process, so a clean exit runs this synchronously. Fail-soft
    /// and `None` without a live wire: an exit must never fail on housekeeping.
    ///
    /// Returns what the pass achieved (#928) — this drain is the only place the turn's queued
    /// records actually reach the node, so it is where the outcome can be counted at all.
    #[cfg(feature = "live-transport")]
    pub(crate) fn drain_outbox_on_exit(&self) -> Option<jack_sage::DrainTally> {
        self.sage
            .client()
            .transport()
            .live(|live| live.drain_outbox_now())
    }

    /// #711: the process is exiting — no more held-retry sleeps.
    ///
    /// While set, a submit the node holds spools straight to the outbox for the next session
    /// instead of sleeping through the held-retry schedule (`HELD_RETRY_BACKOFF_SECS` = 2+4+6 s
    /// plus jitter per write) while the human waits on the exit.
    #[cfg(feature = "live-transport")]
    pub(crate) fn begin_exit(&self) {
        let _ = self
            .sage
            .client()
            .transport()
            .live(|live| live.begin_exit());
    }

    /// #711: how many facts are waiting in the durable outbox for the next session.
    ///
    /// The one number an exiting session says out loud (`memory: N facts queued for the next
    /// session`); `0` without a live wire, since a non-live exit has no outbox to speak for.
    #[cfg(feature = "live-transport")]
    pub(crate) fn outbox_pending_on_exit(&self) -> usize {
        self.sage
            .client()
            .transport()
            .live(|live| live.outbox_count())
            .unwrap_or(0)
    }

    /// **#871** — hand one unit of end-of-turn commit work to the session's ordered commit thread.
    ///
    /// This is the turn thread's whole cost on the commit path: a queue push, never a wait on the
    /// node. The FIFO order is the point — two turns keep their commits in turn order.
    ///
    /// The thread starts on the first job. If it cannot be started, or the queue has closed, the
    /// job runs on this thread instead: slow, but never lost.
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    pub(crate) fn queue_commit(&self, job: impl FnOnce(&SageSurface) + Send + 'static) {
        let mut tx = self
            .commit_worker
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if tx.is_none() {
            let (new_tx, rx) = std::sync::mpsc::channel::<CommitJob>();
            // The worker runs work against a surface of its own; every clone shares this worker,
            // so one thread serves the whole session.
            let worker_surface = self.clone();
            let spawned = std::thread::Builder::new()
                .name("jack-sage-commit".to_string())
                .spawn(move || {
                    for job in rx {
                        // A panicking job must not take the queue down with it: the next turn's
                        // commit still has to run.
                        let surface = worker_surface.clone();
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            job(&surface);
                        }));
                    }
                });
            match spawned {
                Ok(handle) => {
                    *self
                        .commit_worker
                        .handle
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    *tx = Some(new_tx);
                }
                Err(_) => {
                    drop(tx);
                    job(self);
                    return;
                }
            }
        }
        let sent = tx
            .as_ref()
            .expect("armed just above")
            .send(Box::new(job) as CommitJob);
        drop(tx);
        // A failed send hands the job back; the queue is closed by then, so run it here.
        if let Err(err) = sent {
            (err.0)(self);
        }
    }

    /// **#871** — the exit waits for any queued commit, but only up to [`EXIT_COMMIT_BOUND`].
    ///
    /// The worker's remaining work is the NETWORK half of an already-spooled queue, so it can run
    /// for minutes behind a slow node (23 records at ~44 s was 1008 s). A human pressing ctrl+d
    /// must not wait that out. By the time this is called every record is already in the durable
    /// outbox — the turn thread put it there before answering — so leaving early loses nothing:
    /// the next session's retrier delivers the rest.
    ///
    /// The bound is for the common fast case, where the queue drains in milliseconds and the exit
    /// is immediate. Dropping the sender still ends the worker after the queue is empty; only the
    /// WAIT is bounded, never the work.
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    pub(crate) fn join_commit_worker(&self) {
        let handle = self
            .commit_worker
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(
            self.commit_worker
                .tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        let Some(handle) = handle else {
            return;
        };
        // Join on a helper thread so the wait can be timed out; a plain `join` has none.
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _ = handle.join();
            let _ = done_tx.send(());
        });
        // A timeout is normal, not an error: what is left is on disk for the next session.
        let _ = done_rx.recv_timeout(EXIT_COMMIT_BOUND);
    }

    fn wrap(transport: CliTransport) -> Self {
        Self {
            sage: HookedSage::new(transport),
            recall_cache: Arc::new(RecallCache::default()),
            dedupe: jack_sage::recall_dedupe_enabled(),
            reattach: Arc::new(ReattachState::default()),
            #[cfg(feature = "live-transport")]
            promote: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(feature = "live-transport")]
            promote_failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            commit_worker: Arc::new(CommitWorker::default()),
            #[cfg(feature = "live-transport")]
            last_commit: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// **#928** — the last detached commit's outcome, once the worker has reported it.
    ///
    /// The turn is answered before the node has spoken, so a caller that wants the real numbers
    /// joins the worker first ([`Self::join_commit_worker`]) and then reads this. `None` until a
    /// commit has actually been reported.
    #[cfg(feature = "live-transport")]
    #[cfg_attr(not(test), allow(dead_code))]
    fn last_commit_outcome(&self) -> Option<CommitOutcome> {
        self.last_commit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Record a fact through `jack-sage`, returning the observed staging result.
    ///
    /// `fact` maps onto `content`. With the evidence arm off (`JACK_SAGE_EVIDENCE`, default) the
    /// model-facing `evidence`/`source` fields stay **held** — advertised, not forwarded — and the
    /// request is exactly the one `docs/spec/sage/sage-client.md` §3.1 pins. With it on they are
    /// composed into the evidence body uploaded for this write (#457).
    pub(crate) fn remember(&self, input: &Value) -> Outcome {
        let Some(fact) = input.get("fact").and_then(Value::as_str) else {
            return Outcome::error(
                "<tool_use_error>missing required parameter `fact`</tool_use_error>",
            );
        };
        // #456: the replacement fields are read only when the REPLACES arm is on, so the default
        // path is unchanged. A supplied id must name something (an empty id is a caller error).
        // #662 item 5: this `<tool_use_error>` frame is closed by a literal tag, and `message`
        // quotes replay-supplied text (a memory id, a caller reason) — a `</tool_use_error>` in it
        // would close the frame early and let the rest read as ordinary prompt text. Escaped
        // through the shared rule, which leaves an ordinary message byte-identical.
        let (replaces_memory_id, replacement_reason) =
            match replacement_fields(input, jack_sage::replaces_enabled()) {
                Ok(fields) => fields,
                Err(message) => {
                    return Outcome::error(format!(
                        "<tool_use_error>{}</tool_use_error>",
                        jack_core::hooks::escape_frame_tags(message)
                    ))
                }
            };
        // #457: compose the evidence body only when the arm is on. Off leaves the staged record
        // exactly as today — no source read, no upload, no `evidence_id`.
        let evidence = match evidence_body(input, jack_sage::evidence_enabled()) {
            Ok(body) => body,
            Err(message) => {
                return Outcome::error(format!(
                    "<tool_use_error>{}</tool_use_error>",
                    jack_core::hooks::escape_frame_tags(&message)
                ))
            }
        };
        // #436 S3: facts go to the ONE domain the memory gate judges. The gate scopes by domain
        // prefix, so a fact filed anywhere else would be stored without a verdict; a task or
        // observation filed HERE would be judged and could be rejected irreversibly.
        let mut request = RememberRequest::new(fact);
        request.memory_type = Some(jack_sage::MemoryType::Fact);
        request.domain = Some(jack_sage::facts_domain());
        request.replaces_memory_id = replaces_memory_id;
        request.replacement_reason = replacement_reason;
        // The upload happens at commit time (verified turn end), not here: a dropped turn claims
        // no evidence, and the id's 1 h TTL is spent only by a write actually being made.
        request.evidence_source = evidence;
        // #919: a fact the model backed with the check that passed (or the path it read) is
        // GROUNDED, and survives a turn that fails to verify. Read off the input rather than off
        // the evidence arm, which is default-off — otherwise the marker would be dead whenever
        // the arm is, and the arm's `None` would drop grounded facts again.
        request.grounded = cited_grounding(input);
        match self.sage.client().remember(&request) {
            Ok(staged) => {
                let data = serde_json::to_value(&staged).unwrap_or(Value::Null);
                // #364: while first-time setup is pending the node will REFUSE the turn-end
                // commit (measured in the pinned node: `internal/abci/appv24_memory_lifecycle.go`
                // rejects companion writes until app-v24). Say so in the tool result itself — the
                // generic "staged" note reads as "it will land", which is exactly the silent drop
                // the issue reports.
                let note = if crate::sage_node::startup_grace_active() {
                    format!(
                        "NOT YET STORED and it will NOT be queued: {}. This fact is dropped at \
                         turn end unless first-time setup finished in this same turn.",
                        crate::sage_node::startup_grace_message()
                    )
                } else {
                    staged.note.clone()
                };
                // #690: a write can change what a recall answers, so the turn's memo goes —
                // otherwise a repeat query would be served a pre-write answer that no longer
                // describes the store.
                self.recall_cache.clear();
                // #699 stage 2: the same fact, published where the hot set can see it. The memo
                // above is scoped to THIS turn's dedupe; the hot set is the turn's warm recall, so
                // a write that lands must drop it too or the next cue is answered from a store
                // snapshot that no longer exists.
                jack_dynmem::note_memory_write();
                // #711 S1: the same write, reported for COVERAGE. This is not a second freshness
                // mechanism — `note_memory_write` above is that — it is the witness that lets S1's
                // read-out say "the companion saw this write" and S2 invalidate off either.
                //
                // Attribution caveat, stated rather than hidden: the surface this method lives on
                // is built per-agent (a spawned child gets its own via `register`), but the seam
                // does not know WHICH agent it is, so it reports `turn`. For S1's claim — the lead
                // wrote, the companion saw it — that is exact. A child's write would be mis-filed
                // as the lead's, which S2 must settle before relying on per-agent write counts.
                jack_core::companion::record_write_at_seam_with_text(
                    jack_core::companion::AgentId::turn(),
                    "sage.remember",
                    "staged",
                    fact,
                );
                Outcome::ok_with_data(note, data)
            }
            Err(err) => {
                // #909: a domain-claim refusal is permanent, so it also earns the one session
                // warning; the error below is unchanged and still tells the model the write failed.
                announce_domain_refusal(&err);
                Outcome::error(format!("remember_fact failed: {err}"))
            }
        }
    }

    /// #690: start a new turn — the dedupe arm's memo is scoped to one turn, so no answer
    /// outlives the step that paid for it and a later turn always sees a fresh store.
    ///
    /// Gated with its only callers, both in the `live-transport`-gated `turn.rs`: a default build
    /// compiles neither, so an ungated method here is dead code and `-D warnings` (CI's
    /// `cargo clippy --all-targets`) rejects it.
    #[cfg(feature = "live-transport")]
    pub(crate) fn begin_turn(&self) {
        self.recall_cache.clear();
    }

    /// **#885** — if this surface is not live, probe for Jack's own node and promote onto it.
    ///
    /// Returns `true` when this call made the surface live, so the caller re-offers the tools the
    /// launch withheld and announces the change. Called at the TURN BOUNDARY and never mid-turn: a
    /// tool appearing in the middle of a turn would be a capability advertised after the request
    /// that could have used it was already sent.
    ///
    /// The ownership test is the startup one ([`crate::sage_node::reprobe_owned_url`] answers from
    /// the sentinel), so a FOREIGN node answering on the port is still refused. A failed probe
    /// backs off like the re-attach, so a lane that never gets a node does not pay a connect
    /// attempt every turn, and a node that stays down leaves the tools withheld.
    #[cfg(feature = "live-transport")]
    pub(crate) fn promote_if_possible(&self) -> bool {
        if self.is_live() {
            return false;
        }
        if let Ok(guard) = self.promote.lock() {
            if let Some(next) = *guard {
                if std::time::Instant::now() < next {
                    return false;
                }
            }
        }
        let Some(url) = crate::sage_node::reprobe_owned_url() else {
            // Back off, doubling from the re-attach base: a lane with no node must not probe on
            // every turn, and the first probe already ran immediately (the launch's own check just
            // failed, so waiting is what is left).
            if let Ok(mut next) = self.promote.lock() {
                *next = Some(std::time::Instant::now() + PROMOTE_BACKOFF);
            }
            let report = !self
                .promote_failed
                .swap(true, std::sync::atomic::Ordering::SeqCst);
            if report {
                crate::sage_node::memory_node_notice(
                    "jack: memory node still unreachable — the memory tools stay withheld and a \
                     turn-boundary probe is on a backoff (#885)",
                );
            }
            return false;
        };
        if let Err(err) = self.sage.client().transport().promote_live(&url) {
            if let Ok(mut next) = self.promote.lock() {
                *next = Some(std::time::Instant::now() + PROMOTE_BACKOFF);
            }
            crate::sage_node::memory_node_notice(&format!(
                "jack: memory node found at {url} but the wire would not build — {err}"
            ));
            return false;
        }
        if let Ok(mut next) = self.promote.lock() {
            *next = None;
        }
        crate::sage_node::memory_node_notice(&format!(
            "jack: memory node came up at {url} — the memory tools are offered again (#885)"
        ));
        true
    }

    /// **#733** — did this recall fail to reach the node?
    ///
    /// Two shapes mean the same thing here and both must arm the re-probe:
    ///
    /// * `Err(SageError::Transport)` — the call itself could not be made (the wire's own "BROKEN
    ///   signal"). On the #733 path this is the usual one: the node died, so the connect fails.
    /// * `Ok` carrying `query_failed` — the *only* envelope construction site that means "the query
    ///   never ran" (`wire.rs`'s #345 degrade arm), which is what produced the observed
    ///   `empty via keyword_only` line. The lane flag `semantic_degraded` is deliberately NOT used:
    ///   it is true on a healthy hash-lane node too, and re-probing on that would treat a working
    ///   node as lost.
    ///
    /// A `Config`/`Malformed`/`Rejected` failure is NOT a lost node — the node answered, or Jack is
    /// misconfigured — so the wire is left pointing where it is.
    fn node_was_lost(recalled: &Result<RecallOutcome, SageError>) -> bool {
        match recalled {
            Err(err) => err.is_transport(),
            Ok(outcome) => outcome.envelope().query_failed,
        }
    }

    /// **#733** — re-probe Jack's own node on the backoff and, if it answers, re-attach the live
    /// wire to it. Returns `true` when the wire now points at a node this call found.
    ///
    /// The probe is [`crate::sage_node::reprobe_owned_url`], so the #207 ownership test is the
    /// existing one — sentinel + live pid + a port that answers — unchanged, and a FOREIGN node is
    /// refused exactly as at startup. The address written back to `JACK_SAGE_URL` is the one the
    /// sentinel named, so later readers of that variable (a sub-agent inheriting the environment)
    /// see the node that is actually serving.
    ///
    /// A failed probe costs one connect attempt and then doubles the wait, so a node that stays
    /// down is not re-probed on every recall.
    fn try_reattach(&self) -> bool {
        if !self.reattach.probe_due() {
            return false;
        }
        // Report the outage once, on the first probe after a healthy recall rather than once per
        // degraded recall (the measured run had 146 of them).
        if self.reattach.report_lost() {
            crate::sage_node::memory_node_notice(
                "jack: memory node LOST — recall is falling back while Jack's own node is \
                 unreachable; re-probing on a backoff (#733)",
            );
        }
        let url = match crate::sage_node::reprobe_owned_url() {
            Some(url) => url,
            None => {
                // #920: nothing to re-attach to — the node was killed outright rather than
                // restarted, and no attached session ever respawned it, so recall stayed
                // `keyword_only` for the rest of the session. START one here, on the same backoff
                // that gated this probe, so the session recovers on its own instead of waiting for
                // a session that no longer exists. `ensure` takes the start lock and refuses a
                // foreign brain exactly as at startup.
                let Ok(url) = crate::sage_node::ensure() else {
                    self.reattach.probe_failed();
                    return false;
                };
                // `ensure` already recorded this process as an attacher; that is what keeps the
                // node it just started alive past this session's own exit.
                std::env::set_var("JACK_SAGE_URL", &url);
                if !self.sage.client().transport().retarget_live(&url) {
                    self.reattach.probe_failed();
                    return false;
                }
                self.reattach.reattached();
                crate::sage_node::memory_node_notice(&format!(
                    "jack: memory node was gone — started a new one at {url} and re-attached; \
                     recall is semantic again (#920)"
                ));
                return true;
            }
        };
        if !self.sage.client().transport().retarget_live(&url) {
            // Nothing to move: a staging/broken/refused transport carries a reason, not a dial
            // target, and papering over it is the #207 CASE B failure. Do not report a re-attach
            // that did not happen.
            self.reattach.probe_failed();
            return false;
        }
        // #920: re-attaching without a claim is what let the spawner take itself for the last
        // attacher and stop the node under this session.
        crate::sage_node::claim_attached();
        // Later readers of the variable (a spawned child inheriting this process's env) must see
        // the node that is actually serving, not the dead port.
        std::env::set_var("JACK_SAGE_URL", &url);
        self.reattach.reattached();
        crate::sage_node::memory_node_notice(&format!(
            "jack: memory node re-attached at {url} — recall is semantic again (#733)"
        ));
        true
    }

    /// Recall through `jack-sage`, preserving the empty-vs-broken discriminator.
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the recall is **broken**; an empty store is `Ok(RecallOutcome::Empty)`
    /// and is never collapsed into an error.
    pub(crate) fn recall(&self, query: &str) -> Result<RecallOutcome, SageError> {
        // #690: with the dedupe arm on, an identical mid-turn query inside this turn is answered
        // from the answer already bought instead of buying a second embed + hybrid round-trip.
        // Keyed on the exact query text this lane would send, so nothing is merged that the node
        // would have treated as a different question.
        let query_key = format!("{MID_TURN}\u{1f}{query}");
        if self.dedupe {
            if let Some(hit) = self.recall_cache.get(&query_key) {
                return Ok(hit);
            }
        }
        // #436: take the sidecar-log snapshot BEFORE the call, so the witness can only see what
        // this recall made the node do.
        let watch = crate::sage_node::rerank_watch_start();
        // #270: recall cost had no log field anywhere, so a latency comparison between the JSONL
        // and SQLite stores could only be made by proxying the separate `refresh records` line.
        // Timed across the whole call including a #733 re-attach retry, since that time is real
        // user-visible recall cost.
        let started = std::time::Instant::now();
        let mut recalled = self.sage.mid_turn_recall(query);
        // #733: a managed node that is restarted leaves this wire dialing the dead address, and
        // recall then degrades to the node's `keyword_only` lane — measured as 146 recalls over
        // three lanes while a lane started after the restart recalled `via hybrid`. Re-probe Jack's
        // own node on a backoff and, when it is back, re-attach and retry THIS recall, so the
        // session recovers on the turn it noticed rather than on some later one.
        if Self::node_was_lost(&recalled) && self.try_reattach() {
            recalled = self.sage.mid_turn_recall(query);
        }
        // #708 layer 3: the embedder is a distinct cause from a degraded lane — here recall cannot
        // run at all rather than running without its semantic tier — so it warns under
        // `embedder-dim` and names the endpoint the error carries.
        if let Err(err) = &recalled {
            if err.is_embedding_unavailable() {
                crate::vitals::warn_cause(crate::vitals::Cause::EmbedderError, &err.to_string());
            }
        }
        let mut outcome = recalled.map_err(|err| match Self::startup_grace_error(&err) {
            Some(msg) => SageError::Rejected {
                tool: "sage_recall".into(),
                detail: msg,
            },
            None => err,
        })?;
        // #436 S1b: `--debug` names the lane that actually served the recall. `hybrid` is the
        // only lane the node's reranker orders, so a `semantic_only` line is the visible
        // fall-open (the envelope's `filter_note` carries the reason).
        // #270: `in <N> ms` on the same line as the outcome, so recall latency is readable per
        // call and comparable across builds without a proxy measurement.
        // #764: the line now names a node REFUSAL plainly ("refused via … — recall refused: 422
        // too broad") instead of the misleading `empty via keyword_only` the #345 degrade envelope
        // used to produce; a transport failure keeps the old wording. The lane token stays
        // machine-readable, so tests keying on `via <lane>` keep working.
        jack_provider::debug::log(&sage_recall_log_line(
            &outcome,
            started.elapsed().as_millis(),
        ));
        // #764: record the outcome in the bounded ring the new `recall-not-refused` vitals row
        // reads, at the ONE choke point every real recall passes (see `recall_health`). `recall`
        // is the mid-turn read path the incident was about — every turn's memory read lands here.
        crate::vitals::record_real_recall_query_failed(outcome.envelope().query_failed);
        // #603: that line is invisible without `--debug`, so a degraded recall — the managed node
        // died, the embedder is still alive, and the query degraded to an empty answer — reached
        // the operator on no channel at all. The session-notice channel this file already uses for
        // `startup_notice`/`join_line` matches how it surfaces everything else; see
        // [`announce_recall_degraded`] for why it fires once per session mode rather than per call.
        announce_recall_degraded(
            outcome.degradation_note(),
            outcome.envelope().recall_mode.as_str(),
        );
        // #436/#451: "via hybrid" says which LANE served the call, not whether its reranker did.
        // The witness is the reranker's OWN log: the node's request to it is recorded there (a
        // finished task, or `stop: cancel task` when the node's deadline fired). Reading that log
        // costs no rerank call, so the check cannot time out and cannot contend with the recall it
        // is describing — which is exactly what the old re-score probe did under load.
        attach_rerank_witness(&mut outcome, watch.as_ref());
        // #690: memoise the answer for the rest of this turn — but never a degraded one, whose
        // "the node could not be asked" is a fact about this moment and not about the store.
        if self.dedupe && recall_cacheable(&outcome) {
            self.recall_cache.put(query_key, &outcome);
        }
        Ok(outcome)
    }

    /// `sage_recall` (spec §2.1): the model-facing semantic recall. This is the read path the main
    /// agent was missing (#322 point 1) — it rides the embed + recall wire (hybrid by default,
    /// #436 S1b), so it needs **no** kanban write RPC. An empty store is `Ok` (rendered as an
    /// explicit "no memories" line); only a node that could not be asked is an error.
    pub(crate) fn recall_tool(&self, input: &Value) -> Outcome {
        let request: RecallRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_recall: invalid input: {err}")),
        };
        // #690: with the dedupe arm on, an identical tool recall already answered in this turn
        // is rendered from the memo. The key is the WHOLE request (top_k, floor, domain, scope
        // and federation included), so only a request the node would have answered identically
        // can ever hit, and the cached outcome already carries its rerank witness because it is
        // memoised after the witness is attached below.
        let tool_key = if self.dedupe {
            serde_json::to_string(&request)
                .ok()
                .map(|body| format!("{RECALL_TOOL}\u{1f}{body}"))
        } else {
            None
        };
        if let Some(key) = &tool_key {
            if let Some(hit) = self.recall_cache.get(key) {
                let content = hit.render();
                let data = recall_json(&Ok(hit));
                return Outcome::ok_with_data(content, data);
            }
        }
        // #451: the same sidecar-log snapshot the mid-turn recall takes, so a model-facing
        // recall reports an RRF fallback in its own result rather than leaving it to `--debug`.
        let watch = crate::sage_node::rerank_watch_start();
        // #733: this lane lands on the same dead node as `recall()` and needs the same recovery —
        // a session whose only recalls are `sage_recall` calls must not stay degraded either.
        let mut attempted = self.sage.recall_request(&request);
        if Self::node_was_lost(&attempted) && self.try_reattach() {
            attempted = self.sage.recall_request(&request);
        }
        match attempted {
            Ok(mut outcome) => {
                // #764: the second real recall path (the model-facing tool) records into the same
                // ring, so the new vitals row sees every real recall and never the canary.
                crate::vitals::record_real_recall_query_failed(outcome.envelope().query_failed);
                // #708 layer 3: the model-facing recall is a SECOND path onto the same node state,
                // and it never went through `recall()` — so before this line a session whose only
                // recalls were `sage_recall` calls could read a degraded answer in silence. The
                // cause is shared, so whichever path sees the degradation first raises the one line.
                announce_recall_degraded(
                    outcome.degradation_note(),
                    outcome.envelope().recall_mode.as_str(),
                );
                attach_rerank_witness(&mut outcome, watch.as_ref());
                // #690: memoise AFTER the witness, so a later hit renders byte-identically.
                // A degraded answer is never memoised (`recall_cacheable`).
                if let Some(key) = tool_key {
                    if recall_cacheable(&outcome) {
                        self.recall_cache.put(key, &outcome);
                    }
                }
                let content = outcome.render();
                let data = recall_json(&Ok(outcome));
                Outcome::ok_with_data(content, data)
            }
            Err(err) => match Self::startup_grace_error(&err) {
                Some(msg) => Outcome::error(msg),
                None => Outcome::error(format!("sage_recall failed: {err}")),
            },
        }
    }

    /// §13.8: commit one record **now** (verified turn end, harness path).
    ///
    /// # Errors
    ///
    /// [`SageError`] when the node is unreachable or refuses the write.
    #[cfg(feature = "live-transport")]
    pub(crate) fn commit_remember(&self, request: &RememberRequest) -> Result<(), SageError> {
        let committed = self.sage.client().commit_remember(request);
        if let Err(err) = &committed {
            // #909: one session warning on the first ownership refusal; the error is unchanged.
            announce_domain_refusal(err);
        }
        if committed.is_ok() {
            // #690: the store just changed, so nothing recalled before this commit may be
            // replayed from the turn's memo.
            self.recall_cache.clear();
            // #699 stage 2: and the turn's hot set, which is the same staleness one level out.
            jack_dynmem::note_memory_write();
            // #711 S1: coverage witness for the same write (see `remember`).
            jack_core::companion::record_write_at_seam_with_text(
                jack_core::companion::AgentId::turn(),
                "sage.commit_remember",
                "committed",
                &request.content,
            );
        }
        committed
    }

    /// #488: **stage** a harness-derived fact on the same buffer `remember_fact` uses; the
    /// verified end-of-turn commit drains it with the model's own staged facts.
    ///
    /// # Errors
    ///
    /// [`SageError`] when the node is unreachable or refuses the staging call.
    #[cfg(feature = "live-transport")]
    pub(crate) fn stage_remember(&self, request: &RememberRequest) -> Result<(), SageError> {
        let staged = self.sage.client().remember(request).map(|_| ());
        if staged.is_ok() {
            // #690: see `commit_remember` — a stage can be what a later recall returns.
            self.recall_cache.clear();
            // #699 stage 2: a staged row is recallable, so it invalidates the warm set too.
            jack_dynmem::note_memory_write();
            // #711 S1: coverage witness for the same write (see `remember`).
            jack_core::companion::record_write_at_seam_with_text(
                jack_core::companion::AgentId::turn(),
                "sage.stage_remember",
                "staged",
                &request.content,
            );
        }
        staged
    }

    /// **#871**: take this turn's staged records out of the buffer — pure memory, no network.
    ///
    /// This is the only part of the end-of-turn commit the turn thread still does. Everything the
    /// commit needs the NODE for — the per-record evidence upload, the spool write, the drain and
    /// the hold read-back — happens afterwards in [`Self::spool_taken_staged`] on a detached
    /// thread.
    #[cfg(feature = "live-transport")]
    pub(crate) fn take_staged(&self) -> Vec<RememberRequest> {
        self.sage.client().take_staged()
    }

    /// **#871**: spool records [`Self::take_staged`] already took — DISK FIRST, on the turn thread.
    ///
    /// Local writes only, so this is cheap enough to run before the turn is answered: once it
    /// returns, a kill, a crash or a bounded exit loses nothing. It returns the count that reached
    /// the outbox plus the records that did not, which the caller submits via
    /// [`Self::submit_unspooled`] on the detached thread.
    #[cfg(feature = "live-transport")]
    pub(crate) fn spool_taken_staged(
        &self,
        pending: &[RememberRequest],
    ) -> (usize, Vec<RememberRequest>) {
        self.sage.client().spool_taken_staged(pending)
    }

    /// **#871**: submit what the outbox could not carry. Network, so never on the turn thread.
    ///
    /// The refusal is logged rather than counted — by the time this runs the turn has already been
    /// answered, so the log is the only channel left.
    #[cfg(feature = "live-transport")]
    pub(crate) fn submit_unspooled(&self, unspooled: &[RememberRequest]) -> jack_sage::DrainTally {
        self.sage.client().submit_unspooled(unspooled)
    }

    /// §13.8: commit every fact the model staged this turn, returning how many landed.
    ///
    /// # Errors
    ///
    /// The first submit failure (the buffer is drained either way).
    #[cfg(feature = "live-transport")]
    pub(crate) fn commit_staged(&self) -> Result<jack_sage::StagedCommit, SageError> {
        let committed = self.sage.client().commit_staged();
        if let Err(err) = &committed {
            // #909: one session warning on the first ownership refusal; the error is unchanged.
            announce_domain_refusal(err);
        }
        if committed.is_ok() {
            // #690: the turn's staged facts just became durable, so the memo is stale.
            self.recall_cache.clear();
            // #699 stage 2: durable means recallable, so the warm set is stale by the same token.
            jack_dynmem::note_memory_write();
            // #711 S1: coverage witness for the same write (see `remember`).
            jack_core::companion::record_write_at_seam(
                jack_core::companion::AgentId::turn(),
                "sage.commit_staged",
                "committed",
            );
        }
        committed
    }

    /// #919: the unverified turn end — commit the grounded staged facts, drop the rest, and
    /// return how many ungrounded ones were dropped.
    ///
    /// # Errors
    ///
    /// The first submit failure (the buffer is drained either way).
    #[cfg(feature = "live-transport")]
    pub(crate) fn commit_grounded_staged(&self) -> Result<jack_sage::StagedCommit, SageError> {
        let counts = self.sage.client().commit_grounded_staged();
        if counts.is_ok() {
            // The same invalidations as `commit_staged`: a grounded fact is a real write even
            // though the turn did not verify, so the memo and the warm set are stale by it.
            self.recall_cache.clear();
            jack_dynmem::note_memory_write();
            jack_core::companion::record_write_at_seam(
                jack_core::companion::AgentId::turn(),
                "sage.commit_grounded_staged",
                "committed",
            );
        }
        counts
    }

    /// The contents staged this turn, read **before** the verified-end commit drains them (#448).
    #[cfg(feature = "live-transport")]
    pub(crate) fn staged_contents(&self) -> Vec<String> {
        self.sage.client().transport().staged_contents()
    }

    /// The queue's rows for THIS turn's submitted records (#831), with their scores and ids.
    ///
    /// The caller settles the row from the judge's `p_yes` and addresses the decision to its id,
    /// so the rows are returned whole rather than flattened to words. Same guards, same
    /// content attribution, same `None` contract as the read above.
    #[cfg(feature = "live-transport")]
    fn held_items(
        &self,
        submitted: &[String],
        gate_active: bool,
    ) -> Option<Vec<jack_sage::HeldItem>> {
        if submitted.is_empty() || !gate_active {
            return None;
        }
        let endpoint = self.sage.client().transport().node_endpoint()?;
        let queue = self.review_queue(endpoint)?;
        let wanted: Vec<&str> = submitted.iter().map(|content| content.trim()).collect();
        Some(
            queue
                .items
                .into_iter()
                .filter(|item| !item.content_unavailable && wanted.contains(&item.content.trim()))
                .collect(),
        )
    }

    /// The node's review queue, with an unreadable one named on `--debug` (#448).
    ///
    /// A held write must not vanish silently, so the miss is loud; `None` then means "the queue
    /// could not be read", which every caller treats as its own case rather than as an empty
    /// queue.
    #[cfg(feature = "live-transport")]
    fn review_queue(&self, endpoint: String) -> Option<jack_sage::ReviewQueue> {
        match jack_sage::ReviewClient::new(endpoint).queue(jack_sage::REVIEW_DEFAULT_LIMIT) {
            Ok(queue) => Some(queue),
            Err(err) => {
                jack_provider::debug::log(&format!(
                    "jack-memory: the node's held-memory queue could not be read, so a write its \
                     judge held may be counted as committed (#448): {err}"
                ));
                None
            }
        }
    }

    /// #831: settle THIS turn's held rows through the main route, at the verified turn end.
    ///
    /// The node's local judge holds a row it is unsure of; a hold is recoverable, but leaving a
    /// lasting memory in a 1,500-row backlog is how the store stops growing. Each held row's own
    /// verdict is therefore put to the main route by [`settle_held_items`] — the same operator
    /// decide path `/review-queue` and `rejudge` use, never a resubmit.
    ///
    /// `Some` when the queue was read, whatever it held. `None` when it could not be (the caller
    /// keeps its startup-probe fallback), when nothing was held, or when the gate is off.
    #[cfg(feature = "live-transport")]
    pub(crate) fn settle_holds(
        &self,
        submitted: &[String],
        gate_active: bool,
    ) -> Option<HeldSettle> {
        let items = self.held_items(submitted, gate_active)?;
        if items.is_empty() {
            return Some(HeldSettle::default());
        }
        let endpoint = self.sage.client().transport().node_endpoint()?;
        let client = jack_sage::ReviewClient::new(endpoint);
        Some(settle_held_items(
            &items,
            // #831 rule 3/4: `None` here is "no main route in this build", never "unreachable" —
            // an unreachable route is `SecondOpinion::Unavailable`, which holds the row.
            second_opinion_fn(true),
            &|id, decision, note| {
                client
                    .decide(id, decision, note)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
            GateLocalJudge::from_env(),
        ))
    }

    /// `sage_backlog` (spec §5): Jack's task board, from the local store (#436).
    ///
    /// The read no longer depends on the node: an absent brain cannot hide the board, and the
    /// mistake #185 guarded against (a silent empty board when no node exists) is now correct —
    /// the board really is local, and a read of an empty store is an honest empty board.
    /// `JACK_SAGE_ROLE` is not applied as a `domain` filter, exactly as before.
    pub(crate) fn backlog(&self, input: &Value) -> Outcome {
        let request: BacklogRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_backlog: invalid input: {err}")),
        };
        match self.sage.client().backlog(&request) {
            Ok(tasks) => {
                let data = serde_json::to_value(&tasks).unwrap_or(Value::Null);
                Outcome::ok_with_data(render_backlog(&tasks), data)
            }
            Err(err) => Outcome::error(format!("sage_backlog failed: {err}")),
        }
    }

    /// `sage_task` (spec §5): create or advance a task on Jack's local store (#436). Idempotent
    /// on `idempotency_key`.
    pub(crate) fn task(&self, input: &Value) -> Outcome {
        if let Err(err) = serde_json::from_value::<TaskRequest>(input.clone()) {
            return Outcome::error(format!("sage_task: invalid input: {err}"));
        }
        // `jack-sage`'s typed client no longer carries a task method (#436): the tool route is
        // served by the local store inside `CliTransport::call`, so it is dispatched there.
        match self.sage.client().transport().call("sage_task", input) {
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
                Outcome::ok_with_data(format!("task {id}: {status}"), value)
            }
            Err(err) => Outcome::error(format!("sage_task failed: {err}")),
        }
    }

    /// `sage_reflect` (spec §4): submit a per-task fitness reflection.
    pub(crate) fn reflect(&self, input: &Value) -> Outcome {
        let mut request: ReflectRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_reflect: invalid input: {err}")),
        };
        // #436 S3: a fitness reflection is session-shaped, not durable knowledge; file it with
        // the observations the gate never judges.
        request.domain = Some(jack_sage::observations_domain());
        match self.sage.client().reflect(&request) {
            // #461: the content is the node's own message, so a partial store (one half refused by
            // a validator) reads differently from a complete one instead of claiming both landed.
            Ok(value) => {
                let content = value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!("SAGE reflection recorded for: {}", request.task_summary)
                    });
                Outcome::ok_with_data(content, value)
            }
            Err(err) => {
                // #909: same one-line session warning as the write paths; the error is unchanged.
                announce_domain_refusal(&err);
                match Self::startup_grace_error(&err) {
                    Some(msg) => Outcome::error(msg),
                    None => Outcome::error(format!("sage_reflect failed: {err}")),
                }
            }
        }
    }

    /// `sage_turn` (spec §1/§6): the mid-turn recall+store cycle.
    pub(crate) fn turn(&self, input: &Value) -> Outcome {
        let mut request: TurnRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(err) => return Outcome::error(format!("sage_turn: invalid input: {err}")),
        };
        // #436 S3: the turn observation is session-shaped; it must never enter the facts domain
        // the gate judges.
        request.domain = Some(jack_sage::observations_domain());
        match self.sage.client().turn(&request) {
            Ok(value) => Outcome::ok_with_data(
                format!("SAGE turn recorded for topic: {}", request.topic),
                value,
            ),
            Err(err) => {
                // #909: same one-line session warning as the write paths; the error is unchanged.
                announce_domain_refusal(&err);
                match Self::startup_grace_error(&err) {
                    Some(msg) => Outcome::error(msg),
                    None => Outcome::error(format!("sage_turn failed: {err}")),
                }
            }
        }
    }
}

/// The model-facing text for a `sage_backlog` result: one line per task.
fn render_backlog(tasks: &[Value]) -> String {
    if tasks.is_empty() {
        return "Task board (local): no open tasks (Jack keeps its tasks in its own store)"
            .to_string();
    }
    let mut out = format!("Task board (local): {} open task(s):\n", tasks.len());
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

/// #270: the `--debug` line for one recall — outcome and lane (#436 S1b), and the elapsed
/// milliseconds, so recall cost is readable per call instead of proxied from the record refresh.
pub(crate) fn sage_recall_line(status: RecallStatus, lane: &str, ms: u128) -> String {
    format!(
        "jack-sage-recall: {} via {lane} in {ms} ms",
        status_word(status)
    )
}

/// #764: the `--debug` line for a recall the NODE REFUSED, instead of the misleading
/// `empty via keyword_only` the #345 degrade envelope used to produce.
///
/// The degrade arm wraps a failed query (`wire.rs`'s `sage_recall` `Err` branch) into an `Ok`
/// envelope carrying `query_failed`, `recall_mode = keyword_only`, and the error's own `Display`
/// in `filter_note`. On a node that answers HTTP 422 `"Too many candidates require
/// authorization; …"` because `domain_tag` was `""`, every real recall landed in that arm — and
/// the line said the store was **empty** on the keyword lane, which is a lane property, not the
/// refusal it actually was. The machine vocabulary is kept: the status token says `refused` and
/// `via {lane}` still names the lane the envelope reported, so a grep for the lane token keeps
/// working; the prose after the em dash names the refusal plainly.
pub(crate) fn sage_recall_refused_line(lane: &str, refusal: &str, ms: u128) -> String {
    format!("jack-sage-recall: refused via {lane} in {ms} ms — recall refused: {refusal}")
}

/// #764: derive the refusal phrase from a #345 degrade note, or `None` when the note does not
/// carry an HTTP status (a transport failure — the node never answered — keeps the old wording,
/// and #697's FAIL keys on that).
///
/// The note is `recall query failed ({err}); returning a degraded, empty result`, where `err` is
/// `SageError::Rejected`'s `Display`: `POST /v1/memory/hybrid: HTTP 422: {…node body…}`. The
/// phrase is read from the node's OWN body text ("too many candidates" → "too broad"), not a
/// hardcoded guess, so a different status or body cannot be reported as a too-broad query.
pub(crate) fn refusal_from_note(note: &str) -> Option<String> {
    let at = note.find("HTTP ")?;
    let rest = &note[at + "HTTP ".len()..];
    let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if code.is_empty() {
        return None;
    }
    let lower = note.to_ascii_lowercase();
    let why = if lower.contains("too many candidates") || lower.contains("too broad") {
        Some("too broad")
    } else if code.starts_with('5') {
        Some("server error")
    } else if code == "401" || code == "403" {
        Some("not authorized")
    } else {
        None
    };
    Some(match why {
        Some(phrase) => format!("{code} {phrase}"),
        None => code,
    })
}

/// #764: the line for one recall outcome, choosing the refusal wording when the degrade arm's
/// cause was a node REFUSAL (an HTTP answer) rather than a transport failure.
pub(crate) fn sage_recall_log_line(outcome: &RecallOutcome, ms: u128) -> String {
    let envelope = outcome.envelope();
    if envelope.query_failed {
        if let Some(refusal) = envelope.filter_note.as_deref().and_then(refusal_from_note) {
            return sage_recall_refused_line(envelope.recall_mode.as_str(), &refusal, ms);
        }
    }
    sage_recall_line(outcome.status(), envelope.recall_mode.as_str(), ms)
}

/// #201: the cross-session **decisions tier** of the read side — a [`jack_dynmem::RecallDeps`]
/// whose only live method is `recall_decisions`, answered by [`SageSurface::recall`].
///
/// It lives in `jack-cli` because `jack-core` must not depend on `jack-sage`; the agent splices it
/// in with `Agent::with_decision_tier`. **Fail-open and bounded:** a broken or withheld answer
/// yields no items, never an error, and the blocking wire call runs under a short wall clock so an
/// unreachable node can never stall a turn.
///
/// Only the live turn (`live-transport`) and the interactive loop (`tui`) construct it, and those
/// modules are feature-gated — an un-gated adapter is dead code (a `-D warnings` error) in the
/// default build. Gated with its call sites, not `expect`-suspended.
#[cfg(any(feature = "live-transport", feature = "tui"))]
pub(crate) struct SageDecisionRecall {
    surface: SageSurface,
    /// The last successful answer plus the one-refresh-at-a-time guard (#434). Interior mutability
    /// so `recall_decisions(&self)` can hand back the last result and start a refresh without ever
    /// blocking the request thread.
    cache: Arc<DecisionCache>,
}

/// The decisions tier's non-blocking cache (#434): the last successful recall, and a flag that
/// admits at most one background refresh at a time. A request returns the cached list immediately;
/// the wire call that fills it runs on its own thread, so a loaded or wedged node can never spend a
/// request's wall clock.
///
/// #72: `last_key` is the cue the slot was filled for. A turn repeats its cue constantly, and
/// without a key this adapter re-bought the identical ~2.4 s embed+hybrid answer on every turn:
/// sampled from three lane logs, 1,568 of 1,635 refreshes returned the same five items. Serving the
/// slot when the cue has not moved is what makes a rapid recall cheap — it is not a rate limit, so
/// a cue that changes still refreshes at once.
#[cfg(any(feature = "live-transport", feature = "tui"))]
#[derive(Default)]
struct DecisionCache {
    items: std::sync::Mutex<Vec<jack_dynmem::RecalledItem>>,
    refreshing: std::sync::atomic::AtomicBool,
    /// The cue whose answer is in `items`; cleared on a failed refresh so the next turn retries
    /// rather than serving a lie.
    last_key: std::sync::Mutex<Option<String>>,
}

/// #434: the decisions tier no longer puts a wall clock on the **request** thread at all. Before
/// this, every folded request waited up to 5 s on the wire: J2's log (pid `jack-3140810`,
/// 2026-11-01 17:54–18:56) shows `recall timed out` 464 times in 564 requests, i.e. ~39 of 62
/// minutes spent waiting. Three Jack lanes share one SAGE node and one local embedder (the
/// jack-trial `sage-gui` and its llama-server), so the embed step — two signed round-trips, ~1.1 s
/// idle on 2026-10-26 — queues behind other lanes' work. The cure is to stop blocking, not to
/// shave the clock: the last answer is served at once and the refresh runs behind the turn.
#[cfg(any(feature = "live-transport", feature = "tui"))]
impl SageDecisionRecall {
    /// Wrap a session surface as the decisions tier.
    pub(crate) fn new(surface: SageSurface) -> Self {
        Self {
            surface,
            cache: Arc::new(DecisionCache::default()),
        }
    }
}

#[cfg(any(feature = "live-transport", feature = "tui"))]
impl jack_dynmem::RecallDeps for SageDecisionRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        // The transcript tiers belong to the warm store; this adapter contributes tier B only.
        Vec::new()
    }

    fn recall_decisions(&self, cues: &str, k: usize) -> Vec<jack_dynmem::RecalledItem> {
        if k == 0 || cues.trim().is_empty() {
            return Vec::new();
        }
        // #72: a repeated cue is answered from the slot without touching the wire. A turn asks with
        // the same cue over and over (`wait_for_decisions` re-asks while it polls), and the answer
        // for it is already here — re-buying it costs ~2.4 s of node CPU each time. A cue that has
        // MOVED falls through and refreshes at once, so this never delays a new question.
        if let Ok(key) = self.cache.last_key.lock() {
            if key.as_deref() == Some(cues) {
                return self
                    .cache
                    .items
                    .lock()
                    .map(|slot| slot.iter().take(k).cloned().collect())
                    .unwrap_or_default();
            }
        }
        // #434: never block the request. Kick at most ONE background refresh (a cue change while a
        // refresh is in flight is served by the answer that refresh returns), then hand back the
        // last successful list at once. A cold tier returns empty on its first request and fills
        // within one round-trip; every later request is answered without touching the wire.
        if !self
            .cache
            .refreshing
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            let surface = self.surface.clone();
            let query = cues.to_string();
            let cache = Arc::clone(&self.cache);
            let spawned = std::thread::Builder::new()
                .name("jack-sage-decisions".to_string())
                .spawn(move || {
                    let started = std::time::Instant::now();
                    // Fail open, but NEVER silently (#322): a broken decisions tier was
                    // indistinguishable from "the store has nothing", which is how a live session
                    // lost its recall path without a line saying so.
                    match surface.recall(&query) {
                        Ok(outcome) => {
                            let items = decision_items(outcome.envelope().memories.iter());
                            let n = items.len();
                            if let Ok(mut slot) = cache.items.lock() {
                                *slot = items;
                            }
                            // Record the cue AFTER the items, so a concurrent reader can never see
                            // the new key against the old list.
                            if let Ok(mut key) = cache.last_key.lock() {
                                *key = Some(query.clone());
                            }
                            // Measured on this side because it is the number that explains the
                            // timeouts: with one shared embedder, a lane's embed queues.
                            //
                            // #436 S1b: the route is part of the line. Whether this tier was
                            // ordered by the node's reranker is the claim the S1 A/B rests on,
                            // and a line that only says "refresh records" cannot tell a `hybrid`
                            // answer from a `semantic_only` fall-open.
                            let mode = outcome.envelope().recall_mode.as_str();
                            jack_provider::debug::log(&format!(
                                "jack-sage-decisions: refresh {}{} in {} ms; tier now holds {n}",
                                status_word(outcome.status()),
                                if mode.is_empty() {
                                    String::new()
                                } else {
                                    format!(" via {mode}")
                                },
                                started.elapsed().as_millis()
                            ));
                        }
                        Err(err) => {
                            // #72: drop the key too, or the slot would keep answering this cue
                            // from a list the failed refresh never replaced, and no later turn
                            // would retry it.
                            if let Ok(mut key) = cache.last_key.lock() {
                                *key = None;
                            }
                            jack_provider::debug::log(&format!(
                                "jack-sage-decisions: recall broken ({err}); keeping the last answer"
                            ));
                        }
                    }
                    cache
                        .refreshing
                        .store(false, std::sync::atomic::Ordering::Release);
                });
            if spawned.is_err() {
                self.cache
                    .refreshing
                    .store(false, std::sync::atomic::Ordering::Release);
            }
        }
        self.cache
            .items
            .lock()
            .map(|items| items.iter().take(k).cloned().collect())
            .unwrap_or_default()
    }
}

/// Map SAGE `MemoryRecord`s onto the decisions tier's [`jack_dynmem::RecalledItem`]s (#201/#407).
/// Shared by [`SageDecisionRecall`]'s background refresh; the caller applies its own `k` cap.
#[cfg(any(feature = "live-transport", feature = "tui"))]
fn decision_items<'a>(
    records: impl Iterator<Item = &'a jack_sage::MemoryRecord>,
) -> Vec<jack_dynmem::RecalledItem> {
    records
        .map(|record| jack_dynmem::RecalledItem {
            id: record.memory_id.clone(),
            text: record.content.clone(),
            source: jack_dynmem::RecallSource::Decision,
            // A SAGE memory record is a decision/fact, not a stored user prompt (#407).
            is_prompt: false,
            // #407: a SAGE memory records who submitted it, never a session or a folder — the
            // wire carries neither. Naming the agent is what that tier can honestly say about
            // where the text came from.
            provenance: jack_dynmem::RecallProvenance {
                session: None,
                workspace: None,
                agent: Some(record.submitting_agent.clone()),
                // #656: a SAGE memory is not a stored operator turn, so it carries no such flag.
                operator_origin: false,
            },
            links: Vec::new(),
        })
        .collect()
}

/// The `remember_fact` model tool (observed name/description/schema), backed by [`SageSurface`].
pub(crate) struct RememberFactTool {
    surface: SageSurface,
}

impl RememberFactTool {
    /// Build the record tool over a shared surface, so it routes to the same node as the kanban
    /// tools (#140, re-aimed by #185).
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
        remember_fact_schema(jack_sage::replaces_enabled())
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        self.surface.remember(&input)
    }
}

/// The `sage_recall` model tool (#322 point 1), backed by the same shared [`SageSurface`].
///
/// This is the read half of the observed `sage_turn` surface, split out because the bundled node
/// serves **no** turn/kanban write RPC: recall is the `POST /v1/embed` +
/// `POST /v1/memory/hybrid` wire (fall-open to `POST /v1/memory/query`, #436 S1b). Exposing it
/// gives the main agent a recall path that needs no write route at all.
pub(crate) struct SageRecallTool {
    surface: SageSurface,
}

impl SageRecallTool {
    fn new(surface: SageSurface) -> Self {
        Self { surface }
    }
}

#[async_trait]
impl Tool for SageRecallTool {
    fn name(&self) -> &str {
        "sage_recall"
    }

    fn description(&self) -> &str {
        SAGE_RECALL_DESCRIPTION
    }

    fn schema(&self) -> Value {
        serde_json::from_str(SAGE_RECALL_SCHEMA).expect("sage_recall schema is valid JSON")
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        self.surface.recall_tool(&input)
    }
}

/// A model-facing SAGE kanban tool (#140), backed by a shared [`SageSurface`].
///
/// The four tools (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) are the client surface
/// of spec §5/§1, advertised to the model so Jack's task board is reachable from a session. Since
/// #436 the board and its writes are served locally by `jack-tasks`; the tools keep their names.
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
/// Jack's `--invoke-tool` test surface). Every tool shares **one** [`SageSurface`], so they route
/// to the same node (#140, re-aimed by #185). `remember_fact` and `sage_recall` are the record/read
/// pair the main agent uses; `sage_recall` is the recall path that needs no kanban write RPC
/// (#322 point 1).
pub(crate) fn register(set: &mut ToolSet) {
    register_with(set, SageSurface::for_session());
}

/// The session's SAGE surface, built once so the tool set and the §13 memory capture (#303 S2)
/// share one client rather than constructing two.
#[cfg(feature = "live-transport")]
pub(crate) fn session_surface() -> SageSurface {
    SageSurface::for_session()
}

/// Register ONE of the node-backed tools by name (#885's re-offer).
///
/// `register_with` adds all six and is what a launch wants; a re-offer must add only the names it
/// took away, so this is the per-name seam. Unknown names are ignored rather than panicking: the
/// caller's list is `surface::NODE_BACKED_TOOLS`, which is exactly these three.
#[cfg(any(feature = "live-transport", test))]
pub(crate) fn register_node_tool(set: &mut ToolSet, surface: SageSurface, name: &str) {
    match name {
        "sage_recall" => {
            set.register(Arc::new(SageRecallTool::new(surface)));
        }
        "sage_reflect" => {
            set.register(Arc::new(SageReflectTool::new(surface)));
        }
        "sage_turn" => {
            set.register(Arc::new(SageTurnTool::new(surface)));
        }
        _ => {}
    }
}

/// Register the SAGE model tools over a caller-supplied surface (so the `--sage-board` probe can
/// inspect the surface it registered the tools over).
pub(crate) fn register_with(set: &mut ToolSet, surface: SageSurface) {
    set.register(Arc::new(RememberFactTool::new_with(surface.clone())));
    set.register(Arc::new(SageRecallTool::new(surface.clone())));
    set.register(Arc::new(SageBacklogTool::new(surface.clone())));
    set.register(Arc::new(SageTaskTool::new(surface.clone())));
    set.register(Arc::new(SageReflectTool::new(surface.clone())));
    set.register(Arc::new(SageTurnTool::new(surface)));
}

/// The §13 (#303 S2) write path: a `jack-core` [`MemorySink`] over the session's SAGE client.
///
/// The type is sent **explicitly** — the wire defaults an untyped `sage_remember` to `fact`, which
/// would file every turn-end observation as durable knowledge (§13.3) — and so is the domain, so a
/// harness write can never land in the bookkeeping namespace that recall drops wholesale.
#[cfg(feature = "live-transport")]
#[derive(Debug, Clone)]
struct SageMemorySink {
    surface: SageSurface,
}

#[cfg(feature = "live-transport")]
impl MemorySink for SageMemorySink {
    fn write(&self, record: &MemoryRecord) -> Result<(), String> {
        // #436: a **task** record is Jack's own bookkeeping, not SAGE memory. It goes to the local
        // task store, so it never reaches the node or SAGE's managed judge.
        if record.kind == MemoryKind::Task {
            return self
                .surface
                .sage
                .client()
                .transport()
                .task_store()
                .create(&record.content, Some(record.domain.as_str()), None)
                .map(|_| ())
                .map_err(|err| err.to_string());
        }
        // #436: lifecycle noise ("Turn ended (…)", "Session ended (…)") is dropped BEFORE the
        // submit, mirroring SAGE's own `isLowValueObservation`. A genuine observation still
        // flows; a low-value record is a successful no-op, not a failure.
        if is_low_value_observation(record) {
            return Ok(());
        }
        let mut request = RememberRequest::new(record.content.clone());
        // The Task arm returned above; a Fact is a durable knowledge record, everything else an
        // observation.
        request.memory_type = Some(match record.kind {
            MemoryKind::Fact => jack_sage::MemoryType::Fact,
            _ => jack_sage::MemoryType::Observation,
        });
        request.domain = Some(match record.kind {
            // #436 S3: facts live in the ONE domain the memory gate judges — same rule as the
            // model's `remember_fact`.
            MemoryKind::Fact => jack_sage::facts_domain(),
            _ => record.domain.clone(),
        });
        request.confidence = Some(record.confidence);
        request.tags = Some(record.tags.clone());
        // §13.8: this path IS the verified turn end, so it commits directly — it must never go
        // back through the staging arm (`remember`), which would stage a record no later turn
        // would ever flush.
        self.surface
            .commit_remember(&request)
            .map_err(|err| err.to_string())
    }

    fn stage(&self, record: &MemoryRecord) -> Result<(), String> {
        // #488: the harness-derived fact joins the SAME staging buffer the model's
        // `remember_fact` writes to, so `finish_turn` commits it through the one verified path.
        // A Fact must be committed as `fact` in the facts domain (the gate's scope), exactly as
        // `remember()` does for a model-staged fact.
        let mut request = RememberRequest::new(record.content.clone());
        request.memory_type = Some(jack_sage::MemoryType::Fact);
        request.domain = Some(jack_sage::facts_domain());
        request.confidence = Some(record.confidence);
        request.tags = Some(record.tags.clone());
        // #807: a correction is staged as a SUPERSEDING fact. Both fields ride only when the
        // record names a target, so every other staged fact keeps today's wire body.
        request.replaces_memory_id = record.replaces_memory_id.clone();
        request.replacement_reason = record.replacement_reason.clone();
        self.surface
            .stage_remember(&request)
            .map_err(|err| err.to_string())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        self.finish_turn_with_gate(verified, jack_sage::judge_server::gate_active())
    }
}

#[cfg(feature = "live-transport")]
impl SageMemorySink {
    /// [`MemorySink::finish_turn`], with the node's gate state passed in so a test needs no
    /// process-wide env mutation (#448).
    fn finish_turn_with_gate(
        &self,
        verified: bool,
        gate_active: bool,
    ) -> Result<TurnCommit, String> {
        if verified {
            // #448: the review queue is device-wide, so THIS turn's held writes can only be
            // attributed by exact content. Snapshot the contents before the commit drains them.
            let submitted = self.surface.staged_contents();
            // #497: the end-of-turn commit does NOT run on the turn thread any more.
            //
            // It used to: `capture.finish_turn` is called from `run_with_impl` in jack-core
            // (`agent.rs`) BEFORE the turn's result is delivered, so a node that held the submit
            // kept the whole turn alive for as long as the hold lasted. An operator message typed
            // in that window was classified MID-TURN by the driver (`interactive.rs`, the
            // `input_submit_line("queued", ..)` arm) and only became the next turn once the commit
            // returned — while the pane had already promised "queued — the model sees it at the
            // next tool call" with the tool loop over.
            //
            // So the staged records are handed to the SAME durable outbox the slow-node path
            // already spools to (#125/#556), and the backoff retrier delivers them. `queued` is
            // the count the spool call itself returned — the records that really went into the
            // outbox — never a `committed` tally this path cannot know yet.
            // #871: the commit's NETWORK half is off the turn thread too, not just its
            // hold read-back.
            //
            // #497 detached the read-back, but `queue_staged` still ran here, and it submits:
            // each record pays an evidence upload (#457) before it can be spooled, and every
            // submit waits on the node. A slow node therefore held the TURN open for the whole
            // buffer — 23 staged records at a ~44 s upload each was a 1008 s tail, during which
            // the operator's next message could not start a turn.
            //
            // So the turn thread takes the buffer (pure memory, no I/O) and answers at once; the
            // spool, the drain and the hold read-back all run detached. Nothing is lost by that:
            // the outbox and its retrier are the delivery path either way, and the records are
            // handed over before the turn is answered.
            // #871: DISK FIRST, and it is why the exit no longer has to wait long.
            //
            // The evidence upload moved next to the SUBMIT (in the drain), not to queue time, so
            // the spool is only a local write per record. That is cheap enough to stay on the turn
            // thread — and it must, because the moment it returns, every record is on disk in
            // queue order and a kill, a crash or a shutdown loses nothing. Only what the outbox
            // could not take (an unarmed or failed outbox) still needs the network, and only that
            // goes to the detached worker.
            let pending = self.surface.take_staged();
            let handed = pending.len();
            if !pending.is_empty() {
                let (queued, unspooled) = self.surface.spool_taken_staged(&pending);
                if queued > 0 || !unspooled.is_empty() {
                    // The drain and the hold read-back are the slow half: network, so detached.
                    let submitted = submitted.clone();
                    // #871: onto the SESSION's one commit thread, not a fresh thread per turn. Two
                    // turns must keep their commit order, and the exit has to be able to join it.
                    // #928: ONE closure for both halves, so the outcome is reported once.
                    self.surface
                        .queue_commit(Box::new(move |surface: &SageSurface| {
                            commit_verified_detached(surface, submitted, gate_active, unspooled);
                        }));
                }
            }
            // The count reported is what the turn thread actually handed over. A record the outbox
            // refuses from the detached thread is logged, not returned — by then the turn has been
            // answered. `committed` stays 0 by the argument above: this path cannot know what the
            // node has taken yet.
            Ok(TurnCommit {
                committed: 0,
                dropped: 0,
                held: 0,
                held_verdicts: Vec::new(),
                unjudged: 0,
                unverified: 0,
                queued: handed,
            })
        } else {
            // §13.8 (`:530`): an unverified turn used to drop EVERYTHING staged. #919 keeps the
            // half the model actually grounded — the check that ran, the file it read — because
            // grounding does not depend on the turn's verdict: the check ran whether or not the
            // goal proved out. Only the asserted-with-nothing facts are dropped, and that count
            // is what the harness makes visible (#303 M2).
            match self.surface.commit_grounded_staged() {
                Ok(counts) => Ok(TurnCommit {
                    committed: counts.committed,
                    dropped: counts.ungrounded_dropped,
                    held: counts.held,
                    held_verdicts: Vec::new(),
                    unjudged: 0,
                    unverified: counts.unverified,
                    queued: counts.queued,
                }),
                // A failed grounded commit must SAY so rather than report a bare drop count: the
                // grounded facts the model believes it kept are the ones at risk.
                Err(err) => Err(commit_failure_reason(&err.to_string())),
            }
        }
    }
}

/// **#497**: the verified turn end, off the turn thread.
///
/// The staged records are already in the durable outbox and the backoff retrier will deliver
/// them, so nothing here is load-bearing for delivery — the record is safe on disk whether or not
/// this thread ever runs. What it exists for is the **hold evidence** (#448/#831/#798): a queued
/// write can still be held by the node's gate, and that read-back can only happen once the node
/// has seen the record. The turn thread must not wait for a slow node — that is the whole of
/// #497 — so the read-back runs here instead, and a hold still settles and warns without the
/// operator waiting for it.
///
/// # Errors
///
/// A read-back failure, logged by the caller. Never a lost record: the outbox owns delivery.
#[cfg(feature = "live-transport")]
fn commit_verified_detached(
    surface: &SageSurface,
    submitted: Vec<String>,
    gate_active: bool,
    unspooled: Vec<RememberRequest>,
) {
    // One attempt now, on this thread, so the read-back below describes records the node has
    // actually seen. A node still too slow leaves the record queued and the retrier keeps at it.
    let mut tally = surface.drain_outbox_on_exit().unwrap_or_default();
    if !unspooled.is_empty() {
        // Nowhere to queue these: submit them here and add what that achieved, so one report
        // covers the whole turn instead of the outbox half alone.
        let inline = surface.submit_unspooled(&unspooled);
        tally.delivered += inline.delivered;
        tally.held += inline.held;
        tally.failed += inline.failed;
    }
    report_commit_outcome(surface, &submitted, gate_active, tally);
}

/// Say how a detached commit went (#928): settle this turn's held rows, then report.
///
/// The turn was answered long before this runs, so this is the only place the outcome can be told
/// at all. Both detached paths — the outbox drain and the inline submit of what the outbox could
/// not carry — funnel their tally through here, so neither can report nothing.
#[cfg(feature = "live-transport")]
fn report_commit_outcome(
    surface: &SageSurface,
    submitted: &[String],
    gate_active: bool,
    tally: jack_sage::DrainTally,
) {
    let (queued_held, held_verdicts, failed) = match surface.settle_holds(submitted, gate_active) {
        Some(settle) => {
            for verdict in &settle.verdicts {
                jack_provider::debug::log(&format!("sage-submit: queued write: {verdict}"));
            }
            (
                settle.held,
                settle.held_verdicts,
                tally.failed + settle.failed,
            )
        }
        // #708 layer 3: a judge that cannot be asked is a STATE of this session; raised through
        // the once-per-cause watch rather than once per record.
        None => {
            if let Some(reason) = crate::sage_node::judge_unavailable() {
                crate::vitals::warn_cause(crate::vitals::Cause::JudgeTimeout, &reason);
            }
            (0, Vec::new(), tally.failed)
        }
    };
    // A row read back `proposed` is often also in the queue, so the two counts overlap: the larger
    // is this turn's held count, never the sum.
    let held = queued_held.max(tally.held);
    // Record it for a caller that arrives after the turn was answered (#928).
    *surface
        .last_commit
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(CommitOutcome {
        committed: tally.delivered,
        held,
        held_verdicts: held_verdicts.clone(),
        failed,
    });
    // The debug line always carries the real numbers; the operator gets at most one quiet line,
    // and only when there is something to say.
    jack_provider::debug::log(&format!(
        "jack-memory: detached commit done committed={} held={held} failed={failed} verdicts={}",
        tally.delivered,
        held_verdicts.join("; ")
    ));
    if let Some(line) = commit_report(tally.delivered, held, &held_verdicts, failed) {
        crate::notice_sink::emit(&line);
    }
}

/// The one quiet operator line for a detached commit's outcome (#928), or `None` when there is
/// nothing to report.
///
/// The turn is already answered by the time this can be built, so it is the only place `committed`,
/// `held` and `failed` can be told at all. `held` carries the node's own reason and probability,
/// the first one only: this is a notice, not the review queue.
#[cfg(feature = "live-transport")]
fn commit_report(
    committed: usize,
    held: usize,
    held_verdicts: &[String],
    failed: usize,
) -> Option<String> {
    let mut parts = Vec::new();
    if committed > 0 {
        parts.push(format!("stored {committed} fact(s) in SAGE"));
    }
    if held > 0 {
        let verdicts = match held_verdicts.first() {
            Some(verdict) => format!(" ({verdict})"),
            None => String::new(),
        };
        parts.push(format!("{held} fact(s) held for review{verdicts}"));
    }
    if failed > 0 {
        parts.push(format!("{failed} fact(s) failed"));
    }
    (!parts.is_empty()).then(|| format!("memory: {}", parts.join("; ")))
}

/// The verified turn end for a single-tool run (`--invoke-tool --invoke-tool-commit`, #364).
///
/// `--invoke-tool remember_fact` on its own only **stages**: with `commit_on_remember` off (the
/// production config) the request lands in this process's buffer and dies with it, so a
/// store-then-recall witness — two processes, one store and one read — can never observe a node
/// write. This is the same end a real turn takes (`SageMemorySink::finish_turn` with
/// `verified = true`): commit what the tool staged, over the **same** surface the tool staged into.
/// It is deliberately not a second write route.
///
/// # Errors
///
/// [`String`] when the run has no live node (nothing can be committed from a process buffer) or
/// when the node refuses the write — both named in words that say the facts were NOT stored.
pub(crate) fn finish_tool_run(surface: &SageSurface) -> Result<jack_sage::StagedCommit, String> {
    #[cfg(feature = "live-transport")]
    {
        if !surface.is_live() {
            return Err(
                "this run has no live SAGE node, so the staged record cannot be committed — a \
                 store-and-recall witness needs a node write, not a process buffer"
                    .to_string(),
            );
        }
        surface
            .commit_staged()
            .map_err(|err| commit_failure_reason(&err.to_string()))
    }
    #[cfg(not(feature = "live-transport"))]
    {
        let _ = surface;
        Err(
            "this build has no `live-transport` feature, so nothing can be committed — build the \
             witness with `--features live-transport`"
                .to_string(),
        )
    }
}

/// #448: one held row as the turn reports it — the node's own reason plus the probability its
/// judge scored. The node already phrases the reason, so it is quoted **verbatim**; only an
/// empty reason is filled in from `p_yes`, and a zero/unrecorded p is named without a verdict
/// detail.
///
/// #488: the filled-in phrase is Jack's own vocabulary, and the turn-end read-back is a
/// time-scoped observation — the record was `proposed` when sampled and can be committed by
/// consensus moments later (job 177498 at sha 03556093: held at read-back, committed 0.086 s
/// later). So the fallback states pending consensus, not review-queue vocabulary.
///
/// Gated with its only caller, [`settle_held_items`], which is `live-transport`-only: no test
/// reaches it, so a `test`-inclusive gate would leave it dead in a default-feature test build.
#[cfg(feature = "live-transport")]
fn held_verdict_text(item: &jack_sage::HeldItem) -> String {
    let reason = item.reason.trim();
    if !reason.is_empty() {
        return reason.to_string();
    }
    let scored = item.p_yes.is_finite() && item.p_yes > 0.0;
    if scored {
        format!("pending consensus at read-back (p={:.2})", item.p_yes)
    } else {
        "pending consensus at read-back".to_string()
    }
}

/// #364: why a turn-end memory commit failed, in words that name the real cause. While the node
/// reports first-time setup, the pinned node refuses companion writes until app-v24 activates
/// (`internal/abci/appv24_memory_lifecycle.go`), so the transport string is a symptom of a wait —
/// saying that, with the live block height, is what stops "memory silently stays empty".
#[cfg(feature = "live-transport")]
fn commit_failure_reason(err: &str) -> String {
    if crate::sage_node::startup_grace_active() {
        format!(
            "{} — the node refused the write, so the facts staged this turn were NOT stored. \
             Re-state them once first-time setup completes.",
            crate::sage_node::startup_grace_message()
        )
    } else {
        err.to_string()
    }
}

/// #909: the ONE session line for a domain-claim refusal, or `None` when this is not one.
///
/// The node's refusal is permanent for the session — the companion does not OWN the base domain
/// the write targeted — so the operator must learn it once, with the domain and the two ways out.
/// The error itself is returned unchanged beside this line (see [`announce_domain_refusal`]), so
/// the model still sees that the write failed.
///
/// Ungated: the model-facing `remember` tool exists in a default build too, so the call sites do.
fn domain_refusal_line(err: &SageError) -> Option<String> {
    let domain = err.domain_claim_restricted()?;
    Some(format!(
        "warning: the SAGE node refuses memory writes: this companion does not own the domain \
         `{domain}`, every write to it will be refused and nothing is being stored. Fix: set \
         {env} to a domain this companion owns, or have a local administrator assign/reassign \
         the domain to the companion. Permanent for this session — it keeps failing until you \
         restart.",
        env = DOMAIN_ENV
    ))
}

/// The env var the warning names as the first remedy.
const DOMAIN_ENV: &str = "JACK_SAGE_DOMAIN";

/// The once-per-process latch for [`domain_refusal_line`].
///
/// One write refusal is a *state*, and a refused write happens on most turns: a line per write
/// would bury the transcript the line exists to warn (the same reasoning as `vitals::warn_once`).
static DOMAIN_REFUSAL_WARNED: std::sync::Once = std::sync::Once::new();

/// #909: raise the refusal warning **through a given emitter**, at most once per process.
///
/// The emitter is a parameter so a test can drive the once-guard through a counter without
/// capturing real stderr; the production caller passes [`crate::notice_sink::emit`].
fn warn_domain_refusal_once_with(err: &SageError, emit: impl Fn(&str)) {
    let Some(line) = domain_refusal_line(err) else {
        return;
    };
    DOMAIN_REFUSAL_WARNED.call_once(|| emit(&line));
}

/// #909: raise the refusal warning on the session channel (TUI transcript, else stderr).
///
/// Never on stderr while a screen may be drawn: a refused write can land mid-session, and raw
/// bytes there are painted under the frame ratatui does not repaint (#746). `notice_sink` is
/// `live-transport`-gated (the TUI implies that feature and only the interactive launcher installs
/// a sink), so the no-feature build writes stderr directly — there is no screen to protect there.
fn announce_domain_refusal(err: &SageError) {
    warn_domain_refusal_once_with(err, |line| {
        #[cfg(feature = "live-transport")]
        crate::notice_sink::emit(line);
        #[cfg(not(feature = "live-transport"))]
        eprintln!("{line}");
    });
}

/// Arm §13 turn-end memory capture (#303 S2) over a **live** session surface.
///
/// `Err` when no node is reachable: capture stays off and the turn path is unchanged — the
/// existing startup notice already names the absent bridge loudly (`startup_notice`), so this is
/// not a second warning. The fail-soft warning for a bridge that dies *mid-session* is emitted by
/// `jack_core::memory::MemoryCapture` itself, once per session.
#[cfg(feature = "live-transport")]
pub(crate) fn memory_capture(surface: &SageSurface) -> Result<MemoryCapture, String> {
    if !surface.is_live() {
        return Err("no reachable SAGE node".to_string());
    }
    Ok(MemoryCapture::new(
        Arc::new(SageMemorySink {
            surface: surface.clone(),
        }),
        // #436 S3: the capture's own `domain` field is a legacy single-domain value; the sink
        // derives the real split domain per record kind. Seed it with the observation domain (the
        // default record kind) so the field can never read as the judged facts domain.
        jack_sage::observations_domain(),
    ))
}

/// One `--sage-board` step record: `{tool, status, content, data}` (the same shape
/// `--invoke-tool` prints), so the board probe's raw output is machine-readable.
async fn board_step(set: &ToolSet, tool: &str, input: Value) -> Value {
    let ctx = ToolContext {
        workspace_root: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        call_id: "sage-board".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: None,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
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
        Outcome::Error { message, .. } => {
            json!({ "tool": tool, "status": "error", "content": message, "data": Value::Null })
        }
        Outcome::Denied { reason, .. } => {
            json!({ "tool": tool, "status": "denied", "content": reason, "data": Value::Null })
        }
    }
}

/// The one-line join notice: the 12-hex prefix of the agent id the shared key derives (#260 §3).
/// `None` when no readable 32-byte key is available — the wire reports a missing identity loudly on
/// its own, so this notice never invents one.
fn join_line() -> Option<String> {
    let key = std::env::var("SAGE_AGENT_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    let seed = std::fs::read(std::path::PathBuf::from(key.trim())).ok()?;
    let id = jack_sage::SageSigner::from_seed(&seed)
        .ok()?
        .agent_id()
        .to_string();
    let prefix = id.get(..12).unwrap_or(&id);
    Some(format!("SAGE: joined the running brain as agent {prefix}…"))
}

/// The first 16 hex characters of a derived agent id: enough to tell two identities apart in a
/// warning, and deliberately **not** the key or its path (#322).
fn agent_id_prefix(id: &str) -> String {
    id.chars().take(16).collect()
}

/// `jack sage remote add|remove|list` — the #691 opt-in remote managed node.
///
/// Provisioning is the ONLY writer of the pin record, and it refuses to write without `--yes`: the
/// fingerprint is shown first, so an operator confirms a key they have seen rather than accepting a
/// silently-inherited one. Nothing here touches the local sentinel, the node's own config, or any
/// project file — the default local-only path is untouched.
pub(crate) fn remote_cmd(cmd: &SageRemoteCommand) -> Result<Vec<String>, String> {
    let config_home = jack_sage::remote::config_home().ok_or_else(|| {
        "jack: cannot resolve Jack's config home to hold the pin (set JACK_CONFIG_DIR or HOME)"
            .to_string()
    })?;
    match cmd {
        SageRemoteCommand::Add { url, yes } => {
            let origin = jack_sage::remote::normalise_origin(url);
            if !origin.starts_with("https://") {
                return Err(format!(
                    "jack: refusing to pin {url}: a remote node must be https://, so its identity \
                     can be proven by a TLS handshake. A plaintext address carries no proof."
                ));
            }
            // The pin is learned from a LIVE handshake, then shown. `probe` deliberately does NOT
            // trust what it learned for data — seeing a key is not the same as pinning it.
            let probed = jack_sage::remote::probe(&origin).map_err(|detail| {
                format!("jack: cannot read the identity of {origin}: {detail}")
            })?;
            let known = match jack_sage::remote::read_pin(&config_home) {
                Ok(pin) => pin,
                Err(detail) => {
                    return Err(format!(
                        "jack: the existing pin record is unusable ({detail}); remove it from {} \
                         and re-pin",
                        jack_sage::remote::record_path(&config_home).display()
                    ))
                }
            };
            let mut lines = vec![format!("remote node: {}", probed.url)];
            lines.push(format!("key (spki sha256): {}", probed.pin_sha256));
            if let Some(old) = known.as_ref() {
                if old.matches_origin(&probed.url) && old.pin_sha256 != probed.pin_sha256 {
                    // A re-key is a NEW identity. Say it plainly: this is the arm where silently
                    // following the new key would be TOFU forever.
                    lines.push(format!(
                        "warning: this node previously presented {} — a re-key is a NEW identity, \
                         not the one already pinned. Re-pinning replaces it.",
                        old.pin_sha256
                    ));
                }
            }
            if !yes {
                lines.push(format!(
                    "not pinned yet: re-run with --yes to pin {} for {}. Until then this node is \
                     refused, and Jack stays on its own local node.",
                    probed.pin_sha256, probed.url
                ));
                return Ok(lines);
            }
            let path = jack_sage::remote::write_pin(&config_home, &probed)?;
            lines.push(format!("pinned: {} -> {}", probed.url, path.display()));
            lines.push(format!(
                "to use it: JACK_SAGE_URL={} (the pin alone does not point Jack at the node)",
                probed.url
            ));
            Ok(lines)
        }
        SageRemoteCommand::Remove => {
            let removed = jack_sage::remote::clear_pin(&config_home)?;
            Ok(vec![if removed {
                "forgot the pinned remote node; Jack will refuse it until it is pinned again"
                    .to_string()
            } else {
                "no pinned remote node to forget".to_string()
            }])
        }
        SageRemoteCommand::List => match jack_sage::remote::read_pin(&config_home) {
            Ok(Some(pin)) => Ok(vec![
                format!("remote node: {}", pin.url),
                format!("key (spki sha256): {}", pin.pin_sha256),
                format!("pinned at: {} (unix)", pin.added_at),
                format!(
                    "record: {}",
                    jack_sage::remote::record_path(&config_home).display()
                ),
            ]),
            Ok(None) => Ok(vec![
                "no remote node is pinned; Jack uses its own local node (the default)".to_string(),
                "to opt in: jack sage remote add --url https://<host>:<port>".to_string(),
            ]),
            Err(detail) => Err(format!("jack: the pin record is unusable: {detail}")),
        },
    }
}

/// The lane's own SAGE identity (#537): the fleet launcher exports `JACK_SAGE_ROLE=<lane name>`
/// believing it grants the lane "its OWN SAGE principal". It never did — the only consumer was
/// `with_domain`, a request DOMAIN FILTER, and the live path did not even apply that. One reader,
/// so the role is resolved the same way everywhere.
fn sage_role() -> Option<String> {
    std::env::var("JACK_SAGE_ROLE")
        .ok()
        .map(|role| role.trim().to_string())
        .filter(|role| !role.is_empty())
}

/// The name `POST /v1/agent/register` asks to be called. Pure, so the rule is a test rather than
/// something only a live node can exercise: a lane registers as ITSELF, and only a session with no
/// lane at all falls back to plain "jack".
fn register_name(role: Option<&str>) -> &str {
    role.unwrap_or("jack")
}

/// A loud startup notice when SAGE cannot reach its node (#185/#147): an absent brain is announced
/// at session start — **on the ordinary screen, before any terminal takeover** — instead of being
/// deferred to a board that would read empty. `None` when the session surface is live.
///
/// Callers print this themselves (the interactive TUI prints it before entering the alternate
/// screen; stderr written after the TUI owns the terminal would corrupt the composer).
pub(crate) fn startup_notice() -> Option<String> {
    match SageSurface::from_env() {
        Ok(surface) => match &*surface.sage.client().transport().mode() {
            TransportMode::Broken(err) => Some(format!(
                "warning: SAGE node unavailable — {err}. Recall will fail loudly; the task board \
                 is local and keeps working."
            )),
            // The explicit node was refused: the board is NOT local-and-working here, it is
            // refused with the rest of the surface (#207 CASE B).
            TransportMode::Refused(err) => Some(format!(
                "warning: SAGE node refused — {err}. Recall and the task board will fail loudly; \
                 unset JACK_SAGE_URL to use Jack's own node."
            )),
            _ => None,
        },
        Err(err) => Some(format!(
            "warning: SAGE configuration error — {err}. Recall will fail loudly; the task board \
             is local and keeps working."
        )),
    }
}

/// The review surface's client (#436 S2), pointed at **Jack's own** node.
///
/// [`SageSurface::for_session`] is walked first on purpose: it is the path that ensures Jack's own
/// node and points `JACK_SAGE_URL` at it, so the review client can never be built against a
/// stranger's node. A broken surface is returned as its own reason — the queue must not read as
/// empty when the node could not be asked.
fn review_client() -> Result<jack_sage::ReviewClient, String> {
    let surface = SageSurface::for_session();
    if let TransportMode::Broken(err) | TransportMode::Refused(err) =
        &*surface.sage.client().transport().mode()
    {
        return Err(format!("SAGE node unavailable — {err}"));
    }
    jack_sage::ReviewClient::from_env()
        .ok_or_else(|| "SAGE node unavailable — no node address is configured".to_string())
}

/// How many node pages one `/review-queue` listing will follow. The node clamps one page to
/// [`REVIEW_MAX_VISIBLE`](jack_sage::REVIEW_MAX_VISIBLE); the bound keeps a misbehaving cursor
/// from looping forever, and the listing still says rows remain when it stops early.
const MAX_REVIEW_QUEUE_PAGES: usize = 64;

/// The full held-memory listing (#436 S2, #498). Every visible row the node enumerates, page by
/// page, rendered as text. An empty queue says so explicitly; a node that could not be read is
/// an `Err`, never a confident zero.
///
/// # Errors
///
/// The reason the queue could not be read (unreachable node, encrypted dashboard, no route, or a
/// body that is not the node's queue shape).
pub(crate) fn review_list(limit: usize) -> Result<String, String> {
    let client = review_client()?;
    let mut queue = client.queue(limit).map_err(|err| err.to_string())?;
    let mut pages = 1;
    while let Some(cursor) = queue.next_cursor.clone().filter(|c| !c.is_empty()) {
        if pages >= MAX_REVIEW_QUEUE_PAGES {
            break;
        }
        let page = client
            .queue_page(limit, Some(&cursor))
            .map_err(|err| err.to_string())?;
        queue.items.extend(page.items);
        // `count` is the node's per-page visible count; the total is the rows we now hold.
        queue.count = queue.items.len();
        queue.next_cursor = page.next_cursor;
        pages += 1;
    }
    Ok(render_review_queue(&queue))
}

/// One operator decision on a held memory (`accept`|`reject`), returning the node's receipt.
///
/// # Errors
///
/// A missing id, an unreachable node, or the node refusing the decision — each named.
pub(crate) fn review_decide(
    decision: jack_sage::ReviewDecision,
    memory_id: &str,
    note: &str,
) -> Result<String, String> {
    let id = memory_id.trim();
    if id.is_empty() {
        return Err(format!(
            "review-queue: a memory id is required — copy it from /review-queue, e.g. /review-queue {} <id>",
            decision.as_str()
        ));
    }
    let receipt = review_client()?
        .decide(id, decision, note)
        .map_err(|err| err.to_string())?;
    let note = receipt.note.trim();
    Ok(if note.is_empty() {
        format!(
            "review-queue: {} recorded for {}",
            receipt.decision, receipt.memory_id
        )
    } else {
        format!(
            "review-queue: {} recorded for {} — {note}",
            receipt.decision, receipt.memory_id
        )
    })
}

/// `/review-queue [list | accept <id> [note] | reject <id> [note]]` — the whole operator surface in one
/// place, so the TUI and the hidden `--sage-review` CLI cannot drift apart (#436 S2).
///
/// # Errors
///
/// As [`review_list`] / [`review_decide`], plus an unknown subcommand.
pub(crate) fn review_report(args: &str) -> Result<String, String> {
    match parse_review_args(args)? {
        ReviewAction::List { limit } => review_list(limit),
        ReviewAction::Decide {
            decision,
            memory_id,
            note,
        } => review_decide(decision, &memory_id, &note),
        ReviewAction::Rejudge {
            dry_run,
            limit,
            batch,
            pause_ms,
            show,
            second_opinion,
            accept_on_second,
            types,
            gate,
        } => review_rejudge(&RejudgeOptions {
            dry_run,
            limit,
            batch,
            pause_ms,
            show,
            second_opinion,
            accept_on_second,
            types,
            replay: gate.is_some(),
        }),
    }
}

/// What one `rejudge` invocation was asked to do (#798). Grouped rather than threaded as loose
/// parameters: the flags multiply, and every one of them changes the meaning of a live write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RejudgeOptions {
    /// Write nothing; say what would be settled.
    pub(crate) dry_run: bool,
    /// How many rows to act on at most.
    pub(crate) limit: usize,
    /// How many rows per wave.
    pub(crate) batch: usize,
    /// Milliseconds to pause after each judgement.
    pub(crate) pause_ms: u64,
    /// Print each row's type, domain and opening text.
    pub(crate) show: bool,
    /// Re-score would-rejects on the main route; reject only on agreement.
    pub(crate) second_opinion: bool,
    /// Put every row to the main route and ACCEPT the ones it says are lasting (#798 follow-up).
    pub(crate) accept_on_second: bool,
    /// Only these memory types, when any were named.
    pub(crate) types: Vec<String>,
    /// Score the rows under this gate rule (#831). `false` is the shipped, gate-route sweep.
    pub(crate) replay: bool,
}

/// #798 item 4: **re-ask the current judge** for every held row and settle each one on its answer.
///
/// SAGE never re-judges a held row by itself. A row held while the judge was loading, or while it
/// was throttled past the gate's deadline, therefore stays held for as long as nobody decides it —
/// 1,400+ rows and 31 days on the operator's store. This sweep is the drain: it puts each row back
/// in front of the judge that answers NOW and settles it the way that judge would have.
///
/// The question is SAGE's own `lasting` question, quoted from its `internal/hunch/checks.go`
/// (`sage-lasting/1`), because a re-judge answered against different wording settles the row on a
/// standard the gate never applied. The verdict is read as a **probability**, from the same
/// `logprobs` SAGE's own judge client reads, so the gate's thresholds apply unchanged:
/// [`REJUDGE_ACCEPT_AT`] commits, [`REJUDGE_REJECT_BELOW`] rejects, and the band between them —
/// where the gate itself would hold — stays held.
///
/// Rows are settled through the **operator decide path**, never a resubmit: a resubmit re-enters
/// the store's write path and would mint a second record for a memory that already exists, so the
/// backlog would grow as it was drained. The node re-runs its own built-in checks when it applies
/// the decision, so a wrong accept is still caught there.
///
/// Three properties the sweep keeps:
///
/// * **Never floods the judge.** The judge serves one verdict at a time
///   (`OLLAMA_NUM_PARALLEL=1`), so rows are judged one by one, a [`REJUDGE_PAUSE_MS`] pause follows
///   each judgement, and rows go out in waves of `batch` with a blank line between them.
/// * **Idempotent and resumable.** Nothing is held in memory between runs and a settled row leaves
///   the queue, so re-running simply continues where this one stopped; `--limit` is how an operator
///   stops early. A row the judge cannot answer is left exactly as it was, so a re-run retries it.
/// * **A judge that is down is not an accept.** Where the judge does not answer — unreachable,
///   timed out, or a reply carrying no verdict — the row stays held and says why. That is the
///   fail-safe direction: the gate holds on doubt, and so does the drain.
///
/// # Errors
///
/// An unreadable queue, or a first-page read failure. A row whose own judge or decision call fails
/// is reported in the summary rather than aborting the sweep, so one wedged row cannot strand the
/// rest.
pub(crate) fn review_rejudge(opts: &RejudgeOptions) -> Result<String, String> {
    let RejudgeOptions {
        dry_run,
        limit,
        batch,
        pause_ms,
        show,
        second_opinion,
        accept_on_second,
        types,
        replay,
    } = opts;
    let (dry_run, limit, batch, pause_ms) = (*dry_run, *limit, *batch, *pause_ms);
    // A replay SCORES the rows, so it can never write: `--gate` implies a dry run rather than
    // fighting it, or the summary would read as applied while the arms only said what they would do.
    let dry_run = dry_run || *replay;
    let client = review_client()?;
    let mut queue = client
        .queue(jack_sage::REVIEW_MAX_VISIBLE)
        .map_err(|err| err.to_string())?;
    let mut pages = 1;
    // `limit` bounds what is ACTED ON, not what is read: pages are fetched at the node's own size so
    // pages are walked until `limit` rows are in hand. The whole backlog can be read now, because
    // only the first `limit` of it is judged.
    //
    // With a type filter the count that matters is MATCHING rows, not rows read: `--types task
    // --limit 50` must judge fifty tasks, not stop once fifty rows of any type have been read.
    let matches = |item: &jack_sage::HeldItem| {
        types.is_empty() || types.iter().any(|t| item.memory_type.trim() == t)
    };
    loop {
        let matching = queue.items.iter().filter(|item| matches(item)).count();
        if matching >= limit || pages >= MAX_REVIEW_QUEUE_PAGES {
            break;
        }
        let Some(cursor) = queue.next_cursor.clone().filter(|c| !c.is_empty()) else {
            break;
        };
        let page = if dry_run {
            client.queue_page(jack_sage::REVIEW_MAX_VISIBLE, Some(&cursor))
        } else {
            // A dry run only PRINTS, so pages past the first are only read from the node.
            client.queue_page(jack_sage::REVIEW_MAX_VISIBLE, Some(&cursor))
        }
        .map_err(|err| err.to_string())?;
        queue.items.extend(page.items);
        queue.next_cursor = page.next_cursor;
        pages += 1;
    }
    let target = judge_target();
    let mut out = match &target {
        Ok(judge) => format!(
            "review-queue rejudge{}: judge {}, accept at p>={REJUDGE_ACCEPT_AT}, reject below \
             {REJUDGE_REJECT_BELOW}, hold between",
            if dry_run { " (dry run)" } else { "" },
            judge.url
        ),
        Err(err) => format!(
            "review-queue rejudge{}: no judge — every row stays held ({err})",
            if dry_run { " (dry run)" } else { "" }
        ),
    };
    if let Ok(judge) = &target {
        // The node reports no backlog TOTAL, only a page `count`, so this says what was READ off the
        // pages walked — never `queue.count`, which is one page's size and would understate a large
        // store as if that were all there is. Unread rows are named when a cursor remains.
        let more = if queue.next_cursor.is_some() {
            ", more remain unread"
        } else {
            ""
        };
        out.push_str(&format!(
            "\n  judge model {} · {} row(s) read{more}, judging at most {limit} · batches of \
             {batch}, {pause_ms} ms apart",
            judge.model,
            queue.items.len()
        ));
    }
    if !types.is_empty() {
        out.push_str(&format!("\n  types: {} only", types.join(", ")));
    }
    if *replay {
        // The replay's own header says which MAIN ROUTE the NEW arm reads and how strong it is, so
        // a stored count can never be read without its verdict source.
        let route = match main_route_model() {
            Some(model) => format!("the main route ({model})"),
            None => "UNAVAILABLE — no main route in this build, the NEW arm holds every non-accept"
                .to_string(),
        };
        out.push_str(&format!(
            "\n  replay: {} = the local judge alone; {} = the main route decides, the judge may \
             only accept\n  new arm verdict source: {route}",
            GateArm::Old.as_str(),
            GateArm::New.as_str()
        ));
    } else if *second_opinion {
        if cfg!(feature = "live-transport") {
            out.push_str(&format!("\n  second opinion: {SECOND_OPINION_ROUTE}"));
            if *accept_on_second {
                // The accept mode is its own rule and never reaches the reject guard, so saying
                // nothing here would leave a reader expecting a veto that never runs.
                out.push_str(" (inert — `--accept-on-second` decides every row, see below)");
            }
        } else {
            out.push_str(
                "\n  second opinion: UNAVAILABLE — this build has no live transport, so \
                 would-rejects settle on the judge alone",
            );
        }
    }
    if *accept_on_second {
        if cfg!(feature = "live-transport") {
            out.push_str(&format!(
                "\n  accept on second opinion: every row goes to {SECOND_OPINION_ROUTE}; a \
                 `lasting` answer ACCEPTS whatever the judge said, and only a row BOTH call \
                 not-lasting stays held — nothing is rejected in this mode"
            ));
        } else {
            out.push_str(
                "\n  accept on second opinion: UNAVAILABLE — this build has no live transport, so \
                 every row is held",
            );
        }
    }
    if *show {
        out.push_str("\n  showing each row before it is judged");
    }

    let mut tally = RejudgeTally::default();
    // The type filter narrows what is CONSIDERED, before `limit` bounds what is acted on, so
    // `--types task --limit 50` means fifty tasks rather than whatever fifty rows happened to be.
    let filtered: Vec<&jack_sage::HeldItem> = queue
        .items
        .iter()
        .filter(|item| types.is_empty() || types.iter().any(|t| item.memory_type.trim() == t))
        .collect();
    let skipped = queue.items.len() - filtered.len();
    if skipped > 0 {
        out.push_str(&format!(
            "\n  {skipped} row(s) read are not of the named type(s)"
        ));
    }
    let rows: Vec<&jack_sage::HeldItem> = filtered.into_iter().take(limit).collect();
    if rows.is_empty() {
        out.push_str("\n  nothing is held — there is nothing to re-judge");
        return Ok(out);
    }
    // The main route is built once here rather than per row: every row in `--accept-on-second`
    // mode is asked of it, and a replay asks it once per non-accepted row.
    //
    // ALL THREE modes that use the route must be listed. `--accept-on-second` was missing, so it
    // alone got `None` and every row was reported HELD as "this build has no main route" on a build
    // that had one — a regression from !2033, where the route reached the mode through
    // `--second-opinion`. Adding the flag here is the whole fix; the mode then behaves as designed.
    let main = second_opinion_fn(route_is_wanted(*replay, *second_opinion, *accept_on_second));
    settle_rows(
        &rows,
        target.as_ref().ok(),
        dry_run,
        batch,
        pause_ms,
        *show,
        *second_opinion,
        *replay,
        REJUDGE_JUDGE_TIMEOUT,
        &mut out,
        &mut tally,
        main,
        *accept_on_second,
        GateLocalJudge::from_env() == GateLocalJudge::On,
        &|id, decision, note| {
            client
                .decide(id, decision, note)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );

    out.push_str(&format!(
        "\n{}",
        tally.summary(dry_run, rows.len(), *replay)
    ));
    if *accept_on_second {
        // Without this a reader sees "0 rejected" and has to remember WHY: this mode never
        // rejects, so every row it did not accept is still in the queue.
        out.push_str(
            "\n  no row was rejected — this mode only accepts, so any row not listed as accepted \
             is still held",
        );
    }
    if !dry_run {
        // The node applies a decision on its next voter tick, so the queue is not expected to shrink
        // during the sweep; say so rather than letting an unchanged re-list look like a no-op.
        out.push_str(
            "\nthe node applies these on its next voter tick — re-list shortly to confirm",
        );
    } else {
        out.push_str("\nno decision was written (drop --dry-run to apply)");
    }
    Ok(out)
}

/// Settle the rows, in waves, one at a time, writing the log as it goes.
///
/// Split from [`review_rejudge`] so a stub judge and a recording decision callback can drive it
/// without a node or a process-wide environment. Everything load-bearing is here: the per-row
/// verdict handling, the "unjudgeable stays held" rule, the wave/pause pacing, and the counting.
#[allow(clippy::too_many_arguments)]
fn settle_rows(
    rows: &[&jack_sage::HeldItem],
    target: Option<&JudgeTarget>,
    dry_run: bool,
    batch: usize,
    pause_ms: u64,
    show: bool,
    second_opinion: bool,
    replay: bool,
    timeout: std::time::Duration,
    out: &mut String,
    tally: &mut RejudgeTally,
    second: Option<&dyn Fn(&str) -> SecondOpinion>,
    accept_on_second: bool,
    // Whether the LOCAL judge may be asked at all (#864). Resolved once by the caller and threaded
    // here rather than read per row, so a sweep cannot change switch mid-run and a test can drive
    // both arms without touching the process environment.
    local_judge: bool,
    decide: &dyn Fn(&str, jack_sage::ReviewDecision, &str) -> Result<(), String>,
) {
    for (wave, chunk) in rows.chunks(batch.max(1)).enumerate() {
        if !out.is_empty() {
            out.push('\n');
        }
        let first = wave * batch.max(1);
        out.push_str(&format!(
            "  wave {}: rows {}-{} of {}",
            wave + 1,
            first + 1,
            first + chunk.len(),
            rows.len()
        ));
        for item in chunk {
            let label = row_label(item);
            if show {
                out.push_str(&format!("\n    {}", show_row(item)));
            }
            let Some(judge) = target else {
                tally.still_held += 1;
                // Off a replay the row simply stops here. On one it still has to reach the arms, so
                // it is scored below as unjudged — that is what a judge-less replay measures.
                if !replay {
                    out.push_str(&format!("\n    HELD    {label} — no judge"));
                    continue;
                }
                let comparison = replay_verdict(None, "", second, "no judge");
                count_comparison(tally, comparison, &label, None, out);
                if pause_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                }
                continue;
            };
            // The judge is asked about the row's own text; a row the node cannot decrypt has
            // nothing to ask about, so it is left alone rather than judged on its metadata.
            let Some(content) = judgeable_text(item) else {
                tally.still_held += 1;
                let phrase = "the content is unavailable";
                if !replay {
                    out.push_str(&format!("\n    HELD    {label} — {phrase}"));
                    continue;
                }
                let comparison = replay_verdict(None, "", second, phrase);
                count_comparison(tally, comparison, &label, None, out);
                if pause_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                }
                continue;
            };
            // `--accept-on-second` is its own rule, not the reject guard with a wider door: only
            // the main route can ACCEPT there, and nothing is ever rejected.
            if accept_on_second {
                match settle_on_second(Some(judge), local_judge, second, &content, timeout) {
                    SecondSettle::Accept(note) => {
                        if dry_run {
                            tally.accepted += 1;
                            // The operator is shown a SAMPLE before this mode is ever run live, so
                            // a would-accept carries the opening of what it would commit — an id
                            // and a score say nothing about whether the memory is worth keeping.
                            out.push_str(&format!(
                                "\n    would-accept {label} · {}\n        {}",
                                row_peek(item),
                                note
                            ));
                        } else {
                            match decide(&item.memory_id, jack_sage::ReviewDecision::Accept, &note)
                            {
                                Ok(()) => {
                                    tally.accepted += 1;
                                    out.push_str(&format!("\n    ACCEPT  {label}"));
                                }
                                Err(err) => {
                                    tally.failed += 1;
                                    out.push_str(&format!("\n    FAILED  {label} — accept: {err}"));
                                }
                            }
                        }
                    }
                    SecondSettle::Held(why) => {
                        tally.still_held += 1;
                        out.push_str(&format!("\n    HELD    {label} — {why}"));
                    }
                }
                if pause_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                }
                continue;
            }
            match ask_judge(judge, &content, timeout) {
                RejudgeVerdict::Unjudged(why) => {
                    tally.still_held += 1;
                    if !replay {
                        out.push_str(&format!("\n    HELD    {label} — {why}"));
                        continue;
                    }
                    // A row the JUDGE could not score is still replayed: the score is the input to
                    // the arms, so an unjudged row is a fact about the harness and is reported,
                    // never dropped from the denominators.
                    let comparison = replay_verdict(None, &content, second, &why);
                    count_comparison(tally, comparison, &label, None, out);
                }
                RejudgeVerdict::Scored(p) => {
                    if replay {
                        // Both arms read this one score, and neither arm writes.
                        let comparison = replay_verdict(Some(p), &content, second, "");
                        count_comparison(tally, comparison, &label, Some(p), out);
                        if pause_ms > 0 {
                            std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                        }
                        continue;
                    }
                    let Some(decision) = settle_for(p) else {
                        tally.still_held += 1;
                        out.push_str(&format!(
                            "\n    HELD    {label} — p={p:.2} is in the gate's hold band"
                        ));
                        continue;
                    };
                    // A would-reject is where the judge family's bias does its damage, and a
                    // REJECT cannot be undone, so the row is put to the second opinion too.
                    let mut concurred = false;
                    let decision = if decision == jack_sage::ReviewDecision::Reject
                        && second_opinion
                    {
                        match settled_by_second(second, &content) {
                            SecondOutcome::Agreed => {
                                tally.agreed += 1;
                                concurred = true;
                                decision
                            }
                            // No route was compiled in: settle on the judge alone, and leave
                            // `concurred` false so the note does not claim a second opinion.
                            SecondOutcome::NoRoute => decision,
                            SecondOutcome::Disagreed(other) => {
                                tally.still_held += 1;
                                tally.disagreed += 1;
                                out.push_str(&format!(
                                    "\n    HELD    {label} — p={p:.2} says reject, the second \
                                     opinion says accept ({other})"
                                ));
                                if pause_ms > 0 {
                                    std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                                }
                                continue;
                            }
                            SecondOutcome::Unavailable(why) => {
                                tally.still_held += 1;
                                out.push_str(&format!(
                                    "\n    HELD    {label} — p={p:.2} says reject, the second \
                                     opinion did not answer ({why})"
                                ));
                                if pause_ms > 0 {
                                    std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                                }
                                continue;
                            }
                        }
                    } else {
                        decision
                    };
                    if dry_run {
                        count(tally, decision);
                        out.push_str(&format!(
                            "\n    would-{:<7} {label} — p={p:.2}",
                            decision.as_str()
                        ));
                        // A would-accept should say what it would commit, whichever mode reached
                        // it, so the operator can judge the sample.
                        if decision == jack_sage::ReviewDecision::Accept {
                            out.push_str(&format!(" · {}", row_peek(item)));
                        }
                    } else {
                        match decide(
                            &item.memory_id,
                            decision,
                            &settle_note(decision, p, concurred),
                        ) {
                            Ok(()) => {
                                count(tally, decision);
                                out.push_str(&format!(
                                    "\n    {:<7} {label} — p={p:.2}",
                                    decision.as_str().to_uppercase()
                                ));
                            }
                            Err(err) => {
                                tally.failed += 1;
                                out.push_str(&format!(
                                    "\n    FAILED  {label} — {}: {err}",
                                    decision.as_str()
                                ));
                            }
                        }
                    }
                }
            }
            if pause_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
            }
        }
    }
}

/// Which gate's rule a row is scored by (#831).
///
/// The header calls the arms OLD and NEW so neither name can lie about which rule it is: the
/// replay's whole point is that both arms read the SAME judge score and differ only in what they
/// let that score mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateArm {
    /// The shipped gate: the local judge alone settles the row. A doorbell (`local_score`) short
    /// circuits to reject/accept on its own.
    Old,
    /// The #831 gate: a local score that reached the accept bar lands at once, otherwise the MAIN
    /// ROUTE decides. The local judge may only ever accept, and a missing route holds.
    New,
}

impl GateArm {
    /// The word for the report. Named so a count line cannot drift from the arm that made it.
    fn as_str(self) -> &'static str {
        match self {
            Self::Old => "OLD",
            Self::New => "NEW",
        }
    }

    /// Read one arm from its lower-case word — the CLI spelling, and what the report's uppercase
    /// name must round-trip to.
    #[cfg(test)]
    fn parse(word: &str) -> Result<Self, String> {
        <Self as core::str::FromStr>::from_str(word)
    }
}

impl core::str::FromStr for GateArm {
    type Err = String;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word.trim() {
            "old" => Ok(Self::Old),
            "new" => Ok(Self::New),
            other => Err(format!(
                "review-queue: `--gate` is `old` or `new`, not `{other}` — old is the local judge \
                 alone, new is the main route with the judge at most a pre-filter (#831)"
            )),
        }
    }
}

/// What one sweep did, so the summary is counted once and worded in one place.
#[derive(Debug, Default)]
struct RejudgeTally {
    /// Rows the judge accepted (or would accept, on a dry run).
    accepted: usize,
    /// Rows the judge rejected (or would reject, on a dry run).
    rejected: usize,
    /// Rows left held: the judge could not answer, or its score was in the gate's hold band, or a
    /// would-reject the second opinion saved (or could not speak to).
    still_held: usize,
    /// Rows whose own decision call failed.
    failed: usize,
    /// Rows both the judge and the second opinion would reject — the subset of `rejected` that has
    /// two verdicts behind it.
    agreed: usize,
    /// Rows the second opinion saved from a reject (`still_held` includes these).
    disagreed: usize,
    /// Rows scored under the #831 replay: what the two arms said about each, and the tallies they
    /// fed. Empty off the replay, so `summary` degrades to the ordinary line.
    arms: Vec<ArmComparison>,
    old: ArmTally,
    new: ArmTally,
}

impl RejudgeTally {
    /// The summary line. A dry run says so, or the counts would read as already applied.
    ///
    /// `replay` is a parameter and not `!self.arms.is_empty()`, because a replay that scored
    /// NOTHING must still say it was a replay: falling back to the ordinary line on an empty run
    /// would print a four-zero ordinary sweep and hide that the check never ran.
    fn summary(&self, dry_run: bool, considered: usize, replay: bool) -> String {
        let mark = if dry_run { " (dry run)" } else { "" };
        // A replay reports its two arms and says how many rows it could not score. The ordinary
        // line is not repeated: on a replay its `accepted`/`rejected`/`still_held` are the NEW
        // arm's (that is the arm under test), so printing both would read as a third total.
        if replay {
            let scored = self.scored();
            let mut line = format!(
                "summary (replay): {scored} rows scored, {} unjudged — of {considered} considered\
                 \n  {}\n  {}\n  no decision was written (a replay only scores)",
                self.unjudged(),
                self.old.report(),
                self.new.report()
            );
            if scored == 0 {
                line.push_str(
                    "\n  NO ROW WAS SCORED — the counts below are real but prove nothing about \
                     the gate",
                );
            }
            return line;
        }
        let mut line = format!(
            "summary{mark}: {} accepted, {} rejected, {} still held, {} failed — of {considered} \
             considered",
            self.accepted, self.rejected, self.still_held, self.failed
        );
        if self.agreed > 0 || self.disagreed > 0 {
            line.push_str(&format!(
                "\n  second opinion: both reject {} · saved from a reject {} (listed above)",
                self.agreed, self.disagreed
            ));
        }
        line
    }

    /// Rows at least one arm could put a verdict to. Both arms read the same score, so this is the
    /// rows with one.
    fn scored(&self) -> usize {
        self.arms.len() - self.unjudged()
    }

    /// Rows the replay could put no score to, counted from the comparisons rather than a running
    /// total so the number cannot drift out of step with the rows it describes.
    fn unjudged(&self) -> usize {
        self.arms.iter().filter(|c| c.is_unjudged()).count()
    }
}

/// One row's verdict under both arms, so a replay says whether the gate CHANGE moved it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArmComparison {
    /// The row, for the log line.
    label: String,
    /// What the shipped (local-judge-only) gate settles it on.
    old: ArmVerdict,
    /// What the #831 gate settles it on.
    new: ArmVerdict,
}

impl ArmComparison {
    /// Whether either arm could not score the row. A row scored by neither is still a row.
    fn is_unjudged(&self) -> bool {
        matches!(self.old, ArmVerdict::Unjudged(_)) || matches!(self.new, ArmVerdict::Unjudged(_))
    }

    /// The report line: the score, both arms, and a mark when the two disagree.
    fn report(&self, p: Option<f64>) -> String {
        let score = p.map(|p| format!(" p={p:.2}")).unwrap_or_default();
        let moved = if self.old.settled() != self.new.settled() {
            "  <- the change moved this row"
        } else {
            ""
        };
        format!(
            "    {}:{score} old={}{} new={}{}{moved}",
            self.label,
            self.old.reason(),
            self.old.note(),
            self.new.reason(),
            self.new.note()
        )
    }
}

/// What one arm settles a row on, with the reason in the arm's own vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ArmVerdict {
    /// The row lands.
    Accept(String),
    /// The row stays `proposed` for review.
    Hold(String),
    /// The row is rejected (irreversible).
    Reject(String),
    /// The arm could not score the row at all, and why.
    Unjudged(String),
}

impl ArmVerdict {
    /// The word, which is the tally bucket.
    fn reason(&self) -> &'static str {
        match self {
            Self::Accept(_) => "accept",
            Self::Hold(_) => "held",
            Self::Reject(_) => "reject",
            Self::Unjudged(_) => "unjudged",
        }
    }

    /// The arm's own why, in parentheses, or empty when none.
    fn note(&self) -> String {
        match self {
            Self::Accept(why) | Self::Hold(why) | Self::Reject(why) | Self::Unjudged(why)
                if !why.is_empty() =>
            {
                format!(" ({why})")
            }
            _ => String::new(),
        }
    }

    /// The arm's bucket, for the "did the change move this" test. An unjudged row settles
    /// nothing, so it is not compared as a verdict.
    fn settled(&self) -> Option<&'static str> {
        match self {
            Self::Unjudged(_) => None,
            other => Some(other.reason()),
        }
    }
}

/// Three counts, which is the whole check. There is no fourth bucket: an unjudged row is HELD
/// here, because the gate holds on doubt, but the row's own line still says `unjudged` so the
/// reason is not lost inside the number.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ArmTally {
    accepted: usize,
    held: usize,
    rejected: usize,
    unjudged: usize,
}

impl ArmTally {
    /// Count one arm's verdict.
    fn count(&mut self, verdict: &ArmVerdict) {
        match verdict {
            ArmVerdict::Accept(_) => self.accepted += 1,
            ArmVerdict::Hold(_) => self.held += 1,
            ArmVerdict::Reject(_) => self.rejected += 1,
            ArmVerdict::Unjudged(_) => {
                self.unjudged += 1;
                self.held += 1;
            }
        }
    }

    /// The count line. `unjudged` is printed even at zero so a scorer that quietly stopped
    /// scoring cannot hide behind an unchanged accept/reject pair.
    fn report(&self) -> String {
        format!(
            "accepted {} · held {} · rejected {} · unjudged {}",
            self.accepted, self.held, self.rejected, self.unjudged
        )
    }
}

/// Score one row under BOTH arms (#831).
///
/// Both arms read the SAME score, so their difference is the rule and not the judge: `local` is
/// what this row's judge already recorded (`None` when it never scored the row), and `main` is the
/// main route's verdict source. Under the OLD arm that score is the entire verdict; under the NEW
/// arm it is only the pre-filter, and the main route settles everything the pre-filter did not
/// accept.
///
/// `main` is `None` in a build with no live transport. The two arms then read differently on
/// purpose: OLD still rejects, NEW holds every non-accept, and both NEW lines say the route was
/// never called.
///
/// `unjudged` is why the row has no score at all (an empty string when it has one), and it names
/// the same cause on both arms: a row neither arm can read is a fact about the harness, and hiding
/// it behind a bare `held` would make a broken run look like a strict gate.
fn replay_verdict(
    local: Option<f64>,
    content: &str,
    main: Option<&dyn Fn(&str) -> SecondOpinion>,
    unjudged: &str,
) -> ArmComparison {
    let old = match local.and_then(settle_for) {
        Some(jack_sage::ReviewDecision::Accept) => ArmVerdict::Accept(String::new()),
        Some(jack_sage::ReviewDecision::Reject) => ArmVerdict::Reject(String::new()),
        None => match local {
            // A recorded score in the hold band is the ordinary hold, and the one that moves.
            Some(_) => ArmVerdict::Hold("in the gate's hold band".to_string()),
            // No score at all cannot be a verdict, and the old gate could not look further.
            None => ArmVerdict::Unjudged(unjudged.to_string()),
        },
    };
    let new = if prefilter_accepts(local) {
        ArmVerdict::Accept("the pre-filter cleared it".to_string())
    } else if local.is_none() {
        // The NEW gate has no score either, so it holds — the same verdict either way, but the line
        // keeps the harness's reason instead of pretending the route decided.
        ArmVerdict::Hold(unjudged.to_string())
    } else {
        match main {
            Some(route) => match route(content) {
                // The row LANDS. This is the arm the old gate never had, and the one that moves
                // the score the local judge called a reject.
                SecondOpinion::Lasting => {
                    ArmVerdict::Accept("the main route says lasting".to_string())
                }
                SecondOpinion::NotLasting => {
                    ArmVerdict::Reject("the main route says not lasting".to_string())
                }
                // Carries WHY: a route that answered with nothing is the whole reason this replay
                // exists, and "did not answer" alone cannot tell an empty reply from a dead backend.
                SecondOpinion::Unavailable(why) => {
                    ArmVerdict::Hold(format!("the main route did not answer ({why})"))
                }
            },
            None => ArmVerdict::Hold("no main route in this build".to_string()),
        }
    };
    ArmComparison {
        label: String::new(),
        old,
        new,
    }
}

/// Count one replay comparison into both arm tallies, record it, and print its line (#831).
///
/// This is the only place either arm's counts move, so the two tallies cannot disagree with the
/// rows printed above them. It also keeps the ordinary `accepted`/`rejected`/`still_held` in step
/// with the NEW arm, which is the arm under test.
fn count_comparison(
    tally: &mut RejudgeTally,
    mut comparison: ArmComparison,
    label: &str,
    p: Option<f64>,
    out: &mut String,
) {
    comparison.label = label.to_string();
    tally.old.count(&comparison.old);
    tally.new.count(&comparison.new);
    out.push_str(&format!("\n{}", comparison.report(p)));
    tally.arms.push(comparison);
}

/// Count one settled row.
fn count(tally: &mut RejudgeTally, decision: jack_sage::ReviewDecision) {
    match decision {
        jack_sage::ReviewDecision::Accept => tally.accepted += 1,
        jack_sage::ReviewDecision::Reject => tally.rejected += 1,
    }
}

/// The decision a probability settles on, or `None` for the gate's hold band.
///
/// These are the gate's own bounds (accept at `p >= 0.9`, reject below `0.5`), so a re-judged row
/// lands where the gate itself would have put it. A score in between is left held rather than
/// rounded away — that is the one thing a re-judge must not do, because a REJECT is irreversible.
fn settle_for(p: f64) -> Option<jack_sage::ReviewDecision> {
    if p >= REJUDGE_ACCEPT_AT {
        Some(jack_sage::ReviewDecision::Accept)
    } else if p < REJUDGE_REJECT_BELOW {
        Some(jack_sage::ReviewDecision::Reject)
    } else {
        None
    }
}

/// What a `rejudge` verdict was.
enum RejudgeVerdict {
    /// The judge answered: its probability that the row is lasting.
    Scored(f64),
    /// The judge was asked and did not answer. The string is why, for the row's log line.
    Unjudged(String),
}

/// How the routing string reads in the report. Named so the log cannot drift from the code that
/// actually picks the route.
const SECOND_OPINION_ROUTE: &str = "the main route (same provider seam and model as a turn)";

/// A second opinion on a would-reject row, from the main route.
///
/// Every variant is built by `ask_second_opinion`, which is gated on `live-transport`, while the
/// enum itself stays ungated because `settled_by_second` matches it. A default build therefore
/// matches variants it cannot construct, and `-D warnings` calls that dead code.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
enum SecondOpinion {
    /// It says lasting after all (`Y`).
    Lasting,
    /// It also says not lasting (`N`).
    NotLasting,
    /// It was asked and gave nothing readable. The string is why.
    Unavailable(String),
}

/// What putting one would-reject row to the second opinion did.
enum SecondOutcome {
    /// Both say reject, so the row may be rejected.
    Agreed,
    /// No route was available at all, so there was no second opinion to agree with — the row
    /// settles on the judge alone and must not be recorded as concurring.
    NoRoute,
    /// The second opinion says accept; a disagreement stays held.
    Disagreed(String),
    /// The second opinion could not answer; the row stays held.
    Unavailable(String),
}

/// Put one would-reject row to the second opinion and read the outcome.
///
/// The second opinion is advisory in ONE direction only: it can save a row from a reject, never
/// cause one. An accept from the gate is not re-checked, because accepting is reversible.
fn settled_by_second(
    second: Option<&dyn Fn(&str) -> SecondOpinion>,
    content: &str,
) -> SecondOutcome {
    let Some(second) = second else {
        // `--second-opinion` was asked for but the live route was not compiled in, so there was
        // never an opinion to agree with. That was already reported on its own line; the row is
        // still judge-only, and saying AGREE here would both inflate the "both reject" count and
        // write a concurrence into the row's note that no second opinion ever gave.
        return SecondOutcome::NoRoute;
    };
    match second(content) {
        SecondOpinion::NotLasting => SecondOutcome::Agreed,
        SecondOpinion::Lasting => {
            SecondOutcome::Disagreed("the main route says lasting".to_string())
        }
        SecondOpinion::Unavailable(why) => SecondOutcome::Unavailable(why),
    }
}

/// One row put to both engines in `--accept-on-second` mode: accept, or stay held.
///
/// Deliberately not the [`SecondOutcome`] alphabet: that one reads the second opinion only as a
/// veto on a local would-reject, so it has no accept arm and no meaning for a row the local judge
/// would have held.
enum SecondSettle {
    /// The row may be accepted. The string is its durable note, which names the engine that
    /// actually settled it.
    Accept(String),
    /// The row stays held. The string is why, for the row's log line.
    Held(String),
}

/// Put one row to the local judge and the main route together, and settle it the
/// `--accept-on-second` way (#798 follow-up).
///
/// The operator's ruling is the rule: **accept what the main route says to keep.** So a `lasting`
/// answer from the main route accepts the row whatever the local judge said — including where the
/// local judge would have rejected it, which is the bias this mode exists to route around. A row is
/// left held only where the route does not say lasting: both engines saying not-lasting, a route
/// that cannot answer, or a local judge that also did not answer. **Nothing is rejected here**,
/// because a reject is the irreversible direction and this mode is the soft one.
///
/// The local judge is asked so its verdict is on the record and an accept the judge already
/// supported can say so; but it can no longer veto an accept. The remaining arm — the route says
/// not-lasting while the judge itself scored the row at or above the accept bar — accepts on the
/// JUDGE, because that is what the gate itself would have done with it.
///
/// **Except when the operator has switched the local judge off** ([`GATE_LOCAL_JUDGE_ENV`], #864).
/// The judge is then not asked AT ALL, so a host with no GPU does not load a CPU model for the
/// whole sweep; the note says the row was settled on the main route alone. The judge-scores-above-
/// the-bar arm cannot fire without a judge, which is the point rather than a loss: with the switch
/// off the gate would not have consulted that score either.
fn settle_on_second(
    judge: Option<&JudgeTarget>,
    local_judge: bool,
    second: Option<&dyn Fn(&str) -> SecondOpinion>,
    content: &str,
    timeout: std::time::Duration,
) -> SecondSettle {
    // No live route was compiled in. Nothing can accept a row here, so every row stays held and
    // says so rather than settling on the judge — that is what `--second-opinion` is for. The judge
    // is not asked, since nothing it says could commit the row.
    let Some(second) = second else {
        return SecondSettle::Held(
            "this build has no main route, so nothing can accept the row".to_string(),
        );
    };
    // Only asked when the switch allows it AND there is a judge to ask. Skipping the call is what
    // keeps a CPU model unloaded for the sweep; the note then has to say so rather than imply a
    // score nobody took.
    let verdict = match judge {
        Some(judge) if local_judge => Some(ask_judge(judge, content, timeout)),
        _ => None,
    };
    let opinion = second(content);
    // How the local judge answered, worded for the note: an accept must say which engine settled
    // it, and prose that shrugged at a contrary score would not be honest about it.
    let judge_says = match &verdict {
        Some(RejudgeVerdict::Scored(p)) => format!("the local judge said p_yes {p:.2}"),
        Some(RejudgeVerdict::Unjudged(why)) => format!("the local judge did not answer ({why})"),
        None => format!(
            "the local judge was not asked ({GATE_LOCAL_JUDGE_ENV}=off), so the row was settled on \
             the main route alone"
        ),
    };
    let judge_accepts = matches!(
        verdict,
        Some(RejudgeVerdict::Scored(p)) if p >= REJUDGE_ACCEPT_AT
    );
    match opinion {
        SecondOpinion::Lasting if judge_accepts => SecondSettle::Accept(format!(
            "re-judged by `jack --sage-review rejudge --accept-on-second`: both engines say \
             lasting — {judge_says}, and the main route says lasting"
        )),
        SecondOpinion::Lasting => SecondSettle::Accept(format!(
            "re-judged by `jack --sage-review rejudge --accept-on-second`: accepted on the main \
             route's lasting verdict; {judge_says}"
        )),
        // A route that could not answer is a route that did not say lasting, so the row stays held
        // even where the judge itself scored it at the accept bar — the brief's "unreachable ->
        // held", and it is the safe direction. This arm has to precede the judge-bar one below or
        // an unreachable route would ACCEPT on the judge alone and the mode would drain nothing on
        // a node whose route is down.
        SecondOpinion::Unavailable(why) => SecondSettle::Held(format!(
            "the main route did not answer ({why}); {judge_says}"
        )),
        // The judge passed the row on its own score and only the route dissented: the gate itself
        // would have committed it, so it commits — and the note records the dissent.
        _ if judge_accepts => SecondSettle::Accept(format!(
            "re-judged by `jack --sage-review rejudge --accept-on-second`: {judge_says}, at or \
             above the gate's own bar; the main route says not lasting"
        )),
        SecondOpinion::NotLasting => {
            SecondSettle::Held(format!("both say not lasting — {judge_says}"))
        }
    }
}

/// The opening of a held record, for a `--dry-run` line in `--accept-on-second` mode.
///
/// Flattened and clipped exactly as [`show_row`] does it, minus the type/domain prefix the log line
/// already carries.
fn row_peek(item: &jack_sage::HeldItem) -> String {
    let text = judgeable_text(item).unwrap_or_default();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let peek: String = flat.chars().take(SHOW_CHARS).collect();
    if flat.chars().count() > SHOW_CHARS {
        format!("{peek} …")
    } else {
        peek
    }
}

/// One row shown for a human: its type and domain, then the opening of its text.
///
/// The first ~120 characters are what a reject would delete. The text is flattened to one line so
/// a multi-line memory cannot reflow the report.
fn show_row(item: &jack_sage::HeldItem) -> String {
    let kind = {
        let kind = item.memory_type.trim();
        if kind.is_empty() {
            "?".to_string()
        } else {
            kind.to_string()
        }
    };
    let domain = item.domain_tag.trim();
    let where_ = if domain.is_empty() {
        String::new()
    } else {
        format!(" [{domain}]")
    };
    let text = judgeable_text(item).unwrap_or_else(|| {
        if item.content_unavailable {
            "<content unavailable>".to_string()
        } else {
            "<no text>".to_string()
        }
    });
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let peek: String = flat.chars().take(SHOW_CHARS).collect();
    let ellipsis = if flat.chars().count() > SHOW_CHARS {
        " …"
    } else {
        ""
    };
    format!("show    {kind}{where_} · {peek}{ellipsis}")
}

/// How much of a row `--show` prints.
const SHOW_CHARS: usize = 120;

/// Whether any of the three modes that use the main route is running (#864).
///
/// A separate function because it is the exact thing the !2033 regression broke: the expression was
/// written inline with two of the three flags, so `--accept-on-second` on its own built no route and
/// every row was reported HELD as "this build has no main route". Kept pure so the flag set is
/// testable in a default build, where [`second_opinion_fn`] is `None` whatever it is handed.
#[must_use]
fn route_is_wanted(replay: bool, second_opinion: bool, accept_on_second: bool) -> bool {
    replay || second_opinion || accept_on_second
}

/// The second-opinion callback, or `None` when it was not asked for (or cannot run here).
///
/// The route is built from the live turn seam, which needs `reqwest` and so only exists under
/// `live-transport`. A default build therefore reports the flag as unavailable rather than
/// silently rejecting without a second opinion.
#[cfg(feature = "live-transport")]
fn second_opinion_fn(enabled: bool) -> Option<&'static dyn Fn(&str) -> SecondOpinion> {
    enabled.then_some(&(ask_second_opinion as fn(&str) -> SecondOpinion))
}

/// [`second_opinion_fn`] where the live route is not compiled in: there is never a callback.
#[cfg(not(feature = "live-transport"))]
fn second_opinion_fn(_enabled: bool) -> Option<&'static dyn Fn(&str) -> SecondOpinion> {
    None
}

/// The model the NEW arm's verdict comes from, for the replay header (#831).
///
/// Read from the same resolver the route itself uses, so the name printed is the name asked — the
/// number is never reported without the arm that made it. `None` where there is no route at all.
#[cfg(feature = "live-transport")]
fn main_route_model() -> Option<String> {
    let model = crate::resolve_model(None);
    (!model.is_empty()).then_some(model)
}

/// [`main_route_model`] where the route is not compiled in.
#[cfg(not(feature = "live-transport"))]
fn main_route_model() -> Option<String> {
    None
}

/// Ask the main route for a second opinion on one row.
///
/// The route is the one a turn uses — [`crate::turn::live_provider`] over `JACK_BASE_URL`, the
/// `JACK_PROVIDER` adapter and the resolved `JACK_MODEL` — so there is no second endpoint to keep
/// configured, and the opinion comes from a different family than the local judge.
///
/// The answer is a LETTER, not a probability: the main route is not necessarily the OpenAI wire, so
/// the logprob reading the local judge uses is not always available on it. The same question is
/// asked, so the two verdicts answer the same thing.
///
/// # Errors
///
/// No main route configured, a refused request, or a reply carrying neither letter — each reported
/// to the caller rather than defaulted to either verdict.
///
/// Gated with the live turn it calls (`turn` and `resolve_model` exist only under `live-transport`,
/// because `sage` itself is an ungated module and the default build must stay green).
#[cfg(feature = "live-transport")]
fn ask_second_opinion(content: &str) -> SecondOpinion {
    use futures_core::Stream;
    use std::sync::Arc;

    let model = crate::resolve_model(None);
    if model.is_empty() {
        return SecondOpinion::Unavailable("no model is configured on the main route".to_string());
    }
    // `live_provider` takes an ADAPTER NAME, not an empty string: resolve it the way the live turn
    // does (`--provider`, else `JACK_PROVIDER`, else the default wire adapter).
    let provider_name = match crate::resolve_provider(None) {
        Ok(name) => name,
        Err(err) => return SecondOpinion::Unavailable(err),
    };
    let provider: Arc<dyn jack_provider::Provider> =
        match crate::turn::live_provider(&provider_name) {
            Ok(provider) => provider,
            Err(err) => {
                return SecondOpinion::Unavailable(format!("the main route is unusable ({err})"))
            }
        };
    let request = jack_provider::Request {
        model,
        system: None,
        messages: vec![jack_provider::Message {
            role: jack_provider::Role::User,
            content: vec![jack_provider::ContentBlock::Text {
                text: rejudge_prompt(content),
            }],
            is_meta: false,
            // #962: the re-judge prompt IS that one-shot sub-run's ask.
            origin: jack_provider::Origin::Operator,
        }],
        tools: Vec::new(),
        // The answer is one letter, but the call has to afford the SCRATCHPAD that comes first. On a
        // reasoning model 64 tokens went wholly into the reasoning pass and the reply arrived empty,
        // which the gate then read as "no letter" — and a no-letter answer is a HOLD, so every row
        // silently stayed held. The floor is the one the judge path already measured for this exact
        // shape: `jack_dynmem::judge_provider::JUDGE_REASONING_BUDGET_TOKENS` is 512 from a
        // `max_tokens=20` call that came back `length` with `content=null` against `400` returning a
        // verdict (#679). A budget below the reasoning pass is not a cheap verdict, it is no verdict.
        max_tokens: GATE_OPINION_MAX_TOKENS,
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    };
    let mut stream = match provider.stream(request) {
        Ok(stream) => stream,
        Err(err) => return SecondOpinion::Unavailable(format!("the request was refused ({err})")),
    };
    let mut assembler = jack_provider::TurnAssembler::new();
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    loop {
        match std::pin::Pin::new(&mut stream).poll_next(&mut cx) {
            std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
            std::task::Poll::Ready(Some(Err(err))) => {
                return SecondOpinion::Unavailable(err.to_string())
            }
            std::task::Poll::Ready(None) | std::task::Poll::Pending => break,
        }
    }
    let turn = assembler.finish();
    opinion_from_turn(&turn)
}

/// Read the main route's answer out of a finished turn (#831).
///
/// Split from the network so a stub turn drives it with no provider: what it decides is the whole
/// point of the arm, and it is exactly where a reasoning model breaks it. The letter is read from
/// the ANSWER channel only — [`jack_provider::TurnAssembler`] keeps reasoning out of `blocks`
/// (display-only, #T-24) — so a stray `Y` spelled out in the scratchpad cannot be mistaken for the
/// verdict, while a model that spends the whole cap reasoning and answers nothing is NAMED as such
/// instead of being read as a bare "no letter" hold.
#[cfg(any(feature = "live-transport", test))]
fn opinion_from_turn(turn: &jack_provider::AssistantTurn) -> SecondOpinion {
    let reply = turn
        .blocks
        .iter()
        .filter_map(|block| match block {
            jack_provider::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    match first_letter(&reply) {
        Some('Y') => SecondOpinion::Lasting,
        Some('N') => SecondOpinion::NotLasting,
        // An EMPTY reply is the failure this arm was measured to make: the budget went to thinking
        // and nothing was left to answer with. Naming it — in the returned reason AND in the debug
        // log the operator can read afterwards — is what stops it passing as "the route considered
        // the row and said nothing", which settles as a hold with no trace of the real cause.
        None if reply.trim().is_empty() => {
            let cause = empty_opinion_cause(turn);
            jack_provider::debug::log(&format!(
                "jack-memory: the main route answered the gate's lasting question with an EMPTY \
                 reply, so the row is held without a verdict: {cause}"
            ));
            SecondOpinion::Unavailable(format!("it answered nothing at all ({cause})"))
        }
        _ => SecondOpinion::Unavailable(format!("it answered no Y/N letter (`{reply}`)")),
    }
}

/// The output cap for the gate's main-route question (#831).
///
/// One letter is the whole answer, but a reasoning model spends its budget on a scratchpad before
/// writing one — a 64-token cap was measured to come back empty on EVERY row of a 50-row replay,
/// which the gate then read as "no letter" and silently held. `!2029` raised the same call class for
/// the same reason.
///
/// 512 was still too low: on the 2026-12-11 replay of 50 real held rows **6 of them** reasoned for
/// 2,400-2,600 characters and spent all 512 tokens before answering, so those six stayed held on a
/// budget fault rather than on their content. A hold is safe but it is still a lost lasting memory,
/// and a cap the route routinely exhausts is a silent partial outage of the gate. The cap is now
/// well clear of the observed ceiling; the reasoning size is what scales, not the one-letter answer.
#[cfg(any(feature = "live-transport", test))]
const GATE_OPINION_MAX_TOKENS: u32 = 2048;

/// Why a main-route reply carried no letter at all (#831).
///
/// Only called for an EMPTY reply, and it exists so the log names a cause instead of leaving the
/// operator to infer one: a reply whose token budget was entirely consumed by hidden reasoning says
/// so, with the figures that show it, and the cap is named for the raise that would fix it.
/// `thinking_chars` and `stop_reason` are the assembler's own evidence (`#313`, the same pair the
/// turn loop uses for its empty-turn cause), never a guess.
#[cfg(any(feature = "live-transport", test))]
fn empty_opinion_cause(turn: &jack_provider::AssistantTurn) -> String {
    let cap = GATE_OPINION_MAX_TOKENS;
    let stopped = turn
        .stop_reason
        .as_ref()
        .map_or_else(|| "none stated".to_string(), |r| format!("{r:?}"));
    if turn.thinking_chars > 0 {
        format!(
            "the model reasoned for {} character(s) and spent the {cap}-token cap before it wrote \
             an answer (stop_reason={stopped})",
            turn.thinking_chars
        )
    } else {
        format!(
            "it produced no text and reasoned for nothing (stop_reason={stopped}, cap {cap}) — the \
             route may not be a chat model at all"
        )
    }
}

/// The first `Y`/`N` in a reply, upper-cased. `None` when the reply carries neither letter.
///
/// First rather than only: the model is asked for the bare letter but may wrap it in a word.
/// Gated with its one caller (and kept under `test` so the unit test still runs on a default build).
#[cfg(any(feature = "live-transport", test))]
fn first_letter(reply: &str) -> Option<char> {
    reply
        .chars()
        .map(|c| c.to_ascii_uppercase())
        .find(|c| *c == 'Y' || *c == 'N')
}

/// What happens to one write's verdict (#831).
///
/// The gate used to settle a write on the LOCAL judge alone, which measured real, lasting memories
/// at p=0.03-0.25 and so rejected them irreversibly. The main route now decides: the local judge is
/// only a fast pre-filter, and it may accept on its own but never reject on its own.
///
/// Ungated, like [`SecondOpinion`], because the replay path and the verdict row read it outside a
/// `live-transport` build; a non-live build still constructs every variant through them.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateVerdict {
    /// Land it (the node's queue then auto-commits the accept).
    Accept,
    /// Leave it `proposed` for review; never a reject.
    Hold,
    /// Reject it: irreversible, so this arm needs the main route's own "not lasting".
    Reject,
}

/// The operator switch that stops the LOCAL judge deciding a write at all (#831).
///
/// The pre-filter's whole benefit is that it is cheap, but cheap is not free: on the operator
/// laptop the judge is a 5.1 GB CPU model, so every settled write cold-loads it again after it has
/// been unloaded. With this off the recorded score is not consulted, every row goes to the main
/// route, and the local model is never loaded.
pub(crate) const GATE_LOCAL_JUDGE_ENV: &str = "JACK_GATE_LOCAL_JUDGE";

/// Whether the local judge is allowed to decide a write (#831).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateLocalJudge {
    /// Default: the local judge accepts a confident score without a main-route call.
    On,
    /// `JACK_GATE_LOCAL_JUDGE=off`: never consulted, so the main route decides every write.
    Off,
}

impl GateLocalJudge {
    /// The switch as the current process resolves it.
    pub(crate) fn from_env() -> Self {
        resolve_gate_local_judge(std::env::var(GATE_LOCAL_JUDGE_ENV).ok().as_deref()).0
    }

    /// Whether the pre-filter may fire at all.
    ///
    /// Gated with its only callers, [`gate_verdict_reasoned`] and [`gate_route_note`]: a
    /// default-feature build compiles neither, so an ungated `armed` is dead code there under
    /// `-D warnings`.
    #[cfg(any(feature = "live-transport", test))]
    fn armed(self) -> bool {
        self == Self::On
    }
}

/// Resolve the switch from its raw env value: the arm, plus the line to say about it (if any).
///
/// The same asymmetry as [`resolve_memory_tier`], for the same reason: only an explicit `off`
/// changes anything, and an unreadable value falls back to the default `on`, because a typo must
/// not silently take a decision away from the gate.
pub(crate) fn resolve_gate_local_judge(raw: Option<&str>) -> (GateLocalJudge, Option<String>) {
    let Some(value) = raw else {
        return (GateLocalJudge::On, None);
    };
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return (
            GateLocalJudge::Off,
            Some(format!(
                "gate: the local judge is OFF — {GATE_LOCAL_JUDGE_ENV}=off, stated by the \
                 operator, so the pre-filter never fires and the main route decides every write. \
                 The local model is not loaded. Unset {GATE_LOCAL_JUDGE_ENV} or set it to `on` to \
                 restore the cheap accept path."
            )),
        );
    }
    if trimmed.eq_ignore_ascii_case("on") {
        return (GateLocalJudge::On, None);
    }
    (
        GateLocalJudge::On,
        Some(format!(
            "warning: {GATE_LOCAL_JUDGE_ENV}=`{value}` is not a value this build reads (accepted: \
             `on`, `off`), so the local judge stays ON. Set {GATE_LOCAL_JUDGE_ENV}=off if that is \
             what you meant."
        )),
    )
}

/// The pre-filter's reading of the LOCAL judge's score, for the accept short-circuit.
///
/// Only the accept bar is consulted, because the re-judge thresholds are the gate's own and the
/// happy path never needs a main-route call. A `p` in the hold band, or an unscoreable `p`, is not
/// an accept and falls through.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
fn prefilter_accepts(p: Option<f64>) -> bool {
    p.is_some_and(|p| p >= REJUDGE_ACCEPT_AT)
}

/// Decide one write (#831). The whole rule is here and it needs no network.
///
/// `local` is the LOCAL judge's score for the row, when the queue recorded one; `main` is the
/// main-route verdict source, or `None` when there is no main route to ask (a build without the
/// live transport). The closure captures the row's text, so the caller decides what is judged.
///
/// * a local-judge accept short-circuits to accept, without the main-route call: that is the point
///   of a pre-filter that may only accept, and it bounds the per-write cost;
/// * otherwise the main route decides — and it is the ONLY arm that can reject, because a reject is
///   irreversible. An answer that is neither verdict (unreachable, refused, no letter) holds;
/// * no main route at all holds too, so the local judge never rejects on its own anywhere;
/// * `local_judge` off skips the pre-filter entirely, so `local` decides nothing and the main route
///   sees every row — the same rule, with the cheap arm unplugged.
///
/// The write path calls [`gate_verdict_reasoned`] because it needs the why; this thin form exists
/// for the tests, which assert only the verdict.
#[cfg(test)]
fn gate_verdict(
    local: Option<f64>,
    content: &str,
    main: Option<&dyn Fn(&str) -> SecondOpinion>,
    local_judge: GateLocalJudge,
) -> GateVerdict {
    gate_verdict_reasoned(local, content, main, local_judge).0
}

/// [`gate_verdict`], also returning WHY when the main route was asked and settled nothing.
///
/// The reason matters because "held" is two different facts: the route considered the row and gave
/// no usable answer, or there was no route to ask. A row line that says only "held" cannot tell
/// them apart, and the empty-reply case — the one a reasoning model makes when the cap is too small
/// — then reads as an ordinary hold with no trace of its cause. `None` whenever the route either
/// was not asked or did answer; the caller prints it only on a hold.
#[cfg(any(feature = "live-transport", test))]
fn gate_verdict_reasoned(
    local: Option<f64>,
    content: &str,
    main: Option<&dyn Fn(&str) -> SecondOpinion>,
    local_judge: GateLocalJudge,
) -> (GateVerdict, Option<String>) {
    // Rule 4: the cheap arm never costs a main-route call, and it is the only arm that fires
    // without one. Switched off, it fires for nothing at all.
    if local_judge.armed() && prefilter_accepts(local) {
        return (GateVerdict::Accept, None);
    }
    let Some(main) = main else {
        return (GateVerdict::Hold, None);
    };
    match main(content) {
        SecondOpinion::Lasting => (GateVerdict::Accept, None),
        SecondOpinion::NotLasting => (GateVerdict::Reject, None),
        // The main route was asked and did not answer — never a reject, and the reason travels
        // with the hold so the row says which failure it was.
        SecondOpinion::Unavailable(why) => (GateVerdict::Hold, Some(why)),
    }
}

/// The audit note recorded on a row the write path settles (#831).
///
/// The note is what a later reader has once the process log is gone, so it names the route that
/// settled the row and, on the accept arm, that the node has not applied it yet. With the local
/// judge switched off it says so instead of quoting a score the reader would otherwise assume was
/// weighed.
#[cfg(any(feature = "live-transport", test))]
fn gate_route_note(
    verdict: GateVerdict,
    local: Option<f64>,
    local_judge: GateLocalJudge,
) -> String {
    let local = if !local_judge.armed() {
        format!("the local judge is off ({GATE_LOCAL_JUDGE_ENV}=off), ")
    } else {
        match local {
            Some(p) => format!("the local judge scored p={p:.2}, "),
            None => "the local judge recorded no score, ".to_string(),
        }
    };
    match verdict {
        GateVerdict::Accept => format!(
            "{local}so the main route was asked and says lasting (#831): accepted, the node \
             applies it on its next voter tick"
        ),
        GateVerdict::Reject => format!(
            "{local}and the main route says not lasting (#831): rejected — a reject is \
             irreversible and the main route is the only judge allowed to make one"
        ),
        GateVerdict::Hold => format!("{local}and the main route did not settle it (#831): held"),
    }
}

/// How a batch of held rows settled (#831).
///
/// Gated with its only producer, [`settle_held_items`] (`live-transport`-only) and its only
/// consumer, [`SageMemorySink::settle_holds`]. A `test`-inclusive gate left it compiling with
/// nothing to build it in a default-feature test build, i.e. dead code under `-D warnings`.
#[cfg(feature = "live-transport")]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldSettle {
    /// One verdict line per input row, in queue order: what it was settled on, or why it is held.
    verdicts: Vec<String>,
    /// Rows still held: the local score held them, or the route settled nothing, so the node's own
    /// verdict stands. These are exactly the rows whose line is kept in [`Self::held_verdicts`].
    held: usize,
    /// The [`Self::held`] lines, kept apart so the turn-end report can quote them (#928).
    held_verdicts: Vec<String>,
    /// Rows the main route accepted.
    accepted: usize,
    /// Rows the main route rejected.
    rejected: usize,
    /// Settled rows the node refused to apply (a 409 is the ordinary case: it was already done).
    failed: usize,
}

/// Put each held row's verdict to the main route and settle it (#831).
///
/// Split from the turn end so a stub verdict source and a recording decision callback drive it with
/// no node and no network. Everything load-bearing is here: the local score is only the pre-filter,
/// the main route decides, and a row it could not settle stays held.
///
/// The `local` score is the node's own `p_yes`; a row it never scored (`p_yes` of zero, or the
/// judge could not be asked) carries none, so it cannot short-circuit to accept and goes to the
/// main route like any other non-accept.
///
/// Gated with its only caller, [`SageMemorySink::settle_holds`] — also `live-transport`-only. The
/// doc above claims a stub drives it, which is true of the `live-transport` test build; a
/// default-feature test build still has no caller, so the gate must not admit `test`.
#[cfg(feature = "live-transport")]
fn settle_held_items(
    items: &[jack_sage::HeldItem],
    main: Option<&dyn Fn(&str) -> SecondOpinion>,
    decide: &dyn Fn(&str, jack_sage::ReviewDecision, &str) -> Result<(), String>,
    local_judge: GateLocalJudge,
) -> HeldSettle {
    let mut out = HeldSettle::default();
    for item in items {
        // The queue's own score. A row the judge never scored carries none, so it cannot
        // short-circuit to accept and is put to the main route like any other non-accept.
        let local = (item.p_yes.is_finite() && item.p_yes > 0.0).then_some(item.p_yes);
        let Some(content) = judgeable_text(item) else {
            out.verdicts.push(held_verdict_text(item));
            out.held += 1;
            out.held_verdicts.push(held_verdict_text(item));
            continue;
        };
        let (verdict, why) = gate_verdict_reasoned(local, &content, main, local_judge);
        if verdict == GateVerdict::Hold {
            // A hold IS the node's verdict standing, so the row keeps the node's own reason — but a
            // hold the ROUTE caused names the route's failure too, otherwise an empty reply and an
            // unreachable backend both read as the same silent hold.
            let mut line = held_verdict_text(item);
            if let Some(why) = why {
                line.push_str(&format!(" (the main route settled nothing: {why})"));
            }
            out.held += 1;
            out.held_verdicts.push(line.clone());
            out.verdicts.push(line);
            continue;
        }
        let decision = match verdict {
            GateVerdict::Accept => jack_sage::ReviewDecision::Accept,
            _ => jack_sage::ReviewDecision::Reject,
        };
        let note = gate_route_note(verdict, local, local_judge);
        match decide(&item.memory_id, decision, &note) {
            Ok(()) => {
                if decision == jack_sage::ReviewDecision::Accept {
                    out.accepted += 1;
                } else {
                    out.rejected += 1;
                }
                out.verdicts.push(note);
            }
            Err(err) => {
                out.failed += 1;
                out.verdicts
                    .push(format!("{note}; settling it failed: {err}"));
            }
        }
    }
    out
}

/// Where the current judge is and what model to ask (#798).
struct JudgeTarget {
    /// The engine's OpenAI-compatible base URL.
    url: String,
    /// The judge model SAGE pinned.
    model: String,
}

/// Resolve the judge the node is running NOW.
///
/// Read from the node's own sentinel (`sage/jack-node.json`), not from an assumption: the pinned
/// node builds the gate from its managed Ollama and records it there, so that record is the live
/// answer. `JACK_JUDGE_URL`, when the operator set it, wins — it is the same judge `jack vitals`
/// probes, and honouring a second source here would re-judge rows against an engine the gate does
/// not use.
///
/// # Errors
///
/// No sentinel, a sentinel without a usable judge block, or a judge the node reports disabled.
fn judge_target() -> Result<JudgeTarget, String> {
    let configured = jack_dynmem::judge_config();
    if configured.configured {
        return Ok(JudgeTarget {
            url: configured.url,
            model: configured
                .model
                .unwrap_or_else(|| jack_sage::judge_server::JUDGE_MODEL.to_string()),
        });
    }
    let sentinel = crate::config_home().join("sage").join("jack-node.json");
    let raw = std::fs::read_to_string(&sentinel).map_err(|err| {
        format!(
            "no managed node is recorded at {} ({err})",
            sentinel.display()
        )
    })?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| format!("{} is unreadable ({err})", sentinel.display()))?;
    let judge = value
        .get("judge")
        .ok_or_else(|| format!("{} records no judge block", sentinel.display()))?;
    if judge.get("enabled").and_then(serde_json::Value::as_bool) == Some(false) {
        return Err("the node reports its memory gate off, so it runs no judge".to_string());
    }
    let url = judge
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| format!("{} records no judge URL", sentinel.display()))?;
    let model = judge
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(jack_sage::judge_server::JUDGE_MODEL);
    Ok(JudgeTarget {
        url: url.to_string(),
        model: model.to_string(),
    })
}

/// Re-ask the judge about one row: its answer's probability, or why it gave none.
///
/// The call itself lives in `jack_sage::judge_server` with the gate's own probe and verdict
/// alphabet, so a re-judge is the request SAGE makes rather than a second copy of it.
fn ask_judge(judge: &JudgeTarget, content: &str, timeout: std::time::Duration) -> RejudgeVerdict {
    match jack_sage::judge_server::ask_judge_probability(
        &judge.url,
        &judge.model,
        &rejudge_prompt(content),
        timeout,
    ) {
        jack_sage::judge_server::RejudgeAnswer::Scored(p) => RejudgeVerdict::Scored(p),
        jack_sage::judge_server::RejudgeAnswer::Unjudged(why) => RejudgeVerdict::Unjudged(why),
    }
}

/// The prompt for one re-judged row: SAGE's own `lasting` question, then the row.
///
/// The question, `yes_if` and `no_if` are quoted from the node (`internal/hunch/checks.go`,
/// `sage-lasting/1`) because the gate settled these rows against exactly this wording. Only the
/// delivery differs — SAGE asks a constrained token, this asks for the letter — so a re-judge is
/// the same question rather than a second opinion on a different one.
fn rejudge_prompt(content: &str) -> String {
    format!(
        "Should this be stored as lasting memory: does it state something about the world, or a \
         standing rule or method, that stays true outside the conversation it came from?\n\
         Answer Y if: a fact about people, places, systems or events, or a standing rule, \
         convention or method a later reader should follow.\n\
         Answer N if: a statement about the current conversation or session itself: a lost or \
         unreadable message or attachment, truncated context, something that could not be done \
         just now, a request to re-send.\n\
         Answer with the single letter Y or N and nothing else.\n\n\
         Memory:\n{content}"
    )
}

/// The row's text as it may be shown and judged: the content, else the evidence.
///
/// `None` when the node could not produce either in plaintext — a locked or undecryptable row has
/// nothing to ask about, and the node refuses a decision on it until it can be read.
fn judgeable_text(item: &jack_sage::HeldItem) -> Option<String> {
    if item.content_unavailable {
        return None;
    }
    let content = item.content.trim();
    if content.is_empty() {
        return None;
    }
    // The managed judge runs a 4,096-token context and the prompt above spends some of it, so a
    // very long record is clipped. The opening of a memory is what carries its claim.
    Some(if content.chars().count() > REJUDGE_MAX_CHARS {
        content.chars().take(REJUDGE_MAX_CHARS).collect::<String>() + " …"
    } else {
        content.to_string()
    })
}

/// How the row is named in a log line.
fn row_label(item: &jack_sage::HeldItem) -> String {
    let id = if item.memory_id.is_empty() {
        "<no id>".to_string()
    } else {
        item.memory_id.clone()
    };
    let domain = item.domain_tag.trim();
    if domain.is_empty() {
        id
    } else {
        format!("{id} [{domain}]")
    }
}

/// The note written on a settled row, so it says which judge settled it and on what score.
fn settle_note(decision: jack_sage::ReviewDecision, p: f64, concurred: bool) -> String {
    let band = if decision == jack_sage::ReviewDecision::Accept {
        "at or above"
    } else {
        "below"
    };
    let mut note = format!(
        "re-judged by `jack --sage-review rejudge` with the current judge: p_yes {p:.2} is {band} \
         the gate's own bar"
    );
    // A reject is irreversible, so where a second opinion also said no, say so in the row's own
    // reason: the note is what a later reader has after the sweep's log is gone.
    if concurred {
        note.push_str("; a second opinion on the main route also said not lasting");
    }
    note
}

/// One parsed `/review-queue` invocation, split from the I/O so the wording is testable without a
/// node.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReviewAction {
    /// Show the queue.
    List {
        /// How many rows to show.
        limit: usize,
    },
    /// Decide one memory; `note` is the remaining free text (may be empty).
    Decide {
        /// Accept or reject.
        decision: jack_sage::ReviewDecision,
        /// The memory the decision is addressed to.
        memory_id: String,
        /// The operator's note, forwarded unchanged.
        note: String,
    },
    /// #798 item 4: re-ask the current judge for each held row and settle it on the answer.
    Rejudge {
        /// List what would be settled without writing anything.
        dry_run: bool,
        /// How many rows to consider at most.
        limit: usize,
        /// How many rows per wave (a wave is closed by the blank line that ends it).
        batch: usize,
        /// The pause after each judgement, so the judge is not flooded.
        pause_ms: u64,
        /// Print each row's type, domain and opening text (dry runs mainly).
        show: bool,
        /// Re-score would-rejects on the main route; reject only on agreement.
        second_opinion: bool,
        /// Put every row to the main route and accept the ones it says are lasting.
        accept_on_second: bool,
        /// Only these memory types, if any were named.
        types: Vec<String>,
        /// Score under both gate rules — the #831 A/B-free replay.
        gate: Option<GateArm>,
    },
}

/// Parse `/review-queue`'s arguments. Pure: it never reaches the node.
fn parse_review_args(args: &str) -> Result<ReviewAction, String> {
    let mut words = args.split_whitespace();
    match words.next() {
        // `list` takes an optional `--limit N`, so the headless command can page without the TUI.
        None => Ok(ReviewAction::List {
            limit: jack_sage::REVIEW_DEFAULT_LIMIT,
        }),
        Some("list" | "queue") => {
            let mut limit = jack_sage::REVIEW_DEFAULT_LIMIT;
            let mut words = words.peekable();
            while let Some(word) = words.next() {
                if word == "--limit" || word == "-n" {
                    let value = words.next().ok_or_else(|| {
                        "review-queue: use `--limit N` — the value must follow the flag".to_string()
                    })?;
                    limit = parse_rejudge_limit(value)?;
                } else if let Some(n) = word.strip_prefix("--limit=") {
                    limit = parse_rejudge_limit(n)?;
                } else {
                    return Err(format!("review-queue: unknown list flag `{word}`"));
                }
            }
            Ok(ReviewAction::List { limit })
        }
        // #798 item 4: the settlement sweep. Its own subcommand rather than a flag on `list`,
        // because it WRITES decisions and `list` is the read-only surface.
        Some("rejudge") => {
            let (mut dry_run, mut limit) = (false, REJUDGE_DEFAULT_LIMIT);
            let (mut batch, mut pause_ms) = (REJUDGE_DEFAULT_BATCH, REJUDGE_PAUSE_MS);
            let (mut show, mut second_opinion, mut types) = (false, false, Vec::new());
            let mut accept_on_second = false;
            let mut gate = None;
            // Peekable because `--limit` takes its value as the NEXT word, so the flag has to
            // consume two tokens. Both spellings (`--limit 10` and `--limit=10`) are accepted:
            // the issue writes the spaced one, and a flag that only worked `=`-joined would look
            // broken from its own documentation.
            let mut words = words.peekable();
            while let Some(word) = words.next() {
                match word {
                    "--dry-run" | "dry-run" => dry_run = true,
                    "--show" => show = true,
                    "--second-opinion" | "second-opinion" => second_opinion = true,
                    "--accept-on-second" | "accept-on-second" => accept_on_second = true,
                    "--types" => {
                        let value = words.next().ok_or_else(|| {
                            "review-queue: use `--types fact,task` — the list must follow the flag"
                                .to_string()
                        })?;
                        types = parse_rejudge_types(value)?;
                    }
                    "--gate" | "-g" => {
                        let value = words.next().ok_or_else(|| {
                            "review-queue: use `--gate old|new` — the arm must follow the flag"
                                .to_string()
                        })?;
                        gate = Some(value.parse()?);
                    }
                    "--batch" | "-b" => {
                        let value = words.next().ok_or_else(|| {
                            "review-queue: use `--batch N` — the value must follow the flag"
                                .to_string()
                        })?;
                        batch = parse_rejudge_batch(value)?;
                    }
                    "--pause-ms" | "--pause" => {
                        let value = words.next().ok_or_else(|| {
                            "review-queue: use `--pause-ms N` — the value must follow the flag"
                                .to_string()
                        })?;
                        pause_ms = parse_rejudge_pause(value)?;
                    }
                    "--limit" | "-n" => {
                        let value = words.next().ok_or_else(|| {
                            "review-queue: use `--limit N` — the value must follow the flag"
                                .to_string()
                        })?;
                        limit = parse_rejudge_limit(value)?;
                    }
                    other => {
                        if let Some(n) = other.strip_prefix("--limit=") {
                            limit = parse_rejudge_limit(n)?;
                        } else if let Some(n) = other.strip_prefix("--batch=") {
                            batch = parse_rejudge_batch(n)?;
                        } else if let Some(n) = other.strip_prefix("--pause-ms=") {
                            pause_ms = parse_rejudge_pause(n)?;
                        } else if let Some(n) = other.strip_prefix("--types=") {
                            types = parse_rejudge_types(n)?;
                        } else if let Some(n) = other.strip_prefix("--gate=") {
                            gate = Some(n.parse()?);
                        } else {
                            return Err(format!("review-queue: unknown rejudge flag `{other}`"));
                        }
                    }
                }
            }
            Ok(ReviewAction::Rejudge {
                dry_run,
                limit,
                batch,
                pause_ms,
                show,
                second_opinion,
                accept_on_second,
                types,
                gate,
            })
        }
        Some(word @ ("accept" | "reject")) => {
            let decision = if word == "accept" {
                jack_sage::ReviewDecision::Accept
            } else {
                jack_sage::ReviewDecision::Reject
            };
            let memory_id = words.next().ok_or_else(|| {
                format!(
                    "review-queue: a memory id is required — copy it from /review-queue, e.g. /review-queue {} <id>",
                    decision.as_str()
                )
            })?;
            Ok(ReviewAction::Decide {
                decision,
                memory_id: memory_id.to_string(),
                note: words.collect::<Vec<_>>().join(" "),
            })
        }
        Some(other) => Err(format!(
            "review-queue: unknown subcommand `{other}` — use `list`, `accept <id> [note]`, \
             `reject <id> [note]`, or `rejudge [--dry-run] [--limit N]`"
        )),
    }
}

/// How many held rows one `rejudge` considers unless `--limit` says otherwise.
///
/// Bounded on purpose: every row is a judge round trip plus a `POST`, so an unbounded sweep over
/// the 1,469-row backlog would look like a hang even while it worked. The sweep is resumable, so
/// the default is only where one invocation stops.
const REJUDGE_DEFAULT_LIMIT: usize = 25;

/// How many rows a wave holds unless `--batch` says otherwise.
///
/// A wave exists so a long sweep is scannable in the log and can be stopped between groups. Judging
/// is strictly serial inside a wave, so the batch size changes presentation and the break points,
/// never the load on the judge.
const REJUDGE_DEFAULT_BATCH: usize = 10;

/// The pause after each judgement unless `--pause-ms` says otherwise (400 ms).
///
/// The judge serves ONE verdict at a time (`OLLAMA_NUM_PARALLEL=1`) and SAGE holds its gate to a
/// 30 s deadline. A pause is cheaper than a queue: it keeps a large sweep from banking work behind a
/// single slow inference, so the judge is asked again only once it has answered.
const REJUDGE_PAUSE_MS: u64 = 400;

/// Budget for one re-judge call. The gate's own deadline is 30 s
/// ([`JUDGE_GATE_DEADLINE`](jack_sage::judge_server::JUDGE_GATE_DEADLINE)), but a cold CPU load
/// alone is 11-13 s, so a sweep that may be the first caller after an unload gets double that and
/// still reports a timeout as "still held" rather than guessing.
const REJUDGE_JUDGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The gate's accept bar, and the bar a re-judge settles on. SAGE accepts at or above it.
const REJUDGE_ACCEPT_AT: f64 = 0.9;

/// The gate's reject bar: below it a row is rejected, and a REJECT is irreversible.
const REJUDGE_REJECT_BELOW: f64 = 0.5;

/// How much of a held record is sent to the judge.
///
/// The managed judge runs a 4,096-token context and the question above spends part of it, so a very
/// long record is clipped: the opening of a memory carries the claim, and the whole row is what the
/// node still settles — this only bounds what the judge is shown.
const REJUDGE_MAX_CHARS: usize = 6_000;

/// Parse `rejudge`'s `--limit`. The node clamps one page to
/// [`REVIEW_MAX_VISIBLE`](jack_sage::REVIEW_MAX_VISIBLE), so a larger limit is accepted and simply
/// saturates there rather than being refused.
fn parse_rejudge_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("review-queue: `--limit` wants a positive number, not `{value}`"))
}

/// Parse `rejudge`'s `--batch`. A wave must hold at least one row.
fn parse_rejudge_batch(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("review-queue: `--batch` wants a positive number, not `{value}`"))
}

/// Parse `rejudge`'s `--pause-ms`. Zero is allowed — it means no pause at all.
fn parse_rejudge_pause(value: &str) -> Result<u64, String> {
    value.parse::<u64>().map_err(|_| {
        format!("review-queue: `--pause-ms` wants a whole number of milliseconds, not `{value}`")
    })
}

/// Parse `rejudge`'s `--types fact,task`. Blank entries are dropped, so a trailing comma is fine,
/// but an all-blank list is a typo rather than "no filter".
fn parse_rejudge_types(value: &str) -> Result<Vec<String>, String> {
    let types: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    if types.is_empty() {
        return Err(format!(
            "review-queue: `--types` wants at least one memory type, not `{value}`"
        ));
    }
    Ok(types)
}

/// `jack review-queue …` (#798 item 4): the operator surface over the held queue.
///
/// The same actions the TUI's `/review-queue` drives, as a real command so a headless lane can
/// drain the backlog without a session. Parsed into the SAME string the slash command takes and
/// handed to [`review_report`], so the two entry points cannot drift apart.
#[derive(Debug, clap::Args)]
pub(crate) struct ReviewQueueArgs {
    #[command(subcommand)]
    cmd: ReviewQueueCmd,
}

/// The `review-queue` subcommands.
#[derive(Debug, clap::Subcommand)]
enum ReviewQueueCmd {
    /// List the memories held for review.
    List {
        /// How many rows to show.
        #[arg(long, default_value_t = jack_sage::REVIEW_DEFAULT_LIMIT)]
        limit: usize,
    },
    /// Accept one held memory (it commits).
    Accept {
        /// The memory id, copied from `review-queue list`.
        id: String,
        /// An operator note to record with the decision.
        #[arg(num_args = 0..)]
        note: Vec<String>,
    },
    /// Reject one held memory (irreversible).
    Reject {
        /// The memory id, copied from `review-queue list`.
        id: String,
        /// An operator note to record with the decision.
        #[arg(num_args = 0..)]
        note: Vec<String>,
    },
    /// Re-ask the current judge for each held row and settle it on the answer.
    Rejudge {
        /// Show what would be settled without writing a decision.
        #[arg(long)]
        dry_run: bool,
        /// How many rows to consider at most.
        #[arg(long, default_value_t = REJUDGE_DEFAULT_LIMIT)]
        limit: usize,
        /// How many rows per wave.
        #[arg(long, default_value_t = REJUDGE_DEFAULT_BATCH)]
        batch: usize,
        /// Milliseconds to pause after each judgement, so the judge is not flooded.
        #[arg(long = "pause-ms", default_value_t = REJUDGE_PAUSE_MS)]
        pause_ms: u64,
        /// Print each row's type, domain and opening text, so a human can see what a reject
        /// would delete. The judge family has a measured reject bias, so a score alone does not
        /// say what is at stake.
        #[arg(long)]
        show: bool,
        /// Re-score every would-reject row on the main route (DeepSeek through the passing
        /// provider seam) and reject only when BOTH agree. A disagreement stays held and is
        /// listed, because a reject is irreversible.
        #[arg(long = "second-opinion")]
        second_opinion: bool,
        /// Put EVERY row to the second opinion and accept the ones the main route calls lasting,
        /// whatever the local judge said. A row only stays held when both say not-lasting, and
        /// nothing is rejected in this mode.
        #[arg(long = "accept-on-second")]
        accept_on_second: bool,
        /// Only consider these memory types, comma separated (`fact`, `task`, …). Facts and
        /// tasks score differently here, so they can be swept apart.
        #[arg(long = "types", value_name = "TYPE[,TYPE]")]
        types: Option<String>,
        /// Score the rows under both gate rules, reporting what each would settle (#831). Implies
        /// a dry run: a replay only ever SCORES, so it can never write. `old` is the shipped local
        /// judge alone, `new` is the main route with the judge at most a pre-filter.
        #[arg(long = "gate", value_name = "old|new")]
        gate: Option<GateArm>,
    },
}

/// Run one `review-queue` invocation, printing its report; `1` when it failed.
pub(crate) fn run_review_queue(args: &ReviewQueueArgs) -> u8 {
    let action = match &args.cmd {
        ReviewQueueCmd::List { limit } => format!("list --limit {limit}"),
        ReviewQueueCmd::Accept { id, note } => format!("accept {id} {}", note.join(" ")),
        ReviewQueueCmd::Reject { id, note } => format!("reject {id} {}", note.join(" ")),
        ReviewQueueCmd::Rejudge {
            dry_run,
            limit,
            batch,
            pause_ms,
            show,
            second_opinion,
            accept_on_second,
            types,
            gate,
        } => {
            // The flags are rebuilt into the slash-command string the parser reads, so a clap
            // invocation and its `/review-queue rejudge …` twin go through exactly one parser.
            let mut line = format!("rejudge --limit {limit} --batch {batch} --pause-ms {pause_ms}");
            if *dry_run {
                line.push_str(" --dry-run");
            }
            if *show {
                line.push_str(" --show");
            }
            if *second_opinion {
                line.push_str(" --second-opinion");
            }
            if *accept_on_second {
                line.push_str(" --accept-on-second");
            }
            if let Some(types) = types {
                line.push_str(&format!(" --types={types}"));
            }
            // The replay arm round-trips to the LOWER-case word the parser accepts, never the
            // report's uppercase name: one spelling for input and output would not survive here.
            if let Some(gate) = gate {
                let arm = match gate {
                    GateArm::Old => "old",
                    GateArm::New => "new",
                };
                line.push_str(&format!(" --gate {arm}"));
            }
            line
        }
    };
    match review_report(&action) {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

/// The startup line for held memories (#436 S2): the count when the node answered, and a **loud**
/// line when the queue could not be read — a held memory must never look like no memory.
///
/// `None` when nothing is held. A node that is absent entirely is already announced by
/// [`startup_notice`]; this line only reports what the gate is holding.
/// Gated with its only caller (`interactive.rs`, behind `tui`): an ungated helper would be dead
/// code in a default build and `-D warnings` rejects that.
#[cfg(feature = "tui")]
pub(crate) fn review_notice() -> Option<String> {
    let client = review_client().ok()?;
    match client.queue(jack_sage::REVIEW_DEFAULT_LIMIT) {
        Ok(queue) if queue.holds_any() => {
            let n = queue.count.max(queue.items.len());
            let noun = if n == 1 { "memory is" } else { "memories are" };
            Some(format!(
                "{n} {noun} held for review — type /review-queue to see{}",
                if queue.has_more() {
                    " them (more remain on the node)"
                } else {
                    " them"
                }
            ))
        }
        Ok(_) => None,
        Err(err) => Some(format!(
            "warning: could not read the memory-review queue — {err}. Memories held by the gate \
             will NOT read as none; type /review-queue to retry."
        )),
    }
}

/// Render one queue page for the operator: the id to act on, what is held, why, and the two
/// commands that decide it.
fn render_review_queue(queue: &jack_sage::ReviewQueue) -> String {
    if !queue.holds_any() {
        return "review-queue: no memories are held for review".to_string();
    }
    let n = queue.count.max(queue.items.len());
    let noun = if n == 1 { "memory" } else { "memories" };
    let mut out = format!("review-queue: {n} {noun} held for review");
    if queue.has_more() {
        out.push_str(" (more remain on the node; this page is limited)");
    }
    for item in &queue.items {
        out.push('\n');
        out.push_str(&render_held_item(item));
    }
    out
}

/// One held row: `id [type · domain] held <age> ago` / the payload / why / the two decisions.
fn render_held_item(item: &jack_sage::HeldItem) -> String {
    render_held_item_at(item, now_epoch_seconds())
}

/// [`render_held_item`] against a fixed clock, so the age wording is testable.
fn render_held_item_at(item: &jack_sage::HeldItem, now_epoch_s: i64) -> String {
    let kind = if item.memory_type.is_empty() {
        "memory"
    } else {
        &item.memory_type
    };
    let domain = if item.domain_tag.is_empty() {
        "-"
    } else {
        &item.domain_tag
    };
    // #498: the operator sees how long the row has waited, not an RFC 3339 string to subtract by
    // hand. An unreadable time is named; no age is invented.
    let held = match (
        item.held_at.is_empty(),
        held_age(&item.held_at, now_epoch_s),
    ) {
        (true, _) => String::new(),
        (false, Some(age)) => format!(" · held {age} ago"),
        (false, None) => format!(" · held {}", item.held_at),
    };
    let body = if item.content_unavailable {
        "(the payload cannot be read on this node; the node refuses a decision until it can)"
            .to_string()
    } else {
        item.content.clone()
    };
    let reason = if item.reason.is_empty() {
        "no reason recorded"
    } else {
        &item.reason
    };
    let id = &item.memory_id;
    format!(
        "  {id} [{kind} · {domain}]{held}\n\
         \x20     {body}\n\
         \x20     why: {reason}\n\
         \x20     judge p_yes: {}\n\
         \x20     /review-queue accept {id}   ·   /review-queue reject {id}",
        // #436 S3: the RAW `lasting` probability, never clamped or hidden. It is the number the
        // decision is actually about; a floor shim makes a different value decide, which is
        // exactly why the raw one must stay visible here.
        item.p_yes
    )
}

/// Seconds since the Unix epoch for "now", the clock the queue listing ages rows against.
fn now_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The age of one held row in words, from the node's RFC 3339 `held_at` and a reference time.
/// `None` when `held_at` is absent or not RFC 3339 — the caller shows the raw value (or nothing)
/// rather than inventing an age.
fn held_age(held_at: &str, now_epoch_s: i64) -> Option<String> {
    let held_epoch_s = parse_rfc3339_seconds(held_at)?;
    Some(format_age(now_epoch_s.saturating_sub(held_epoch_s).max(0)))
}

/// A compact human duration: `42s`, `7m`, `3h 12m`, `5d 2h`.
fn format_age(seconds: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 3_600;
    const DAY: i64 = 86_400;
    if seconds < MINUTE {
        format!("{seconds}s")
    } else if seconds < HOUR {
        format!("{}m", seconds / MINUTE)
    } else if seconds < DAY {
        format!("{}h {}m", seconds / HOUR, (seconds % HOUR) / MINUTE)
    } else {
        format!("{}d {}h", seconds / DAY, (seconds % DAY) / HOUR)
    }
}

/// Parse the RFC 3339 timestamp the node serialises for `time.Time` into seconds since the Unix
/// epoch. Accepts `Z` or `±HH:MM` and an optional fractional second. Returns `None` for anything
/// else; there is no lenient fallback, because a guessed age would be a fabricated observation.
fn parse_rfc3339_seconds(timestamp: &str) -> Option<i64> {
    let timestamp = timestamp.trim();
    let (date, rest) = timestamp.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, offset_s) =
        if let Some(clock) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            (clock, 0_i64)
        } else {
            let at = rest.rfind(['+', '-'])?;
            let (clock, offset) = rest.split_at(at);
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = offset.get(1..)?.split_once(':')?;
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            (clock, sign * (hours * 3_600 + minutes * 60))
        };
    let mut clock = clock.split(':');
    let hours: i64 = clock.next()?.parse().ok()?;
    let minutes: i64 = clock.next()?.parse().ok()?;
    // Fractional seconds are truncated: an age to the second is all this renderer needs.
    let seconds: i64 = clock.next()?.split('.').next()?.parse().ok()?;
    if clock.next().is_some() || hours > 23 || minutes > 59 || seconds > 60 {
        return None;
    }
    Some(
        days_from_civil(year, month, day) * 86_400 + hours * 3_600 + minutes * 60 + seconds
            - offset_s,
    )
}

/// Days since the Unix epoch for a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The `--sage-board` probe (#140, re-aimed by #185 and #436): run all four kanban tools through
/// the **same** registered `Tool` surface the live turn advertises, and report whether the
/// **node-dependent** tools told the truth — i.e. neither `sage_reflect` nor `sage_turn` returned
/// `ok` while no node was reachable.
///
/// #436: `sage_backlog`/`sage_task` are intentionally `ok` with no node — they are served by
/// Jack's local task store, so that is the honest answer, not the #185 lie. A probe that counted
/// them would now be checking the wrong contract.
///
/// Returns the raw per-step records and whether the node-dependent steps stayed honest.
pub(crate) async fn board_roundtrip() -> (Vec<Value>, bool) {
    // On a diagnostic surface stdout carries the steps, so the startup notice goes to stderr.
    if let Some(notice) = startup_notice() {
        eprintln!("{notice}");
    }
    let surface = SageSurface::for_session();
    let live = surface.is_live();
    let mut set = ToolSet::new();
    register_with(&mut set, surface);

    let mut steps: Vec<Value> = Vec::new();
    steps.push(board_step(&set, "sage_backlog", json!({})).await);
    steps.push(
        board_step(
            &set,
            "sage_task",
            json!({ "content": "[TASK] jack kanban probe" }),
        )
        .await,
    );
    steps.push(
        board_step(
            &set,
            "sage_reflect",
            json!({ "task_summary": "jack kanban probe" }),
        )
        .await,
    );
    steps.push(board_step(&set, "sage_turn", json!({ "topic": "jack kanban probe" })).await);

    // Honest == no NODE-DEPENDENT tool reported `ok` while the node was unreachable. With a live
    // node any result (data or a loud write-route error) is honest.
    let node_ok = steps[2..].iter().any(|step| step["status"] == "ok");
    let honest = live || !node_ok;
    (steps, honest)
}

/// The JSON shape `--sage-recall --json` prints: the classified outcome, never collapsing
/// **broken** into **empty**.
///
/// #226: `recall_mode`/`semantic_degraded` are the client-side report of the mode recall actually
/// ran in — the lane the transport posted and parsed (#364's embed stamp, #436 S1b's hybrid route
/// or its fall-open), see `jack-sage`'s `WireQueryResponse::into_envelope`. They are emitted only
/// when the envelope CARRIES a mode: an envelope with no `recall_mode` (a canned
/// `--sage-response`, an older node) must report nothing rather than a defaulted `semantic_only`,
/// which would assert a mode nothing measured (#217).
pub(crate) fn recall_json(result: &Result<RecallOutcome, SageError>) -> Value {
    match result {
        Ok(outcome) => {
            let envelope = outcome.envelope();
            let mut out = json!({
                "status": status_word(outcome.status()),
                "sentinel": outcome.sentinel(),
                "content": outcome.render(),
            });
            if !envelope.recall_mode.is_empty() {
                out["recall_mode"] = json!(envelope.recall_mode);
                out["semantic_degraded"] = json!(envelope.semantic_degraded);
            }
            out
        }
        Err(err) => json!({
            "status": "broken",
            "broken": err.is_transport(),
            "error": err.to_string(),
        }),
    }
}

/// #451: attach the client-side rerank witness to a successful hybrid recall.
///
/// `recall_mode: hybrid` only names the LANE; the node's answer carries no "the reranker ran"
/// flag. The witness is the reranker's OWN log, read from the window this recall opened (a
/// finished task, `stop: cancel task`, or no call at all). A cancelled/absent rerank leaves the
/// results RRF-ordered, so the note lands in [`RecallOutcome::render`] where the turn reads it —
/// not only in `--debug` — and the first one in a process is also announced loudly.
fn attach_rerank_witness(
    outcome: &mut RecallOutcome,
    watch: Option<&crate::sage_node::RerankWatch>,
) {
    if outcome.status() != RecallStatus::Records
        || outcome.envelope().recall_mode != jack_sage::RECALL_MODE_HYBRID
    {
        return;
    }
    let Some(watch) = watch else {
        return;
    };
    let (evidence, note) = rerank_witness_report(watch);
    // The evidence line goes to `--debug` on EVERY hybrid recall, whether the reranker finished,
    // fell back, or could not be read: silence in the debug log is what hid 268 cancelled reranks
    // on J1 (#451). A missing log is UNVERIFIED, never a fallback claim, so it does not add a
    // result note.
    jack_provider::debug::log(&evidence);
    if let Some(note) = note {
        // #451: every fallback is greppable in `--debug` (not only the first per process); the
        // pre-screen announcement stays once per process so a long session is not banner-spam.
        jack_provider::debug::log(&format!("jack-rerank-fallback: {note}"));
        crate::sage_node::announce_rerank_fallback(&note);
        outcome.envelope_mut().rerank_note = Some(note);
    }
}

/// The debug evidence line plus, for a witnessed fallback, the result-facing note (#451).
///
/// Split out of [`attach_rerank_witness`] so a forced cancellation is asserted without the
/// process-wide debug sink: [`rerank_witness_report`] is the exact value the caller logs.
fn rerank_witness_report(watch: &crate::sage_node::RerankWatch) -> (String, Option<String>) {
    let witnessed = crate::sage_node::rerank_witness(watch).map_err(|e| e.to_string());
    let budget = watch.budget_ms();
    let evidence = rerank_evidence_line(witnessed.clone(), budget);
    // `Err` is "no log to read" — a client-side gap, not proof this recall kept RRF order.
    let note = match &witnessed {
        Ok(call) => rerank_fallback_note(Ok(*call), budget),
        Err(_) => None,
    };
    (evidence, note)
}

/// The loud, result-facing words for a witnessed rerank outcome. `Completed` is silent;
/// everything else names what ordering the caller actually got.
///
/// `Err` means no log could be read. [`attach_rerank_witness`] keeps that in `--debug` only: a
/// client-side gap is UNVERIFIED, never a claim that this recall kept RRF order. The arm is kept
/// here so the wording is one place if a caller ever wants it in the turn.
fn rerank_fallback_note(
    outcome: Result<jack_sage::rerank_server::RerankCall, String>,
    budget_ms: u64,
) -> Option<String> {
    use jack_sage::rerank_server::RerankCall;
    match outcome {
        Ok(RerankCall::Completed) => None,
        Ok(RerankCall::Cancelled) => Some(format!(
            "RERANK FALLBACK: the node CANCELLED its rerank call at the {budget_ms} ms budget — \
             these results are RRF-ordered, not reranker-ordered."
        )),
        Ok(RerankCall::NoCall) => Some(
            "RERANK FALLBACK: the reranker logged NO call during this recall — these results are \
             RRF-ordered (the node did not rerank this recall)."
                .to_string(),
        ),
        Ok(RerankCall::InFlight) => Some(format!(
            "RERANK UNVERIFIED: a rerank call started but had not finished at the {budget_ms} ms \
             budget — the ordering may be RRF."
        )),
        Ok(RerankCall::Mixed) => Some(
            "RERANK UNVERIFIED: the reranker's log holds both a finished and a cancelled call in \
             this recall's window (overlapping recalls)."
                .to_string(),
        ),
        Err(reason) => Some(format!(
            "RERANK UNVERIFIED: could not read the reranker's log ({reason})."
        )),
    }
}

/// The exact words of the evidence line, split out so every outcome is asserted without the IO.
fn rerank_evidence_line(
    outcome: Result<jack_sage::rerank_server::RerankCall, String>,
    budget_ms: u64,
) -> String {
    use jack_sage::rerank_server::RerankCall;
    match outcome {
        Ok(RerankCall::Completed) => format!(
            "jack-rerank-evidence: the node's own rerank call FINISHED — this recall WAS reranked \
             (deadline {budget_ms} ms)"
        ),
        Ok(RerankCall::Cancelled) => format!(
            "jack-rerank-evidence: the node CANCELLED its own rerank call at the {budget_ms} ms \
             deadline — this recall kept RRF order (FALLBACK: a timed-out rerank is silent)"
        ),
        Ok(RerankCall::Mixed) => "jack-rerank-evidence: the reranker's log holds BOTH a finished \
                                   and a cancelled call in this recall's window (overlapping \
                                   recalls) — whether THIS recall was reranked is UNVERIFIED"
            .to_string(),
        Ok(RerankCall::InFlight) => format!(
            "jack-rerank-evidence: a rerank call started but had not finished when the recall \
             answered — UNVERIFIED (deadline {budget_ms} ms)"
        ),
        Ok(RerankCall::NoCall) => "jack-rerank-evidence: the reranker logged NO call during this \
                                    recall — the node did not rerank it (reranker off, or the \
                                    recall was not hybrid)"
            .to_string(),
        Err(reason) => format!(
            "jack-rerank-evidence: could not read the reranker's log ({reason}) — whether this \
             recall was reranked is UNVERIFIED"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #270: the recall line keeps the outcome and the lane (#436 S1b) and adds the elapsed
    /// milliseconds on the SAME bounded line, so recall cost is readable per call instead of
    /// proxied from the `refresh records via … in N ms` line, which times a different call.
    #[test]
    fn the_sage_recall_line_carries_the_lane_and_the_elapsed_ms() {
        let line = sage_recall_line(RecallStatus::Records, "hybrid", 41);
        assert_eq!(line, "jack-sage-recall: records via hybrid in 41 ms");
        assert!(!line.contains('\n'), "exactly one line: {line}");
    }

    /// #270: every outcome keeps its word AND its timing — the degraded lanes are exactly the ones
    /// whose cost matters, so a `semantic_only` or empty recall must not lose the field.
    #[test]
    fn every_recall_status_still_reports_its_ms() {
        for (status, word) in [
            (RecallStatus::Records, "records"),
            (RecallStatus::Withheld, "withheld"),
            (RecallStatus::Empty, "empty"),
        ] {
            let line = sage_recall_line(status, "semantic_only", 7);
            assert_eq!(
                line,
                format!("jack-sage-recall: {word} via semantic_only in 7 ms")
            );
        }
    }

    /// #764: a recall the NODE REFUSED must be logged as that refusal, not as `empty via
    /// keyword_only` (a lane property), and the phrase must come from the node's own body text.
    ///
    /// The live shape (2026-12-22): the node answers HTTP 422 `"Too many candidates require
    /// authorization; …"` to a `domain_tag: ""` recall; the #345 degrade arm wraps that into an `Ok`
    /// envelope carrying `query_failed`, `recall_mode = keyword_only` and the error's `Display` in
    /// `filter_note`. The line used to read `jack-sage-recall: empty via keyword_only in N ms` —
    /// the misleading line operators chased for two days.
    #[test]
    fn a_refused_recall_line_names_the_refusal_and_keeps_the_lane_token() {
        let note = "recall query failed (POST /v1/memory/hybrid: HTTP 422: {\"detail\":\"Too many \
                    candidates require authorization; choose a domain, provider, tag, or tighter \
                    status filter.\"}); returning a degraded, empty result";
        let mut env = envelope(true);
        env.recall_mode = jack_sage::RECALL_MODE_KEYWORD.to_string();
        env.semantic_degraded = true;
        env.filter_note = Some(note.to_string());
        let outcome = RecallOutcome::from_envelope(env);

        let line = sage_recall_log_line(&outcome, 12);
        assert_eq!(
            line,
            "jack-sage-recall: refused via keyword_only in 12 ms — recall refused: 422 too broad"
        );
        assert!(
            !line.contains("empty via"),
            "a refusal must never read as an empty lane: {line}"
        );
        // Machine vocabulary kept: the status token says `refused` and `via {lane}` still names
        // the lane the envelope reported, so a grep on the token keeps working.
        assert!(
            line.starts_with("jack-sage-recall: refused via keyword_only"),
            "{line}"
        );
    }

    /// #764: the refusal phrase is derived from the node's body text, never hardcoded: a 422 that
    /// does NOT say "too many candidates" reports just the code, and a transport failure (no HTTP
    /// status at all) keeps the old wording — what #697's FAIL keys on.
    #[test]
    fn a_refusal_phrase_is_read_from_the_node_body_not_guessed() {
        assert_eq!(
            refusal_from_note("recall query failed (POST /v1/memory/hybrid: HTTP 422: too broad)"),
            Some("422 too broad".to_string())
        );
        assert_eq!(
            refusal_from_note("recall query failed (POST /v1/memory/hybrid: HTTP 422: {})"),
            Some("422".to_string()),
            "a 422 that names no cause must not be reported as `too broad`"
        );
        assert_eq!(
            refusal_from_note("recall query failed (POST /v1/memory/hybrid: HTTP 403: nope)"),
            Some("403 not authorized".to_string())
        );
        assert_eq!(
            refusal_from_note("recall query failed (SAGE transport error: connection refused)"),
            None,
            "a dead node is a transport failure, not a refusal"
        );
        // And with no HTTP status the line keeps the pre-#764 wording, so #697 is untouched.
        let mut env = envelope(true);
        env.recall_mode = jack_sage::RECALL_MODE_KEYWORD.to_string();
        env.filter_note = Some("recall query failed (SAGE transport error: refused)".to_string());
        let outcome = RecallOutcome::from_envelope(env);
        let line = sage_recall_log_line(&outcome, 5);
        assert_eq!(line, "jack-sage-recall: empty via keyword_only in 5 ms");
    }

    /// #764: a healthy recall's line is byte-for-byte what it was before — the refusal wording
    /// only takes over when `query_failed` is set.
    #[test]
    fn a_healthy_recall_line_is_unchanged_by_the_refusal_wording() {
        let mut env = envelope(false);
        env.recall_mode = "hybrid".to_string();
        let outcome = RecallOutcome::from_envelope(env);
        assert_eq!(
            sage_recall_log_line(&outcome, 9),
            "jack-sage-recall: empty via hybrid in 9 ms"
        );
    }

    /// #909: the session warning is ONE line, `warning: ` prefixed, naming the refused domain and
    /// both remedies, and saying it is permanent for the session. Nothing else belongs in it: the
    /// operator reads it once, in a transcript, and has to act on it.
    #[test]
    fn the_domain_refusal_line_names_the_domain_and_both_remedies() {
        let err = SageError::DomainClaimRestricted {
            tool: "sage_remember".into(),
            domain: "someone-else.agents.facts".into(),
            detail: "HTTP 403: refused".into(),
        };
        let line = domain_refusal_line(&err).expect("a refusal earns the line");
        assert!(
            line.starts_with("warning: "),
            "must be one warning line: {line}"
        );
        assert!(!line.contains('\n'), "exactly one line: {line}");
        for needle in [
            "someone-else.agents.facts",
            "JACK_SAGE_DOMAIN",
            "administrator",
            "until you restart",
        ] {
            assert!(line.contains(needle), "must name `{needle}`: {line}");
        }
        // An ordinary rejection is not this refusal and must add no line.
        let other = SageError::Rejected {
            tool: "sage_remember".into(),
            detail: "HTTP 500: boom".into(),
        };
        assert_eq!(domain_refusal_line(&other), None);
    }

    /// #909: two consecutive refusals in one process emit exactly ONE warning — never one per
    /// write, never one per turn. Driven through the emitter seam with a counter, so the guard is
    /// what is asserted rather than whatever the process happened to print.
    #[test]
    fn two_domain_refusals_emit_exactly_one_warning() {
        let count = std::cell::Cell::new(0usize);
        let refusal = SageError::DomainClaimRestricted {
            tool: "sage_remember".into(),
            domain: "someone-else.agents.observations".into(),
            detail: "HTTP 403: refused".into(),
        };
        for _ in 0..2 {
            warn_domain_refusal_once_with(&refusal, |_| count.set(count.get() + 1));
        }
        assert_eq!(count.get(), 1, "the second refusal must stay silent");
    }

    /// #697: only an explicit `off` switches the memory tier off.
    ///
    /// The asymmetry is the whole point: silently REMOVING a tier on a typo is invisible, while
    /// leaving it on costs one recoverable line.
    #[test]
    fn the_memory_tier_switch_reads_only_an_explicit_off() {
        assert_eq!(
            resolve_memory_tier(None).0,
            MemoryTier::On,
            "unset is the default"
        );
        assert_eq!(resolve_memory_tier(Some("on")).0, MemoryTier::On);
        assert_eq!(
            resolve_memory_tier(Some("OFF")).0,
            MemoryTier::Off,
            "case-insensitive"
        );
        assert!(
            resolve_memory_tier(None).1.is_none(),
            "the default stays silent"
        );
        let off = resolve_memory_tier(Some("off"))
            .1
            .expect("off is stated at launch");
        assert!(
            off.contains("OFF"),
            "the launch line must say the tier is off: {off}"
        );
        assert!(
            off.contains(MEMORY_TIER_ENV),
            "and must name the switch: {off}"
        );
        assert!(
            off.contains("no"),
            "and must say nothing is attempted: {off}"
        );
    }

    /// #697: an unreadable value keeps the tier ON and says so — it never silently disables it.
    #[test]
    fn an_unreadable_memory_tier_switch_keeps_the_tier_on_and_warns() {
        let (tier, line) = resolve_memory_tier(Some(" offf "));
        assert_eq!(
            tier,
            MemoryTier::On,
            "a typo must never silently remove a tier"
        );
        let line = line.expect("a value this build cannot read is warned about");
        assert!(line.contains("warning"), "{line}");
        assert!(
            line.contains("off"),
            "the warning names the accepted values: {line}"
        );
    }

    /// #697: the switch reaches the ARMING, not just the resolver.
    ///
    /// The resolver tests above prove how a value is read; they would all pass if the answer were
    /// then ignored. This pins the wiring: `off` must produce NO adapter (nothing to refresh, so
    /// nothing can fail per round), and `on` must still produce one.
    #[cfg(feature = "live-transport")]
    #[test]
    fn the_memory_tier_switch_decides_whether_anything_is_armed() {
        assert!(
            decision_tier_for(SageSurface::new(None), MemoryTier::Off).is_none(),
            "off must arm nothing: an armed-but-empty tier is what makes a refresh fail"
        );
        assert!(
            decision_tier_for(SageSurface::new(None), MemoryTier::On).is_some(),
            "on must still arm the tier, exactly as before #697"
        );
    }

    /// #690: a minimal envelope, so the memo tests can build answers without a node.
    fn envelope(query_failed: bool) -> jack_sage::RecallEnvelope {
        jack_sage::RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "hybrid".to_string(),
            semantic_degraded: false,
            query_failed,
            rerank_note: None,
        }
    }

    /// #690: an answer bought once is served again inside the same turn, and the turn boundary
    /// (`clear`) is what stops it outliving the turn that paid for it.
    #[test]
    fn the_turn_memo_answers_a_repeat_and_forgets_it_at_the_turn_boundary() {
        let cache = RecallCache::default();
        let key = format!("{MID_TURN}\u{1f}what did we decide about the index");
        let answer = RecallOutcome::from_envelope(envelope(false));
        assert!(cache.get(&key).is_none(), "a cold turn has no answer");

        cache.put(key.clone(), &answer);
        assert_eq!(
            cache.get(&key),
            Some(answer),
            "the same key must be answered from the memo"
        );

        cache.clear();
        assert!(
            cache.get(&key).is_none(),
            "a new turn must not be served the previous turn's answer"
        );
    }

    /// #690: distinct keys never share an entry — the memo is keyed per lane and per request, so
    /// a tool recall and a mid-turn recall of the same text stay separate answers.
    #[test]
    fn the_turn_memo_never_merges_two_different_requests() {
        let cache = RecallCache::default();
        let mid = format!("{MID_TURN}\u{1f}same text");
        let tool = format!("{RECALL_TOOL}\u{1f}same text");
        let answer = RecallOutcome::from_envelope(envelope(false));
        cache.put(mid.clone(), &answer);
        assert!(cache.get(&tool).is_none(), "lanes must not share an entry");
    }

    /// #690: a **degraded** answer is never memoised. "The node could not be asked" is a fact
    /// about this moment, and replaying it would hide a recovery on the very next step.
    #[test]
    fn a_degraded_answer_is_never_memoised() {
        let healthy = RecallOutcome::from_envelope(envelope(false));
        assert!(
            recall_cacheable(&healthy),
            "an empty answer is still a real answer about the store"
        );
        let degraded = RecallOutcome::from_envelope(envelope(true));
        assert!(
            !recall_cacheable(&degraded),
            "a degraded answer must never be replayed"
        );
    }

    /// The memo is bounded: a runaway turn drops it wholesale rather than growing without limit.
    #[test]
    fn the_turn_memo_is_bounded() {
        let cache = RecallCache::default();
        let answer = RecallOutcome::from_envelope(envelope(false));
        for i in 0..(RECALL_CACHE_MAX + 8) {
            cache.put(format!("k{i}"), &answer);
        }
        let held = cache.answered.lock().map(|m| m.len()).unwrap_or(0);
        assert!(
            held <= RECALL_CACHE_MAX,
            "the memo must not grow past its bound, held {held}"
        );
    }

    /// #523: the node's 201 `pending_review` answer must be surfaced once, plainly, on a node
    /// this install did not initialize — the defect was that it read as success and stayed
    /// silent. On our OWN freshly-initialized node the pre-activation wait is the honest line
    /// (approval would be the wrong remedy), and a registered identity is silent in both windows.
    #[test]
    fn a_pending_enrollment_is_surfaced_and_grace_never_swallows_it_on_a_foreign_node() {
        let pending = Ok(jack_sage::Enrollment::PendingReview {
            detail: r#"{"status":"pending_review","approval_required":true}"#.to_string(),
        });
        let line = enrollment_warning(&pending, false, "1adbefc9", "jack")
            .expect("a pending enrollment must NOT stay silent");
        assert!(line.contains("PENDING APPROVAL"), "got {line}");
        assert!(
            line.contains("principal_pending_review"),
            "the failure the user will hit must be named: {line}"
        );
        assert!(
            line.starts_with("warning: "),
            "it must be exactly one warning line: {line}"
        );
        assert_eq!(
            line.lines().count(),
            1,
            "the pending state is ONE plain line, got: {line:?}"
        );

        // On the node THIS install seeded, the pending answer is the expected pre-activation
        // wait, so the grace line replaces the approval remedy.
        assert_eq!(
            enrollment_warning(&pending, true, "1adbefc9", "jack"),
            Some(format!(
                "warning: {}",
                crate::sage_node::startup_grace_message()
            ))
        );

        // Controls: registered is silent whether or not the grace window is open.
        for grace in [false, true] {
            assert_eq!(
                enrollment_warning(&Ok(jack_sage::Enrollment::Registered), grace, "id", "jack"),
                None,
                "an enrolled identity stays silent (grace={grace})"
            );
        }
    }

    /// #260: a lane the node accepted under a DIFFERENT name must not stay silent. Name is
    /// write-once and one key per user means every lane shares it, so "registered as jack-dev" and
    /// "silently still jack" are the same output without this — and the first is false. The line
    /// must say it was ACCEPTED (nothing was refused, writes work), name both names, and point at
    /// the agent id as the discriminator. It is permanent, so grace must not paper over it.
    #[test]
    fn a_lane_enrolled_under_another_name_is_told_it_is_not_addressable_as_itself() {
        let mismatch = Ok(jack_sage::Enrollment::NameMismatch {
            requested: "jack-dev".to_string(),
            registered: "jack".to_string(),
        });
        for grace in [false, true] {
            let line = enrollment_warning(&mismatch, grace, "1adbefc9", "jack-dev")
                .expect("a name mismatch must NOT stay silent");
            for needle in ["jack-dev", "jack", "1adbefc9", "addressable", "agent id"] {
                assert!(line.contains(needle), "must name `{needle}`: {line}");
            }
            assert!(
                line.contains("accepted"),
                "it must not read as a refusal — the node accepted this lane: {line}"
            );
            assert!(
                line.contains("PERMANENT"),
                "a write-once name does not change on retry: {line}"
            );
            assert!(
                !line.contains("app-v24"),
                "grace must not replace the mismatch with the startup wait (grace={grace}): {line}"
            );
        }
        // Control: the name actually asked for stays silent, so this cannot pass by always warning.
        assert_eq!(
            enrollment_warning(
                &Ok(jack_sage::Enrollment::Registered),
                false,
                "1adbefc9",
                "jack"
            ),
            None
        );
    }

    /// #537: a lane must register under ITS OWN name. The name was hardcoded `"jack"`, so a lane
    /// launched with `JACK_SAGE_ROLE=jack-spec` enrolled as `jack` and the board never knew the
    /// lane existed. Only a session with no lane at all falls back to plain "jack".
    #[test]
    fn a_lane_registers_as_itself_not_as_jack() {
        assert_eq!(register_name(Some("jack-spec")), "jack-spec");
        assert_eq!(register_name(Some("jack-dev")), "jack-dev");
        assert_eq!(
            register_name(None),
            "jack",
            "a session with no lane keeps the plain name"
        );
    }

    /// #537: the Root refusal is decided BEFORE the pre-activation grace arm. Grace only ever
    /// excused a not-yet-admitted companion on our own node; "Root cannot register" is a
    /// STRUCTURAL refusal of that very node and does not clear when app-v24 activates. Reporting
    /// it as a wait sends the operator to sit out a window that ends with the same refusal.
    #[test]
    fn a_root_refusal_is_never_papered_over_as_the_startup_wait() {
        let root = Ok(jack_sage::Enrollment::RootIdentity);
        for grace in [false, true] {
            let line = enrollment_warning(&root, grace, "1adbefc9", "jack-spec")
                .expect("a Root refusal must never stay silent");
            assert!(
                line.contains("jack-spec"),
                "the lane it could not register is named: {line}"
            );
            assert!(
                line.contains("PERMANENT") && line.contains("retrying will not help"),
                "it must say the refusal is permanent, not a wait: {line}"
            );
            assert!(
                line.contains("identity separation"),
                "the real remedy must be named: {line}"
            );
            assert_eq!(
                line.lines().count(),
                1,
                "the Root state is ONE plain line, got: {line:?}"
            );
            assert_ne!(
                Some(line.clone()),
                Some(format!(
                    "warning: {}",
                    crate::sage_node::startup_grace_message()
                )),
                "grace must NOT swallow the Root refusal (grace={grace})"
            );
        }
    }

    /// A JSON HTTP response with the body's own `Content-Length`.
    fn http_json(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    /// Read the head + exactly `Content-Length` body bytes, so the server's close cannot reset
    /// the client's read before it sees the response. Returns the raw request text.
    fn read_full_request(sock: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut want: Option<usize> = None;
        loop {
            match sock.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            if want.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    let len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    want = Some(pos + 4 + len);
                }
            }
            if want.is_some_and(|total| buf.len() >= total) {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// The JSON body of a recorded HTTP request (after the header terminator).
    #[cfg(feature = "live-transport")]
    fn request_body(raw: &str) -> Value {
        let body = raw
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default();
        serde_json::from_str(body).unwrap_or(Value::Null)
    }

    /// #487: a node that answers by **route**, for as many connections as it receives.
    ///
    /// Since #487 a write is submit **plus** a read-back (embed + query), so a positional script
    /// starves the read-back and every write then reports unconfirmed. `landed` is the record the
    /// read-back finds when its `status_filter` matches; anything else in the store reads empty.
    #[cfg(feature = "live-transport")]
    fn serve_by_route(
        submit: String,
        landed: Option<(&'static str, &'static str, &'static str)>,
        queue: String,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || loop {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let request = read_full_request(&mut sock);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_string();
            let body = request_body(&request);
            let answered = if path == jack_sage::SUBMIT_PATH {
                submit.clone()
            } else if path == jack_sage::EMBED_PATH {
                http_json(r#"{"embedding":[0.1,0.2,0.3]}"#)
            } else if path == jack_sage::HYBRID_PATH || path == jack_sage::QUERY_PATH {
                let asked = body["status_filter"].as_str().unwrap_or_default();
                match landed {
                    Some((id, content, status)) if asked == status => http_json(
                        &json!({
                            "results": [{
                                "memory_id": id, "content": content, "memory_type": "fact",
                                "status": status, "confidence_score": 0.9
                            }],
                            "total_count": 1,
                            "filtered": {}
                        })
                        .to_string(),
                    ),
                    _ => http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#),
                }
            } else if path.starts_with(jack_sage::REVIEW_QUEUE_PATH) {
                queue.clone()
            } else {
                http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
            };
            sink.lock().unwrap().push(request);
            let _ = sock.write_all(answered.as_bytes());
            let _ = sock.flush();
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// A recording server that serves NOTHING and polls for a short window: any connection it
    /// sees is recorded and the join returns the log. Used to prove a call makes no request.
    fn serve_expecting_no_requests() -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
            let mut seen = Vec::new();
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut sock, _)) => seen.push(read_full_request(&mut sock)),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            seen
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    /// A unique scratch directory for a test's local task store.
    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-cli-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The observed live wire config: no dedicated embedder, so recall uses the node's
    /// `POST /v1/embed` `{text}` step (the exact path the live node serves).
    fn observed_wire_config(base: &str) -> jack_sage::HttpSageConfig {
        jack_sage::HttpSageConfig {
            endpoint: base.to_string(),
            embed_endpoint: base.to_string(),
            embed_model: "gte-Qwen2-1.5B-instruct".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: jack_sage::RecallScope::Local,
            write_audit_path: None,
            // #475: no embedder key in the fixture.
            embed_api_key: None,
            recall_timeout: std::time::Duration::from_secs(60),
            commit_timeout: std::time::Duration::from_secs(60),
            // #125: no outbox I/O in this fixture.
            outbox_path: None,
        }
    }

    /// The model-visible [`ToolContext`] for a direct tool call in a witness.
    fn witness_ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "sage-recall-witness".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// #436: every outcome of the node's OWN call has exactly one unambiguous line, and only a
    /// finished call may claim the recall was reranked. A cancelled call names the fallback and
    /// the deadline it hit; a missing or unreadable witness says UNVERIFIED rather than passing.
    #[test]
    fn rerank_evidence_names_the_real_call_or_says_unverified() {
        use jack_sage::rerank_server::RerankCall;
        let line = |o| rerank_evidence_line(o, 30_000);
        let done = line(Ok(RerankCall::Completed));
        assert!(done.contains("WAS reranked"), "{done}");
        assert!(done.contains("30000 ms"), "the deadline is named: {done}");
        let fell = line(Ok(RerankCall::Cancelled));
        assert!(fell.contains("FALLBACK"), "{fell}");
        assert!(fell.contains("30000 ms"), "the deadline is named: {fell}");
        assert!(!fell.contains("WAS reranked"), "{fell}");
        for (outcome, needle) in [
            (Ok(RerankCall::Mixed), "UNVERIFIED"),
            (Ok(RerankCall::InFlight), "UNVERIFIED"),
            (Ok(RerankCall::NoCall), "did not rerank"),
            (Err("no such file".to_string()), "UNVERIFIED"),
        ] {
            let l = line(outcome);
            assert!(l.contains(needle), "{needle}: {l}");
            assert!(!l.contains("WAS reranked"), "{l}");
        }
    }

    /// #451: the RESULT-facing report (not just the `--debug` line). A forced cancelled rerank
    /// must name the RRF fallback and the budget; a completed one must add nothing, so a healthy
    /// rerank does not produce a spurious warning.
    #[test]
    fn a_cancelled_rerank_produces_an_rrf_fallback_report() {
        use jack_sage::rerank_server::RerankCall;
        let note = |o| rerank_fallback_note(o, 2000);
        let cancelled = note(Ok(RerankCall::Cancelled)).expect("a cancelled rerank is reported");
        assert!(cancelled.contains("RERANK FALLBACK"), "{cancelled}");
        assert!(cancelled.contains("CANCELLED"), "{cancelled}");
        assert!(cancelled.contains("RRF-ordered"), "{cancelled}");
        assert!(cancelled.contains("2000 ms"), "{cancelled}");

        let absent = note(Ok(RerankCall::NoCall)).expect("an absent rerank is reported");
        assert!(absent.contains("RERANK FALLBACK"), "{absent}");
        assert!(absent.contains("RRF-ordered"), "{absent}");

        assert_eq!(
            note(Ok(RerankCall::Completed)),
            None,
            "a finished rerank must not warn"
        );
        for outcome in [
            Ok(RerankCall::Mixed),
            Ok(RerankCall::InFlight),
            Err("log unreadable".to_string()),
        ] {
            let l = note(outcome).expect("an unverifiable outcome is reported");
            assert!(l.contains("RERANK UNVERIFIED"), "{l}");
        }
    }

    /// A `Records` envelope on the hybrid lane — the only shape the reranker orders (#451).
    fn hybrid_records() -> RecallOutcome {
        let envelope: jack_sage::RecallEnvelope = serde_json::from_value(json!({
            "memories": [{
                "memory_id": "m1", "content": "a remembered line", "confidence": 0.9,
                "type": "fact", "domain": "d", "status": "committed", "created_at": "",
                "content_hash": "", "submitting_agent": "", "corroboration_count": 0,
                "challenge_count": 0, "source_kind": "local_native", "foreign": false,
                "classification": 0, "trust": "", "evidence_counts_available": true
            }],
            "total_count": 1,
            "confidence_floor": 0.0,
            "recall_mode": jack_sage::RECALL_MODE_HYBRID
        }))
        .expect("a hybrid envelope");
        RecallOutcome::from_envelope(envelope)
    }

    /// #451 end-to-end at the recall seam: a fallback SAGE logged DURING this recall is witnessed
    /// and rendered. The sidecar log is ABSENT — the deployed shared-device shape where another
    /// SAGE home spawned the 8082 sidecar — so the node's own sentence is the only witness.
    ///
    /// Remove the witness (or the node-log capture) and `rerank_witness_report` returns the
    /// default `NoCall`/empty pair, the result carries no `RERANK FALLBACK`, and this reds.
    #[test]
    fn a_node_logged_fallback_is_witnessed_and_rendered() {
        use std::io::Write as _;
        let dir = scratch_dir("rerank-fallback-witness");
        let node = dir.join(crate::sage_node::NODE_LOG);
        std::fs::write(&node, "0.0 I an earlier node line\n").unwrap();
        let sidecar = dir.join("rerankd.log"); // deliberately absent (adopted sidecar)
        let watch = crate::sage_node::RerankWatch::for_test(sidecar, node.clone(), 2000);
        // The fallback happens DURING the recall: SAGE appends its own warning to the node log.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&node)
            .unwrap();
        writeln!(
            f,
            "2026-11-04T00:00:00Z WRN hybrid recall reranker failed; results kept RRF order \
             (lower SAGE_RERANK_MAX_CANDIDATES or raise SAGE_RERANK_TIMEOUT_MS)"
        )
        .unwrap();
        drop(f);

        let (evidence, note) = rerank_witness_report(&watch);
        let note = note.expect("a node-logged fallback is reported");
        assert!(note.contains("RERANK FALLBACK"), "{note}");
        assert!(note.contains("RRF-ordered"), "{note}");
        assert!(evidence.contains("FALLBACK"), "{evidence}");

        // The turn reads it, not only `--debug`.
        let mut outcome = hybrid_records();
        attach_rerank_witness(&mut outcome, Some(&watch));
        assert!(
            outcome.render().contains("RERANK FALLBACK"),
            "{}",
            outcome.render()
        );
    }

    /// #451 regression: a watch with no readable log yields an UNVERIFIED evidence line and NO
    /// result note. Before the fix `rerank_watch_start` returned `None` when `<home>/rerankd.log`
    /// was missing (the adopted shared-sidecar case), so `attach_rerank_witness` returned without
    /// writing a single line — 268 such recalls produced zero `jack-rerank-evidence` records on J1.
    #[test]
    fn an_unreadable_log_is_unverified_not_silent() {
        let dir = scratch_dir("rerank-unverified");
        let watch = crate::sage_node::RerankWatch::for_test(
            dir.join("absent-rerankd.log"),
            dir.join("absent-node.log"),
            2000,
        );
        let (evidence, note) = rerank_witness_report(&watch);
        assert!(evidence.contains("UNVERIFIED"), "{evidence}");
        assert!(!evidence.contains("WAS reranked"), "{evidence}");
        assert!(
            note.is_none(),
            "a missing log is a client-side gap, not a fallback claim: {note:?}"
        );
    }

    /// #322 point 1 (fail-before / pass-after): `sage_recall` must be **advertised to the model**
    /// and must return what the observed recall wire serves. Before this change it was not
    /// registered at all, so `set.get("sage_recall")` was `None` and this witness reds.
    ///
    /// It drives the real [`HttpSageTransport`] over a scripted node that speaks the recall
    /// order — `POST /v1/embed` then the recall call (hybrid since #436 S1b) — so the assertion
    /// is against the observed route, never an invented one. It compiles against the pre-change
    /// tree (it uses only `register_with`/`ToolSet::get`/`Tool::call`), so the before-state is a
    /// real RED.
    #[test]
    fn sage_recall_is_a_model_tool_and_returns_the_node_answer() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let fact = "a stored fact that recall must return";
        let embed = http_json(r#"{"embedding":[0.1,0.2,0.3]}"#);
        let query = http_json(
            &json!({
                "results": [{
                    "memory_id": "m1", "content": fact, "memory_type": "fact",
                    "domain_tag": "d", "confidence_score": 0.9
                }],
                "total_count": 1,
                "filtered": {"confidence_floor": 0.7, "hidden_by_confidence_floor": 0}
            })
            .to_string(),
        );
        std::thread::spawn(move || {
            for body in [embed, query] {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                read_full_request(&mut sock);
                let _ = sock.write_all(body.as_bytes());
                let _ = sock.flush();
            }
        });

        let live = HttpSageTransport::new(observed_wire_config(&base)).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));
        let mut set = ToolSet::new();
        register_with(&mut set, surface);

        let tool = set
            .get("sage_recall")
            .expect("sage_recall must be advertised to the model (#322 point 1)");
        assert_eq!(tool.name(), "sage_recall");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let outcome = rt.block_on(tool.call(json!({ "query": "where is it" }), &witness_ctx()));
        match outcome {
            Outcome::Ok { content, .. } => assert!(
                content.contains(fact),
                "the recall tool must return the node's record: {content}"
            ),
            other => panic!("sage_recall must succeed over the observed wire: {other:?}"),
        }
    }

    /// #322 done-when, at the transport level: a fact **committed through the submit path** comes
    /// back through the `sage_recall` tool. The scripted node serves the three observed routes in
    /// order — `POST /v1/memory/submit` (the commit), then the recall pair `POST /v1/embed` and
    /// the recall call (hybrid since #436 S1b). This is the `remember_fact`/submit → recall round
    /// trip, driven through the real transport, with no invented route.
    ///
    /// Gated with the §13.8 commit call it exercises (it runs in the `feature-live-transport` and
    /// `msrv-floor` sets). It compiles pre-change and reds at the `set.get` — the pre-change
    /// before-state, not merely a type error.
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_fact_committed_through_submit_comes_back_from_the_sage_recall_tool() {
        let fact = "a fact committed in an earlier session";
        // #487: the write reads back (embed + query) before it may be called done, and the recall
        // then reuses those same routes — so the node must answer by ROUTE, not by position.
        let (base, _seen) = serve_by_route(
            http_json(r#"{"status":"committed","committed":true}"#),
            Some(("m1", fact, jack_sage::OBSERVED_STATUS_FILTER)),
            http_json(r#"{"gate":{"enabled":true},"items":[],"count":0}"#),
        );

        let live = HttpSageTransport::new(observed_wire_config(&base)).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));

        // Stage then commit through the observed submit route (the harness's verified turn end).
        assert!(
            matches!(
                surface.remember(&json!({ "fact": fact })),
                Outcome::Ok { .. }
            ),
            "the record must stage"
        );
        // #494: the counts are the read-back's — this node answers `committed`, so the staged
        // record is durable, not held.
        let counts = surface.commit_staged().expect("the submit must land");
        assert_eq!(
            counts.committed, 1,
            "exactly the staged record is committed: {counts:?}"
        );
        assert_eq!(counts.held, 0, "nothing was held: {counts:?}");

        let mut set = ToolSet::new();
        register_with(&mut set, surface);
        let tool = set
            .get("sage_recall")
            .expect("sage_recall must be advertised to the model (#322 point 1)");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let outcome =
            rt.block_on(tool.call(json!({ "query": "the earlier fact" }), &witness_ctx()));
        match outcome {
            Outcome::Ok { content, .. } => assert!(
                content.contains(fact),
                "a committed fact must come back by recall: {content}"
            ),
            other => panic!("the committed fact must be recallable: {other:?}"),
        }
    }

    /// #448 follow-up: a write the node's judge HELD must be counted `held` and carry the judge's
    /// own reason and probability — not counted `committed`. Before this change the sink inferred
    /// `held` only from the startup judge probe, so the operator saw `committed=1 held=0` for a
    /// write SAGE recorded as `abstain 0.657 held for review: lasting-memory uncertain (p=0.66)`.
    ///
    /// The scripted node serves the two observed routes in the order the sink calls them: the
    /// signed `POST /v1/memory/submit` commit, then the operator `review-queue` read.
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_held_verdict_is_reported_as_held_with_its_probability() {
        let fact = "a fact the judge scored below its acceptance bar";
        let queue = http_json(
            &json!({
                "gate": { "enabled": true, "judges": 1 },
                "items": [{
                    "memory_id": "mem-held",
                    "domain_tag": "d",
                    "memory_type": "observation",
                    "content": fact,
                    // The node stores its reason already phrased (internal/voter/gate.go); the
                    // sink must quote it, not prefix and re-append the probability.
                    "reason": "held for review: lasting-memory uncertain (p=0.66)",
                    "p_yes": 0.657,
                    "held_at": "2026-11-03T03:06:00Z"
                }],
                "count": 1
            })
            .to_string(),
        );
        // #487: the submit is now followed by a read-back (embed + query) that must SEE the record
        // as `proposed`, or the write is reported unconfirmed and never reaches the gate count.
        let (base, seen) = serve_by_route(
            http_json(r#"{"status":"proposed","memory_id":"mem-held"}"#),
            Some(("mem-held", fact, jack_sage::HELD_STATUS_FILTER)),
            queue,
        );

        let live = HttpSageTransport::new(observed_wire_config(&base)).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));
        let sink = SageMemorySink {
            surface: surface.clone(),
        };
        assert!(
            matches!(
                surface.remember(&json!({ "fact": fact })),
                Outcome::Ok { .. }
            ),
            "the record must stage"
        );

        let commit = sink
            .finish_turn_with_gate(true, true)
            .expect("the turn must be answered");
        // The turn thread only handed the record over; it cannot know the node's verdict yet.
        assert_eq!(commit.committed, 0, "the turn cannot know yet: {commit:?}");
        assert_eq!(commit.held, 0, "the turn cannot know yet: {commit:?}");
        // #928: the turn is answered before the node has spoken, so the outcome arrives on the
        // commit thread. Join it and read what the worker reported.
        surface.join_commit_worker();
        let outcome = surface
            .last_commit_outcome()
            .expect("the worker must report an outcome for the turn");
        assert_eq!(
            outcome.committed, 0,
            "a held write is not committed: {outcome:?}"
        );
        assert_eq!(
            outcome.held, 1,
            "the queue's held row is this turn's write: {outcome:?}"
        );
        let verdict = outcome
            .held_verdicts
            .first()
            .expect("the node's verdict must be carried");
        // The node's reason is quoted VERBATIM at the head of the line — not prefixed, not
        // re-scored. A route-caused hold is allowed one `(...)` suffix AFTER it naming the route's
        // own failure, so the comparison is on the prefix rather than the whole string.
        assert!(
            verdict.starts_with("held for review: lasting-memory uncertain (p=0.66)"),
            "the node's verdict is quoted verbatim, not prefixed/re-scored: {verdict}"
        );
        assert_eq!(
            verdict.matches("held for review").count(),
            1,
            "the verdict phrase is not duplicated: {verdict}"
        );
        assert_eq!(
            verdict.matches("p=0.66").count(),
            1,
            "the judge's probability is not duplicated: {verdict}"
        );
        assert!(
            verdict.contains("no model is configured"),
            "the route that settled nothing names why, so the hold is not silent: {verdict}"
        );

        let seen = seen.lock().unwrap().clone();
        // #487: a write is submit + read-back, so count the calls by ROUTE — the submit is first,
        // the operator queue read is last, and the read-back's embed/query sit between them.
        let submits = seen
            .iter()
            .filter(|r| r.starts_with("POST /v1/memory/submit "))
            .count();
        assert_eq!(submits, 1, "exactly one submit for this turn: {seen:?}");
        assert!(
            seen[0].starts_with("POST /v1/memory/submit "),
            "the commit is the first call: {}",
            seen[0]
        );
        assert!(
            seen.last()
                .expect("the sink makes calls")
                .starts_with("GET /v1/dashboard/memory/review-queue"),
            "the verdict read is the node's own operator route: {seen:?}"
        );
    }

    /// The negative control: when the gate holds none of this turn's writes, they are still
    /// reported as `committed` and no verdict is invented.
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_committed_write_still_reports_committed() {
        let fact = "a fact the judge accepted";
        // #487: the read-back must find the record `committed`, or the write is unconfirmed.
        let (base, _seen) = serve_by_route(
            http_json(r#"{"status":"committed","memory_id":"mem-ok"}"#),
            Some(("mem-ok", fact, jack_sage::OBSERVED_STATUS_FILTER)),
            http_json(r#"{"gate":{"enabled":true},"items":[],"count":0}"#),
        );

        let live = HttpSageTransport::new(observed_wire_config(&base)).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));
        let sink = SageMemorySink {
            surface: surface.clone(),
        };
        assert!(
            matches!(
                surface.remember(&json!({ "fact": fact })),
                Outcome::Ok { .. }
            ),
            "the record must stage"
        );

        let commit = sink
            .finish_turn_with_gate(true, true)
            .expect("the turn must be answered");
        assert_eq!(commit.committed, 0, "the turn cannot know yet: {commit:?}");
        // #928: the turn is answered before the node has spoken, so the outcome arrives on the
        // commit thread. Join it and read what the worker reported.
        surface.join_commit_worker();
        let outcome = surface
            .last_commit_outcome()
            .expect("the worker must report an outcome for the turn");
        assert_eq!(outcome.committed, 1, "{outcome:?}");
        assert_eq!(outcome.held, 0, "{outcome:?}");
        assert!(
            outcome.held_verdicts.is_empty(),
            "a committed write has no held verdict: {outcome:?}"
        );
    }

    /// #494: the counts must come from the **read-back**, not from the review queue.
    ///
    /// This is the measured failure exactly: `sage-write-audit.jsonl` recorded
    /// `readback.confirmation:"held", new_held:true, ran:true` for both writes while the receipt
    /// said `committed=2 held=0` and told the model the facts were durable. The old sink derived
    /// `held` from `held_verdicts.len()` — a bounded, content-matched queue read — so a hold the
    /// queue did not list was counted as a commit. Here the queue answers with **no items** while
    /// the read-back sees the record `proposed`: the write must still be reported held.
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_readback_hold_is_held_even_when_the_review_queue_is_silent() {
        let fact = "a fact the gate held but the queue did not list";
        // The record is visible ONLY in the held lane (`proposed`), and the operator queue is
        // empty — the reviewer never saw it, or the content match missed it.
        let (base, _seen) = serve_by_route(
            http_json(r#"{"status":"proposed","memory_id":"mem-quiet"}"#),
            Some(("mem-quiet", fact, jack_sage::HELD_STATUS_FILTER)),
            http_json(r#"{"gate":{"enabled":true},"items":[],"count":0}"#),
        );

        let live = HttpSageTransport::new(observed_wire_config(&base)).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));
        let sink = SageMemorySink {
            surface: surface.clone(),
        };
        assert!(
            matches!(
                surface.remember(&json!({ "fact": fact })),
                Outcome::Ok { .. }
            ),
            "the record must stage"
        );

        let commit = sink
            .finish_turn_with_gate(true, true)
            .expect("the turn must be answered");
        // The held count is a read-back the detached half makes, so the turn cannot have it yet.
        assert_eq!(commit.held, 0, "the turn cannot know yet: {commit:?}");
        assert_eq!(
            commit.committed, 0,
            "a held write is NOT durable: {commit:?}"
        );
        // #928: the turn is answered before the node has spoken, so the outcome arrives on the
        // commit thread. Join it and read what the worker reported.
        surface.join_commit_worker();
        let outcome = surface
            .last_commit_outcome()
            .expect("the worker must report an outcome for the turn");
        assert_eq!(
            outcome.held, 1,
            "the read-back saw `proposed`, so the write is held: {outcome:?}"
        );
        assert_eq!(
            outcome.committed, 0,
            "a held write is NOT durable: {outcome:?}"
        );
        assert!(
            outcome.held_verdicts.is_empty(),
            "the queue listed nothing, so no verdict may be invented: {outcome:?}"
        );
        // The operator line is the whole point: it must report the hold, and never say the fact
        // was stored.
        let line = commit_report(
            outcome.committed,
            outcome.held,
            &outcome.held_verdicts,
            outcome.failed,
        )
        .expect("a held write must leave a report");
        assert!(
            line.contains("held for review"),
            "the report must say the write is held: {line}"
        );
        assert!(
            !line.contains("stored"),
            "a held fact must never be reported as durable: {line}"
        );
    }

    /// #556 PIECE A — THE RED PROOF.
    ///
    /// Operator session SM-PT-CtoE, 2026-12-18 10:35:48Z: the node was NOT down (pid 359741, up
    /// 82 h, `/health` answered in 3 ms) — it was SLOW (laptop at load 62 on 8 cores, hybrid
    /// recall p50 3.5 s, max 45 s). ONE commit read timeout past the 60 s write deadline turned
    /// into the transcript receipt
    /// `memory: the facts staged this turn were NOT stored — the commit failed (SAGE node
    /// unreachable at http://127.0.0.1:39205: read response: read timeout with no header
    /// terminator yet (the peer is still loading?)). Nothing from this turn is in the node;
    /// re-state anything that must persist.`
    /// and the turn's staged facts were gone for good: `commit_staged` drains the buffer
    /// (`take_staged`) BEFORE submitting, so a transport failure discards it and the next turn
    /// sends nothing at all.
    ///
    /// This drives the REAL path — `MemoryCapture::finish_turn` →
    /// `SageMemorySink::finish_turn_with_gate` → `SageSurface::commit_staged` → the HTTP submit —
    /// against a mock node that ACCEPTS the connection, reads the request and then answers
    /// NOTHING (the `an_empty_timeout_still_says_no_header_terminator` idiom from
    /// `crates/jack-sage/src/http.rs`, reused rather than re-invented). Every connection after the
    /// first answers normally, so the test can also see that today's next turn delivers NOTHING.
    ///
    /// No new seam: the test waits the node's own 60 s write deadline, so the budget proved here
    /// is the production one and not a test-only shortening.
    ///
    /// RED today: `delivered` is false (the record was dropped; the node never sees the content
    /// on any later attempt) and the receipt says `NOT stored … re-state`. GREEN (#556): the
    /// staged records survive in a durable local outbox and are retried until the node accepts
    /// them, and the receipt says the node was slow / queued — never that the facts are lost.
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_commit_read_timeout_must_not_drop_the_turns_staged_facts() {
        let fact = "the fact staged on the turn whose commit timed out";
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // Every deliverable submit body the node ever answered, so the assertion is about
        // delivery and not about wording.
        let submits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        // What the SLOW connection received: proof the node ACCEPTED the connection and read the
        // commit request, and merely held its answer past the client deadline.
        let slow_seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        // #556: delivery is event-driven — the node announces the moment it accepts `fact`, so
        // the test never polls on a wall-clock budget.
        let (delivered, delivered_rx) = std::sync::mpsc::channel::<()>();
        let record = Arc::clone(&submits);
        let slow_record = Arc::clone(&slow_seen);
        // Move the only Sender into the node thread, so if the node dies the wait ends at once
        // with `Disconnected` rather than sitting out the ceiling.
        let notify = delivered;
        std::thread::spawn(move || {
            // The FIRST connection is the slow node: it accepts, reads the request, and says
            // nothing until the CLIENT drops the connection on its deadline. Later connections
            // answer normally (the node was up the whole time — it had merely been slow), so a
            // retry can succeed.
            let mut first = true;
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { return };
                let slow = std::mem::replace(&mut first, false);
                let seen = Arc::clone(&record);
                let slow_seen = Arc::clone(&slow_record);
                let notify = notify.clone();
                std::thread::spawn(move || {
                    use std::io::{Read, Write};
                    let request = read_full_request(&mut sock);
                    if slow {
                        let path = request
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or_default()
                            .to_string();
                        slow_seen
                            .lock()
                            .unwrap()
                            .push(format!("{path} {}", request_body(&request)));
                        // #556: hold the answer open until the client gives up on its own
                        // deadline (the test sets a short `commit_timeout`), so the test never
                        // waits a wall-clock 90 s. The read returns 0 when the client closes.
                        let mut byte = [0u8; 1];
                        let _ = sock.read(&mut byte);
                        return;
                    }
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_string();
                    let body = request_body(&request);
                    let answered = if path == jack_sage::SUBMIT_PATH {
                        let content = body
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        seen.lock().unwrap().push(content.clone());
                        if content == fact {
                            // The fact landed: wake the test's wait instead of polling.
                            let _ = notify.send(());
                        }
                        http_json(r#"{"status":"committed","memory_id":"mem-slow"}"#)
                    } else if path == jack_sage::EMBED_PATH {
                        http_json(r#"{"embedding":[0.1,0.2,0.3]}"#)
                    } else if path == jack_sage::HYBRID_PATH || path == jack_sage::QUERY_PATH {
                        // #561 finding 1: the node reports the fact ONLY once it has actually
                        // accepted a submit. A node cannot hold a record it never answered for —
                        // and answering the read-back with it while it is merely spooled made
                        // the (correct) read-back-before-resubmit retire the record as ALREADY
                        // in the store, so the retry never happened.
                        let committed = seen.lock().unwrap().iter().any(|c| c == fact);
                        if committed
                            && body.get("status_filter").and_then(Value::as_str)
                                == Some(jack_sage::OBSERVED_STATUS_FILTER)
                        {
                            http_json(
                                &json!({
                                    "results": [{
                                        "memory_id": "mem-slow", "content": fact,
                                        "memory_type": "fact",
                                        "status": jack_sage::OBSERVED_STATUS_FILTER,
                                        "confidence_score": 0.9
                                    }],
                                    "total_count": 1,
                                    "filtered": {}
                                })
                                .to_string(),
                            )
                        } else {
                            http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
                        }
                    } else if path.starts_with(jack_sage::REVIEW_QUEUE_PATH) {
                        http_json(r#"{"gate":{"enabled":true},"items":[],"count":0}"#)
                    } else {
                        http_json(r#"{"results":[],"total_count":0,"filtered":{}}"#)
                    };
                    let _ = sock.write_all(answered.as_bytes());
                    let _ = sock.flush();
                });
            }
        });

        let base = format!("http://127.0.0.1:{}", addr.port());
        // #125 already ships a durable write spool, wired through this existing seam. Pointed at
        // a scratch dir so a deadline-timeout commit CAN spool: if the staged facts survive
        // anywhere on disk today, they are here.
        let outbox = scratch_dir("556-outbox");
        let mut config = observed_wire_config(&base);
        config.outbox_path = Some(outbox.clone());
        // #556: the write deadline is a seam, so the slow connection costs ~1 s rather than the
        // production 60 s (which put this test at 90.36 s against its 90 s CI deadline). One
        // second is still far more than a loopback round trip needs on a loaded machine, so the
        // DELIVERING connections never trip it.
        config.commit_timeout = std::time::Duration::from_secs(1);
        let live = HttpSageTransport::new(config).unwrap();
        let surface = SageSurface::wrap(CliTransport::new(TransportMode::live(live)));
        let sink = Arc::new(SageMemorySink {
            surface: surface.clone(),
        });
        let capture = jack_core::memory::MemoryCapture::new(sink, "project.test");

        // The model's `remember_fact` staged this fact for the turn-end commit (nothing on the
        // wire yet).
        assert!(
            matches!(
                surface.remember(&json!({ "fact": fact })),
                Outcome::Ok { .. }
            ),
            "the fact must stage"
        );
        assert_eq!(
            surface.staged_contents(),
            vec![fact.to_string()],
            "exactly the turn's staged fact is buffered before the commit"
        );

        // The turn verifies. The commit hits the slow node and burns the test write deadline.
        let started = std::time::Instant::now();
        let commit = capture.finish_turn(true, None);
        let elapsed = started.elapsed();
        let failure = capture.last_failure();
        let receipt = commit.receipt(true, failure.as_deref()).unwrap_or_default();
        // The buffer AFTER the failed commit is the drop itself: `commit_staged` drained it
        // before submitting and never put it back.
        let staged_after = surface.staged_contents();
        let accepted_by_slow = slow_seen.lock().unwrap().clone();
        // Anything durable left on disk by the failed commit: 0 files means the record exists
        // nowhere the next turn or a restart could find it.
        let spooled_on_disk = std::fs::read_dir(&outbox)
            .map(|d| d.filter_map(|e| e.ok()).count())
            .unwrap_or(0);
        eprintln!("WITNESS #556 commit_elapsed={elapsed:?}");
        eprintln!("WITNESS #556 slow_connection_received={accepted_by_slow:?}");
        eprintln!("WITNESS #556 failure={failure:?}");
        eprintln!("WITNESS #556 receipt={receipt}");
        eprintln!("WITNESS #556 staged_after_failure={staged_after:?}");
        eprintln!("WITNESS #556 spooled_on_disk={spooled_on_disk}");

        // The NEXT turn. #556 asks for the staged records to be retried until the node accepts
        // them (inline, at the next turn, or from a durable outbox); today the buffer is already
        // empty, so this turn sends no submit at all.
        let _ = capture.finish_turn(true, None);
        // #497: the verified turn end no longer submits anything — it spools to the durable
        // outbox and returns. It is the backoff retrier that walks into the slow connection this
        // stub puts FIRST and comes back after its 1 s pause to a node that answers. Delivery is
        // announced over the channel by the node itself, so the wait is event-driven: the retrier
        // delivers about 2 s in (one 1 s write deadline, one 1 s backoff pause) and the wait ends
        // the instant it does. The ceiling is only the failure path — a broken retrier fails here
        // after 20 s instead of hanging the binary.
        let delivered = delivered_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .is_ok();
        let seen = submits.lock().unwrap().clone();
        eprintln!("WITNESS #556 submits_seen={seen:?}");

        assert!(
            delivered,
            "#556 (piece A): a SAGE READ TIMEOUT on the turn-end commit must not lose the turn's \
             staged facts — the node was up and merely slow, and a budget must delay a write, \
             never drop it. The fact `{fact}` reached the node on NO attempt (submit bodies the \
             node saw: {seen:?}; elapsed={elapsed:?}; staged_after_failure={staged_after:?}; \
             spooled_on_disk={spooled_on_disk}). \
             #556 requires the staged records to be kept in a durable local outbox and retried \
             with backoff until the node accepts them, including at the next turn and after a \
             restart. The receipt the model got for this turn was: {receipt}"
        );
        assert!(
            !receipt.contains("NOT stored") && !receipt.contains("re-state"),
            "#556 (piece A): a slow node must not be reported to the model as facts that were \
             NOT stored with an instruction to re-state them (that is what made the model fall \
             back to writing the facts into a project LOG.md). #556 requires the receipt to say \
             the write is queued / the node is slow — will retry. Got: {receipt}"
        );
    }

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

    /// #456 flag OFF: the model-facing schema is the captured schema unchanged — no replacement
    /// properties exist, so the default model surface cannot ask for supersession.
    #[test]
    fn the_replaces_flag_off_schema_has_no_replacement_properties() {
        let off = remember_fact_schema(false);
        let captured: Value = serde_json::from_str(REMEMBER_FACT_SCHEMA).unwrap();
        assert_eq!(off, captured, "flag off is the captured schema, unchanged");
        assert!(off["properties"].get("replaces_memory_id").is_none());
        assert!(off["properties"].get("replacement_reason").is_none());
    }

    /// #456 flag ON: both optional fields are exposed and nothing previously visible is removed.
    #[test]
    fn the_replaces_flag_on_schema_exposes_the_replacement_properties() {
        let on = remember_fact_schema(true);
        assert_eq!(on["properties"]["replaces_memory_id"]["type"], "string");
        assert_eq!(on["properties"]["replacement_reason"]["type"], "string");
        assert_eq!(on["additionalProperties"], false);
        assert_eq!(on["required"][0], "fact");
        for kept in ["fact", "evidence", "source"] {
            assert_eq!(on["properties"][kept]["type"], "string", "{kept}");
        }
    }

    /// The input reader forwards the pair only when the arm is on; off it ignores both fields
    /// whatever the caller supplied.
    #[test]
    fn replacement_fields_are_ignored_off_and_forwarded_on() {
        let input = json!({
            "fact": "a fact",
            "replaces_memory_id": " old-1 ",
            "replacement_reason": " stale ",
        });
        assert_eq!(replacement_fields(&input, false).unwrap(), (None, None));
        assert_eq!(
            replacement_fields(&input, true).unwrap(),
            (Some("old-1".to_string()), Some("stale".to_string()))
        );
    }

    /// A blank replacement id names nothing and is refused when the arm is on; a blank reason is
    /// optional and simply omitted.
    #[test]
    fn replacement_fields_refuse_a_blank_id() {
        let blank_id = json!({"fact": "a fact", "replaces_memory_id": "   "});
        assert!(replacement_fields(&blank_id, true).is_err());
        let blank_reason = json!({"fact": "a fact", "replacement_reason": " "});
        assert_eq!(
            replacement_fields(&blank_reason, true).unwrap(),
            (None, None)
        );
    }

    /// #457 flag OFF: the model-facing `evidence`/`source` fields stay **held** — advertised by
    /// the captured schema, never composed into a body and never forwarded.
    #[test]
    fn the_evidence_flag_off_holds_the_fields() {
        let input = json!({
            "fact": "a fact",
            "evidence": "the gate run was green",
            "source": "/definitely/not/a/real/path",
        });
        assert_eq!(evidence_body(&input, false).unwrap(), None);
        // The schema still advertises both, because that is the captured shape.
        let schema = remember_fact_schema(false);
        assert_eq!(schema["properties"]["evidence"]["type"], "string");
        assert_eq!(schema["properties"]["source"]["type"], "string");
    }

    /// #457 flag ON: `evidence` and the text at `source` compose into ONE uploaded body, and a
    /// `source` that cannot be read is a caller error rather than a silent omission.
    #[test]
    fn the_evidence_flag_on_composes_the_body_and_refuses_an_unreadable_source() {
        let dir = scratch_dir("evidence-body");
        let path = dir.join("datasheet.txt");
        std::fs::write(&path, "rated 40 kW").unwrap();

        let input = json!({
            "fact": "a fact",
            "evidence": "  the gate run was green  ",
            "source": path.to_string_lossy(),
        });
        let body = evidence_body(&input, true).unwrap().expect("a body");
        assert!(
            body.contains("How established: the gate run was green"),
            "{body}"
        );
        assert!(
            body.contains("rated 40 kW"),
            "the source text rides along: {body}"
        );

        let missing = json!({
            "fact": "a fact",
            "source": dir.join("nope.txt").to_string_lossy(),
        });
        let err = evidence_body(&missing, true).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
    }

    /// #457 flag ON with neither field supplied uploads nothing — the write is unchanged.
    #[test]
    fn the_evidence_flag_on_with_no_fields_uploads_nothing() {
        let input = json!({"fact": "a fact"});
        assert_eq!(evidence_body(&input, true).unwrap(), None);
        let blank = json!({"fact": "a fact", "evidence": "   "});
        assert_eq!(evidence_body(&blank, true).unwrap(), None);
    }

    /// `/review-queue`'s grammar is parsed without a node: the default page, the two decisions, a
    /// free-text note, and the refusals (#436 S2).
    #[test]
    fn review_arguments_parse_into_the_three_shapes() {
        assert_eq!(
            parse_review_args("").unwrap(),
            ReviewAction::List {
                limit: jack_sage::REVIEW_DEFAULT_LIMIT,
            }
        );
        assert_eq!(
            parse_review_args("list").unwrap(),
            ReviewAction::List {
                limit: jack_sage::REVIEW_DEFAULT_LIMIT,
            }
        );
        assert_eq!(
            parse_review_args("queue").unwrap(),
            ReviewAction::List {
                limit: jack_sage::REVIEW_DEFAULT_LIMIT,
            }
        );
        // The headless command passes its own limit through; both spellings, as for `rejudge`.
        for spelled in ["list --limit 5", "list --limit=5"] {
            assert_eq!(
                parse_review_args(spelled).unwrap(),
                ReviewAction::List { limit: 5 },
                "{spelled}"
            );
        }
        let err = parse_review_args("list --wat").unwrap_err();
        assert!(err.contains("unknown list flag"), "{err}");
        assert_eq!(
            parse_review_args("accept mem-1 looks right to me").unwrap(),
            ReviewAction::Decide {
                decision: jack_sage::ReviewDecision::Accept,
                memory_id: "mem-1".into(),
                note: "looks right to me".into(),
            }
        );
        assert_eq!(
            parse_review_args("reject mem-2").unwrap(),
            ReviewAction::Decide {
                decision: jack_sage::ReviewDecision::Reject,
                memory_id: "mem-2".into(),
                note: String::new(),
            }
        );
        // A missing id is refused with the id the user is told to copy, not a silent list.
        let err = parse_review_args("accept").unwrap_err();
        assert!(err.contains("a memory id is required"), "{err}");
        let err = parse_review_args("frobnicate").unwrap_err();
        assert!(err.contains("unknown subcommand"), "{err}");
        // The refusal names the new subcommand too, so the operator can find it from the error.
        assert!(err.contains("rejudge"), "{err}");
    }

    /// #798 item 4: `rejudge` parses with its flags, in either spelling, and refuses a bad value
    /// rather than silently defaulting.
    #[test]
    fn rejudge_parses_its_flags_and_refuses_a_bad_limit() {
        // `Rejudge` is an enum VARIANT, so functional-record-update does not apply to `defaults`
        // (which is a `ReviewAction`); this builder spells the defaults out once instead.
        let mk = |dry_run: bool, limit: usize, batch: usize, pause_ms: u64| ReviewAction::Rejudge {
            dry_run,
            limit,
            batch,
            pause_ms,
            show: false,
            second_opinion: false,
            accept_on_second: false,
            types: Vec::new(),
            gate: None,
        };
        let defaults = mk(
            false,
            REJUDGE_DEFAULT_LIMIT,
            REJUDGE_DEFAULT_BATCH,
            REJUDGE_PAUSE_MS,
        );
        assert_eq!(parse_review_args("rejudge").unwrap(), defaults);
        assert_eq!(
            parse_review_args("rejudge --dry-run --limit=10").unwrap(),
            mk(true, 10, REJUDGE_DEFAULT_BATCH, REJUDGE_PAUSE_MS)
        );
        assert_eq!(
            parse_review_args("rejudge dry-run").unwrap(),
            mk(
                true,
                REJUDGE_DEFAULT_LIMIT,
                REJUDGE_DEFAULT_BATCH,
                REJUDGE_PAUSE_MS
            ),
            "the bare spelling is accepted too"
        );
        // Both `--limit` spellings: the issue writes the SPACED one, and a flag that only worked
        // `=`-joined would look broken against its own help text.
        assert_eq!(
            parse_review_args("rejudge --limit 10").unwrap(),
            mk(false, 10, REJUDGE_DEFAULT_BATCH, REJUDGE_PAUSE_MS),
            "the spaced form takes the next word"
        );
        // The rate limit is settable in both spellings, including a zero pause.
        for spelled in [
            "rejudge --batch 5 --pause-ms 100",
            "rejudge --batch=5 --pause-ms=100",
        ] {
            assert_eq!(
                parse_review_args(spelled).unwrap(),
                mk(false, REJUDGE_DEFAULT_LIMIT, 5, 100),
                "{spelled}"
            );
        }
        assert_eq!(
            parse_review_args("rejudge --pause-ms=0").unwrap(),
            mk(false, REJUDGE_DEFAULT_LIMIT, REJUDGE_DEFAULT_BATCH, 0),
            "no pause at all is a legal rate limit"
        );
        assert_eq!(
            parse_review_args("--limit").ok(),
            None,
            "without a subcommand the word is not a limit"
        );

        let err = parse_review_args("rejudge --limit=0").unwrap_err();
        assert!(err.contains("positive number"), "{err}");
        let err = parse_review_args("rejudge --limit=abc").unwrap_err();
        assert!(err.contains("positive number"), "{err}");
        let err = parse_review_args("rejudge --batch=0").unwrap_err();
        assert!(err.contains("positive number"), "{err}");
        let err = parse_review_args("rejudge --pause-ms=soon").unwrap_err();
        assert!(err.contains("milliseconds"), "{err}");
        // A dangling flag is named, not read as an unknown one.
        let err = parse_review_args("rejudge --limit").unwrap_err();
        assert!(err.contains("must follow the flag"), "{err}");
        let err = parse_review_args("rejudge --wat").unwrap_err();
        assert!(err.contains("unknown rejudge flag"), "{err}");
    }

    /// #798 item 4 follow-up: `--show`, `--second-opinion` and `--types` parse, and a filter that
    /// names nothing is a typo rather than "no filter".
    #[test]
    fn rejudge_parses_the_show_and_second_opinion_and_type_flags() {
        let rejudge = |args: &str| match parse_review_args(args).unwrap() {
            ReviewAction::Rejudge {
                show,
                second_opinion,
                accept_on_second,
                types,
                ..
            } => (show, second_opinion, accept_on_second, types),
            other => panic!("not a rejudge: {other:?}"),
        };
        // The defaults are off, so the flags are what turn them on.
        assert_eq!(rejudge("rejudge"), (false, false, false, Vec::new()));
        assert!(rejudge("rejudge --show").0);
        assert!(rejudge("rejudge --second-opinion").1);
        assert!(rejudge("rejudge --accept-on-second").2);

        // `--accept-on-second` is its own switch, not a spelling of `--second-opinion`: either can
        // be asked for without the other, and both together is legal too.
        assert_eq!(
            rejudge("rejudge --accept-on-second --second-opinion"),
            (false, true, true, Vec::new())
        );

        // `--types` takes a comma list in both spellings and trims around the entries.
        for spelled in ["rejudge --types fact,task", "rejudge --types=fact,task"] {
            assert_eq!(
                rejudge(spelled).3,
                vec!["fact".to_string(), "task".to_string()],
                "{spelled}"
            );
        }
        // Arguments are split on whitespace, so the `=` form takes its list with no space after
        // it; blank entries around the commas are dropped.
        assert_eq!(
            rejudge("rejudge --types=fact,,task,").3,
            vec!["fact".to_string(), "task".to_string()]
        );

        let err = parse_review_args("rejudge --types").unwrap_err();
        assert!(err.contains("must follow the flag"), "{err}");
        let err = parse_review_args("rejudge --types=,").unwrap_err();
        assert!(err.contains("at least one memory type"), "{err}");
    }

    /// The type filter narrows on the row's own type, and an empty filter keeps everything.
    #[test]
    fn the_type_filter_matches_only_the_named_types() {
        let row = |kind: &str| jack_sage::HeldItem {
            memory_type: kind.to_string(),
            ..Default::default()
        };
        let items = [row("fact"), row("task"), row("observation")];
        let wanted = ["task".to_string()];
        let kept: Vec<&str> = items
            .iter()
            .filter(|i| wanted.iter().any(|t| i.memory_type.trim() == t))
            .map(|i| i.memory_type.as_str())
            .collect();
        assert_eq!(kept, vec!["task"]);
        // An empty filter keeps every row: `rejudge` applies the same predicate with `is_empty`
        // short-circuiting it.
        assert_eq!(
            items
                .iter()
                .filter(|i| {
                    let empty: [String; 0] = [];
                    empty.is_empty() || empty.iter().any(|t| i.memory_type.trim() == t)
                })
                .count(),
            3
        );
    }

    /// #798 item 4, end to end against a stub judge: a confident accept COMMITS, a confident
    /// reject REJECTS, a dead judge leaves the row HELD, and the summary counts all three. The
    /// judge is a real loopback stub, so the verdict really travels the wire.
    #[test]
    fn a_sweep_commits_accepts_rejects_and_leaves_the_unjudged_held() {
        use std::io::{Read, Write};

        // One stub that answers a ready row with a strong Y, a hopeless row with a strong N, then
        // dies — so the third row's call finds nothing listening.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        let verdict = |letter: &str, yes: f64, no: f64| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                body_len(letter, yes, no),
                body(letter, yes, no)
            )
        };
        std::thread::spawn(move || {
            for answer in [verdict("Y", -0.01, -4.6), verdict("N", -4.6, -0.01)] {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(answer.as_bytes());
                let _ = sock.flush();
            }
        });

        let row = |id: &str, content: &str| jack_sage::HeldItem {
            memory_id: id.to_string(),
            domain_tag: "jack-core".to_string(),
            content: content.to_string(),
            ..Default::default()
        };
        let rows = [
            row("mem-yes", "the child settle leaves the row on screen"),
            row("mem-no", "please re-send the attachment"),
            row("mem-locked", "this one is fine"),
        ];
        // The locked row is unjudgeable, so it must stay held without the judge being asked.
        let mut locked = rows[2].clone();
        locked.content_unavailable = true;
        let rows: Vec<&jack_sage::HeldItem> = vec![&rows[0], &rows[1], &locked];

        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };
        let committed = std::cell::RefCell::new(Vec::new());
        {
            let decide = |id: &str, decision: jack_sage::ReviewDecision, note: &str| {
                committed
                    .borrow_mut()
                    .push((id.to_string(), decision, note.to_string()));
                Ok(())
            };
            let mut out = String::new();
            let mut tally = RejudgeTally::default();
            settle_rows(
                &rows,
                Some(&judge),
                false,
                2,
                0,
                false,
                false,
                false,
                std::time::Duration::from_secs(5),
                &mut out,
                &mut tally,
                None,
                false,
                true,
                &decide,
            );

            // Two rows settled, the locked one never asked about and left held.
            assert_eq!(
                (tally.accepted, tally.rejected, tally.still_held),
                (1, 1, 1)
            );
            assert!(
                out.contains("HELD    mem-locked [jack-core] — the content is unavailable"),
                "{out}"
            );
            assert!(
                out.contains("wave 1: rows 1-2 of 3"),
                "the log is batched: {out}"
            );
            assert!(
                out.contains("wave 2: rows 3-3 of 3"),
                "and continues: {out}"
            );

            let committed = committed.borrow();
            assert_eq!(committed.len(), 2, "only the two judged rows settle");
            assert_eq!(committed[0].0, "mem-yes");
            assert_eq!(committed[0].1, jack_sage::ReviewDecision::Accept);
            assert!(
                committed[0].2.contains("p_yes 0.99"),
                "the note carries the score: {}",
                committed[0].2
            );
            assert_eq!(committed[1].0, "mem-no");
            assert_eq!(committed[1].1, jack_sage::ReviewDecision::Reject);
        }

        // A dry run writes nothing but still counts what it WOULD do.
        let none = |_: &str, _: jack_sage::ReviewDecision, _: &str| Ok(());
        let mut dry_out = String::new();
        let mut dry = RejudgeTally::default();
        settle_rows(
            &rows[..2],
            Some(&judge),
            true,
            10,
            0,
            false,
            false,
            false,
            std::time::Duration::from_secs(5),
            &mut dry_out,
            &mut dry,
            None,
            false,
            true,
            &none,
        );
        // The stub only had two answers, so this pair is unjudged rather than scored.
        assert_eq!(dry_out.matches("HELD").count(), 2, "{}", dry_out);
        assert!(dry_out.contains("unreachable"), "{dry_out}");
    }

    /// #798 item 4 follow-up: on a would-REJECT row the second opinion is consulted, and only its
    /// AGREEMENT lets the reject through. A row it saves stays held; a row where it cannot answer
    /// stays held too. `show` was off, so no row text is printed.
    #[test]
    fn a_second_opinion_saves_a_row_and_an_unavailable_one_holds_it() {
        use std::io::{Read, Write};

        // Two would-rejects. The second opinion disagrees on the first and cannot answer on the
        // second, so NEITHER may be written.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let payload = body("N", -4.6, -0.01);
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                         {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    )
                    .as_bytes(),
                );
                let _ = sock.flush();
            }
        });

        let row = |id: &str| jack_sage::HeldItem {
            memory_id: id.to_string(),
            content: format!("{id} is a statement about this session"),
            ..Default::default()
        };
        let rows = [row("mem-saved"), row("mem-mute")];
        let all: Vec<&jack_sage::HeldItem> = rows.iter().collect();
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };

        let calls = std::cell::Cell::new(0usize);
        let second = |_: &str| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                SecondOpinion::Lasting
            } else {
                SecondOpinion::Unavailable("the route is down".to_string())
            }
        };
        let written = std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, decision: jack_sage::ReviewDecision, _note: &str| {
            written.borrow_mut().push((id.to_string(), decision));
            Ok(())
        };
        let mut out = String::new();
        let mut tally = RejudgeTally::default();
        settle_rows(
            &all,
            Some(&judge),
            false,
            10,
            0,
            false,
            true,
            false,
            std::time::Duration::from_secs(5),
            &mut out,
            &mut tally,
            Some(&second),
            false,
            true,
            &decide,
        );

        assert!(
            written.borrow().is_empty(),
            "neither row settles: {:?}",
            written.borrow()
        );
        assert_eq!((tally.rejected, tally.still_held), (0, 2));
        assert_eq!(tally.disagreed, 1);
        assert_eq!(tally.agreed, 0);
        assert!(
            out.contains("says reject, the second opinion says accept"),
            "{out}"
        );
        assert!(
            out.contains("the second opinion did not answer (the route is down)"),
            "{out}"
        );
        assert!(
            tally
                .summary(false, 2, false)
                .contains("saved from a reject 1"),
            "{}",
            tally.summary(false, 2, false)
        );
    }

    /// Where the second opinion AGREES, the reject is written.
    #[test]
    fn an_agreeing_second_opinion_lets_the_reject_through() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let payload = body("N", -4.6, -0.01);
            let _ = sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                )
                .as_bytes(),
            );
            let _ = sock.flush();
        });

        let row = jack_sage::HeldItem {
            memory_id: "mem-no".to_string(),
            content: "please re-send the attachment".to_string(),
            ..Default::default()
        };
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };
        let second = |_: &str| SecondOpinion::NotLasting;
        let written = std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, decision: jack_sage::ReviewDecision, _note: &str| {
            written.borrow_mut().push((id.to_string(), decision));
            Ok(())
        };
        let mut out = String::new();
        let mut tally = RejudgeTally::default();
        settle_rows(
            &[&row],
            Some(&judge),
            false,
            10,
            0,
            false,
            true,
            false,
            std::time::Duration::from_secs(5),
            &mut out,
            &mut tally,
            Some(&second),
            false,
            true,
            &decide,
        );

        assert_eq!(tally.rejected, 1);
        assert_eq!(tally.agreed, 1);
        let written = written.borrow();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].1, jack_sage::ReviewDecision::Reject);
    }

    /// With `--second-opinion` asked for on a build where the live route is not compiled in, there
    /// is no callback at all. The row must still settle on the judge, and must NOT be counted as
    /// concurred — otherwise "both reject" is claimed for a reject only one engine ever saw, and
    /// the durable note records a second opinion that never happened.
    #[test]
    fn a_missing_route_settles_on_the_judge_without_claiming_concurrence() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let payload = body("N", -4.6, -0.01);
            let _ = sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                )
                .as_bytes(),
            );
            let _ = sock.flush();
        });

        let row = jack_sage::HeldItem {
            memory_id: "mem-noroute".to_string(),
            content: "mem-noroute is a statement about this session".to_string(),
            ..Default::default()
        };
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };

        let notes = std::cell::RefCell::new(Vec::new());
        let decide = |_id: &str, decision: jack_sage::ReviewDecision, note: &str| {
            notes.borrow_mut().push((decision, note.to_string()));
            Ok(())
        };
        let mut out = String::new();
        let mut tally = RejudgeTally::default();
        settle_rows(
            &[&row],
            Some(&judge),
            false,
            10,
            0,
            false,
            true,
            false,
            std::time::Duration::from_secs(5),
            &mut out,
            &mut tally,
            None,
            false,
            true,
            &decide,
        );

        assert_eq!(tally.rejected, 1);
        assert_eq!(tally.agreed, 0, "no second opinion ran: {out}");
        let notes = notes.borrow();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, jack_sage::ReviewDecision::Reject);
        assert!(
            !notes[0].1.contains("second opinion"),
            "the note must not claim one: {}",
            notes[0].1
        );
    }

    /// An ACCEPT is not re-checked by the second opinion: accepting is reversible, so the extra
    /// round trip is only spent where a reject would be.
    #[test]
    fn an_accept_skips_the_second_opinion() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let payload = body("Y", -0.01, -4.6);
            let _ = sock.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                )
                .as_bytes(),
            );
            let _ = sock.flush();
        });

        let row = jack_sage::HeldItem {
            memory_id: "mem-yes".to_string(),
            content: "the child settle leaves the row on screen".to_string(),
            ..Default::default()
        };
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };
        let calls = std::cell::Cell::new(0usize);
        let second = |_: &str| {
            calls.set(calls.get() + 1);
            SecondOpinion::Lasting
        };
        let written = std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, decision: jack_sage::ReviewDecision, _note: &str| {
            written.borrow_mut().push((id.to_string(), decision));
            Ok(())
        };
        let mut tally = RejudgeTally::default();
        settle_rows(
            &[&row],
            Some(&judge),
            false,
            10,
            0,
            false,
            true,
            false,
            std::time::Duration::from_secs(5),
            &mut String::new(),
            &mut tally,
            Some(&second),
            false,
            true,
            &decide,
        );

        assert_eq!(calls.get(), 0, "an accept is not re-checked");
        assert_eq!(tally.accepted, 1);
    }

    /// A local judge answering with the given letter at a decisive logprob, forever.
    ///
    /// Written as a stub server rather than a fake `ask_judge` so the whole settled path is real:
    /// the prompt, the logprob reading, and the probability the row settles on.
    fn judge_answering(letter: &'static str) -> (JudgeTarget, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        let handle = std::thread::spawn(move || {
            // Enough answers for any of these tests; a finished test drops the listener.
            while let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                // A `Y` scores p≈0.99, an `N` p≈0.01 — decisively either side of both bars.
                let payload = if letter == "Y" {
                    body("Y", -0.01, -4.6)
                } else {
                    body("N", -4.6, -0.01)
                };
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                         {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    )
                    .as_bytes(),
                );
                let _ = sock.flush();
            }
        });
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };
        (judge, handle)
    }

    /// One settle run over one row, reporting what was written, the tally and the log.
    fn settle_one(
        judge: &JudgeTarget,
        row: &jack_sage::HeldItem,
        dry_run: bool,
        second: Option<&dyn Fn(&str) -> SecondOpinion>,
        accept_on_second: bool,
    ) -> (
        Vec<(String, jack_sage::ReviewDecision, String)>,
        RejudgeTally,
        String,
    ) {
        settle_one_with(judge, row, dry_run, second, accept_on_second, true)
    }

    /// [`settle_one`] with the local-judge switch spelled out, for the arms that take it away.
    #[allow(clippy::too_many_arguments)]
    fn settle_one_with(
        judge: &JudgeTarget,
        row: &jack_sage::HeldItem,
        dry_run: bool,
        second: Option<&dyn Fn(&str) -> SecondOpinion>,
        accept_on_second: bool,
        local_judge: bool,
    ) -> (
        Vec<(String, jack_sage::ReviewDecision, String)>,
        RejudgeTally,
        String,
    ) {
        let written = std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, decision: jack_sage::ReviewDecision, note: &str| {
            written
                .borrow_mut()
                .push((id.to_string(), decision, note.to_string()));
            Ok(())
        };
        let mut out = String::new();
        let mut tally = RejudgeTally::default();
        settle_rows(
            &[row],
            Some(judge),
            dry_run,
            10,
            0,
            false,
            false,
            false,
            std::time::Duration::from_secs(5),
            &mut out,
            &mut tally,
            second,
            accept_on_second,
            local_judge,
            &decide,
        );
        (written.into_inner(), tally, out)
    }

    fn held(id: &str, content: &str) -> jack_sage::HeldItem {
        jack_sage::HeldItem {
            memory_id: id.to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    /// #864 regression: `--accept-on-second` ALONE must want the main route.
    ///
    /// The bug was an inline expression listing `replay` and `second_opinion` but not this flag, so
    /// the mode that is nothing BUT the main route ran with no route and held every row as "this
    /// build has no main route" — on a build that had one. Each flag is asserted on its own so a
    /// future edit that drops one names which.
    #[test]
    fn every_mode_that_uses_the_main_route_asks_for_it() {
        assert!(
            route_is_wanted(false, false, true),
            "--accept-on-second alone"
        );
        assert!(
            route_is_wanted(false, true, false),
            "--second-opinion alone"
        );
        assert!(route_is_wanted(true, false, false), "--replay alone");
        assert!(!route_is_wanted(false, false, false), "no mode, no route");
    }

    /// #864: with the local judge switched off it is not asked AT ALL — the whole point being that a
    /// GPU-less host does not load a CPU model for a sweep. The stub judge's counter proves the
    /// request never went out, and the accept note says the row was settled on the route alone.
    #[test]
    fn the_switched_off_local_judge_is_never_asked() {
        let calls = std::cell::Cell::new(0usize);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub judge");
        let addr = listener.local_addr().expect("stub address");
        // One accept means at most one request; a second connection would block forever if asked.
        let counter = calls.clone();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            counter.set(counter.get() + 1);
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut sock, &mut buf);
            let payload = body("N", -4.6, -0.01);
            let _ = std::io::Write::write_all(
                &mut sock,
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                )
                .as_bytes(),
            );
        });
        let judge = JudgeTarget {
            url: format!("http://{addr}"),
            model: jack_sage::judge_server::JUDGE_MODEL.to_string(),
        };
        let row = held("mem-noload", "a fact worth keeping");
        let second = |_: &str| SecondOpinion::Lasting;
        let (written, tally, out) =
            settle_one_with(&judge, &row, false, Some(&second), true, false);

        assert_eq!(calls.get(), 0, "the local judge was not asked: {out}");
        assert_eq!(tally.accepted, 1, "{out}");
        assert_eq!(written.len(), 1, "{out}");
        let note = &written[0].2;
        assert!(note.contains("was not asked"), "{note}");
        assert!(note.contains("settled on the main route alone"), "{note}");
        // A judge score that was never taken is not reported as one.
        assert!(!note.contains("p_yes"), "{note}");
    }

    /// `--accept-on-second`, arm 1: the route says lasting and the local judge would have REJECTED
    /// the row. The route wins — that is the operator's ruling — and the note says so plainly.
    #[test]
    fn a_lasting_second_opinion_accepts_a_row_the_judge_rejected() {
        let (judge, _stub) = judge_answering("N");
        let row = held("mem-reject", "a fact the local judge dislikes");
        let second = |_: &str| SecondOpinion::Lasting;
        let (written, tally, out) = settle_one(&judge, &row, false, Some(&second), true);

        assert_eq!(tally.accepted, 1, "{out}");
        assert_eq!(tally.rejected, 0, "nothing is rejected in this mode: {out}");
        assert_eq!(written.len(), 1, "{out}");
        assert_eq!(written[0].1, jack_sage::ReviewDecision::Accept);
        // The note records the truth: the route settled it, and the judge had dissented.
        let note = &written[0].2;
        assert!(
            note.contains("accepted on the main route's lasting verdict"),
            "{note}"
        );
        assert!(note.contains("the local judge said p_yes 0.01"), "{note}");
    }

    /// Arm 2: both engines say not-lasting. The row stays held and nothing is written — no reject.
    #[test]
    fn a_row_both_call_not_lasting_stays_held_and_is_not_rejected() {
        let (judge, _stub) = judge_answering("N");
        let row = held("mem-no", "please re-send the attachment");
        let second = |_: &str| SecondOpinion::NotLasting;
        let (written, tally, out) = settle_one(&judge, &row, false, Some(&second), true);

        assert!(written.is_empty(), "{out}");
        assert_eq!(
            (tally.accepted, tally.rejected, tally.still_held),
            (0, 0, 1)
        );
        assert!(out.contains("HELD    mem-no"), "{out}");
        assert!(out.contains("both say not lasting"), "{out}");
    }

    /// Arm 3: the route cannot answer. The row is held, even though the local judge would have
    /// ACCEPTED it — a route that is down is not a verdict.
    #[test]
    fn an_unreachable_second_opinion_holds_the_row_even_on_a_judge_accept() {
        let (judge, _stub) = judge_answering("Y");
        let row = held("mem-yes", "the child settle leaves the row on screen");
        let second = |_: &str| SecondOpinion::Unavailable("the route is down".to_string());
        let (written, tally, out) = settle_one(&judge, &row, false, Some(&second), true);

        assert!(written.is_empty(), "{out}");
        assert_eq!(tally.still_held, 1, "{out}");
        assert!(out.contains("HELD    mem-yes"), "{out}");
        assert!(
            out.contains("the main route did not answer (the route is down)"),
            "{out}"
        );
        assert!(
            out.contains("p_yes 0.99"),
            "the judge's own score is still reported: {out}"
        );
    }

    /// Arm 4: both engines agree the row is lasting. It accepts, and the note says both agreed.
    #[test]
    fn a_double_lasting_accepts_and_says_both_agreed() {
        let (judge, _stub) = judge_answering("Y");
        let row = held("mem-both", "the child settle leaves the row on screen");
        let second = |_: &str| SecondOpinion::Lasting;
        let (written, tally, _out) = settle_one(&judge, &row, false, Some(&second), true);

        assert_eq!(tally.accepted, 1);
        assert_eq!(written[0].1, jack_sage::ReviewDecision::Accept);
        assert!(
            written[0].2.contains("both engines say lasting"),
            "{}",
            written[0].2
        );
    }

    /// Arm 5: the route dissents (not lasting) while the judge itself scored the row at or above
    /// the gate's accept bar. The gate would have committed it, so it commits — and the dissent
    /// is on the record rather than hidden.
    #[test]
    fn a_judge_accept_survives_a_dissenting_route_and_the_note_names_the_dissent() {
        let (judge, _stub) = judge_answering("Y");
        let row = held("mem-judge", "the child settle leaves the row on screen");
        let second = |_: &str| SecondOpinion::NotLasting;
        let (written, tally, _out) = settle_one(&judge, &row, false, Some(&second), true);

        assert_eq!(tally.accepted, 1);
        let note = &written[0].2;
        assert!(note.contains("at or above the gate's own bar"), "{note}");
        assert!(note.contains("the main route says not lasting"), "{note}");
    }

    /// No compiled-in route at all: nothing can accept, so every row is held and says why.
    #[test]
    fn without_a_route_the_mode_holds_every_row() {
        let (judge, _stub) = judge_answering("Y");
        let row = held("mem-noroute", "the child settle leaves the row on screen");
        let (written, tally, out) = settle_one(&judge, &row, false, None, true);

        assert!(written.is_empty(), "{out}");
        assert_eq!(tally.still_held, 1, "{out}");
        assert!(out.contains("no main route"), "{out}");
    }

    /// A dry run writes nothing but LISTS each would-accept with its opening text, so the operator
    /// can sample the mode before it is ever run live.
    #[test]
    fn a_dry_run_lists_each_would_accept_with_its_text() {
        let (judge, _stub) = judge_answering("N");
        let row = held(
            "mem-shown",
            "the office printer is on the second floor by the stairwell",
        );
        let second = |_: &str| SecondOpinion::Lasting;
        let (written, tally, out) = settle_one(&judge, &row, true, Some(&second), true);

        assert!(written.is_empty(), "a dry run writes nothing: {out}");
        assert_eq!(tally.accepted, 1, "{out}");
        assert!(out.contains("would-accept mem-shown"), "{out}");
        assert!(
            out.contains("the office printer is on the second floor"),
            "the line carries the row's opening text: {out}"
        );
        assert!(out.contains("the main route's lasting verdict"), "{out}");
    }

    /// The replay's whole point (#831): the SAME local score reads differently under the two arms.
    /// A p the local judge called a reject is a reject OLD and an accept NEW, and the only thing
    /// that changed is which arm is allowed to settle it.
    #[test]
    fn the_two_arms_read_the_same_score_differently() {
        let content = "the child settle leaves the row on screen";
        let lasting = |_: &str| SecondOpinion::Lasting;

        // The gate's own miss, verbatim: a confident local reject the main route calls lasting.
        let c = replay_verdict(Some(0.10), content, Some(&lasting), "");
        assert_eq!(c.old.reason(), "reject");
        assert_eq!(
            c.new.reason(),
            "accept",
            "the row LANDS on the route's word"
        );
        assert_eq!(c.new.note(), " (the main route says lasting)");

        // A high local score short-circuits to accept on BOTH arms, and the route is not asked.
        let asked = std::cell::Cell::new(0usize);
        let counting = |_: &str| {
            asked.set(asked.get() + 1);
            SecondOpinion::NotLasting
        };
        let c = replay_verdict(Some(0.97), content, Some(&counting), "");
        assert_eq!((c.old.reason(), c.new.reason()), ("accept", "accept"));
        assert_eq!(asked.get(), 0, "the pre-filter must not spend a route call");

        // A hold-band score is a hold OLD and lets the route settle it NEW.
        let not_lasting = |_: &str| SecondOpinion::NotLasting;
        let c = replay_verdict(Some(0.75), content, Some(&not_lasting), "");
        assert_eq!(c.old.reason(), "held");
        assert_eq!(c.new.reason(), "reject");

        // No route in the build: the NEW arm can never reject on the local judge alone.
        let c = replay_verdict(Some(0.02), content, None, "");
        assert_eq!(c.old.reason(), "reject");
        assert_eq!(c.new.reason(), "held");
        assert_eq!(c.new.note(), " (no main route in this build)");
    }

    /// A route that does not answer holds the row, and says so — never a reject, never a silent
    /// hold that reads as a verdict.
    #[test]
    fn an_unreachable_main_route_holds_and_says_why() {
        let c = replay_verdict(
            Some(0.2),
            "anything",
            Some(&|_: &str| SecondOpinion::Unavailable("the route is down".to_string())),
            "",
        );
        assert_eq!(c.new.reason(), "held");
        // The route's own why is carried, not just "did not answer": an empty reply and a dead
        // backend are the same verdict but not the same failure, and the line has to say which.
        assert_eq!(
            c.new.note(),
            " (the main route did not answer (the route is down))"
        );
        // But the OLD arm still rejects it, which is the damage the change is for.
        assert_eq!(c.old.reason(), "reject");
    }

    /// An unjudged row is counted, flagged on BOTH arms with the harness's own reason, and never
    /// dropped from the denominator.
    #[test]
    fn an_unjudged_row_is_counted_not_dropped() {
        let c = replay_verdict(None, "", None, "the local judge did not score it");
        assert!(c.is_unjudged());
        assert_eq!(c.old.reason(), "unjudged");
        // The NEW arm holds it — the gate holds on doubt — but keeps the harness's reason, so it
        // does not read as the route having considered it.
        assert_eq!(c.new.reason(), "held");
        assert_eq!(c.new.note(), " (the local judge did not score it)");

        let mut tally = RejudgeTally::default();
        let mut out = String::new();
        count_comparison(&mut tally, c, "mem-1", None, &mut out);
        assert_eq!((tally.old.unjudged, tally.new.unjudged), (1, 0));
        assert_eq!(tally.new.held, 1, "an unjudged row is held there");
        assert_eq!(tally.unjudged(), 1);
        assert_eq!(tally.scored(), 0);
    }

    /// The tally a future run depends on: every verdict lands in the bucket its arm named, the
    /// rows are recorded, and both arms are counted independently.
    #[test]
    fn the_tally_counts_each_arm_independently() {
        let mut tally = RejudgeTally::default();
        let mut out = String::new();
        let lasting = |_: &str| SecondOpinion::Lasting;
        for (i, p) in [0.95, 0.2, 0.7].into_iter().enumerate() {
            let c = replay_verdict(Some(p), "row", Some(&lasting), "");
            count_comparison(&mut tally, c, &format!("mem-{i}"), Some(p), &mut out);
        }
        // OLD: one accept, one hold, one reject. NEW: all three land, one on the pre-filter and two
        // on the route's word.
        assert_eq!(
            tally.old.report(),
            "accepted 1 · held 1 · rejected 1 · unjudged 0"
        );
        assert_eq!(
            tally.new.report(),
            "accepted 3 · held 0 · rejected 0 · unjudged 0"
        );
        assert_eq!(tally.arms.len(), 3);
        // The moved-row mark fires only where the two arms disagree, which is the reading a count
        // alone cannot give.
        assert_eq!(out.matches("the change moved this row").count(), 2, "{out}");
    }

    /// A replay that scored NOTHING must not print the ordinary four-zero line: otherwise a run
    /// whose every row failed to score looks exactly like a clean sweep of rejects and holds.
    #[test]
    fn a_zero_row_replay_says_it_scored_nothing() {
        let summary = RejudgeTally::default().summary(true, 0, true);
        assert!(
            summary.starts_with("summary (replay): 0 rows scored"),
            "{summary}"
        );
        assert!(summary.contains("NO ROW WAS SCORED"), "{summary}");
        // And it still prints both arms, so the zeroes are attributable.
        assert!(
            summary.contains("accepted 0 · held 0 · rejected 0"),
            "{summary}"
        );
        // The ordinary line is what it deliberately is NOT.
        assert!(!summary.contains("0 failed"), "{summary}");
    }

    /// `--gate` takes only the two arm words, and names both in its refusal.
    #[test]
    fn the_gate_flag_takes_only_the_two_arms() {
        assert_eq!(GateArm::parse("old").unwrap(), GateArm::Old);
        assert_eq!(GateArm::parse("new").unwrap(), GateArm::New);
        assert_eq!(GateArm::parse(" new ").unwrap(), GateArm::New, "trimmed");
        let err = GateArm::parse("both").unwrap_err();
        assert!(err.contains("`old` or `new`"), "{err}");
        assert_eq!(
            (GateArm::Old.as_str(), GateArm::New.as_str()),
            ("OLD", "NEW")
        );
    }

    /// `--gate` parses on the replay subcommand in both spellings, and leaves the shipped sweep
    /// alone when absent.
    #[test]
    fn the_replay_flag_parses_and_is_off_by_default() {
        for (args, want, dry) in [
            ("rejudge --gate old --dry-run", GateArm::Old, true),
            ("rejudge --gate=new", GateArm::New, false),
        ] {
            match super::parse_review_args(args).expect(args) {
                super::ReviewAction::Rejudge { gate, dry_run, .. } => {
                    assert_eq!(gate, Some(want), "{args}");
                    assert_eq!(dry_run, dry, "{args}");
                }
                other => panic!("{args}: not a rejudge ({other:?})"),
            }
        }
        match super::parse_review_args("rejudge --limit 3").expect("plain sweep") {
            super::ReviewAction::Rejudge { gate, .. } => assert_eq!(gate, None),
            other => panic!("not a rejudge ({other:?})"),
        }
        let err = super::parse_review_args("rejudge --gate sideways").unwrap_err();
        assert!(err.contains("`old` or `new`"), "{err}");
    }

    /// #831's regression: the local judge's own miss no longer rejects a lasting memory.
    ///
    /// The old gate settled the write on the score alone, so this row's p=0.10 was an irreversible
    /// reject — the exact damage the issue measured (p=0.03-0.25 on memories the main route called
    /// lasting 30 times of 31). Under the #831 rule the same score is only the pre-filter's miss and
    /// the main route's "lasting" lands the row.
    #[test]
    fn a_local_miss_the_main_route_calls_lasting_is_accepted_not_rejected() {
        let lasting = |_: &str| SecondOpinion::Lasting;
        let verdict = gate_verdict(
            Some(0.10),
            "a CI fact worth keeping",
            Some(&lasting),
            GateLocalJudge::On,
        );
        assert_eq!(verdict, GateVerdict::Accept);
        // And the note a later reader gets says which arm decided, not which arm guessed.
        let note = gate_route_note(verdict, Some(0.10), GateLocalJudge::On);
        assert!(note.contains("says lasting"), "{note}");
        assert!(note.contains("p=0.10"), "{note}");
    }

    /// A REJECT needs the main route to have SAID not-lasting — never the local judge alone.
    #[test]
    fn a_reject_needs_the_main_route_to_say_not_lasting() {
        let no = |_: &str| SecondOpinion::NotLasting;
        assert_eq!(
            gate_verdict(
                Some(0.05),
                "a transient note",
                Some(&no),
                GateLocalJudge::On
            ),
            GateVerdict::Reject
        );
        // The same score with no route at all only holds: the local judge can veto nothing.
        assert_eq!(
            gate_verdict(Some(0.05), "a transient note", None, GateLocalJudge::On),
            GateVerdict::Hold
        );
    }

    /// An unreachable main route HOLDS the row — never a reject.
    #[test]
    fn an_unreachable_main_route_holds_the_write() {
        let down = |_: &str| SecondOpinion::Unavailable("the route is down".to_string());
        assert_eq!(
            gate_verdict(Some(0.03), "anything", Some(&down), GateLocalJudge::On),
            GateVerdict::Hold,
            "a gate that cannot ask must not destroy the row"
        );
    }

    /// A held row with the fields the settle path reads. `p_yes` of zero is a row the judge never
    /// scored, which is the ordinary shape: it cannot short-circuit to accept.
    #[cfg(feature = "live-transport")]
    fn held_row(id: &str, content: &str, p_yes: f64) -> jack_sage::HeldItem {
        jack_sage::HeldItem {
            memory_id: id.to_string(),
            content: content.to_string(),
            p_yes,
            ..Default::default()
        }
    }

    /// The LIVE write path, not just the rule: `settle_held_items` is what a turn end calls, and it
    /// must put an unscoreable row to the main route and APPLY the accept it gets back.
    ///
    /// Driven with a stub verdict source and a recording decision callback, so no node and no
    /// network. `gate_verdict` is already proven above; this proves the caller wires its verdict to
    /// `decide` rather than computing one and dropping it.
    #[cfg(feature = "live-transport")]
    #[test]
    fn an_unscored_row_is_settled_on_the_route_and_the_accept_is_applied() {
        let lasting = |_: &str| SecondOpinion::Lasting;
        let seen: std::cell::RefCell<Vec<(String, jack_sage::ReviewDecision, String)>> =
            std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, decision: jack_sage::ReviewDecision, note: &str| {
            seen.borrow_mut()
                .push((id.to_string(), decision, note.to_string()));
            Ok(())
        };
        let items = [held_row("m1", "a CI fact worth keeping", 0.0)];
        let settle = settle_held_items(&items, Some(&lasting), &decide, GateLocalJudge::On);

        assert_eq!(settle.accepted, 1);
        assert_eq!(settle.rejected, 0);
        assert_eq!(settle.failed, 0);
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "the verdict must reach the node");
        assert_eq!(seen[0].0, "m1");
        assert_eq!(seen[0].1, jack_sage::ReviewDecision::Accept);
        // The note names the arm that settled it, so the audit trail survives the process log.
        assert!(seen[0].2.contains("says lasting"), "{}", seen[0].2);
    }

    /// The same path with the route down: the row stays held, the node is never asked to apply
    /// anything, and the line carries the route's own failure rather than a bare "held".
    #[cfg(feature = "live-transport")]
    #[test]
    fn a_route_that_cannot_answer_leaves_the_live_row_held_and_unsent() {
        let down = |_: &str| SecondOpinion::Unavailable("the route is down".to_string());
        let seen: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let decide = |id: &str, _: jack_sage::ReviewDecision, _: &str| {
            seen.borrow_mut().push(id.to_string());
            Ok(())
        };
        let items = [held_row("m1", "anything", 0.0)];
        let settle = settle_held_items(&items, Some(&down), &decide, GateLocalJudge::On);

        assert_eq!(settle.accepted, 0);
        assert!(seen.borrow().is_empty(), "a held row is not applied");
        let line = &settle.verdicts[0];
        assert!(line.contains("the route is down"), "{line}");
    }

    /// A finished turn carrying `reasoning` first and then `answer`, the way a reasoning model
    /// streams: the scratchpad arrives, the answer may or may not follow inside the cap.
    fn turn_after_reasoning(
        reasoning: &str,
        answer: &str,
        stop: jack_provider::StopReason,
    ) -> jack_provider::AssistantTurn {
        use jack_provider::{ContentBlock, Event, StopReason, TurnAssembler};
        let mut asm = TurnAssembler::new();
        for event in [
            Event::ThinkingDelta {
                text: reasoning.to_string(),
            },
            Event::TextDelta {
                text: answer.to_string(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ] {
            asm.push(&event);
        }
        let mut turn = asm.finish();
        turn.stop_reason = Some(stop);
        debug_assert!(turn
            .blocks
            .iter()
            .all(|b| matches!(b, ContentBlock::Text { .. })));
        turn
    }

    /// #831 finding: the answer is read AFTER the reasoning, never instead of it.
    ///
    /// The measured failure was a 64-token cap on a reasoning model: the scratchpad ate the budget,
    /// no letter followed, and the gate read the silence as a plain hold — every row stayed held and
    /// nothing in the output said why. Both halves are pinned here: the letter still wins when it
    /// arrives after the reasoning, and a reply that only reasoned is NAMED, with the reasoning size
    /// and the stop reason that prove it, rather than reported as a bare "no letter".
    #[test]
    fn a_reasoning_reply_is_read_after_the_scratchpad_and_named_when_it_has_no_letter() {
        // The scratchpad names both letters, so a naive read would see the `Y` in "yes it is
        // lasting" and a naive fold-in of thinking would keep it even when the answer is `N`.
        let reasoning = "Let me weigh this: is it lasting? Yes or No...";
        let answered = turn_after_reasoning(reasoning, "N", jack_provider::StopReason::EndTurn);
        assert!(
            matches!(opinion_from_turn(&answered), SecondOpinion::NotLasting),
            "the ANSWER's letter must win over the letters inside the reasoning"
        );
        let accepted = turn_after_reasoning(reasoning, "Y", jack_provider::StopReason::EndTurn);
        assert!(matches!(
            opinion_from_turn(&accepted),
            SecondOpinion::Lasting
        ));

        // The measured failure: the cap landed INSIDE the reasoning, so there is no answer at all.
        let starved = turn_after_reasoning(reasoning, "", jack_provider::StopReason::MaxTokens);
        let SecondOpinion::Unavailable(why) = opinion_from_turn(&starved) else {
            panic!("a starved reply must not read as a verdict");
        };
        assert!(
            why.contains("nothing at all"),
            "the empty reply is named: {why}"
        );
        assert!(
            why.contains(&format!("{} character(s)", reasoning.chars().count())),
            "the reasoning size is the evidence: {why}"
        );
        assert!(
            why.contains("MaxTokens"),
            "the stop reason is the evidence: {why}"
        );
        assert!(
            why.contains(&GATE_OPINION_MAX_TOKENS.to_string()),
            "the cap that was hit is named so the raise is obvious: {why}"
        );
        // And the cap really is above the ones that failed — the 64-token cap of !2029, and the
        // 512-token cap the 2026-12-11 replay starved 6 of 50 rows with.
        const {
            assert!(
                GATE_OPINION_MAX_TOKENS >= 2048,
                "neither the 64-token nor the 512-token cap may come back"
            )
        };
    }

    /// A route that answers neither letter yet DID answer says so, and is not confused with the
    /// empty case — the two reasons differ.
    ///
    /// The sample must avoid `y` and `n` entirely: [`first_letter`] scans for the first of the two
    /// anywhere in the reply, so "maybe so" would be read as a `Y` (see the letter test above).
    #[test]
    fn a_nonempty_reply_with_no_letter_is_not_the_empty_case() {
        let chatter = turn_after_reasoning(
            "thinking",
            "sure, quite so",
            jack_provider::StopReason::EndTurn,
        );
        let SecondOpinion::Unavailable(why) = opinion_from_turn(&chatter) else {
            panic!("chatter is not a verdict");
        };
        assert!(why.contains("no Y/N letter"), "{why}");
        assert!(!why.contains("nothing at all"), "{why}");
    }

    /// The gate carries the route's why onto the held row, so the row line distinguishes an empty
    /// reply from a dead backend — the two are the same VERDICT and different FAILURES.
    #[test]
    fn a_hold_caused_by_the_route_says_which_route_failure_it_was() {
        let empty =
            |_: &str| SecondOpinion::Unavailable("it answered nothing at all (starved)".into());
        assert_eq!(
            gate_verdict_reasoned(Some(0.03), "row", Some(&empty), GateLocalJudge::On),
            (
                GateVerdict::Hold,
                Some("it answered nothing at all (starved)".to_string())
            )
        );
        // No route in the build is a different thing, and carries no route reason.
        assert_eq!(
            gate_verdict_reasoned(Some(0.03), "row", None, GateLocalJudge::On),
            (GateVerdict::Hold, None)
        );
    }

    /// The pre-filter's accept is the one arm that spends no main-route call, which is what keeps
    /// the happy path cheap.
    #[test]
    fn a_local_accept_short_circuits_without_asking_the_route() {
        let asked = std::cell::Cell::new(0usize);
        let never = |_: &str| {
            asked.set(asked.get() + 1);
            SecondOpinion::NotLasting
        };
        assert_eq!(
            gate_verdict(
                Some(0.97),
                "a lasting decision",
                Some(&never),
                GateLocalJudge::On
            ),
            GateVerdict::Accept
        );
        assert_eq!(asked.get(), 0, "the pre-filter must not spend a route call");
    }

    /// #831 review finding: with the local judge off, NO call reaches it.
    ///
    /// The recorded score is still on the row, so the pre-filter is the only thing that could use
    /// it. Off, a confident 0.99 must not short-circuit: the main route is asked for that row and
    /// the local model is never loaded. On, the same row never reaches the route at all — which is
    /// the other half of the claim, and the reason the switch has to exist.
    #[test]
    fn the_off_switch_means_no_write_reaches_the_local_judge() {
        let asked = std::cell::Cell::new(0usize);
        let route = |_: &str| {
            asked.set(asked.get() + 1);
            SecondOpinion::Lasting
        };
        let confident = Some(0.99);

        // OFF: the pre-filter fires for nothing, so every row is put to the route.
        assert_eq!(
            gate_verdict(confident, "any row", Some(&route), GateLocalJudge::Off),
            GateVerdict::Accept
        );
        assert_eq!(
            asked.get(),
            1,
            "with the judge off the route must be asked about a row the pre-filter would have taken"
        );

        // ON: the same row is taken by the local score and costs no route call.
        asked.set(0);
        assert_eq!(
            gate_verdict(confident, "any row", Some(&route), GateLocalJudge::On),
            GateVerdict::Accept
        );
        assert_eq!(
            asked.get(),
            0,
            "the pre-filter must still short-circuit when on"
        );
    }

    /// Off with no main route holds rather than falling back to the local score.
    #[test]
    fn the_off_switch_holds_when_there_is_no_route_to_take_over() {
        assert_eq!(
            gate_verdict(Some(0.99), "any row", None, GateLocalJudge::Off),
            GateVerdict::Hold,
            "a confident local score must not accept a write the off switch removed"
        );
    }

    /// The note names the switch when it is off, instead of a score nothing weighed.
    #[test]
    fn a_settled_row_says_the_local_judge_was_off() {
        let note = gate_route_note(GateVerdict::Accept, Some(0.99), GateLocalJudge::Off);
        assert!(note.contains("local judge is off"), "{note}");
        assert!(note.contains(GATE_LOCAL_JUDGE_ENV), "{note}");
        assert!(
            !note.contains("p=0.99"),
            "a score nothing weighted must not read as if it were weighed: {note}"
        );
        // On, the score IS the record and must still be quoted.
        let on = gate_route_note(GateVerdict::Accept, Some(0.99), GateLocalJudge::On);
        assert!(on.contains("p=0.99"), "{on}");
    }

    /// The switch reads only an explicit `off`, like the memory-tier switch beside it.
    #[test]
    fn the_gate_local_judge_switch_reads_only_an_explicit_off() {
        assert_eq!(
            resolve_gate_local_judge(None).0,
            GateLocalJudge::On,
            "unset is the default"
        );
        assert_eq!(resolve_gate_local_judge(None).1, None, "unset is silent");
        assert_eq!(resolve_gate_local_judge(Some("off")).0, GateLocalJudge::Off);
        assert_eq!(
            resolve_gate_local_judge(Some(" OFF ")).0,
            GateLocalJudge::Off
        );
        assert_eq!(resolve_gate_local_judge(Some("on")).0, GateLocalJudge::On);
        assert_eq!(resolve_gate_local_judge(Some("on")).1, None);
        // An unreadable value keeps the judge ON and says so, rather than silently disabling it.
        let (arm, line) = resolve_gate_local_judge(Some("maybe"));
        assert_eq!(arm, GateLocalJudge::On);
        let line = line.expect("a typo must be reported");
        assert!(line.contains("stays ON"), "{line}");
        // The off line names the variable, so the operator can undo it.
        let (arm, line) = resolve_gate_local_judge(Some("off"));
        assert_eq!(arm, GateLocalJudge::Off);
        assert!(line.expect("off is stated").contains(GATE_LOCAL_JUDGE_ENV));
    }

    /// `show` prints the row before judging it, flattened to one line and clipped.
    #[test]
    fn show_prints_the_row_it_is_about_to_judge() {
        let row = jack_sage::HeldItem {
            memory_id: "mem-1".to_string(),
            domain_tag: "core".to_string(),
            memory_type: "fact".to_string(),
            content: format!("first line\n   second   line {}", "x".repeat(300)),
            ..Default::default()
        };
        let shown = show_row(&row);
        assert!(
            shown.starts_with("show    fact [core] · first line second line"),
            "{shown}"
        );
        assert!(!shown.contains('\n'), "one line: {shown}");
        // Clipped: the marker plus a short body.
        assert!(shown.ends_with('…'), "{shown}");
        assert!(shown.chars().count() < SHOW_CHARS + 40, "{shown}");
    }

    /// The letter reader takes the first `Y`/`N` in a reply, in either case.
    #[test]
    fn the_first_letter_is_read_from_a_reply() {
        assert_eq!(first_letter("Y"), Some('Y'));
        assert_eq!(first_letter("n"), Some('N'));
        assert_eq!(first_letter("Yes, it is lasting"), Some('Y'));
        assert_eq!(first_letter(" No."), Some('N'));
        assert_eq!(first_letter(""), None);
        // Neither letter anywhere in it.
        assert_eq!(first_letter("???"), None);
        // The FIRST Y/N wins, wherever it is — "maybe" carries a `y`.
        assert_eq!(first_letter("maybe"), Some('Y'));
    }

    /// The JSON body a stub judge answers with, and its length, for the test above.
    fn body(letter: &str, yes: f64, no: f64) -> String {
        let top = if letter == "Y" {
            format!(r#"{{"token":"Y","logprob":{yes}}},{{"token":"N","logprob":{no}}}"#)
        } else {
            format!(r#"{{"token":"N","logprob":{no}}},{{"token":"Y","logprob":{yes}}}"#)
        };
        format!(
            r#"{{"choices":[{{"message":{{"content":"{letter}"}},"logprobs":{{"content":[{{"token":"{letter}","logprob":-0.01,"top_logprobs":[{top}]}}]}}}}]}}"#
        )
    }

    fn body_len(letter: &str, yes: f64, no: f64) -> usize {
        body(letter, yes, no).len()
    }

    /// A held memory is never rendered as an empty queue: the row carries the id to act on, what
    /// is held, why, and both decisions.
    #[test]
    fn one_held_memory_renders_its_id_reason_and_both_decisions() {
        let queue = jack_sage::ReviewQueue {
            count: 1,
            items: vec![jack_sage::HeldItem {
                memory_id: "mem-1".into(),
                domain_tag: "core".into(),
                memory_type: "fact".into(),
                content: "a fact that needs a decision".into(),
                reason: "below the yes threshold".into(),
                held_at: "2026-11-01T00:00:00Z".into(),
                // #436 S3: the raw probability, below the reject threshold on purpose — the
                // surface must show it UNCLAMPED, not a floored or hidden value.
                p_yes: 0.37,
                ..jack_sage::HeldItem::default()
            }],
            ..jack_sage::ReviewQueue::default()
        };
        let text = render_review_queue(&queue);
        assert!(text.contains("1 memory held for review"), "{text}");
        assert!(text.contains("mem-1 [fact · core]"), "{text}");
        assert!(text.contains("a fact that needs a decision"), "{text}");
        assert!(text.contains("why: below the yes threshold"), "{text}");
        assert!(text.contains("judge p_yes: 0.37"), "{text}");
        assert!(text.contains("/review-queue accept mem-1"), "{text}");
        assert!(text.contains("/review-queue reject mem-1"), "{text}");
    }

    /// #436 S3 recovery path: a memory held because the judge was UNAVAILABLE is listed with the
    /// node's reason and remains decidable — the turn proceeded, and the memory is visible, not
    /// dropped and not silently committed.
    #[test]
    fn a_judge_unavailable_hold_is_listed_and_decidable() {
        let item = jack_sage::HeldItem {
            memory_id: "mem-u".into(),
            domain_tag: "home.facts".into(),
            memory_type: "fact".into(),
            content: "a fact written while the judge was down".into(),
            reason: "judge unavailable".into(),
            p_yes: 0.0,
            ..jack_sage::HeldItem::default()
        };
        let text = render_held_item(&item);
        assert!(text.contains("judge unavailable"), "{text}");
        assert!(
            text.contains("a fact written while the judge was down"),
            "{text}"
        );
        assert!(text.contains("/review-queue accept mem-u"), "{text}");
        assert!(text.contains("/review-queue reject mem-u"), "{text}");
    }

    #[test]
    fn an_empty_queue_says_so_in_words() {
        let text = render_review_queue(&jack_sage::ReviewQueue::default());
        assert_eq!(text, "review-queue: no memories are held for review");
    }

    /// #498: the queue listing shows every held row with its id, domain and a human age — the
    /// operator does not subtract RFC 3339 by hand, and a row a similarity recall would never
    /// surface is still listed.
    #[test]
    fn review_queue_lists_each_held_row_with_id_domain_and_age() {
        let now = parse_rfc3339_seconds("2026-11-02T12:00:00Z").expect("reference time");
        let rows = [
            jack_sage::HeldItem {
                memory_id: "mem-1".into(),
                domain_tag: "jack-core".into(),
                held_at: "2026-11-02T09:30:00Z".into(),
                ..jack_sage::HeldItem::default()
            },
            jack_sage::HeldItem {
                memory_id: "mem-2".into(),
                domain_tag: "home.facts".into(),
                held_at: "2026-11-01T11:00:00Z".into(),
                ..jack_sage::HeldItem::default()
            },
            jack_sage::HeldItem {
                memory_id: "mem-3".into(),
                domain_tag: String::new(),
                held_at: "2026-11-02T11:59:10Z".into(),
                ..jack_sage::HeldItem::default()
            },
        ];
        let mut text = String::new();
        for item in &rows {
            text.push_str(&render_held_item_at(item, now));
            text.push('\n');
        }
        assert!(
            text.contains("mem-1 [memory · jack-core] · held 2h 30m ago"),
            "{text}"
        );
        assert!(
            text.contains("mem-2 [memory · home.facts] · held 1d 1h ago"),
            "{text}"
        );
        // An empty domain is still shown, so the row cannot be mistaken for a different domain.
        assert!(text.contains("mem-3 [memory · -] · held 50s ago"), "{text}");
    }

    /// #498: an age the node did not record (or recorded in an unexpected shape) falls back to
    /// the raw value. The id and domain stay visible; no age is invented.
    #[test]
    fn an_unparseable_hold_time_is_shown_raw_not_invented() {
        let now = parse_rfc3339_seconds("2026-11-02T12:00:00Z").expect("reference time");
        let item = jack_sage::HeldItem {
            memory_id: "mem-bad".into(),
            domain_tag: "d".into(),
            held_at: "not-a-timestamp".into(),
            ..jack_sage::HeldItem::default()
        };
        let text = render_held_item_at(&item, now);
        assert!(
            text.contains("mem-bad [memory · d] · held not-a-timestamp"),
            "{text}"
        );
        assert!(!text.contains("ago"), "an age must not be invented: {text}");
    }

    /// The age reader accepts the shapes the node serialises for `time.Time`: `Z`, a `±HH:MM`
    /// offset, and a fractional second all name the same instant.
    #[test]
    fn held_age_reads_the_nodes_rfc3339_clock() {
        let now = parse_rfc3339_seconds("2026-11-02T12:00:00Z").expect("reference time");
        assert_eq!(
            held_age("2026-11-02T11:30:00Z", now),
            Some("30m".to_string())
        );
        assert_eq!(
            held_age("2026-11-02T12:30:00+01:00", now),
            Some("30m".to_string())
        );
        assert_eq!(
            held_age("2026-11-02T11:30:00.987654321Z", now),
            Some("30m".to_string())
        );
        assert_eq!(held_age("", now), None);
        assert_eq!(held_age("2026-13-02T11:30:00Z", now), None);
    }

    /// A locked payload is named as unreadable — the node refuses a decision on it — rather than
    /// printed as an empty body the operator might accept.
    #[test]
    fn an_unreadable_payload_is_named_not_blank() {
        let item = jack_sage::HeldItem {
            memory_id: "mem-3".into(),
            content_unavailable: true,
            ..jack_sage::HeldItem::default()
        };
        let text = render_held_item(&item);
        assert!(text.contains("cannot be read on this node"), "{text}");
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
        assert!(!outcome.render().contains(jack_sage::MEMORY_SENTINEL));
    }

    /// #434: poll the tier until its **background** refresh lands (or the deadline passes). The
    /// request path never waits, so a test that wants the answer must wait the way the turn loop
    /// does — by asking again on a later step.
    #[cfg(any(feature = "live-transport", feature = "tui"))]
    fn wait_for_decisions(
        tier: &SageDecisionRecall,
        cue: &str,
        k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let items = jack_dynmem::RecallDeps::recall_decisions(tier, cue, k);
            if !items.is_empty() || std::time::Instant::now() >= deadline {
                return items;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// #201: the decisions tier maps SAGE `MemoryRecord`s onto `RecalledItem`s (id → memory_id,
    /// text → content, source → Decision), honours `k`, and **fails open**: `k == 0` and a
    /// node-less staging surface both yield an empty list, never an error or a hang (#434: the
    /// first request starts a background refresh and returns empty; the refresh fills the tier).
    ///
    /// Gated with the adapter: `test` builds without `live-transport`/`tui`, so the witness runs
    /// in `feature-live-transport` and `msrv-floor` sets 2/3. NOT `feature-tui`: its jack-cli
    /// invocation is filtered to `--test tui_pty`, so bin unit tests never execute there.
    #[cfg(any(feature = "live-transport", feature = "tui"))]
    #[test]
    fn the_decisions_tier_maps_sage_records_and_fails_open() {
        let surface = SageSurface::new(Some(json!({
            "memories": [
                {
                    "memory_id": "aaa-111", "content": "decision one", "confidence": 0.93,
                    "type": "fact", "domain": "core", "status": "committed",
                    "created_at": "2026-10-24T00:00:00Z", "content_hash": "00",
                    "submitting_agent": "11", "corroboration_count": 1,
                    "challenge_count": 0, "source_kind": "local_native", "foreign": false,
                    "classification": 0, "trust": "", "evidence_counts_available": false
                },
                {
                    "memory_id": "bbb-222", "content": "decision two", "confidence": 0.91,
                    "type": "fact", "domain": "core", "status": "committed",
                    "created_at": "2026-10-24T00:00:01Z", "content_hash": "01",
                    "submitting_agent": "11", "corroboration_count": 0,
                    "challenge_count": 0, "source_kind": "local_native", "foreign": false,
                    "classification": 0, "trust": "", "evidence_counts_available": false
                }
            ],
            "total_count": 2, "confidence_floor": 0.7
        })));
        let tier = SageDecisionRecall::new(surface);
        let items = wait_for_decisions(&tier, "anything", 1);
        assert_eq!(items.len(), 1, "k caps the tier");
        assert_eq!(items[0].id, "aaa-111");
        assert_eq!(items[0].text, "decision one");
        assert!(
            matches!(items[0].source, jack_dynmem::RecallSource::Decision),
            "the mapped item must claim the decisions tier"
        );
        assert!(
            jack_dynmem::RecallDeps::recall_decisions(&tier, "anything", 0).is_empty(),
            "k == 0 is an empty tier, not a call"
        );

        // No node configured (staging, no canned response): the recall is BROKEN, and the tier
        // must fail open — an unreachable node can never error or stall the turn path.
        let broken = SageDecisionRecall::new(SageSurface::new(None));
        assert!(
            jack_dynmem::RecallDeps::recall_decisions(&broken, "anything", 4).is_empty(),
            "a broken transport yields an empty tier"
        );
    }

    /// #322 item 2 + #434 — **recall after `--continue`, without blocking**. The decisions tier
    /// must survive the real embed→query latency: the observed embed dependency alone takes ~1.1 s,
    /// and on 2026-11-01 `recall timed out` fired 464 times in 564 requests while 5 s each was
    /// spent on the **request** thread. This drives the **real** adapter over a scripted node whose
    /// embed step deliberately takes 1.8 s and grades both halves of the fix: the request returns
    /// at once (far under the embed), and a later step sees the stored fact the background refresh
    /// fetched. Under the old 5 s blocking bound the first call took 1.8 s; under the pre-#322
    /// 1500 ms bound the fact was never returned at all.
    #[cfg(any(feature = "live-transport", feature = "tui"))]
    #[test]
    fn a_slow_embed_round_trip_still_returns_the_stored_fact() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        /// A JSON HTTP response with the body's own `Content-Length`.
        fn http_json(body: &str) -> String {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        }

        /// Read the head + exactly `Content-Length` body bytes, so the server's close cannot reset
        /// the client's `read_to_end` before it sees the response (same reason as `jack-sage`'s
        /// test helper).
        fn read_full_request(sock: &mut std::net::TcpStream) {
            let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            let mut want: Option<usize> = None;
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                if want.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        want = Some(pos + 4 + len);
                    }
                }
                if want.is_some_and(|total| buf.len() >= total) {
                    break;
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let embed = http_json(r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#);
        let query = http_json(
            r#"{"results":[{"memory_id":"m1","content":"a durable fact","memory_type":"fact",
                "domain_tag":"d","confidence_score":0.9}],"total_count":1,
                "filtered":{"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
        );
        std::thread::spawn(move || {
            // Step 1 — the embed. Slower than the old 1500 ms bound, faster than the real
            // endpoint's worst case. The client must wait for it.
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            read_full_request(&mut sock);
            std::thread::sleep(std::time::Duration::from_millis(1800));
            let _ = sock.write_all(embed.as_bytes());
            let _ = sock.flush();
            drop(sock);
            // Step 2 — the query, answered immediately.
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            read_full_request(&mut sock);
            let _ = sock.write_all(query.as_bytes());
            let _ = sock.flush();
        });

        let config = jack_sage::HttpSageConfig {
            endpoint: base.clone(),
            embed_endpoint: format!("{base}/v1/embeddings"),
            embed_model: "gte-Qwen2-1.5B-instruct".into(),
            embedder_configured: true,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: jack_sage::RecallScope::Local,
            write_audit_path: None,
            // #475: the mock endpoint needs no key.
            embed_api_key: None,
            recall_timeout: std::time::Duration::from_secs(60),
            commit_timeout: std::time::Duration::from_secs(60),
            // #125: no outbox I/O in this fixture.
            outbox_path: None,
        };
        let live = HttpSageTransport::new(config).unwrap();
        let transport = CliTransport::new(TransportMode::live(live));
        let tier = SageDecisionRecall::new(SageSurface::wrap(transport));

        // #434: the request thread never waits on the 1.8 s embed — a cold tier answers empty at
        // once and starts the refresh behind the turn.
        let started = std::time::Instant::now();
        let cold = jack_dynmem::RecallDeps::recall_decisions(&tier, "a durable fact", 4);
        let waited = started.elapsed();
        assert!(
            cold.is_empty(),
            "a cold tier serves the last (empty) answer, not the in-flight one: {cold:?}"
        );
        assert!(
            waited < std::time::Duration::from_millis(500),
            "the recall must not block on the embed (took {waited:?})"
        );
        // ...and the background refresh still delivers the fact to the next step.
        let items = wait_for_decisions(&tier, "a durable fact", 4);
        assert_eq!(
            items.len(),
            1,
            "the background refresh must return the stored fact: {items:?}"
        );
        assert_eq!(items[0].text, "a durable fact");
    }

    /// #72: a repeated cue must not re-buy the answer it already holds.
    ///
    /// A turn re-asks `recall_decisions` with the same cue constantly (`wait_for_decisions`
    /// re-asks while it polls), and each miss cost a ~2.4 s embed+hybrid round-trip on the node.
    /// The first request here legitimately spends its embed+query pair; every request with that
    /// same cue afterwards must be served from the slot, so the wire sees no further request.
    #[cfg(any(feature = "live-transport", feature = "tui"))]
    #[test]
    fn a_repeated_cue_does_not_rebuy_the_answer() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let embed = http_json(r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#);
        let query = http_json(
            r#"{"results":[{"memory_id":"m1","content":"a durable fact","memory_type":"fact",
                "domain_tag":"d","confidence_score":0.9}],"total_count":1,
                "filtered":{"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
        );
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        std::thread::spawn(move || {
            // Answer every request by path: the first refresh is ONE embed plus ONE scoped query
            // per domain (#764 fans the recall out over `recall_domains`), and any request beyond
            // that is a repeated cue buying the answer a second time. Bounded so the thread ends
            // with the test rather than blocking forever on `accept`.
            for _ in 0..64 {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let request = read_full_request(&mut sock);
                counted.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let body = if request.contains("/embed") {
                    &embed
                } else {
                    &query
                };
                let _ = sock.write_all(body.as_bytes());
                let _ = sock.flush();
            }
        });
        let live = HttpSageTransport::new(jack_sage::HttpSageConfig {
            endpoint: base.clone(),
            embed_endpoint: format!("{base}/v1/embeddings"),
            embed_model: "gte-Qwen2-1.5B-instruct".into(),
            embedder_configured: true,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: jack_sage::RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: std::time::Duration::from_secs(60),
            commit_timeout: std::time::Duration::from_secs(60),
            outbox_path: None,
        })
        .unwrap();
        let tier = SageDecisionRecall::new(SageSurface::wrap(CliTransport::new(
            TransportMode::live(live),
        )));

        // Fill the slot for this cue.
        let filled = wait_for_decisions(&tier, "a durable fact", 4);
        assert_eq!(filled.len(), 1, "the first refresh must land: {filled:?}");
        let after_fill = hits.load(std::sync::atomic::Ordering::Acquire);
        // One embed + one scoped query per domain (#764): the fan-out is the price of never
        // sending an empty `domain_tag`, and the slot must stop every repeat after this.
        let per_refresh = 1 + jack_sage::recall_domains().len();
        assert_eq!(
            after_fill, per_refresh,
            "the first refresh spends one embed + one scoped query per domain"
        );

        // Every repeat is identical and must be answered from the slot: give a would-be second
        // refresh plenty of time to show itself if the key were not doing its job.
        for _ in 0..20 {
            let again = jack_dynmem::RecallDeps::recall_decisions(&tier, "a durable fact", 4);
            assert_eq!(
                again.len(),
                1,
                "the repeat is served the held answer: {again:?}"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::Acquire),
            after_fill,
            "a repeated cue must not touch the wire"
        );
    }

    /// #436 proof (1): a task create, advance and board read make **no node request at all**.
    /// The surface sits on a **live** transport pointed at a recording server; every task answer
    /// comes from the local store, so the log stays empty and neither `/v1/memory/submit` nor
    /// `/v1/memory/{id}/task-status` is ever emitted.
    #[test]
    fn task_create_and_advance_issue_no_sage_task_writes() {
        let (endpoint, requests) = serve_expecting_no_requests();
        let live = HttpSageTransport::new(observed_wire_config(&endpoint)).unwrap();
        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir(
            "no-task-writes",
        )));
        let surface = SageSurface::wrap(CliTransport::with_store(TransportMode::live(live), store));

        let created = surface.task(&json!({ "content": "do the thing", "domain": "core" }));
        let id = match created {
            Outcome::Ok {
                data: Some(value), ..
            } => value["memory_id"]
                .as_str()
                .expect("the local create returns an id")
                .to_string(),
            other => panic!("a local create must succeed: {other:?}"),
        };
        let advanced = surface.task(&json!({ "memory_id": id, "status": "in_progress" }));
        assert!(
            matches!(&advanced, Outcome::Ok { .. }),
            "the local advance must succeed: {advanced:?}"
        );
        match surface.backlog(&json!({})) {
            Outcome::Ok {
                data: Some(value), ..
            } => {
                let rows = value.as_array().expect("the board is an array");
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["memory_id"], id.as_str());
                assert_eq!(rows[0]["task_status"], "in_progress");
            }
            other => panic!("the local board read must succeed: {other:?}"),
        }

        let seen = requests.join().expect("the recording server joins");
        assert!(
            seen.is_empty(),
            "no task call may reach the node, saw: {seen:?}"
        );
        assert!(
            seen.iter().all(|request| {
                !request.contains("/v1/memory/submit") && !request.contains("task-status")
            }),
            "there must be zero task submits: {seen:?}"
        );
    }

    /// #436 proof (2): the lifecycle filter runs BEFORE the submit. A turn-end observation and a
    /// session-end observation produce NO request, while a genuine observation still lands.
    #[cfg(feature = "live-transport")]
    #[test]
    fn lifecycle_observations_never_reach_the_node() {
        // #487: the one genuine write is submit + read-back (embed + query); the two lifecycle
        // records must still produce NO submit at all.
        let (endpoint, seen) = serve_by_route(
            http_json(r#"{"memory_id":"m1","status":"committed","committed":true}"#),
            Some((
                "m1",
                "A genuine observation about the build",
                jack_sage::OBSERVED_STATUS_FILTER,
            )),
            http_json(r#"{"gate":{"enabled":true},"items":[],"count":0}"#),
        );
        let live = HttpSageTransport::new(observed_wire_config(&endpoint)).unwrap();
        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir(
            "lifecycle-filter",
        )));
        let surface = SageSurface::wrap(CliTransport::with_store(TransportMode::live(live), store));
        let sink = SageMemorySink { surface };

        let turn_end = MemoryRecord {
            kind: MemoryKind::Observation,
            domain: "core".into(),
            content: "Turn ended (end-turn) after 3 model call(s) and 1 tool call(s), session s."
                .into(),
            confidence: 0.8,
            tags: vec!["turn-end".into()],
            replaces_memory_id: None,
            replacement_reason: None,
        };
        let session_end = MemoryRecord {
            kind: MemoryKind::Observation,
            domain: "core".into(),
            content: "Session ended (eof).".into(),
            confidence: 0.8,
            tags: vec!["session-end".into()],
            replaces_memory_id: None,
            replacement_reason: None,
        };
        let genuine = MemoryRecord {
            kind: MemoryKind::Observation,
            domain: "core".into(),
            content: "A genuine observation about the build".into(),
            confidence: 0.8,
            tags: vec!["observation".into()],
            replaces_memory_id: None,
            replacement_reason: None,
        };
        MemorySink::write(&sink, &turn_end).expect("a dropped lifecycle record is a no-op");
        MemorySink::write(&sink, &session_end).expect("a dropped lifecycle record is a no-op");
        MemorySink::write(&sink, &genuine).expect("a genuine observation must land");

        let seen = seen.lock().unwrap();
        // #487: the genuine write is submit + read-back, so count submits by ROUTE; the two
        // lifecycle records must contribute none at all.
        let submits: Vec<_> = seen
            .iter()
            .filter(|r| r.starts_with("POST /v1/memory/submit "))
            .collect();
        assert_eq!(
            submits.len(),
            1,
            "only the genuine observation may submit, saw: {seen:?}"
        );
        let body = request_body(submits[0]);
        assert_eq!(body["content"], "A genuine observation about the build");
        assert_eq!(body["memory_type"], "observation");
    }

    /// #479 end-to-end: a **multi-step turn on the production sink** writes no task.
    ///
    /// The unit tests shape the records and the integration test drives a real `Agent` with a
    /// recording sink; this closes the last seam by routing the same two-call turn through the
    /// shipped [`SageMemorySink`] over a scratch [`jack_tasks::LocalTaskStore`]. Before !1130 the
    /// turn minted a `MemoryKind::Task` "Multi-step turn completed" record, and the sink's task
    /// arm created a `planned` row here — this test would have seen it. The store is the
    /// product's own board (#436), so an empty board after a busy turn is the end-to-end witness.
    #[cfg(feature = "live-transport")]
    #[tokio::test]
    async fn a_multi_step_turn_writes_no_task_to_the_local_store() {
        use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
        use jack_core::{Agent, AgentConfig};
        use jack_provider::{
            ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
        };

        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir(
            "production-sink-no-task",
        )));
        let surface = SageSurface::wrap(CliTransport::with_store(
            TransportMode::Staging(StagingTransport::default()),
            Arc::clone(&store),
        ));
        let capture = MemoryCapture::new(
            Arc::new(SageMemorySink {
                surface: surface.clone(),
            }),
            jack_sage::observations_domain(),
        );
        // One user turn, two model calls: the model asks for a Read, clears it, then answers.
        let stub = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "t1".into(),
                        name: Some("Read".into()),
                        arguments_json: json!({ "file_path": "/tmp/ops/release-gate.sh" })
                            .to_string(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                .with_script(vec![
                    Event::TextDelta {
                        text: "the gate rejects signature-less archives".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    },
                ]),
        );
        let agent = Agent::new(
            Box::new(stub),
            AgentConfig {
                session_id: Some("s479".to_string()),
                ..Default::default()
            },
        )
        .with_tools(
            vec![ToolDefinition {
                name: "Read".to_string(),
                description: "read a file".to_string(),
                input_schema: json!({ "type": "object" }),
            }],
            Box::new(StubToolRunner::returning("archive gate contents")),
        )
        .with_memory_capture(capture);
        let result = agent
            .run(vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "work out why the release gate rejects our archive".into(),
                }],
                is_meta: false,
                // A one-shot side run: the prompt is Jack's own, not the operator's.
                origin: Origin::Harness,
            }])
            .await
            .expect("turn");
        assert_eq!(
            result.turns, 2,
            "the turn must be multi-step for this witness"
        );
        let rows = store.list(None, None, None).expect("the board reads");
        assert!(
            rows.is_empty(),
            "a multi-step turn must write no task, found {rows:?}"
        );
    }

    /// #436: with **no node** (Staging), the task board and its writes still work locally; the
    /// tools that genuinely need the node (`sage_reflect`/`sage_turn`) fail loudly.
    #[test]
    fn task_tools_work_without_a_node_and_node_tools_fail_loudly() {
        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir(
            "staging-tasks",
        )));
        let surface = SageSurface::wrap(CliTransport::with_store(
            TransportMode::Staging(StagingTransport::default()),
            store,
        ));
        match surface.backlog(&json!({})) {
            Outcome::Ok {
                data: Some(value), ..
            } => {
                assert_eq!(value.as_array().map(Vec::len), Some(0));
            }
            other => panic!("an empty local board is an honest empty board: {other:?}"),
        }
        match surface.task(&json!({ "content": "x" })) {
            Outcome::Ok { .. } => {}
            other => panic!("the local task create needs no node: {other:?}"),
        }
        for (tool, outcome) in [
            (
                "sage_reflect",
                surface.reflect(&json!({ "task_summary": "x" })),
            ),
            ("sage_turn", surface.turn(&json!({ "topic": "x" }))),
        ] {
            match outcome {
                Outcome::Error { message, .. } => assert!(
                    message.contains(tool),
                    "`{tool}` error must name the tool: {message}"
                ),
                other => panic!("`{tool}` must fail without a node: {other:?}"),
            }
        }
    }

    /// #436: a **Broken** mode no longer blocks the board — tasks are local. The node-dependent
    /// tools still fail loudly with the reason.
    #[test]
    fn broken_mode_still_serves_the_local_board() {
        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir("broken-tasks")));
        let surface = SageSurface::wrap(CliTransport::with_store(
            TransportMode::Broken(SageError::Transport(
                "no node listening on 127.0.0.1:8097".into(),
            )),
            store,
        ));
        assert!(matches!(surface.backlog(&json!({})), Outcome::Ok { .. }));
        assert!(matches!(
            surface.task(&json!({ "content": "x" })),
            Outcome::Ok { .. }
        ));
        for outcome in [
            surface.reflect(&json!({ "task_summary": "x" })),
            surface.turn(&json!({ "topic": "x" })),
        ] {
            match outcome {
                Outcome::Error { message, .. } => assert!(
                    message.contains("no node listening on 127.0.0.1:8097"),
                    "the broken reason must reach the model-visible result: {message}"
                ),
                other => panic!("a broken node must fail the node tools: {other:?}"),
            }
        }
    }

    /// #207 CASE B: an explicit `JACK_SAGE_URL` naming a node Jack does NOT own is refused, and the
    /// local board must **not** answer in its place. `Broken` (above) still serves the board; only a
    /// refused *configuration* reaches every tool, so a configured stranger cannot be masked by
    /// Jack's local rows — the silent-dead-path the ownership gate exists to catch. This is what
    /// `jack --dump-tasks` must surface (non-zero, naming the declined address).
    #[test]
    fn refused_mode_fails_the_local_board_and_names_the_address() {
        let store = Arc::new(jack_tasks::LocalTaskStore::new(scratch_dir(
            "refused-tasks",
        )));
        let surface = SageSurface::wrap(CliTransport::with_store(
            TransportMode::Refused(SageError::Transport(
                "refusing SAGE node at http://198.51.100.9:8099".into(),
            )),
            store,
        ));
        for outcome in [
            surface.backlog(&json!({})),
            surface.task(&json!({ "content": "x" })),
        ] {
            match outcome {
                Outcome::Error { message, .. } => assert!(
                    message.contains("198.51.100.9"),
                    "the refused address must reach the caller: {message}"
                ),
                other => panic!("a refused node must fail every tool: {other:?}"),
            }
        }
    }

    // ---- #415: the authored SAGE usage guides are pinned ------------------------------------
    //
    // The five SAGE tools Jack authors have no entry in `conformance/fixtures/tools/tools.json`,
    // so the capture arm of `ops/tool-descriptions-gate.py` can never hold them. The recorded
    // decision that they have none lives on the description consts and in
    // `docs/provenance/tools.md`; these tests are the pin that replaces the capture, so a drift
    // in any guide is a red exactly as a paraphrase of a captured description would be.

    /// A tool set carrying the six SAGE tools a live session registers (`remember_fact` plus the
    /// five authored guides), over the offline staging surface.
    fn advertised_sage_set() -> ToolSet {
        let mut set = ToolSet::new();
        register_with(&mut set, SageSurface::new(None));
        set
    }

    #[test]
    fn every_advertised_sage_tool_has_a_description_source() {
        let set = advertised_sage_set();
        let mut advertised: Vec<&str> = set.names().collect();
        advertised.sort_unstable();
        assert_eq!(
            advertised.join(","),
            "remember_fact,sage_backlog,sage_recall,sage_reflect,sage_task,sage_turn",
            "a new SAGE tool must arrive with a captured description or its own authored pin (#415)"
        );
    }

    #[test]
    fn sage_recall_description_is_pinned() {
        let set = advertised_sage_set();
        assert_eq!(
            set.get("sage_recall").expect("advertised").description(),
            concat!(
                "Recall memories from SAGE by semantic query. Returns the memory records the node ranks for ",
                "the query, plus the node's confidence floor and how many matches it withheld below that ",
                "floor. Use it before acting on a stated decision, constraint, or earlier finding, so you ",
                "build on what is already known instead of re-deriving it. Do not use it for in-turn state ",
                "you can see directly, or to read back a fact you staged this turn — staged writes commit ",
                "only at the turn end, so they are not recallable yet. A write the memory judge holds for ",
                "review is returned only from the held lane and only when it ranks among the top-K held rows, ",
                "never unconditionally, so its absence is not proof it was dropped: the recall reports how ",
                "many rows are held and `/review-queue` lists every one. A zero-result answer is a distinct ",
                "empty store; only a node that could not be asked is reported as an error."
            ),
            "sage_recall drifted from its authored usage guide (#415)"
        );
    }

    #[test]
    fn sage_backlog_description_is_pinned() {
        let set = advertised_sage_set();
        assert_eq!(
            set.get("sage_backlog").expect("advertised").description(),
            concat!(
                "List Jack's task board (a local store, not SAGE memory): the OPEN tasks, one line per task ",
                "with its status, content and id. Use it at the start of work to pick up what you have been ",
                "assigned, and before creating a task so you advance an existing one instead of duplicating ",
                "it. Do not use it as a general memory search — use sage_recall for that. An empty board ",
                "means no open tasks; it is not a failure."
            ),
            "sage_backlog drifted from its authored usage guide (#415)"
        );
    }

    #[test]
    fn sage_task_description_is_pinned() {
        let set = advertised_sage_set();
        assert_eq!(
            set.get("sage_task").expect("advertised").description(),
            concat!(
                "Create or update a task on Jack's local task board (tasks are never SAGE memories). Omit ",
                "`memory_id` to create (give an `idempotency_key` to make creation permanent-idempotent); ",
                "pass `memory_id` to advance an existing task's `status`. The result reports the task id and ",
                "its new status. Use it for a unit of work that outlives this turn: record it as `planned`, ",
                "move it to `in_progress` when you start, and `done` when it lands. Do not use it for ",
                "ephemeral in-turn steps (track those with the todo list), and never to delete work — a task ",
                "is dropped by moving it to `dropped`, not removed. Read the board back with sage_backlog, ",
                "and close the task with a fitness note via sage_reflect."
            ),
            "sage_task drifted from its authored usage guide (#415)"
        );
    }

    #[test]
    fn sage_reflect_description_is_pinned() {
        let set = advertised_sage_set();
        assert_eq!(
            set.get("sage_reflect").expect("advertised").description(),
            concat!(
                "Record a per-task fitness reflection after a task: what went right (`dos`) and wrong ",
                "(`donts`), under one `task_summary`. Each half must be ONE STRING — the node stores it as a ",
                "separate memory and silently drops any other shape, and the node's validators may reject a ",
                "part (the result then names the part and why; a duplicate is skipped benignly, a rejected ",
                "part is never written). Use it right after you finish or abandon a task, so the next attempt ",
                "on similar work starts from what worked and avoids what did not. Do not use it mid-task, as ",
                "a substitute for a sage_task status update, or for one-off chatter — a reflection is the ",
                "closing half of a task, not a progress log."
            ),
            "sage_reflect drifted from its authored usage guide (#415, #461)"
        );
    }

    #[test]
    fn sage_turn_description_is_pinned() {
        let set = advertised_sage_set();
        assert_eq!(
            set.get("sage_turn").expect("advertised").description(),
            concat!(
                "Run the SAGE mid-turn cycle for a topic: recall what is known about it and, when an ",
                "`observation` is given, store that observation alongside the recall; the result names the ",
                "topic it recorded. Use it at the start of a turn when you need both a read and a write in ",
                "one call — the topic frames the recall, the observation captures what this turn just ",
                "learned. Do not use it when you only need to read (use sage_recall) or only need to record ",
                "a durable fact (use remember_fact); and the write half needs a node that serves the turn ",
                "route — when it does not, the call reports the failure rather than silently dropping the ",
                "observation."
            ),
            "sage_turn drifted from its authored usage guide (#415)"
        );
    }

    /// #364: an offline surface must NOT report a successful turn end. `CliTransport::commit_staged`
    /// answers an all-zero count off the live wire, so a caller that read that as "stored" would
    /// certify a staged record that dies with its process — the vacuous green the store arm exists
    /// to prevent.
    #[test]
    fn finish_tool_run_refuses_an_offline_surface() {
        let surface = SageSurface::new(None);
        match finish_tool_run(&surface) {
            Err(reason) => assert!(
                reason.contains("committed"),
                "the refusal must say what was NOT committed: {reason}"
            ),
            Ok(counts) => panic!(
                "an offline surface reported {} committed record(s) — a stage that dies with its \
                 process is not a store",
                counts.landed()
            ),
        }
    }

    /// #871 — a staging surface with no node: the worker rows below hand it their own closures.
    fn worker_surface() -> SageSurface {
        SageSurface::wrap(CliTransport::new(TransportMode::Staging(
            StagingTransport::default(),
        )))
    }

    /// #871 row 1 — input typed during a commit starts its turn at once.
    ///
    /// The turn thread's whole cost on this path is the queue push, so a commit that takes the
    /// operator's measured tail (596 commits over 30 s, longest 1008 s) must still be running
    /// while the next turn is already free to begin.
    #[test]
    fn a_turn_queues_its_commit_and_does_not_wait_for_it() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let surface = worker_surface();
        let running = std::sync::Arc::new(AtomicBool::new(false));
        let release = std::sync::Arc::new(AtomicBool::new(false));
        let finished = std::sync::Arc::new(AtomicBool::new(false));
        let (r1, r2, r3) = (
            std::sync::Arc::clone(&running),
            std::sync::Arc::clone(&release),
            std::sync::Arc::clone(&finished),
        );
        surface.queue_commit(move |_: &SageSurface| {
            r1.store(true, Ordering::SeqCst);
            while !r2.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            r3.store(true, Ordering::SeqCst);
        });
        for _ in 0..400 {
            if running.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(running.load(Ordering::SeqCst), "the commit must start");
        assert!(
            !finished.load(Ordering::SeqCst),
            "the commit is still running, so the turn did not wait for it"
        );
        release.store(true, Ordering::SeqCst);
        surface.join_commit_worker();
        assert!(finished.load(Ordering::SeqCst), "the commit does finish");
    }

    /// #871 row 2 — two turns keep the order their commits were queued in.
    ///
    /// The work is deliberately uneven, so order can only come from the FIFO queue and not from
    /// finishing times.
    #[test]
    fn queued_commits_keep_the_order_they_were_queued_in() {
        let surface = worker_surface();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        for n in 0..5u32 {
            let seen = std::sync::Arc::clone(&seen);
            surface.queue_commit(move |_: &SageSurface| {
                let wait = if n % 2 == 0 { 30 } else { 5 };
                std::thread::sleep(std::time::Duration::from_millis(wait));
                seen.lock().unwrap().push(n);
            });
        }
        surface.join_commit_worker();
        assert_eq!(*seen.lock().unwrap(), vec![0, 1, 2, 3, 4]);
    }

    /// #928 item 1, the fast case — a commit already queued that finishes inside the bound is
    /// waited for, so the common exit loses nothing and costs nothing.
    #[test]
    fn an_exit_waits_for_a_queued_commit_that_finishes_inside_the_bound() {
        let surface = worker_surface();
        let landed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&landed);
        surface.queue_commit(move |_: &SageSurface| {
            std::thread::sleep(std::time::Duration::from_millis(120));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        surface.join_commit_worker();
        assert!(
            landed.load(std::sync::atomic::Ordering::SeqCst),
            "the join waits for the commit instead of racing the exit"
        );
    }

    /// A node that accepts and reads a request, then never answers it: the measured 60 s store.
    #[cfg(feature = "live-transport")]
    fn silent_node() -> (String, std::sync::Arc<std::sync::Mutex<usize>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let counter = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { return };
                let counter = std::sync::Arc::clone(&counter);
                std::thread::spawn(move || {
                    let _ = read_full_request(&mut sock);
                    *counter.lock().unwrap() += 1;
                    // Hold the answer past any exit bound: the client gives up first.
                    std::thread::sleep(std::time::Duration::from_secs(60));
                });
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// A live surface whose wire spools into `outbox`, against `base`.
    #[cfg(feature = "live-transport")]
    fn outbox_surface(base: &str, outbox: &std::path::Path) -> SageSurface {
        let mut config = observed_wire_config(base);
        config.outbox_path = Some(outbox.to_path_buf());
        let live = jack_sage::HttpSageTransport::new(config).unwrap();
        SageSurface::wrap(CliTransport::new(TransportMode::live(live)))
    }

    /// Queue `facts` straight into `outbox`, exactly as the turn thread leaves them before it
    /// answers: durably on disk, with no network attempt behind them yet.
    ///
    /// The record is spooled under the surface's OWN agent id rather than a literal: the drain skips
    /// a record naming a different signer (#561), so a fixture spooling `"agent"` was never reached
    /// and a "nothing was sent" row passed for the wrong reason.
    #[cfg(feature = "live-transport")]
    fn queue_records(surface: &SageSurface, outbox: &std::path::Path, facts: &[&str]) {
        let agent = surface
            .sage
            .client()
            .transport()
            .live(|t| t.agent_id().to_string())
            .expect("the fixture surface is live");
        for fact in facts {
            let body = json!({ "content": fact }).to_string();
            jack_sage::outbox::spool_as(outbox, "sage_remember", &agent, body.as_bytes())
                .expect("the record spools");
        }
    }

    /// #928 item 1, the bound — against a store that takes 60 s the exit returns inside its 3 s
    /// bound, and every record is still in the outbox for the next session.
    ///
    /// The whole point of committing off the turn thread: a human pressing ctrl+d must not wait
    /// out a slow node, and nothing may be lost by leaving early.
    #[cfg(feature = "live-transport")]
    #[test]
    fn an_exit_returns_within_the_bound_when_the_store_is_slow_and_leaves_every_record_queued() {
        let (base, seen) = silent_node();
        let outbox = scratch_dir("928-exit-slow");
        let surface = outbox_surface(&base, &outbox);
        queue_records(&surface, &outbox, &["one", "two", "three"]);
        assert_eq!(jack_sage::outbox::count(&outbox), 3, "all three are queued");

        surface.queue_commit(|s: &SageSurface| {
            let _ = s.drain_outbox_on_exit();
        });
        let started = std::time::Instant::now();
        surface.join_commit_worker();
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "the exit must not wait the 60 s store out, took {elapsed:?}"
        );
        assert!(
            *seen.lock().unwrap() > 0,
            "the worker really did reach the node, so the wait was on the store"
        );
        assert_eq!(
            jack_sage::outbox::count(&outbox),
            3,
            "every record is still queued for the next session"
        );
    }

    /// #871 row 4 — a failing commit is reported once and does not take the queue down.
    #[test]
    fn a_failing_commit_is_absorbed_and_the_next_one_still_runs() {
        let surface = worker_surface();
        let after = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        surface.queue_commit(|_: &SageSurface| panic!("the node refused the write"));
        let flag = std::sync::Arc::clone(&after);
        surface.queue_commit(move |_: &SageSurface| {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        surface.join_commit_worker();
        assert!(
            after.load(std::sync::atomic::Ordering::SeqCst),
            "the panic is absorbed and the next turn's commit still runs"
        );
    }

    /// #871 row 5 — nothing is lost when the process ends with the queue still full.
    #[test]
    fn an_exit_mid_queue_still_runs_every_queued_commit() {
        let surface = worker_surface();
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..8u32 {
            let runs = std::sync::Arc::clone(&runs);
            surface.queue_commit(move |_: &SageSurface| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
        surface.join_commit_worker();
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            8,
            "every queued record is handed over before the exit completes"
        );
    }
}
