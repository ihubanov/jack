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
    DeferredPolicy, DeferredState, DeferredTool, Embedder, FindTools, Gate, GateContext, LoadTrace,
    TokenOverlap, ToolSet,
};

/// One batched, low-effort gate call for a whole shortlist (§8).
const GATE_TIMEOUT_MS: u64 = 20_000;

/// The environment variable an operator uses to mark tools eager without editing a config (#694).
///
/// Comma-separated; each entry is an exact tool name (`ReadMcpResourceTool`) or a family pattern
/// (`mcp__<server>__*`). Listed here as ONE literal so the self-map's `JACK_*` scan sees it.
const EAGER_TOOLS_ENV: &str = "JACK_EAGER_TOOLS";

/// Where an eager spec came from, for the `--debug` witness (#694).
///
/// The three layers are named separately because they answer different questions: `config` is what
/// the server's own operator declared, `env` is the escape hatch for a server whose config cannot
/// be edited, and `builtin` is the report contract a spawned child is armed with (#577) — which is
/// not an operator setting at all and must not look like one in the log.
const EAGER_SOURCE_ENV: &str = "env";
#[cfg(feature = "live-transport")]
const EAGER_SOURCE_CONFIG: &str = "config";
#[cfg(feature = "live-transport")]
const EAGER_SOURCE_BUILTIN: &str = "builtin";

/// One eager spec plus the layer that supplied it (#694).
///
/// The spec is kept as WRITTEN — not pre-resolved — so the debug line can report the operator's own
/// spelling, and so a `mcp__<server>__*` still matches roster tools that only appear later (#315).
#[derive(Debug, Clone)]
pub struct EagerSpec {
    /// The spec as the operator or the config wrote it.
    pub spec: String,
    /// The layer it came from: `env`, `config`, or `builtin`.
    pub source: &'static str,
}

impl EagerSpec {
    /// Whether this spec covers `name` (see [`jack_tools::eager_spec_matches`]).
    #[must_use]
    fn covers(&self, name: &str) -> bool {
        jack_tools::eager_spec_matches(&self.spec, name)
    }
}

/// The operator's `JACK_EAGER_TOOLS` specs, or nothing when it is unset (#694).
///
/// Split from [`arm`] so the parse is testable as a value. Absent and empty are the SAME state —
/// no extra eager tools — which is what keeps today's surface byte-identical when the variable is
/// unset.
fn env_eager_specs() -> Vec<EagerSpec> {
    let Ok(raw) = std::env::var(EAGER_TOOLS_ENV) else {
        return Vec::new();
    };
    parse_eager_specs(&raw)
        .into_iter()
        .map(|spec| EagerSpec {
            spec,
            source: EAGER_SOURCE_ENV,
        })
        .collect()
}

/// Parse a comma-separated eager list into specs, dropping blanks.
///
/// A blank entry (`a,,b`) and a whitespace-only one are dropped rather than treated as "everything"
/// — see [`jack_tools::eager_spec_prefix`], which also makes a bare `*` inert.
fn parse_eager_specs(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .map(str::to_string)
        .collect()
}

/// A built-in whose tool roster is only known once it has connected (#315).
///
/// The catalogue is built before any server exists (that is the point of a lazy built-in), so
/// something has to widen it later. This trait is the seam: `builtin_mcp` is gated behind
/// `live-transport` and this module is not, so naming its type here would break a default build.
pub trait LiveRoster: Send + Sync {
    /// The `mcp__<server>__` clip this built-in's tool names share.
    fn wire_prefix(&self) -> String;

    /// The roster the running server advertises, or `None` before it has started.
    fn live_definitions(&self) -> Option<Vec<ToolDefinition>>;
}

/// The per-session tool selector: a [`DeferredState`] plus the optional judge gate.
pub struct DeferredSelector {
    state: DeferredState,
    gate: Option<Arc<dyn Gate>>,
    /// §7 stage 1 for the turn-start preload. `None` is the documented fail-open: the preload
    /// then ranks by token overlap instead of cosine.
    embedder: Option<Arc<dyn Embedder>>,
    /// Built-ins whose roster arrives from their server (#315). Checked at the start of every
    /// turn: before the first call each is a no-op, and after it the catalogue grows to what the
    /// running server advertises.
    live_rosters: std::sync::Mutex<Vec<Arc<dyn LiveRoster>>>,
    /// The operator's eager specs and where each came from (#694). Kept as WRITTEN so the
    /// `--debug` witness can name the operator's own spelling; the policy holds the resolved form.
    eager_specs: Vec<EagerSpec>,
}

impl DeferredSelector {
    /// Build the catalogue from the definitions the session advertises.
    ///
    /// The eager core is split off inside [`DeferredState::new`]; every other name is pooled.
    /// Stage 1 starts as token overlap until [`DeferredSelector::with_embedder`] supplies the
    /// semantic ranker — an unconfigured endpoint keeps the coarser instrument, never nothing.
    #[must_use]
    pub fn with_eager(defs: &[ToolDefinition], extra_eager: &[EagerSpec]) -> Self {
        let pool: Vec<DeferredTool> = defs
            .iter()
            .map(|def| DeferredTool::from_parts(&def.name, &def.description, &def.input_schema))
            .collect();
        let mut policy = DeferredPolicy::default();
        for spec in extra_eager {
            // #694: a spec, not a bare name — `mcp__<server>__*` names a family. An exact name
            // (the child's `Brief`, #577) takes the identical path it always did.
            policy.mark_eager(&spec.spec);
        }
        Self {
            state: DeferredState::new(policy, Arc::new(TokenOverlap), pool),
            gate: None,
            embedder: None,
            live_rosters: std::sync::Mutex::new(Vec::new()),
            eager_specs: extra_eager.to_vec(),
        }
    }

    /// Attach a built-in whose roster arrives from its server (#315). See `live_rosters`.
    ///
    /// Exists only where it can be called: both production callers (`turn`, `interactive`) are
    /// behind `live-transport`, and the unit tests attach a stand-in roster. In a default build
    /// this module is still compiled while those callers are not, so an ungated method is dead
    /// code and `-D warnings` reds the build.
    #[cfg(any(test, feature = "live-transport"))]
    pub fn with_live_roster(&self, roster: Arc<dyn LiveRoster>) {
        self.live_rosters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(roster);
    }

    /// Append the connected roster's tools to the pool, skipping names already known.
    ///
    /// This is `add_pool`, not `sync_catalogue`: the latter is retain-only, so passing it one
    /// server's roster would drop every other tool — including the eager core — from later turns.
    pub fn widen_with(&self, definitions: &[ToolDefinition]) -> usize {
        let tools: Vec<DeferredTool> = definitions
            .iter()
            .map(|def| DeferredTool::from_parts(&def.name, &def.description, &def.input_schema))
            .collect();
        self.state.add_pool(tools)
    }

    /// Attach `gate` as the stage-2 selection gate.
    #[must_use]
    fn with_gate(mut self, gate: Option<Arc<dyn Gate>>) -> Self {
        self.gate = gate;
        self
    }

