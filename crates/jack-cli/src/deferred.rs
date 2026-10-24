//! §7 (#305) runtime wiring: the per-turn advertised tool set.
//!
//! `jack-tools` owns the catalogue mechanics — the eager core, the one-line stubs, the
//! two-stage selection (shortlist 12 → judge ≥ 0.5), per-agent loaded sets, and idle
//! eviction after 3 turns. `jack-core` owns the turn: it asks a [`ToolSelector`] for the
//! set once per user turn and filters the request by it. This module is the bridge: it
//! builds the state from the CLI's advertised surface, registers the `find_tools` loader,
//! and adapts the dynmem judge to the gate.
//!
//! Everything is fail-open. With no reachable judge the shortlist is kept whole; with no
//! embedder the shortlist is token overlap; with neither, `find_tools` still loads tools
//! (the model can always pull one explicitly). A deferral layer must never be the reason a
//! turn cannot run.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use jack_core::{ToolSelection, ToolSelector};
use jack_dynmem::{Effort, JudgeProvision, JudgeTransport, YesNoCheck};
use jack_provider::ToolDefinition;
use jack_tools::{
    DeferredPolicy, DeferredState, DeferredTool, FindTools, Gate, GateContext,
    TokenOverlap, ToolSet,
};

/// One batched, low-effort gate call for a whole shortlist (§8).
const GATE_TIMEOUT_MS: u64 = 20_000;

/// The per-session tool selector: a [`DeferredState`] plus the optional judge gate.
pub struct DeferredSelector {
    state: DeferredState,
    gate: Option<Arc<dyn Gate>>,
}

impl DeferredSelector {
    /// Build the catalogue from the definitions the session advertises.
    ///
    /// The eager core is split off inside [`DeferredState::new`]; every other name is pooled.
    /// Selection starts as token overlap — the semantic embedder seam is not wired in this
    /// build (there is no embedding service client in the tree), which the provenance row
    /// declares.
    #[must_use]
    pub fn from_definitions(defs: &[ToolDefinition]) -> Self {
        let pool: Vec<DeferredTool> = defs
            .iter()
            .map(|def| DeferredTool::from_parts(&def.name, &def.description, &def.input_schema))
            .collect();
        Self {
            state: DeferredState::new(DeferredPolicy::default(), Arc::new(TokenOverlap), pool),
            gate: None,
        }
    }

    /// Judge the shortlist with the session's configured judge, if one is reachable.
    ///
    /// The transport is the dynmem one ([`jack_dynmem::live_judge_transport_with_model`]);
    /// without the `live-transport` feature it is `NoTransport`, whose answer is `None` — the
    /// gate's documented fail-open, so the shortlist is kept whole.
    #[must_use]
    pub fn with_judge_from_env(mut self) -> Self {
        let transport: Box<dyn JudgeTransport> = jack_dynmem::live_judge_transport_with_model(
            jack_dynmem::judge_config(),
            JudgeProvision::from_env(),
            None,
        );
        self.gate = Some(Arc::new(JudgeGate {
            transport: Arc::from(transport),
        }));
        self
    }

    /// The state the `find_tools` loader drives and the selector filters by.
    #[must_use]
    pub fn state(&self) -> DeferredState {
        self.state.clone()
    }
}

#[async_trait]
impl ToolSelector for DeferredSelector {
    async fn begin_turn(&self, key: u64, request: &str) -> ToolSelection {
        let selection = self
            .state
            .preload_gated(key, request, None, self.gate.as_deref())
            .await;
        let stubs = self.state.render_stubs(&selection);
        let out = ToolSelection {
            loaded: selection.loaded.clone(),
            stubs,
            degraded: selection.degraded.clone(),
        };
        // The `--debug` witness: one line per turn names the advertised set, the number of
        // stubs, and whether the scorer degraded. With no instrumentation armed this is a
        // no-op (the sink is absent), so the turn path is unchanged.
        jack_provider::debug::log(&format!(
            "tool-preload loaded=[{}] stubs={} degraded={}",
            out.loaded.iter().cloned().collect::<Vec<_>>().join(","),
            selection.stubs.len(),
            out.degraded.as_deref().unwrap_or("-"),
        ));
        out
    }

    fn mark_used(&self, name: &str) {
        self.state.mark_used(name);
    }

    fn direct_call_hint(&self, name: &str) -> Option<String> {
        self.state.direct_call_hint(name)
    }

    fn end_turn(&self) {
        self.state.end_turn();
    }
}

/// Register the `find_tools` loader over `defs` and return the selector that drives it.
///
/// One call site per launch path, so `--dump-tools`, the `-p` turn, and the interactive turn
/// all advertise the loader from the same construction (the #216 rule).
#[must_use]
pub fn arm(set: &mut ToolSet, defs: &[ToolDefinition]) -> Arc<DeferredSelector> {
    let selector = Arc::new(DeferredSelector::from_definitions(defs).with_judge_from_env());
    set.register(Arc::new(FindTools::new(selector.state())));
    selector
}

/// The §7 stage-2 gate over the dynmem judge transport.
struct JudgeGate {
    transport: Arc<dyn JudgeTransport>,
}

#[async_trait]
impl Gate for JudgeGate {
    async fn judge(&self, ctx: &GateContext) -> Option<Vec<f64>> {
        if ctx.candidates.is_empty() {
            return Some(Vec::new());
        }
        let mut checks = BTreeMap::new();
        let mut keys = Vec::with_capacity(ctx.candidates.len());
        for (index, candidate) in ctx.candidates.iter().enumerate() {
            // Positional keys: the answer map is keyed by check id, and candidate NAMES are
            // not unique guarantees (two installs of one capability share a `capability_key`).
            let key = index.to_string();
            keys.push(key.clone());
            checks.insert(
                key,
                YesNoCheck::new(ctx.framing.question(), &candidate.text, ctx.framing.no_if()),
            );
        }
        let context = serde_json::json!({ "request": ctx.request });
        // The live transport `block_on`s its own runtime, and this gate runs on the session's
        // async turn path — calling it here panics with "Cannot start a runtime from within a
        // runtime" (observed in dynmem-resident-budget). The documented contract is that the
        // caller runs the judge OFF the async runtime, so hand it to a plain OS thread and await
        // the answer; a panicking or failing judge leaves the channel closed, which is the same
        // fail-open `None` as an unreachable one.
        let transport = Arc::clone(&self.transport);
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("jack-tool-gate".to_string())
            .spawn(move || {
                let _ = tx.send(transport.judge(
                    &context,
                    &checks,
                    Some(Effort::Low),
                    GATE_TIMEOUT_MS,
                ));
            })
            .ok()?;
        let verdicts = rx.await.ok()??;
        let mut answers = Vec::with_capacity(keys.len());
        for key in keys {
            // One missing or malformed answer is NO answer: the whole judgement fails open
            // rather than filtering on a partial set.
            answers.push(*verdicts.get(&key)?);
        }
        Some(answers)
    }
}
