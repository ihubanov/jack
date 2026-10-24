//! Deferred tool loading (#305): keep a large tool catalogue out of the request's tool
//! definitions, leave one-line stubs in the prompt, and load a tool on demand.
//!
//! Three mechanisms, each independently observable:
//!
//! 1. **Eager core** — a fixed set of tools is always surfaced. Everything else in the
//!    catalogue is *pooled*: absent from the definitions, present as a stub line.
//! 2. **Relevance preload** — at the start of each request the current thread text is scored
//!    against the pool and up to [`DeferredPolicy::preload_max`] tools are loaded, so the
//!    common case needs no `find_tools` round trip.
//! 3. **Explicit load** — [`DeferredState::load`] (the `find_tools` tool) ranks the pool and
//!    loads the best `max_results` matches.
//!
//! ## Degradation is reported, never silent
//!
//! Scoring is a [`Relevance`] implementation; [`TokenOverlap`] is the built-in. When the
//! scorer cannot answer (e.g. the thread text has no usable tokens) it returns `None` and
//! the state FAILS OPEN: the previously loaded set is kept unchanged, no eviction runs, and
//! the selection carries `degraded: Some(reason)`. A degraded turn that evicted a tool the
//! model was about to use would be a silent regression, so the fail-open path deliberately
//! does less, not more.
//!
//! ## Eviction
//!
//! A tool that has not been used for [`DeferredPolicy::idle_turns`] completed turns is
//! evicted back to the pool, which keeps the surfaced set bounded over a long session.
//! A tool is "used" when it is loaded explicitly or called directly; preload alone does not
//! count as use.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::{Outcome, Tool, ToolContext};

/// The tool name the loader is registered under — the name the model calls.
pub const FIND_TOOLS: &str = "find_tools";

/// Policy for the deferred-tool layer.
#[derive(Debug, Clone)]
pub struct DeferredPolicy {
    /// Tool names always surfaced, never pooled.
    pub eager: BTreeSet<String>,
    /// Name prefixes always surfaced (e.g. `sage_` for the memory tools). A prefix rule keeps
    /// a family eager without listing every member, which is what the observed surface does.
    pub eager_prefixes: Vec<String>,
    /// Completed turns without use before a loaded tool is evicted back to the pool.
    pub idle_turns: u32,
    /// How many pool entries relevance preload may load per request.
    pub preload_max: usize,
    /// `max_results` used when the caller does not pass one.
    pub default_max_results: usize,
    /// Upper bound `max_results` is clamped to, so a bogus argument cannot load a whole
    /// catalogue into one request.
    pub hard_max_results: usize,
}

impl Default for DeferredPolicy {
    /// The observed defaults: 3 idle turns, 5 default results, 25 hard maximum.
    fn default() -> Self {
        Self {
            eager: EAGER_CORE.iter().map(|s| (*s).to_string()).collect(),
            eager_prefixes: vec!["sage_".to_string()],
            idle_turns: 3,
            preload_max: 5,
            default_max_results: 5,
            hard_max_results: 25,
        }
    }
}

/// The always-surfaced core. These are the tools a turn needs regardless of topic: running a
/// command, reading and editing files, finding files and text, tracking work, ending plan
/// mode, delegating, and the loader itself (a pool without its loader is unreachable).
pub const EAGER_CORE: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "TodoWrite",
    "ExitPlanMode",
    "Agent",
    "find_tools",
    "remember_fact",
];

/// One pooled tool, as the stub carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredTool {
    /// The tool's registered name.
    pub name: String,
    /// One-line description.
    pub summary: String,
    /// Argument names, for the stub's `(args: …)` hint.
    pub arg_names: Vec<String>,
}