    /// Attach `embedder` as the stage-1 semantic ranker (§7).
    #[must_use]
    fn with_embedder(mut self, embedder: Option<Arc<dyn Embedder>>) -> Self {
        self.embedder = embedder;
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
        // #315: a built-in's roster is only known after its server starts, and the catalogue was
        // built before that. WIDEN it here (a no-op until the first call) — grow, never replace,
        // so a release newer than the shipped manifest can offer its new tools on a later turn.
        //
        // The `Arc`s are cloned OUT of the lock. A `std::sync::MutexGuard` is not `Send`, so if
        // one is still alive at the `.await` below the whole future stops being `Send` and the
        // turn path fails to compile. `drop(guard)` does not help — the async lowering decides
        // from scope — but a temporary drops at the end of this statement, before the await.
        let rosters = self
            .live_rosters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for roster in &rosters {
            if let Some(defs) = roster.live_definitions() {
                let added = self.widen_with(&defs);
                if added > 0 {
                    jack_provider::debug::log(&format!(
                        "jack-squire: widened the deferred catalogue with {added} live tool(s) \
                         under {}",
                        roster.wire_prefix()
                    ));
                }
            }
        }
        let selection = self
            .state
            .preload_gated(key, request, self.embedder.as_deref(), self.gate.as_deref())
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
        jack_provider::debug::log(&preload_line(&out, selection.stubs.len()));
        // #694: which operator-supplied tools this turn actually surfaced as eager. Silent when
        // no eager spec was configured, so an unconfigured session logs exactly what it did
        // before this setting existed.
        if let Some(line) = eager_mcp_line(&self.eager_specs, &out.loaded) {
            jack_provider::debug::log(&line);
        }
        // #680: what the preload COST and what it did. A separate line rather than extra
        // fields on the one above, so the existing shape stays stable for readers and tests
        // that parse it. Absent when the load returned before measuring (degraded, or an
        // empty shortlist), which is itself the signal that nothing was timed.
        if let Some(trace) = self.state.last_trace() {
            jack_provider::debug::log(&preload_trace_line(&trace));
        }
        out
    }

    fn mark_used(&self, name: &str) {
        self.state.mark_used(name);
    }

    fn direct_call_hint(&self, name: &str) -> Option<String> {
        self.state.direct_call_hint(name)
    }

    fn loaded_now(&self) -> Option<std::collections::BTreeSet<String>> {
        Some(self.state.loaded())
    }

    fn end_turn(&self) {
        self.state.end_turn();
    }
}

/// The `--debug` preload line for one turn.
///
/// Split out of [`DeferredSelector::begin_turn`] so the CLAIM it makes is testable as a value:
/// the line is a statement about which definitions the model receives, so the assertion that it
/// agrees with the request must not have to read it back out of a process-global, concurrently
/// written log (#341).
fn preload_line(out: &ToolSelection, stub_count: usize) -> String {
    format!(
        "tool-preload loaded=[{}] stubs={} degraded={}",
        out.loaded.iter().cloned().collect::<Vec<_>>().join(","),
        stub_count,
        out.degraded.as_deref().unwrap_or("-"),
    )
}

/// The `--debug` witness for operator-supplied eager tools (#694), or `None` when there were none.
///
/// Reports what was actually LOADED, not what was requested: a spec naming a tool this build does
/// not carry loads nothing, and a line that echoed the request would claim otherwise. Silence on a
/// turn with no eager specs keeps an unconfigured session's `--debug` output unchanged.
///
/// A pure `String` builder for the same reason as [`preload_line`]: the claim is asserted as a
/// value in the suite rather than by scraping the process-global sink.
fn eager_mcp_line(
    specs: &[EagerSpec],
    loaded: &std::collections::BTreeSet<String>,
) -> Option<String> {
    if specs.is_empty() {
        return None;
    }
    let names: Vec<&str> = loaded
        .iter()
        .map(String::as_str)
        .filter(|name| specs.iter().any(|spec| spec.covers(name)))
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "tool-eager loaded=[{}] specs=[{}]",
        names.join(","),
        specs
            .iter()
            .map(|spec| format!("{}:{}", spec.source, spec.spec))
            .collect::<Vec<_>>()
            .join(","),
    ))
}

/// The `--debug` measurement line for one preload (#680).
///
/// Separate from [`preload_line`] so that line's shape stays stable, and so the numbers are
/// greppable as one record: what the whole load cost, how much of that was the embedder and how
/// much the stage-2 judge, whether the vectors came from cache, and which scorer answered. Kept
/// as a pure `String` builder for the same reason as `preload_line` — the claim is testable
/// without reading a process-global log.
fn preload_trace_line(trace: &LoadTrace) -> String {
    format!(
        "tool-preload-timing total_ms={} embed_ms={} gate_ms={} embed_texts={} \
         cache_hits={} cache_misses={} shortlist={} scorer={}",
        trace.total_ms,
        trace.embed_ms,
        trace.gate_ms,
        trace.embed_texts,
        trace.cache_hits,
        trace.cache_misses,
        trace.shortlist,
        trace.scorer,
    )
}

/// Register the `find_tools` loader over `defs` and return the selector that drives it.
///
/// One call site per launch path, so `--dump-tools`, the `-p` turn, and the interactive turn
/// all advertise the loader from the same construction (the #216 rule).
#[must_use]
pub fn arm(set: &mut ToolSet, defs: &[ToolDefinition]) -> Arc<DeferredSelector> {
    arm_with_embedder(
        set,
        defs,
        judge_gate_from_env(),
        embedder_from_env(),
        &env_eager_specs(),
    )
}

/// #443: the same wiring over the **session's shared judge**, so the deferred stage-2 gate holds the
/// same transport — and the same Hunch child — as every other judge site in the session.
///
/// `config_eager` is the run's own `mcpServers[].eager` declarations (#694), already reduced to
/// specs like `mcp__<server>__*`. It is APPENDED to [`env_eager_specs`]: the config says what a
/// server's operator intended for that server, the environment variable is the escape hatch for a
/// server whose config cannot be edited. Neither can unmake the other.
///
/// Gated with the live launches: a default build has no `turn`/`interactive` to call it, and an
/// unused `pub fn` in a binary crate is a dead-code error.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn arm_shared(
    set: &mut ToolSet,
    defs: &[ToolDefinition],
    judge: Arc<dyn JudgeTransport>,
    config_eager: &[String],
) -> Arc<DeferredSelector> {
    let mut specs = env_eager_specs();
    specs.extend(config_eager.iter().cloned().map(|spec| EagerSpec {
        spec,
        source: EAGER_SOURCE_CONFIG,
    }));
    arm_with_embedder(
        set,
        defs,
        Some(Arc::new(JudgeGate { transport: judge })),
        embedder_from_env(),
        &specs,
    )
}

