//! The beast/SAGE surface in `jack-cli` (issue #103): the observed `remember_fact` record
//! tool, and a recall surface — both driving `jack-beast`'s client seam (#93).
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
//!   §3).
//! - **Recall** — the observed `sage_recall` envelope/outcome
//!   (`docs/spec/beast/sage-client.md` §2.2/§2.3) through [`BeastSage::mid_turn_recall`].
//!   Recall is **not** a model-facing tool: the reference tool list has no recall tool, so
//!   `jack-cli` exposes recall as its own hidden `--sage-recall` surface rather than inventing a
//!   tool name. Memory is *meant* to arrive through the SessionStart/mid-turn hooks (§6), but
//!   Jack's SessionStart prefetch is **deliberately unwired**: the reference's prefetch selection
//!   rule (the query) is unobserved, so wiring it would mean inventing behavior. The omission is
//!   declared as non-coverage in the M7 gate, not silently satisfied — see #116.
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

use std::sync::Arc;

use async_trait::async_trait;
use jack_beast::{
    BeastSage, HttpSageTransport, RecallOutcome, RecallStatus, RememberRequest, SageError,
    SageTransport, StagedRecord,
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
                "SAGE tool `{other}` is not observed/wired"
            ))),
        }
    }
}

/// The transport selected for a CLI run: the offline staging surface, the live SAGE wire, or a
/// loud configuration failure (the node is configured but no agent key is readable — #106).
#[derive(Debug, Clone)]
enum CliTransport {
    /// Offline: record stages locally; recall is broken unless a canned response was supplied.
    Staging(StagingTransport),
    /// The live, signed SAGE recall wire (`sage-recall-wire.json`).
    Live(HttpSageTransport),
    /// Configuration failed before any call could succeed; every recall carries the reason.
    Broken(SageError),
}

impl SageTransport for CliTransport {
    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        match self {
            Self::Staging(t) => t.call(tool, input),
            Self::Live(t) => t.call(tool, input),
            Self::Broken(err) => {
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
        let mut beast = BeastSage::new(CliTransport::Staging(StagingTransport { recall_response }));
        // The observed role wiring (`BEAST_SAGE_ROLE`, spec §6) is applied to outgoing requests.
        if let Ok(role) = std::env::var("BEAST_SAGE_ROLE") {
            if !role.is_empty() {
                beast = beast.with_domain(role);
            }
        }
        Self { beast }
    }

    /// Build the surface over the **live** SAGE wire when `SAGE_API_URL` is configured; otherwise
    /// the offline staging transport (a session with no SAGE keeps the broken-not-empty signal).
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] when the node is configured but the agent key is missing/invalid.
    pub(crate) fn from_env() -> Result<Self, SageError> {
        let transport = match HttpSageTransport::from_env()? {
            Some(live) => CliTransport::Live(live),
            None => CliTransport::Staging(StagingTransport::default()),
        };
        Ok(Self::wrap(transport))
    }

    /// A surface whose recall reports `err` (used when a live transport could not be built).
    pub(crate) fn broken(err: SageError) -> Self {
        Self::wrap(CliTransport::Broken(err))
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
    /// Build the record tool over the session surface (live SAGE when `SAGE_API_URL` is
    /// configured, otherwise offline staging).
    pub(crate) fn new() -> Self {
        Self {
            surface: SageSurface::for_session(),
        }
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

/// Register the SAGE model tools into a tool set (used by both the live turn's tool list and
/// Jack's `--invoke-tool` test surface).
pub(crate) fn register(set: &mut ToolSet) {
    set.register(Arc::new(RememberFactTool::new()));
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
        let tool = RememberFactTool::new();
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
}