impl DeferredTool {
    /// Build a stub from a tool's own name/summary/schema.
    ///
    /// Argument names come from the schema's `properties` keys — the same public shape the
    /// wire protocol sees, so no tool has to describe itself twice.
    #[must_use]
    pub fn from_tool(tool: &dyn Tool) -> Self {
        let schema = tool.schema();
        let arg_names = schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|props| props.keys().cloned().collect())
            .unwrap_or_default();
        Self {
            name: tool.name().to_string(),
            summary: tool.description().to_string(),
            arg_names,
        }
    }

    /// The stub line: `name (args: a, b) — summary`.
    #[must_use]
    pub fn stub_line(&self) -> String {
        if self.arg_names.is_empty() {
            format!("- {} — {}", self.name, self.summary)
        } else {
            format!(
                "- {} (args: {}) — {}",
                self.name,
                self.arg_names.join(", "),
                self.summary
            )
        }
    }
}

/// Scores pool entries against a request. `None` means the scorer cannot answer for this
/// input — the caller treats that as degraded, not as "no matches".
pub trait Relevance: Send + Sync {
    /// Ranked `(pool index, score)` pairs, best first. Only positive scores are returned.
    fn rank(&self, query: &str, pool: &[DeferredTool]) -> Option<Vec<(usize, u32)>>;
}

/// Token-overlap scoring: lowercase alphanumeric tokens of length ≥ 2.
///
/// A token shared with more than 80% of the pool is noise (every `mcp__*` tool carries the
/// integration prefix) and is skipped. An exact whole-query match on the name is decisive.
/// A query with no usable tokens returns `None` — there is nothing to score, which is a
/// degradation, not an empty result.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokenOverlap;

impl Relevance for TokenOverlap {
    fn rank(&self, query: &str, pool: &[DeferredTool]) -> Option<Vec<(usize, u32)>> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        let query_tokens = tokens(&needle);
        if query_tokens.is_empty() {
            return None;
        }

        // Per-tool token bag, computed once.
        let bags: Vec<BTreeSet<String>> = pool
            .iter()
            .map(|t| {
                let mut text = t.name.to_lowercase();
                text.push(' ');
                text.push_str(&t.summary.to_lowercase());
                tokens(&text).into_iter().collect()
            })
            .collect();

        // A needle carried by almost every name is integration-prefix noise, not evidence of
        // relevance, so it earns no whole-query boost either.
        let name_hits = pool
            .iter()
            .filter(|t| t.name.to_lowercase().contains(&needle))
            .count();
        let name_boost = name_hits * 5 <= pool.len() * 4;

        let mut scored: Vec<(usize, u32)> = Vec::new();
        for (idx, bag) in bags.iter().enumerate() {
            let mut score = 0u32;
            for tok in &query_tokens {
                if bag.contains(tok) {
                    // Skip tokens that every tool carries: they rank nothing.
                    let hits = bags.iter().filter(|b| b.contains(tok)).count();
                    if hits * 5 > pool.len() * 4 {
                        continue;
                    }
                    score += 3;
                } else if bag.iter().any(|b| b.starts_with(tok.as_str())) {
                    score += 1;
                }
            }
            if name_boost && pool[idx].name.to_lowercase().contains(&needle) {
                score += 100;
            }
            if score > 0 {
                scored.push((idx, score));
            }
        }
        scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Some(scored)
    }
}

/// Tokens: maximal runs of alphanumeric characters, lowercased, length ≥ 2.
fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() >= 2)
        .map(str::to_string)
        .collect()
}

/// What one request may surface: the loaded tools, the stubs for the rest, and whether the
/// scoring was degraded.
#[derive(Debug, Clone)]
pub struct Selection {
    /// Names surfaced in full this request, sorted.
    pub loaded: BTreeSet<String>,
    /// Pool entries surfaced as stubs, in pool (catalogue) order.
    pub stubs: Vec<DeferredTool>,
    /// `Some(reason)` when relevance was degraded and the previous set was kept.
    pub degraded: Option<String>,
}

impl Selection {
    /// Whether `name` is fully surfaced in this selection.
    #[must_use]
    pub fn is_loaded(&self, name: &str) -> bool {
        self.loaded.contains(name)
    }
}