/// #577: arm a **spawned child's** selector, forcing the report contract (`Brief`) to be eager on
/// that child's surface.
///
/// A child's report is part of the handoff, so the tool that produces it must be callable on the
/// child's FIRST request. `DeferredState::new` pools every name the policy does not mark eager and
/// then filters the request by `loaded`, so a pooled `Brief` would be advertised as a stub and the
/// child's first call would be refused with a "load it and retry" hint. It is NOT added to the
/// global `EAGER_CORE`: that set is the lead's surface and is pinned against the recorded capture.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn arm_child(
    set: &mut ToolSet,
    defs: &[ToolDefinition],
    judge: Option<Arc<dyn JudgeTransport>>,
) -> Arc<DeferredSelector> {
    let extra = [EagerSpec {
        spec: jack_tools::BRIEF_TOOL_NAME.to_string(),
        source: EAGER_SOURCE_BUILTIN,
    }];
    match judge {
        Some(judge) => arm_with_embedder(
            set,
            defs,
            Some(Arc::new(JudgeGate { transport: judge })),
            embedder_from_env(),
            &extra,
        ),
        None => arm_with_embedder(
            set,
            defs,
            judge_gate_from_env(),
            embedder_from_env(),
            &extra,
        ),
    }
}

/// The same wiring with an injected gate — the seam the unit tests drive without a judge.
///
/// The gate is shared: §7's two-stage selection applies to BOTH the turn-start preload and the
/// model's own `find_tools` call, so the loader must not be left with token overlap alone.
///
/// Stage 1 is deliberately left as token overlap here. A test asserts a specific advertised set,
/// and reading `JACK_EMBED_URL` from the test process would make that assertion depend on the
/// developer's environment — the production paths ([`arm`], [`arm_shared`]) attach the embedder.
///
/// `#[cfg(test)]`: since [`arm`] and [`arm_shared`] took the embedder, every non-test caller goes
/// through [`arm_with_embedder`], so this wrapper exists only for the suite.
#[cfg(test)]
#[must_use]
fn arm_with(
    set: &mut ToolSet,
    defs: &[ToolDefinition],
    gate: Option<Arc<dyn Gate>>,
) -> Arc<DeferredSelector> {
    arm_with_embedder(set, defs, gate, None, &[])
}

/// The same wiring with the stage-1 ranker injected too — the seam the tests drive to prove the
/// semantic shortlist runs on the preload path, which is the path an unconfigured endpoint cannot
/// exercise.
#[must_use]
fn arm_with_embedder(
    set: &mut ToolSet,
    defs: &[ToolDefinition],
    gate: Option<Arc<dyn Gate>>,
    embedder: Option<Arc<dyn Embedder>>,
    extra_eager: &[EagerSpec],
) -> Arc<DeferredSelector> {
    let selector = Arc::new(
        DeferredSelector::with_eager(defs, extra_eager)
            .with_gate(gate.clone())
            .with_embedder(embedder.clone()),
    );
    let mut loader = FindTools::new(selector.state());
    if let Some(gate) = gate {
        loader = loader.with_gate(gate);
    }
    if let Some(embedder) = embedder {
        loader = loader.with_embedder(embedder);
    }
    set.register(Arc::new(loader));
    selector
}

/// The stage-1 semantic ranker, if an embedding endpoint is configured.
///
/// `JACK_EMBED_URL` + `JACK_EMBED_MODEL` unset is the documented "no embedding tier" state, and
/// the preload then ranks by token overlap — the coarser instrument, never nothing.
fn embedder_from_env() -> Option<Arc<dyn Embedder>> {
    let cfg = jack_dynmem::embed_config()?;
    Some(Arc::new(EmbedEndpoint { cfg }))
}

/// The §7 stage-1 ranker over the dynmem embedding client.
struct EmbedEndpoint {
    cfg: jack_dynmem::EmbedConfig,
}

#[async_trait]
impl Embedder for EmbedEndpoint {
    async fn embed(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        jack_dynmem::embed_texts(texts, &self.cfg).await
    }
}

