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
    DeferredPolicy, DeferredState, DeferredTool, FindTools, Gate, GateContext, TokenOverlap,
    ToolSet,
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

    /// Attach `gate` as the stage-2 selection gate.
    #[must_use]
    fn with_gate(mut self, gate: Option<Arc<dyn Gate>>) -> Self {
        self.gate = gate;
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
    arm_with(set, defs, judge_gate_from_env())
}

/// The same wiring with an injected gate — the seam the unit tests drive without a judge.
///
/// The gate is shared: §7's two-stage selection applies to BOTH the turn-start preload and the
/// model's own `find_tools` call, so the loader must not be left with token overlap alone.
#[must_use]
fn arm_with(
    set: &mut ToolSet,
    defs: &[ToolDefinition],
    gate: Option<Arc<dyn Gate>>,
) -> Arc<DeferredSelector> {
    let selector = Arc::new(DeferredSelector::from_definitions(defs).with_gate(gate.clone()));
    let mut loader = FindTools::new(selector.state());
    if let Some(gate) = gate {
        loader = loader.with_gate(gate);
    }
    set.register(Arc::new(loader));
    selector
}

/// The session's judge gate, if one is reachable.
///
/// The transport is the dynmem one ([`jack_dynmem::live_judge_transport_with_model`]); without
/// the `live-transport` feature it is `NoTransport`, whose answer is `None` — the gate's
/// documented fail-open, so the shortlist is kept whole.
fn judge_gate_from_env() -> Option<Arc<dyn Gate>> {
    let transport: Box<dyn JudgeTransport> = jack_dynmem::live_judge_transport_with_model(
        jack_dynmem::judge_config(),
        JudgeProvision::from_env(),
        None,
    );
    Some(Arc::new(JudgeGate {
        transport: Arc::from(transport),
    }))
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
                let _ =
                    tx.send(transport.judge(&context, &checks, Some(Effort::Low), GATE_TIMEOUT_MS));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use jack_tools::{Outcome, Tool, ToolContext, FIND_TOOLS};

    /// Counts consultations and loads everything it is asked about, so a test can tell whether
    /// a path went through stage 2 at all.
    struct CountingGate {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Gate for CountingGate {
        async fn judge(&self, ctx: &GateContext) -> Option<Vec<f64>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Some(ctx.candidates.iter().map(|_| 1.0).collect())
        }
    }

    /// Captures the `--debug` lines this test binary emits.
    #[derive(Default)]
    struct CaptureSink {
        lines: Mutex<Vec<String>>,
    }

    impl jack_provider::debug::DebugSink for CaptureSink {
        fn log(&self, message: &str) {
            self.lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(message.to_string());
        }
    }

    /// The deferred tool under test: registered in the set, described in the catalogue, and
    /// answerable once loaded.
    struct PdfMerge;

    #[async_trait]
    impl Tool for PdfMerge {
        fn name(&self) -> &str {
            "pdf_merge"
        }

        fn description(&self) -> &str {
            "Merge PDF files into one document."
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": { "files": { "type": "array" } }
            })
        }

        async fn call(&self, _input: serde_json::Value, _ctx: &ToolContext) -> Outcome {
            Outcome::ok("merged")
        }
    }

    /// The catalogue under test. Exactly ONE pooled tool (`pdf_merge`) is deliberate: every
    /// assertion names "the loaded tool", so the singleton keeps the witness unambiguous. It is
    /// also the degenerate shape the scorer must handle — the token-noise floor only applies to
    /// a token two or more tools carry (`token_overlap_noise_floor_flips_at_two_carriers` pins
    /// the boundary in `jack-tools`), so the pool size here is not read as the production shape.
    fn defs() -> Vec<ToolDefinition> {
        let def = |name: &str, description: &str| ToolDefinition {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        vec![
            def("Bash", "Run a shell command."),
            def(FIND_TOOLS, "Load deferred tools by keyword."),
            def("pdf_merge", "Merge PDF files into one document."),
        ]
    }

    fn tool_set() -> ToolSet {
        let mut set = ToolSet::new();
        set.register(Arc::new(PdfMerge));
        set
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: "/w".into(),
            cwd: "/w".into(),
            call_id: "t1".into(),
            allowed_roots: Vec::new(),
        }
    }

    #[tokio::test]
    async fn model_discovery_consults_the_shared_gate() {
        let counter = Arc::new(CountingGate {
            calls: AtomicUsize::new(0),
        });
        let gate: Arc<dyn Gate> = counter.clone();
        let mut set = tool_set();
        let _selector = arm_with(&mut set, &defs(), Some(gate));
        let loader = set.get(FIND_TOOLS).expect("the loader is registered");
        let outcome = loader
            .call(serde_json::json!({ "query": "merge pdf files" }), &ctx())
            .await;
        let content = match outcome {
            Outcome::Ok { content, .. } => content,
            other => panic!("find_tools failed: {other:?}"),
        };
        assert!(content.contains("pdf_merge"), "{content}");
        assert!(
            counter.calls.load(Ordering::SeqCst) >= 1,
            "the model-initiated path must judge its shortlist, not load on token overlap alone"
        );
    }

    #[tokio::test]
    async fn the_debug_line_names_only_the_eager_core_plus_loaded_tools() {
        let sink = Arc::new(CaptureSink::default());
        // First-wins and process-wide: this test binary is the only owner of the sink, and the
        // other tests' lines are irrelevant because the assertions grep by prefix.
        assert!(
            jack_provider::debug::install(sink.clone()),
            "this test binary installs the sink before any turn"
        );

        // An unrelated request advertises the eager core alone.
        let mut unrelated = tool_set();
        let selector = arm_with(&mut unrelated, &defs(), None);
        let sel = selector.begin_turn(1, "summarize the weather").await;
        assert!(sel.is_loaded("Bash"));
        assert!(!sel.is_loaded("pdf_merge"));

        // A matching request advertises the tool the two-stage preload kept.
        let mut matching = tool_set();
        let selector = arm_with(&mut matching, &defs(), None);
        let sel = selector.begin_turn(1, "merge pdf files").await;
        assert!(sel.is_loaded("pdf_merge"));

        let lines = sink
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Other unit tests in this binary may log concurrently, so the witness is the presence
        // of both line SHAPES, not a count.
        let preload: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("tool-preload "))
            .collect();
        assert!(
            preload.iter().any(|line| line.contains("loaded=[")
                && line.contains("Bash")
                && !line.contains("pdf_merge")),
            "an unrelated request's line names the eager core and no deferred tool: {preload:#?}"
        );
        assert!(
            preload
                .iter()
                .any(|line| line.contains("loaded=[") && line.contains("pdf_merge")),
            "a matching request's line names the loaded tool: {preload:#?}"
        );
    }

    #[tokio::test]
    async fn loading_by_query_makes_the_tool_callable_on_the_next_turn() {
        let mut set = tool_set();
        let selector = arm_with(&mut set, &defs(), None);

        // Turn 1 shares no tokens with the pooled tool: the eager core is all that is advertised.
        let before = selector.begin_turn(1, "summarize the weather").await;
        assert!(
            before.is_loaded("Bash"),
            "the eager core is always surfaced"
        );
        assert!(
            !before.is_loaded("pdf_merge"),
            "a deferred tool is not advertised before it is loaded"
        );

        // The model loads it by keyword through the registered loader.
        let loader = set.get(FIND_TOOLS).expect("the loader is registered");
        let loaded = loader
            .call(serde_json::json!({ "query": "merge pdf files" }), &ctx())
            .await;
        let content = match loaded {
            Outcome::Ok { content, .. } => content,
            other => panic!("find_tools failed: {other:?}"),
        };
        assert!(content.contains("pdf_merge"), "{content}");

        // Turn 2 shares no tokens either, so only the load can explain the new advertisement.
        let after = selector.begin_turn(2, "zzz qqq").await;
        assert!(
            after.is_loaded("pdf_merge"),
            "the loaded tool joins the advertised set"
        );

        // And the call the model would now make executes.
        let tool = set
            .get("pdf_merge")
            .expect("the deferred tool is registered");
        let outcome = tool.call(serde_json::json!({ "files": [] }), &ctx()).await;
        let content = match outcome {
            Outcome::Ok { content, .. } => content,
            other => panic!("the loaded tool failed: {other:?}"),
        };
        assert_eq!(content, "merged");
    }
}