/// The report `find_tools` returns.
#[derive(Debug, Clone)]
pub struct LoadReport {
    /// Names loaded by this call, best match first.
    pub names: Vec<String>,
    /// `Some(reason)` when the call could not rank.
    pub degraded: Option<String>,
}

/// The deferred-tool state machine. Cheap to clone-share: all state is behind one mutex and
/// every method takes `&self`.
#[derive(Clone)]
pub struct DeferredState {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    policy: DeferredPolicy,
    // Shared rather than boxed: a registry mints one state per agent and must give each the
    // same scorer without owning it. A `Box` here would force a clone the trait cannot provide.
    relevance: Arc<dyn Relevance>,
    pool: Vec<DeferredTool>,
    loaded: BTreeSet<String>,
    /// Last request key served, so a turn is scored once even if the request is rebuilt.
    last_request_key: Option<u64>,
    /// Completed turns with no explicit load, per loaded tool.
    idle: std::collections::BTreeMap<String, u32>,
    last_degraded: Option<String>,
}

impl DeferredState {
    /// Build a state over `pool`, splitting off the eager core.
    ///
    /// `pool` entries whose name is eager are dropped here rather than by the caller: eager is
    /// a policy property, and a caller that registers a tool twice must not get a stub line
    /// for something it also surfaces in full.
    #[must_use]
    pub fn new(
        policy: DeferredPolicy,
        relevance: Arc<dyn Relevance>,
        pool: Vec<DeferredTool>,
    ) -> Self {
        let pool: Vec<DeferredTool> = pool
            .into_iter()
            .filter(|t| !policy.is_eager(&t.name))
            .collect();
        let loaded = policy.eager.clone();
        let idle = loaded.iter().map(|n| (n.clone(), 0)).collect();
        Self {
            inner: Arc::new(Mutex::new(Inner {
                policy,
                relevance,
                pool,
                loaded,
                last_request_key: None,
                idle,
                last_degraded: None,
            })),
        }
    }

    /// The policy in force.
    #[must_use]
    pub fn policy(&self) -> DeferredPolicy {
        self.lock().policy.clone()
    }

    /// The pooled (not eager) catalogue.
    #[must_use]
    pub fn pool(&self) -> Vec<DeferredTool> {
        self.lock().pool.clone()
    }

    /// Named pool entry, if pooled.
    #[must_use]
    pub fn pooled(&self, name: &str) -> Option<DeferredTool> {
        let inner = self.lock();
        inner.pool.iter().find(|t| t.name == name).cloned()
    }

    /// Score `request` and preload, once per `key`.
    ///
    /// Calling twice with the same `key` is a no-op the second time: a request rebuilt within
    /// one turn must not preload twice and inflate the surfaced set.
    #[must_use]
    pub fn begin_request(&self, key: u64, request: &str) -> Selection {
        let mut inner = self.lock();
        if inner.last_request_key == Some(key) {
            return inner.selection();
        }
        inner.last_request_key = Some(key);

        // Bind the ranking to a local first: a `match` on the call expression would hold the
        // borrow of `inner` for the whole match and block the mutations below.
        let ranked = inner.relevance.rank(request, &inner.pool);
        match ranked {
            None => {
                // Degraded: keep the previous loaded set, skip eviction, report it.
                inner.last_degraded = Some("relevance unavailable".to_string());
            }
            Some(ranked) => {
                inner.last_degraded = None;
                let picks: Vec<String> = ranked
                    .iter()
                    .take(inner.policy.preload_max)
                    .map(|(idx, _)| inner.pool[*idx].name.clone())
                    .collect();
                for name in picks {
                    inner.loaded.insert(name.clone());
                    inner.idle.insert(name, 0);
                }
                inner.evict_idle();
            }
        }
        inner.selection()
    }