/// Re-sync the loaded set with the catalogue the launch actually advertises (#341).
///
/// `arm` splits the eager core off from `defs` and then `FindTools` registers itself, so at arm
/// time the catalogue is still missing the loader and may name eager tools this build does not
/// compile (a default build has no `Grep`). Every caller re-advertises right after arming — that
/// final list is what the request carries, so it is what `loaded` must be measured against.
pub fn sync_catalogue(selector: &DeferredSelector, defs: &[ToolDefinition]) {
    let offered = defs.iter().map(|def| def.name.clone()).collect();
    selector.state().sync_catalogue(&offered);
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
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use jack_core::{ToolOutput, ToolRunner};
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

    /// The one debug sink for this test binary.
    ///
    /// `debug::install` is process-wide and first-wins, so two tests each installing their own
    /// sink makes whichever runs second see nothing. The tests that read the `--debug` lines
    /// share this sink and select their own lines by shape.
    fn debug_sink() -> Arc<CaptureSink> {
        static SINK: std::sync::OnceLock<Arc<CaptureSink>> = std::sync::OnceLock::new();
        SINK.get_or_init(|| {
            let sink = Arc::new(CaptureSink::default());
            assert!(
                jack_provider::debug::install(sink.clone()),
                "the test binary installs the debug sink once"
            );
            sink
        })
        .clone()
    }

    /// A snapshot of every `--debug` line this test binary has captured so far.
    ///
    /// Exposed for the other `jack-cli` test modules that assert a new debug line: the sink is
    /// process-wide and first-wins, so they read this one rather than installing their own.
    ///
    /// Gated with `live-transport` because `adopt_probe`, its only caller, is: a default-feature
    /// build compiles neither, so the helper would read as dead code under `-D warnings`.
    #[cfg(feature = "live-transport")]
    pub(crate) fn captured_lines() -> Vec<String> {
        debug_sink()
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Write a witness line to fd 2 DIRECTLY: libtest captures the Rust print macros and hides
    /// them for a PASSING test, so a witness printed with `println!` would never reach the CI
    /// trace. Same discipline as `witness()` in `jack-core`'s agent tests (#295 U3); fd 2
    /// belongs to the harness, so it is `ManuallyDrop` — we write to it, we never close it.
    #[cfg(unix)]
    fn witness(line: &str) {
        use std::io::Write as _;
        use std::os::unix::io::FromRawFd as _;
        let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
        // One `write_all`: fd 2 is unbuffered, so `writeln!` is TWO syscalls and libtest's harness
        // can land between them (#623). Payload and newline must go out as ONE write.
        let _ = fd2.write_all(format!("{line}\n").as_bytes());
    }

    /// Windows has no `FromRawFd`; [`std::io::stderr`] hands back the console handle itself, which
    /// the libtest print capture does not intercept, so the witness still reaches the trace.
    #[cfg(windows)]
    fn witness(line: &str) {
        use std::io::Write as _;
        let mut err = std::io::stderr();
        let _ = err.write_all(format!("{line}\n").as_bytes());
        let _ = err.flush();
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
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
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

    /// **#885 acceptance, visibility half** — a re-offered tool must reach the REQUEST.
    ///
    /// Registering a readmitted name makes it dispatchable; it does not make it visible. The
    /// launch builds its catalogue AFTER the withhold (`interactive.rs:1706` then `:1990`), so a
    /// withheld `sage_*` is in neither the pool nor the loaded set, and `agent.run` filters the
    /// advertised list by the loaded set — registered alone, the rebuilt list is filtered straight
    /// back out and the tool stays invisible, which is #680's defect in reverse. `widen_with` is
    /// what puts it back: it goes through `add_pool`, which records an eager-prefix (`sage_`)
    /// name as loaded rather than as a stub. Both sides are pinned here.
    #[tokio::test]
    async fn a_readmitted_tool_is_visible_to_the_request_only_once_widened() {
        let readmitted = ToolDefinition {
            name: "sage_recall".to_string(),
            description: "Recall memories from SAGE.".to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        // The catalogue as the launch built it: the withheld name is absent.
        let mut set = tool_set();
        let selector = arm_with(&mut set, &defs(), None);

        // Dispatch alone is not enough — this is the defect the note found.
        let unprepared = selector.begin_turn(1, "summarize the weather").await;
        assert!(
            !unprepared.is_loaded("sage_recall"),
            "a name nothing widened is not advertised, however it is registered"
        );

        // With the widen, the name is loaded from the next turn on, which is what puts it in the
        // request's tool list (`agent.run` filters by exactly this set).
        selector.widen_with(&[readmitted]);
        let prepared = selector.begin_turn(2, "summarize the weather").await;
        assert!(
            prepared.is_loaded("sage_recall"),
            "a widened re-offer reaches the request: {:?}",
            prepared.loaded
        );
    }

    #[tokio::test]
    async fn the_debug_line_names_only_the_eager_core_plus_loaded_tools() {
        let sink = debug_sink();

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

    /// The real session-shaped pool for the N3 witness: the eager core the CLI always sends,
    /// plus one tool per topic the scripted session visits.
    fn session_defs() -> Vec<ToolDefinition> {
        let def = |name: &str, description: &str| ToolDefinition {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        vec![
            def("Bash", "Run a shell command."),
            def("Read", "Read a file from disk."),
            def("Edit", "Edit a file in place."),
            def("Write", "Write a file to disk."),
            def(FIND_TOOLS, "Load deferred tools by keyword."),
            def(
                "WebFetch",
                "Fetch a web page and answer a question about it.",
            ),
            def("WebSearch", "Search the web and return results."),
            // #341: eager — carried in the catalogue so the split sees it, but never pooled.
            def("SendMessage", "Send a message to a teammate's session."),
            def("chart_draw", "Draw a bar chart from a spreadsheet."),
        ]
    }

    /// #310 / N3: ONE selector through a scripted session — edit -> web lookup -> messaging ->
    /// chart — with the `--debug` line showing the advertised set change turn by turn and the
    /// eager core present on every turn.
    ///
    /// This is a session at the selector seam, not two single-turn selectors: the load state
    /// and the idle age carry across the scripted turns exactly as they do under the turn loop.
    ///
    /// #341 moved `SendMessage` from the pool into the eager core, so the messaging turn no longer
    /// "joins" it — it is present on every turn. The topic-loaded half of the witness is
    /// `chart_draw` (pooled, and disconnected from every other topic), which keeps this test
    /// measuring the SESSION's behaviour rather than one tool's eager flag.
    #[tokio::test]
    async fn a_scripted_session_advertises_only_the_relevant_tools_turn_by_turn() {
        let sink = debug_sink();
        let mark = sink
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();

        let mut set = ToolSet::new();
        let selector = arm_with(&mut set, &session_defs(), None);
        let eager = ["Bash", "Read", "Edit", "Write", FIND_TOOLS, "SendMessage"];
        let assert_turn = |sel: &ToolSelection, present: &[&str], absent: &[&str], what: &str| {
            for name in present {
                assert!(
                    sel.is_loaded(name),
                    "{what}: `{name}` must be advertised: {:?}",
                    sel.loaded
                );
            }
            for name in absent {
                assert!(
                    !sel.is_loaded(name),
                    "{what}: `{name}` must not be advertised: {:?}",
                    sel.loaded
                );
            }
        };

        // Turn 1 — edit a file. The eager core is advertised; none of the topic tools are.
        let edit = selector
            .begin_turn(1, "edit src/main.rs fix failing test")
            .await;
        assert_turn(
            &edit,
            &eager,
            &["WebFetch", "WebSearch", "chart_draw"],
            "the edit turn",
        );
        selector.end_turn();

        // Turn 2 — look something up. The web tools join, messaging does not.
        let lookup = selector
            .begin_turn(2, "search web rust release notes")
            .await;
        assert_turn(&lookup, &eager, &["chart_draw"], "the lookup turn");
        assert!(
            lookup.is_loaded("WebFetch") && lookup.is_loaded("WebSearch"),
            "the lookup turn advertises both web tools: {:?}",
            lookup.loaded
        );
        selector.end_turn();

        // Two neutral turns age the lookup tools past the 3-turn idle policy, so they are gone
        // by the messaging turn. This is what makes the advertised set a property of the
        // SESSION rather than of the last request alone.
        for key in [3, 4] {
            // Function words would score (`TokenOverlap` has no stopword list), so the sweep
            // requests are token-neutral: neither description shares a token or a prefix.
            let neutral = selector.begin_turn(key, "queue job").await;
            assert_turn(&neutral, &eager, &[], "a neutral turn");
            selector.end_turn();
        }

        // Turn 5 — message a teammate. The messaging tool joins; the aged lookup tools do not
        // leak into it.
        let message = selector.begin_turn(5, "send message teammate alice").await;
        assert_turn(
            &message,
            &eager,
            &["WebFetch", "WebSearch"],
            "the messaging turn",
        );
        assert!(
            message.is_loaded("SendMessage"),
            "the messaging turn advertises SendMessage without a load round: {:?}",
            message.loaded
        );
        selector.end_turn();

        // Turn 6 — ask for a chart. The pooled chart tool joins.
        let chart = selector.begin_turn(6, "draw a bar chart spreadsheet").await;
        assert_turn(&chart, &eager, &["WebFetch", "WebSearch"], "the chart turn");
        assert!(
            chart.is_loaded("chart_draw"),
            "a pooled tool still loads by topic: {:?}",
            chart.loaded
        );
        selector.end_turn();

        // The `--debug` witness, selected by shape. The sink is PROCESS-GLOBAL and this binary's
        // tests `begin_turn` concurrently, so the lines here interleave with other tests' — only
        // presence is assertable, never order. The `chart_draw` lines are this test's alone (its
        // own fixture), so those two are checked exactly.
        let lines = sink
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mine = lines.get(mark.min(lines.len())..).unwrap_or_default();
        let preload = |predicate: &dyn Fn(&str) -> bool| -> bool {
            mine.iter()
                .any(|line| line.starts_with("tool-preload ") && predicate(line))
        };
        // Turn 2 (lookup): both web tools, and never the chart tool.
        assert!(
            preload(&|line: &str| {
                line.contains("stubs=1")
                    && line.contains("WebSearch")
                    && !line.contains("chart_draw")
            }),
            "the lookup turn's line is missing: {mine:#?}"
        );
        // Turn 6 (chart): the pooled chart tool, and NOT the aged-out web tools.
        assert!(
            preload(&|line: &str| {
                line.contains("stubs=2")
                    && line.contains("chart_draw")
                    && !line.contains("WebSearch")
            }),
            "the chart turn's line is missing: {mine:#?}"
        );
        // #341: on the line this test owns, the messaging tool is present WITHOUT a load round —
        // that is the eager claim, and it costs no ordering assumption about the shared sink.
        assert!(
            preload(&|line: &str| line.contains("chart_draw") && line.contains("SendMessage")),
            "the chart turn advertises SendMessage without loading it (#341): {mine:#?}"
        );
        witness(
            "WITNESS #310-N3 session=edit,lookup,neutral,neutral,message,chart turns=6 \
             edit=core-only lookup=WebFetch,WebSearch message=SendMessage-eager \
             chart=chart_draw eager_core=always",
        );
    }

    /// #341 done-when (b): the `--debug` preload claim is checked AGAINST THE REQUEST, not against
    /// itself. `loaded=[…]` is a claim about which definitions the model receives, so the oracle
    /// here is the filtered request list the turn would send — computed from the selection the
    /// same way `jack-core`'s turn seam does it.
    ///
    /// The claim is asserted as a VALUE ([`preload_line`]) rather than by scraping the debug sink.
    /// The sink is process-global and this binary's tests run concurrently, so a scraped line is
    /// whichever turn wrote last — reading one back answers a different question than the one
    /// asked. The formatting is the only thing the split forgoes, and it is pinned exactly below.
    ///
    /// The pre-fix hazard this excludes: `DeferredState::new` seeded `loaded` from
    /// `policy.eager`, and `EAGER_CORE` names `Grep` unconditionally. A default build (no
    /// `grep-tool`) therefore printed `loaded=[…,Grep,…]` while the request carried no `Grep` at
    /// all — a debug line describing a surface the model never saw.
    #[tokio::test]
    async fn the_debug_claim_names_exactly_the_tools_the_request_carries() {
        // The catalogue a DEFAULT build advertises. `defs()` has no `Grep` — the name
        // `EAGER_CORE` lists unconditionally and a build without `grep-tool` never registers,
        // which is precisely the case the old `loaded = policy.eager` seeding got wrong.
        let catalogue = defs();
        let mut set = tool_set();
        let selector = arm_with(&mut set, &catalogue, None);
        // The re-advertise + sync every launch path performs after arming.
        let final_catalogue = defs();
        sync_catalogue(&selector, &final_catalogue);

        let sel = selector.begin_turn(1, "summarize the weather").await;

        // The oracle: what the request carries, derived from the selection exactly as the turn
        // seam derives it (`jack-core`'s `agent.rs` filters `self.tools` by `sel.is_loaded`).
        let request: Vec<&str> = final_catalogue
            .iter()
            .filter(|def| sel.is_loaded(&def.name))
            .map(|def| def.name.as_str())
            .collect();
        assert!(
            !request.contains(&"Grep"),
            "precondition: this build has no Grep, so the request cannot carry it: {request:?}"
        );
        assert!(
            request.contains(&"Bash"),
            "precondition: something is advertised, so the comparison is not vacuously empty: \
             {request:?}"
        );

        // The claim, as the exact string the debug sink would receive.
        let line = preload_line(&sel, 1);
        let start = line.find("loaded=[").expect("the line carries loaded=[") + "loaded=[".len();
        let end = line[start..].find(']').expect("loaded=[ is closed") + start;
        let claimed: BTreeSet<String> = line[start..end]
            .split(',')
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        let carried: BTreeSet<String> = request.iter().map(|name| (*name).to_string()).collect();
        assert_eq!(
            claimed, carried,
            "#341: the --debug line claims a preloaded set the request does not carry. \
             line={line:?} carried={carried:?}"
        );
        // The whole line's shape, so the split above did not quietly drop a field the sink shows.
        assert!(
            line.starts_with("tool-preload loaded=[") && line.ends_with("stubs=1 degraded=-"),
            "the preload line's shape changed: {line:?}"
        );
    }

    /// #680: the timing line is its own record, and it does NOT masquerade as the preload line.
    ///
    /// The two are adjacent in the log, so a reader that greps `tool-preload ` must still find
    /// only the claim line: the measurement starts `tool-preload-timing`, which shares the
    /// prefix up to `-` and not the space.
    #[test]
    fn the_timing_line_is_a_separate_greppable_record() {
        let trace = LoadTrace {
            embed_ms: 12,
            embed_texts: 5,
            cache_hits: 3,
            cache_misses: 4,
            shortlist: 2,
            scorer: "semantic",
            gate_ms: 7,
            total_ms: 19,
        };
        let line = preload_trace_line(&trace);
        assert_eq!(
            line,
            "tool-preload-timing total_ms=19 embed_ms=12 gate_ms=7 embed_texts=5 \
             cache_hits=3 cache_misses=4 shortlist=2 scorer=semantic",
            "every measurement is named, so the next run can read them without guessing"
        );
        assert!(
            !line.starts_with("tool-preload "),
            "the timing line must not be picked up by readers of the claim line: {line:?}"
        );
    }

    /// The positive control for the sync: WITHOUT it, this exact catalogue claims `Grep` — the
    /// eager name the build does not offer. So the test above measures the sync, not the fixture.
    #[tokio::test]
    async fn without_a_sync_the_eager_name_the_build_lacks_is_claimed() {
        let catalogue = defs();
        let mut set = tool_set();
        let selector = arm_with(&mut set, &catalogue, None);
        // No `sync_catalogue` call — the pre-#341 launch path.
        let sel = selector.begin_turn(1, "summarize the weather").await;
        assert!(
            sel.is_loaded("Grep"),
            "precondition: the eager split alone claims Grep, which this catalogue never offers — \
             this is the defect #341 fixes: {:?}",
            sel.loaded
        );
    }

    /// Counterpart of the test above: WITH the sync, the same catalogue claims no `Grep` (#341).
    #[tokio::test]
    async fn the_sync_retracts_the_eager_name_the_build_lacks() {
        let catalogue = defs();
        let mut set = tool_set();
        let selector = arm_with(&mut set, &catalogue, None);
        sync_catalogue(&selector, &catalogue);
        let sel = selector.begin_turn(1, "summarize the weather").await;
        assert!(
            !sel.is_loaded("Grep"),
            "the sync must retract a name the catalogue does not offer: {:?}",
            sel.loaded
        );
        assert!(
            sel.is_loaded("Bash"),
            "and must keep the eager names it DOES offer: {:?}",
            sel.loaded
        );
    }

    /// #348: `arm` registers `find_tools` AFTER the launch removal ran, so the flag is silently
    /// undone unless the caller re-applies it. This pins both halves: the hazard is real (the set
    /// carries the loader right after arming) and the re-apply removes it from set and request.
    #[test]
    fn a_removed_find_tools_is_reapplied_after_arming() {
        let mut set = jack_tools::default_set_with_history(None);
        let removed: BTreeSet<String> = ["find_tools".to_string()].into_iter().collect();
        let mut catalogue = crate::surface::advertised_tool_definitions(&set, &removed);
        let _selector = arm_with(&mut set, &catalogue, None);
        assert!(
            set.get("find_tools").is_some(),
            "fail-before witness: arming re-registers the removed loader"
        );
        set.disallow(&removed);
        catalogue = crate::surface::advertised_tool_definitions(&set, &removed);
        assert!(
            !catalogue.iter().any(|def| def.name == "find_tools"),
            "the removal survives the arming re-registration"
        );
        assert!(set.get("find_tools").is_none());
    }

    /// #310 / D3: the bytes the model is prompted with are the eager core plus exactly the
    /// tools loaded this turn — never a pooled tool's full description before it is loaded.
    #[tokio::test]
    async fn the_advertised_prompt_is_the_eager_core_plus_only_the_loaded_tools() {
        let mut set = jack_tools::default_set_with_history(None);
        let catalogue_before_arm =
            crate::surface::advertised_tool_definitions(&set, &BTreeSet::new());
        let selector = arm_with(&mut set, &catalogue_before_arm, None);
        // The same re-advertise `turn::prepare` does after arming, so `find_tools` is on the
        // list the request actually carries.
        let catalogue = crate::surface::advertised_tool_definitions(&set, &BTreeSet::new());
        let eager: BTreeSet<&str> = jack_tools::EAGER_CORE.iter().copied().collect();

        let bytes = |defs: &[&ToolDefinition]| -> usize {
            let body: usize = defs
                .iter()
                .map(|def| {
                    serde_json::to_string(def)
                        .expect("a tool definition serializes")
                        .len()
                })
                .sum();
            body + defs.len().saturating_sub(1) + 2
        };

        let full: Vec<&ToolDefinition> = catalogue.iter().collect();
        let full_bytes = bytes(&full);
        let webfetch = catalogue
            .iter()
            .find(|def| def.name == "WebFetch")
            .expect("WebFetch is in the default surface");
        assert!(
            !eager.contains("WebFetch"),
            "the size bound is about a POOLED tool; WebFetch must not be eager"
        );
        let webfetch_bytes = serde_json::to_string(webfetch)
            .expect("a tool definition serializes")
            .len();

        // Turn 1 asks about none of the pooled tools: the prompt is the eager core alone.
        // (`zzz qqq` is token-neutral even against the captured prose descriptions.)
        let first = selector.begin_turn(1, "zzz qqq").await;
        let first_defs: Vec<&ToolDefinition> = catalogue
            .iter()
            .filter(|def| first.is_loaded(&def.name))
            .collect();
        assert!(
            first_defs
                .iter()
                .all(|def| eager.contains(def.name.as_str())),
            "only eager definitions are advertised before a load: {:?}",
            first_defs.iter().map(|def| &def.name).collect::<Vec<_>>()
        );
        assert!(!first.is_loaded("WebFetch"), "no pooled tool yet");
        let eager_bytes = bytes(&first_defs);
        assert!(
            full_bytes > eager_bytes,
            "the deferred catalogue keeps its pooled descriptions out of the prompt"
        );
        selector.end_turn();

        // Turn 2 asks for the pooled tool by topic: its full description joins, and the
        // arithmetic is byte-exact — one definition added, nothing else. The request names a
        // token unique to WebFetch's text (`Confluence`): a second pooled tool exists now
        // (#316's WebSearch, whose guidance says "markdown"), so a word shared by both would
        // load two definitions and the "exactly one joins" premise would no longer hold.
        let second = selector.begin_turn(2, "confluence").await;
        assert!(second.is_loaded("WebFetch"), "{:?}", second.loaded);
        let second_defs: Vec<&ToolDefinition> = catalogue
            .iter()
            .filter(|def| second.is_loaded(&def.name))
            .collect();
        assert_eq!(
            second_defs.len(),
            first_defs.len() + 1,
            "exactly one definition joins the prompt"
        );
        let loaded_bytes = bytes(&second_defs);
        // A JSON array of `n` elements is `[` + the elements joined by commas + `]`: adding one
        // element adds its bytes AND one comma. The brackets are unchanged, so the delta is
        // `webfetch_bytes + 1`, never `webfetch_bytes - 1`.
        assert_eq!(
            loaded_bytes,
            eager_bytes + webfetch_bytes + 1,
            "the prompt is byte-exactly the eager core plus the loaded tool"
        );
        witness(&format!(
            "WITNESS #310-D3 eager_bytes={eager_bytes} full_catalogue_bytes={full_bytes} \
             after_load_bytes={loaded_bytes} deferred_bytes_kept_out={}",
            full_bytes - eager_bytes
        ));
    }

    /// Runs every tool through the session's own [`ToolSet`], so `find_tools` is the real loader
    /// and a deferred tool really executes — not a recorded name.
    struct SetRunner {
        set: Arc<ToolSet>,
        calls: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait]
    impl ToolRunner for SetRunner {
        async fn run(&self, _call_id: &str, tool: &str, input: &serde_json::Value) -> ToolOutput {
            let Some(registered) = self.set.get(tool) else {
                return ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content: format!("no such tool: {tool}"),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                    outcome: None,
                };
            };
            let output = match registered.call(input.clone(), &ctx()).await {
                Outcome::Ok { content, .. } => ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content,
                    blocks: None,
                    transcript: None,
                    is_error: false,
                    outcome: None,
                },
                Outcome::Error { message, .. } => ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content: message,
                    blocks: None,
                    transcript: None,
                    is_error: true,
                    outcome: None,
                },
                other => ToolOutput {
                    harness_authored: false,
                    floor_refused: false,
                    guard_refused: false,
                    refusal: None,
                    content: format!("{other:?}"),
                    blocks: None,
                    transcript: None,
                    is_error: true,
                    outcome: None,
                },
            };
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((tool.to_string(), output.content.clone()));
            output
        }
    }

    /// #310 / D2: a fake provider drives a REAL turn through `Agent::run_with`. The stub is
    /// advertised, the model calls `find_tools`, and on the next turn of the same session the
    /// loaded tool is advertised and its call executes through the session's own runner.
    ///
    /// Note 15777 recorded the path unreachable from the plain CLI surface; this is the
    /// core-harness attempt that note scoped out, and it reaches the path.
    #[tokio::test]
    async fn a_real_turn_loads_the_stub_and_the_next_turn_calls_it() {
        use jack_core::testing::{SharedStub, StubProvider};
        use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

        let mut set = tool_set();
        let selector = arm_with(&mut set, &defs(), None);
        let set = Arc::new(set);
        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                // Turn 1, model call 1: the loader is advertised, so the model asks it.
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "c1".into(),
                        name: Some(FIND_TOOLS.into()),
                        arguments_json: r#"{"query":"merge pdf files"}"#.into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                // Turn 1, model call 2: the loader's answer closes the turn.
                .with_script(vec![
                    Event::TextDelta {
                        text: "loaded".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    },
                ])
                // Turn 2, model call 1: the tool is advertised now, so the model calls it.
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "c2".into(),
                        name: Some("pdf_merge".into()),
                        arguments_json: r#"{"files":[]}"#.into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                .with_script(vec![
                    Event::TextDelta {
                        text: "merged".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    },
                ]),
        );
        let agent = jack_core::Agent::new(
            Box::new(provider.clone()),
            jack_core::AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_tools(
            defs(),
            Box::new(SetRunner {
                set,
                calls: calls.clone(),
            }),
        )
        .with_tool_selector(selector);

        let user = |text: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Legacy,
        };

        let first = agent
            .run(vec![user("look at the attachment")])
            .await
            .expect("turn 1 runs");
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "turn 1 makes two model calls");
        let turn1: Vec<&str> = requests[0]
            .tools
            .iter()
            .map(|def| def.name.as_str())
            .collect();
        assert!(
            turn1.contains(&FIND_TOOLS),
            "the loader is advertised: {turn1:?}"
        );
        assert!(
            !turn1.contains(&"pdf_merge"),
            "the deferred tool is a stub, not a definition: {turn1:?}"
        );

        // A second user turn over the same session history, the way the CLI drives it: the
        // loaded set persists, and the new request text shares no token with the pooled tool.
        let mut history = first.messages;
        history.push(user("go ahead"));
        let second = agent
            .run(history)
            .await
            .expect("turn 2 runs in the same session");
        let requests = provider.requests();
        assert_eq!(requests.len(), 4, "turn 2 makes two model calls");
        let turn2: Vec<&str> = requests[2]
            .tools
            .iter()
            .map(|def| def.name.as_str())
            .collect();
        assert!(
            turn2.contains(&"pdf_merge"),
            "the loaded tool joins the next turn's request: {turn2:?}"
        );

        let calls = calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            calls
                .iter()
                .any(|(tool, content)| tool == FIND_TOOLS && content.contains("pdf_merge")),
            "the real loader ran and advertised the tool: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|(tool, content)| tool == "pdf_merge" && content == "merged"),
            "the loaded tool executed through the session runner: {calls:?}"
        );
        drop(calls);

        // The execution's result is in the committed transcript, not just the runner's log.
        let ran = second.messages.iter().any(|message| {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text } if text == "merged"))
        });
        assert!(
            ran,
            "the deferred call's turn completed: {:?}",
            second.messages
        );
        witness(
            "WITNESS #310-D2 provider=stub turn1_tools=find_tools turn2_tools=pdf_merge \
             loader_ran=true deferred_call_executed=true",
        );
    }

    /// #392: the bug was MID-TURN, and the production wiring is exactly where it lived — the
    /// stale-set read was in core, but what core re-reads is this selector. A test that drives a
    /// stub selector proves the core seam and not the fix, so this drives the REAL
    /// [`DeferredSelector`] (whose `loaded_now` reads [`DeferredState::loaded`]) through a real
    /// turn over the real `find_tools` loader.
    ///
    /// One turn, three model calls: step 1 loads `pdf_merge`, step 2 calls it. Before the fix the
    /// call is refused against the turn-start snapshot — the runner never sees `pdf_merge`, and
    /// the second request advertises no schema for it. After the fix both follow the load.
    #[tokio::test]
    async fn a_deferred_tool_loaded_mid_turn_is_callable_on_the_next_step() {
        use jack_core::testing::{SharedStub, StubProvider};
        use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

        let mut set = tool_set();
        let selector = arm_with(&mut set, &defs(), None);
        let set = Arc::new(set);
        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                // Step 1: the model loads the deferred tool by keyword.
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "m1".into(),
                        name: Some(FIND_TOOLS.into()),
                        arguments_json: r#"{"query":"merge pdf files"}"#.into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                // Step 2: the SAME turn calls the tool it just loaded — this is #392.
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "m2".into(),
                        name: Some("pdf_merge".into()),
                        arguments_json: r#"{"files":[]}"#.into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                // Step 3: the call completed, so the turn closes on its own text.
                .with_script(vec![
                    Event::TextDelta {
                        text: "merged".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    },
                ]),
        );
        let agent = jack_core::Agent::new(
            Box::new(provider.clone()),
            jack_core::AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_tools(
            defs(),
            Box::new(SetRunner {
                set,
                calls: calls.clone(),
            }),
        )
        .with_tool_selector(selector);

        let user = |text: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Legacy,
        };

        // The request shares no token with the pooled tool when the turn STARTS, so only the
        // mid-turn load can explain `pdf_merge` becoming advertised.
        let turn = agent
            .run(vec![user("look at the attachment")])
            .await
            .expect("the turn runs");
        let requests = provider.requests();
        assert_eq!(requests.len(), 3, "one turn, three model calls");
        let names = |i: usize| -> Vec<String> {
            requests[i]
                .tools
                .iter()
                .map(|def| def.name.clone())
                .collect()
        };
        assert!(
            !names(0).iter().any(|name| name == "pdf_merge"),
            "the deferred tool starts as a stub, not a definition: {:?}",
            names(0)
        );
        assert!(
            names(1).iter().any(|name| name == "pdf_merge"),
            "the schema reaches the next request of the SAME turn: {:?}",
            names(1)
        );

        let calls = calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            calls
                .iter()
                .any(|(tool, content)| tool == FIND_TOOLS && content.contains("pdf_merge")),
            "the real loader loaded the tool: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|(tool, content)| tool == "pdf_merge" && content == "merged"),
            "the tool loaded mid-turn executed on the next step instead of being refused: {calls:?}"
        );
        drop(calls);

        let ran = turn.messages.iter().any(|message| {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text } if text == "merged"))
        });
        assert!(
            ran,
            "the deferred call completed inside the same turn: {:?}",
            turn.messages
        );
        witness(
            "WITNESS #392 selector=DeferredSelector provider=stub turn=1 step1=find_tools \
             step2=pdf_merge executed=true schema_on_next_request=true",
        );
    }

    /// A stage-1 ranker that can answer where token overlap cannot: the query and `pdf_merge` are
    /// embedded along the same direction, so cosine ranks the tool relevant even though the
    /// request shares no word with its description.
    struct DirectionEmbedder;

    #[async_trait]
    impl Embedder for DirectionEmbedder {
        async fn embed(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
            Some(
                texts
                    .iter()
                    .map(|text| {
                        // `semantic_rank` embeds the query first and then `name: summary` per
                        // pooled tool, so the query is the one text carrying no `: `.
                        if text.contains("pdf_merge") || !text.contains(": ") {
                            vec![1.0, 0.0]
                        } else {
                            vec![0.0, 1.0]
                        }
                    })
                    .collect(),
            )
        }
    }

    /// §7 stage 1 (#305): the turn-start preload selects by embedding cosine, not only by shared
    /// tokens.
    ///
    /// The control is the point of the test. `arm_with` is the no-embedder seam, so the SAME
    /// request against the SAME catalogue loads nothing — `zzz qqq` shares no token with any
    /// pooled description, and `TokenOverlap` therefore has no signal. Only the embedder can
    /// load `pdf_merge` here, which makes the assertion a measurement of stage 1 rather than of
    /// the query happening to match.
    #[tokio::test]
    async fn the_turn_start_preload_ranks_by_the_embedder_not_only_by_tokens() {
        let mut semantic = tool_set();
        let embedder: Arc<dyn Embedder> = Arc::new(DirectionEmbedder);
        let ranked = arm_with_embedder(&mut semantic, &defs(), None, Some(embedder), &[]);
        let semantic_turn = ranked.begin_turn(1, "zzz qqq").await;
        assert!(
            semantic_turn.is_loaded("pdf_merge"),
            "the embedder ranks pdf_merge relevant on the preload path: {:?}",
            semantic_turn.loaded
        );

        let mut lexical = tool_set();
        let token_only = arm_with(&mut lexical, &defs(), None);
        let lexical_turn = token_only.begin_turn(1, "zzz qqq").await;
        assert!(
            !lexical_turn.is_loaded("pdf_merge"),
            "control: token overlap alone finds nothing in this request: {:?}",
            lexical_turn.loaded
        );
        witness(
            "WITNESS #305 preload=stage1 embedder=stub loaded_pdf_merge=true \
             control_token_overlap_loaded_pdf_merge=false",
        );
    }
}