    /// Load the best `max_results` matches for `query`.
    #[must_use]
    pub fn load(&self, query: &str, max_results: Option<usize>) -> LoadReport {
        let mut inner = self.lock();
        let want = max_results
            .unwrap_or(inner.policy.default_max_results)
            .clamp(1, inner.policy.hard_max_results);

        let ranked = inner.relevance.rank(query, &inner.pool);
        let Some(ranked) = ranked else {
            inner.last_degraded = Some("relevance unavailable".to_string());
            return LoadReport {
                names: Vec::new(),
                degraded: inner.last_degraded.clone(),
            };
        };
        inner.last_degraded = None;

        let names: Vec<String> = ranked
            .iter()
            .take(want)
            .map(|(idx, _)| inner.pool[*idx].name.clone())
            .collect();
        for name in &names {
            inner.loaded.insert(name.clone());
            inner.idle.insert(name.clone(), 0);
        }
        LoadReport {
            names,
            degraded: None,
        }
    }

    /// Record that a loaded tool was actually used, resetting its idle counter.
    pub fn mark_used(&self, name: &str) {
        let mut inner = self.lock();
        if inner.pool.iter().any(|t| t.name == name) {
            inner.loaded.insert(name.to_string());
            inner.idle.insert(name.to_string(), 0);
        }
    }

    /// End the turn: age every pooled loaded tool by one.
    pub fn end_turn(&self) {
        let mut inner = self.lock();
        for name in inner
            .pool
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>()
        {
            if inner.loaded.contains(&name) {
                *inner.idle.entry(name).or_insert(0) += 1;
            }
        }
    }

    /// Hint for a direct call to a pooled tool: load it and return the text to hand back.
    ///
    /// Calling a deferred tool without loading is the observed backstop, not an error: the
    /// model asked for it by name, so it is obviously relevant.
    #[must_use]
    pub fn direct_call_hint(&self, name: &str) -> Option<String> {
        let mut inner = self.lock();
        // Membership test first, then mutate — the `find` borrow would still be live when the
        // insert below needs `&mut inner`.
        if !inner.pool.iter().any(|t| t.name == name) {
            return None;
        }
        inner.loaded.insert(name.to_string());
        inner.idle.insert(name.to_string(), 0);
        Some(format!(
            "{name} was not loaded in this turn; it has been loaded now and is available \
             on the next call. Retry with the same arguments."
        ))
    }

    /// Render the stub block for `sel`. Empty string when nothing is pooled but visible.
    #[must_use]
    pub fn render_stubs(&self, sel: &Selection) -> String {
        if sel.stubs.is_empty() {
            return String::new();
        }
        let mut out = String::from("<available-deferred-tools>\n");
        out.push_str(&format!(
            "{} tool(s) exist but are NOT loaded. Call {FIND_TOOLS} with keywords to load one, \
             or call a tool by name and it will be loaded.\n",
            sel.stubs.len()
        ));
        for tool in &sel.stubs {
            out.push_str(&tool.stub_line());
            out.push('\n');
        }
        if let Some(reason) = &sel.degraded {
            out.push_str(&format!(
                "note: relevance preload degraded ({reason}); loaded set kept.\n"
            ));
        }
        out.push_str("</available-deferred-tools>");
        out
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned lock means a panic while holding only this bookkeeping state; recover the
        // data rather than propagating a panic that would take the whole turn down.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl DeferredPolicy {
    /// Whether `name` is always surfaced.
    #[must_use]
    pub fn is_eager(&self, name: &str) -> bool {
        self.eager.contains(name) || self.eager_prefixes.iter().any(|p| name.starts_with(p))
    }
}

impl Inner {
    fn selection(&self) -> Selection {
        let stubs = self
            .pool
            .iter()
            .filter(|t| !self.loaded.contains(&t.name))
            .cloned()
            .collect();
        Selection {
            loaded: self.loaded.clone(),
            stubs,
            degraded: self.last_degraded.clone(),
        }
    }

    fn evict_idle(&mut self) {
        let keep_after = self.policy.idle_turns;
        let evict: Vec<String> = self
            .pool
            .iter()
            .filter(|t| {
                self.loaded.contains(&t.name)
                    && self.idle.get(&t.name).copied().unwrap_or(0) >= keep_after
            })
            .map(|t| t.name.clone())
            .collect();
        for name in evict {
            self.loaded.remove(&name);
            self.idle.insert(name, 0);
        }
    }
}

/// Per-agent [`DeferredState`]s over one catalogue.
///
/// A subagent gets its own loaded set: the parent's warmed tools must not silently appear in a
/// child's request, and a child's preload must not leak back up. States are created on first
/// use and can be dropped when the agent ends.
pub struct DeferredRegistry {
    policy: DeferredPolicy,
    relevance: Arc<dyn Relevance>,
    pool: Vec<DeferredTool>,
    states: Mutex<std::collections::BTreeMap<String, DeferredState>>,
}

impl DeferredRegistry {
    /// Build a registry that mints states from `policy`, `relevance` and `pool`.
    #[must_use]
    pub fn new(
        policy: DeferredPolicy,
        relevance: Arc<dyn Relevance>,
        pool: Vec<DeferredTool>,
    ) -> Self {
        Self {
            policy,
            relevance,
            pool,
            states: Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    /// The state for `agent`, created on first use and shared thereafter.
    #[must_use]
    pub fn state_for(&self, agent: &str) -> DeferredState {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        states
            .entry(agent.to_string())
            .or_insert_with(|| {
                DeferredState::new(
                    self.policy.clone(),
                    Arc::clone(&self.relevance),
                    self.pool.clone(),
                )
            })
            .clone()
    }

    /// Drop the state for `agent`. A no-op for an unknown agent.
    pub fn forget(&self, agent: &str) {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        states.remove(agent);
    }

    /// The agents that currently have a state, sorted.
    #[must_use]
    pub fn agents(&self) -> Vec<String> {
        let states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        states.keys().cloned().collect()
    }
}

/// The `find_tools` tool: load deferred tools by keyword.
pub struct FindTools {
    state: DeferredState,
}

impl FindTools {
    /// Wrap a state as the `find_tools` tool.
    #[must_use]
    pub fn new(state: DeferredState) -> Self {
        Self { state }
    }

    /// The state this tool drives, for the caller that filters definitions by it.
    #[must_use]
    pub fn state(&self) -> &DeferredState {
        &self.state
    }
}

#[async_trait::async_trait]
impl Tool for FindTools {
    fn name(&self) -> &str {
        FIND_TOOLS
    }

    fn description(&self) -> &str {
        "Load tools that exist but are not currently available. Pass keywords describing \
         what you want to do; matches are loaded and become callable on the next turn."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords describing the capability you need."
                },
                "max_results": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum tools to load (default 5, at most 25)."
                }
            },
            "required": ["query"]
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(query) = input.get("query").and_then(Value::as_str) else {
            return Outcome::error("missing `query`");
        };
        let max = input
            .get("max_results")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let report = self.state.load(query, max);
        if let Some(reason) = report.degraded {
            return Outcome::Error {
                message: format!(
                    "could not rank tools ({reason}); the currently loaded set is unchanged"
                ),
            };
        }
        if report.names.is_empty() {
            return Outcome::ok("no matching tools");
        }
        Outcome::ok(format!("loaded: {}", report.names.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stub(name: &str, summary: &str, args: &[&str]) -> DeferredTool {
        DeferredTool {
            name: name.to_string(),
            summary: summary.to_string(),
            arg_names: args.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn state(pool: Vec<DeferredTool>) -> DeferredState {
        DeferredState::new(DeferredPolicy::default(), Arc::new(TokenOverlap), pool)
    }

    fn pool() -> Vec<DeferredTool> {
        vec![
            stub(
                "pdf_merge",
                "Merge PDF files into one document.",
                &["files"],
            ),
            stub("pdf_split", "Split a PDF into pages.", &["file"]),
            stub("db_migrate", "Run database migrations.", &["target"]),
            stub("csv_query", "Query a CSV file with SQL.", &["sql"]),
        ]
    }

    #[test]
    fn eager_names_never_become_stubs() {
        let st = state(vec![
            stub("Bash", "Run a shell command.", &["command"]),
            stub("pdf_merge", "Merge PDF files.", &[]),
        ]);
        let sel = st.begin_request(1, "merge the pdf");
        assert!(sel.is_loaded("Bash"), "eager core is always surfaced");
        assert!(!sel.stubs.iter().any(|s| s.name == "Bash"));
    }

    #[test]
    fn eager_prefix_keeps_a_family_surfaced() {
        let st = state(vec![stub("sage_recall", "Search memory.", &["query"])]);
        let sel = st.begin_request(1, "unrelated words about weather");
        assert!(sel.is_loaded("sage_recall"));
    }

    #[test]
    fn relevance_preloads_the_matching_tool() {
        let st = state(pool());
        let sel = st.begin_request(7, "please merge these pdf files");
        assert!(sel.is_loaded("pdf_merge"), "loaded: {:?}", sel.loaded);
        assert!(
            sel.stubs.iter().any(|s| s.name == "db_migrate"),
            "an unrelated tool stays a stub"
        );
    }

    #[test]
    fn same_request_key_is_scored_once() {
        let st = state(pool());
        let a = st.begin_request(3, "merge pdf");
        let b = st.begin_request(3, "completely different text about migrations");
        assert_eq!(
            a.loaded, b.loaded,
            "a rebuild within one turn must not rescore"
        );
    }

    #[test]
    fn load_clamps_to_the_hard_maximum() {
        let many: Vec<DeferredTool> = (0..40)
            .map(|i| stub(&format!("pdf_tool_{i}"), "pdf helper", &[]))
            .collect();
        let st = state(many);
        let report = st.load("pdf", Some(1000));
        assert_eq!(report.names.len(), 25, "clamped, not 40 and not 1000");
    }

    #[test]
    fn load_returns_matches_best_first() {
        let st = state(pool());
        let report = st.load("split pdf into pages", None);
        assert_eq!(report.names.first().map(String::as_str), Some("pdf_split"));
        assert!(report.names.len() <= 5);
    }

    #[test]
    fn degraded_scoring_fails_open_and_says_so() {
        let st = state(pool());
        let first = st.begin_request(1, "merge pdf");
        assert!(first.is_loaded("pdf_merge"));
        assert!(first.degraded.is_none());

        // "!!!" yields no usable tokens → the scorer cannot answer.
        let second = st.begin_request(2, "!!!");
        assert!(
            second.is_loaded("pdf_merge"),
            "previous set kept: {:?}",
            second.loaded
        );
        assert!(
            second.degraded.is_some(),
            "degradation is reported, not silent"
        );
        let block = st.render_stubs(&second);
        assert!(block.contains("degraded"), "{block}");
    }

    #[test]
    fn used_tools_survive_eviction_and_idle_ones_do_not() {
        let st = state(pool());
        let _ = st.begin_request(1, "merge pdf");
        st.mark_used("pdf_merge");
        st.mark_used("db_migrate");
        // Age both: every end_turn counts one turn; idle_turns is 3.
        for turn in 2..=5 {
            st.end_turn();
            st.mark_used("pdf_merge"); // kept warm by use
            let _ = st.begin_request(turn, "completely unrelated weather words");
        }
        let sel = st.begin_request(6, "completely unrelated weather words");
        assert!(sel.is_loaded("pdf_merge"), "warm tool kept");
        assert!(
            !sel.is_loaded("db_migrate"),
            "idle tool evicted back to a stub"
        );
        assert!(sel.stubs.iter().any(|s| s.name == "db_migrate"));
    }

    #[test]
    fn direct_call_loads_the_named_tool_and_returns_a_hint() {
        let st = state(pool());
        let hint = st.direct_call_hint("csv_query").expect("pooled tool");
        assert!(hint.contains("csv_query"));
        let sel = st.begin_request(1, "!!! different");
        assert!(sel.is_loaded("csv_query"));
        assert!(st.direct_call_hint("not_a_tool").is_none());
    }

    #[test]
    fn stubs_are_rendered_with_args_and_summary() {
        let st = state(pool());
        let sel = st.begin_request(1, "!!!!");
        let block = st.render_stubs(&sel);
        assert!(block.contains("<available-deferred-tools>"), "{block}");
        assert!(
            block.contains("- pdf_merge (args: files) — Merge PDF files"),
            "{block}"
        );
        assert!(block.contains("- db_migrate (args: target)"), "{block}");
        assert!(
            !block.contains("- find_tools"),
            "the loader is eager, never a stub"
        );
    }

    #[test]
    fn a_scored_miss_loads_nothing() {
        let st = state(pool());
        let report = st.load("zzzzz", None);
        assert!(report.names.is_empty(), "no token overlap loads nothing");
        assert!(
            report.degraded.is_none(),
            "a scored miss is not a degradation"
        );
    }

    fn registry() -> DeferredRegistry {
        DeferredRegistry::new(DeferredPolicy::default(), Arc::new(TokenOverlap), pool())
    }

    #[test]
    fn registry_gives_each_agent_its_own_loaded_set() {
        let reg = registry();
        let parent = reg.state_for("parent");
        let report = parent.load("merge pdf", None);
        assert_eq!(report.names.first().map(String::as_str), Some("pdf_merge"));

        let child = reg.state_for("child");
        let child_sel = child.begin_request(1, "!!!");
        assert!(
            !child_sel.is_loaded("pdf_merge"),
            "a child must not inherit the parent's warmed set: {:?}",
            child_sel.loaded
        );
        let parent_sel = parent.begin_request(1, "!!!");
        assert!(
            parent_sel.is_loaded("pdf_merge"),
            "the loading agent keeps it: {:?}",
            parent_sel.loaded
        );
    }

    #[test]
    fn registry_hands_back_the_same_state_per_agent() {
        let reg = registry();
        let _ = reg.state_for("agent").load("merge pdf", None);
        let again = reg.state_for("agent");
        let sel = again.begin_request(1, "different words entirely");
        assert!(
            sel.is_loaded("pdf_merge"),
            "same state shared: {:?}",
            sel.loaded
        );
        assert_eq!(reg.agents(), vec!["agent".to_string()]);
    }

    #[test]
    fn registry_forget_drops_the_loaded_set() {
        let reg = registry();
        let _ = reg.state_for("agent").load("merge pdf", None);
        reg.forget("agent");
        assert!(reg.agents().is_empty());
        let fresh = reg.state_for("agent");
        let sel = fresh.begin_request(1, "!!!");
        assert!(
            !sel.is_loaded("pdf_merge"),
            "forget resets the loaded set: {:?}",
            sel.loaded
        );
    }

    #[test]
    fn token_overlap_skips_a_token_shared_by_the_whole_pool() {
        let shared: Vec<DeferredTool> = (0..5)
            .map(|i| stub(&format!("mcp_tool_{i}"), "mcp server tool", &[]))
            .collect();
        let ranked = TokenOverlap.rank("mcp", &shared).unwrap();
        assert!(
            ranked.is_empty(),
            "a ubiquitous prefix ranks nothing: {ranked:?}"
        );
    }

    #[tokio::test]
    async fn find_tools_reports_loaded_names_and_errors_on_bad_input() {
        let st = state(pool());
        let tool = FindTools::new(st.clone());
        assert_eq!(tool.name(), FIND_TOOLS);
        let ctx = ToolContext {
            workspace_root: "/w".into(),
            cwd: "/w".into(),
            call_id: "c".into(),
            allowed_roots: vec![],
        };
        let out = tool
            .call(serde_json::json!({ "query": "split a pdf" }), &ctx)
            .await;
        match out {
            Outcome::Ok { content, .. } => assert!(content.contains("pdf_split"), "{content}"),
            other => panic!("expected Ok, got {other:?}"),
        }
        let bad = tool.call(serde_json::json!({}), &ctx).await;
        assert!(matches!(bad, Outcome::Error { .. }));
        assert!(st.pool().iter().any(|t| t.name == "pdf_split"));
    }
}