#[cfg(test)]
mod live_roster_tests {
    use super::*;
    use jack_provider::ToolDefinition;
    use std::collections::BTreeSet;

    fn def(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: format!("{name} does a thing"),
            input_schema: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    /// #315: the refresh must GROW the catalogue. This is the regression that a retain-only
    /// `sync_catalogue` caused: passing it one server's roster dropped every other tool —
    /// including the eager core — so later turns advertised no Bash/Read/Edit at all.
    #[tokio::test]
    async fn widening_adds_tools_and_drops_nothing() {
        let base = vec![
            def("Bash"),
            def("Read"),
            def("mcp__squire__select_platform"),
        ];
        let selector = DeferredSelector::with_eager(&base, &[]);
        let before = selector.state().loaded();

        let added = selector.widen_with(&[
            def("mcp__squire__select_platform"), // already known: must not duplicate
            def("mcp__squire__playwright_user_activity"), // genuinely new
        ]);
        assert_eq!(added, 1, "only the unknown tool is appended");

        let after = selector.state().loaded();
        for name in &before {
            assert!(
                after.contains(name),
                "#315: widening dropped {name} — the eager core must survive a roster refresh"
            );
        }
        assert!(
            selector
                .state()
                .pooled("mcp__squire__playwright_user_activity")
                .is_some(),
            "#315: the new tool never reached the pool, so no turn could ever offer it"
        );
        assert_eq!(
            selector.widen_with(&[def("mcp__squire__playwright_user_activity")]),
            0,
            "a repeated refresh is a no-op, not a duplicate"
        );
    }

    /// Before the server has started there is no roster, and the catalogue must not change just
    /// because a session was opened.
    #[tokio::test]
    async fn a_roster_that_has_not_arrived_changes_nothing() {
        struct NotYet;
        impl LiveRoster for NotYet {
            fn wire_prefix(&self) -> String {
                "mcp__squire__".to_string()
            }
            fn live_definitions(&self) -> Option<Vec<ToolDefinition>> {
                None
            }
        }

        let selector = DeferredSelector::with_eager(&[def("Bash"), def("Read")], &[]);
        selector.with_live_roster(Arc::new(NotYet));
        let before = selector.state().loaded();
        let _ = selector.begin_turn(1, "anything").await;
        assert_eq!(
            before,
            selector.state().loaded(),
            "a not-yet-connected roster must not touch the catalogue"
        );
    }

    /// #694: the `--debug` witness names what actually became eager, and where each spec came from.
    ///
    /// It reports the LOADED set filtered by the specs, so an eager-core tool the operator did not
    /// name is absent — the line answers "which operator setting took effect", not "what is eager".
    #[test]
    fn the_eager_witness_names_the_loaded_tools_and_their_source() {
        let specs = vec![
            EagerSpec {
                spec: "mcp__squire__*".to_string(),
                source: EAGER_SOURCE_ENV,
            },
            EagerSpec {
                spec: "mcp__other__*".to_string(),
                // Written literally: the `config` const is gated with the live launches, and this
                // witness must compile in a build that has neither.
                source: "config",
            },
        ];
        let loaded: BTreeSet<String> = ["Bash", "mcp__squire__click", "mcp__other__go"]
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        let line = eager_mcp_line(&specs, &loaded).expect("a turn with eager specs logs a line");
        assert!(line.starts_with("tool-eager "), "{line}");
        assert!(
            line.contains("loaded=[mcp__other__go,mcp__squire__click]"),
            "only the covered names, sorted: {line}"
        );
        assert!(line.contains("env:mcp__squire__*"), "{line}");
        assert!(line.contains("config:mcp__other__*"), "{line}");
        assert!(
            !line.contains("Bash"),
            "an eager-core tool is not operator-supplied and must not be claimed as one: {line}"
        );
    }

    /// #694: an unconfigured session logs exactly what it did before the setting existed.
    #[test]
    fn the_eager_witness_is_silent_with_no_specs() {
        let loaded: BTreeSet<String> = ["Bash"].iter().map(|name| (*name).to_string()).collect();
        assert_eq!(
            eager_mcp_line(&[], &loaded),
            None,
            "no specs means no line, so `--debug` output is byte-identical to before"
        );
    }

    /// #694: a spec naming a tool this build does not carry loaded nothing, so the line must not
    /// claim otherwise — the witness reports the outcome, not the request.
    #[test]
    fn the_eager_witness_is_silent_when_a_spec_loaded_nothing() {
        let specs = vec![EagerSpec {
            spec: "mcp__absent__*".to_string(),
            source: EAGER_SOURCE_ENV,
        }];
        let loaded: BTreeSet<String> = ["Bash"].iter().map(|name| (*name).to_string()).collect();
        assert_eq!(
            eager_mcp_line(&specs, &loaded),
            None,
            "a spec that covered nothing must not report a load it did not make"
        );
    }

    /// #694: the environment parse drops blanks, so a trailing or doubled comma is not an empty
    /// spec (and an empty spec is inert rather than "everything").
    #[test]
    fn the_eager_list_parse_drops_blanks() {
        assert_eq!(parse_eager_specs(""), Vec::<String>::new());
        assert_eq!(parse_eager_specs(" , ,"), Vec::<String>::new());
        assert_eq!(
            parse_eager_specs("mcp__squire__*, ReadMcpResourceTool,"),
            vec![
                "mcp__squire__*".to_string(),
                "ReadMcpResourceTool".to_string()
            ]
        );
        assert_eq!(
            parse_eager_specs(" a , b "),
            vec!["a".to_string(), "b".to_string()],
            "entries are trimmed"
        );
    }
}
