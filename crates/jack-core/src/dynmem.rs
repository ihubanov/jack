//! The dynmem fold's **live wiring** — the request-side recall source (slice 2), the store-**write**
//! seam (slice 3, #235), and the read-side **recall scope** (slice 4).
//!
//! Slice 1 (`jack-dynmem::virtualize`) is the pure policy: split the history, keep a bounded tail,
//! reuse a stable prefix, and resolve the cue so a fold cannot destroy its own cue. Slice 2 wired
//! the request-side **recall source**: a [`RecallDeps`] over the on-disk transcript store the
//! storage half already ships (`jack_dynmem::vector`). Slice 3 added the **writer** that populates
//! that store ([#235]). This slice scopes the **read**: recall draws candidates only from *this
//! session's* chunks (plus any live ids), so two sessions sharing one cwd and one store never recall
//! each other (ledger #228 row 21, the read half).
//!
//! # One store, shared
//!
//! A session must recall what it just wrote. The fold recalls the *older* history a session evicted,
//! so a reader that saw the file only at startup would recall nothing and the fold would stay off.
//! [`DynmemStore`] is therefore a single handle over one [`VectorStore`], shared (behind a lock)
//! between the writer ([`DynmemStore::record`]) and the reader ([`DynmemStore::recall_deps`]);
//! [`crate::Agent::with_dynmem_store`] arms both at once. Because the store is per **cwd**
//! (`<config_home>/dynmem`), a shared-cwd deployment keeps several sessions in it — so the reader
//! must scope, not see everything.
//!
//! # Scoping, without losing the corpus
//!
//! [`RecallScope`] is the candidate filter: [`ScopeMode::Session`] (the default) admits a chunk only
//! when its `sessionId` tag matches the reader's session, or its id is a "live id" the caller pinned.
//! [`ScopeMode::Project`] (the `JACK_DYNMEM_SCOPE=project` opt-out) admits the whole store. The
//! filter is applied at the **ranking** seam ([`jack_dynmem::search_scoped`]) so the BM25 corpus
//! statistics — IDF, `avgdl` — stay store-wide; a session-filtered corpus must never compute
//! degenerate IDF. Scoping is reachable only from the main thread ([`crate::Agent`] returns early
//! for a non-main thread), so it never has to key on a sub-agent's behalf (invariant 1).
//!
//! # Fail-open, by construction
//!
//! The fold only replaces the evicted `older` history when recall returns a non-empty attachment
//! (invariant 3). An empty store, an absent store directory, an empty cue, or a scope that admits
//! nothing therefore leaves the request **byte-identical to today** — the fold simply does not
//! engage. The write seam is likewise fail-open: a write error is swallowed and never fails the
//! turn. This mirrors [`jack_dynmem::recall_for_request`]'s contract; nothing here errors.
//!
//! # The embedding tier
//!
//! [`StoreRecall`] ranks on the **sparse (token-overlap)** signal by default, and fuses a dense
//! signal when a [`crate::transcript_dense::TranscriptDense`] tier is attached (#706). The seam is
//! synchronous while the embedder is a `/v1/embeddings` round trip, so the tier is what bridges
//! them: [`StoreRecall::embed_one`] calls [`crate::transcript_dense::TranscriptDense::embed_cue`],
//! which **never blocks** — it answers from its cache when this cue was the one the last background
//! refresh computed, and otherwise starts one refresh and answers `None`. A cold tier therefore
//! serves one request sparsely and later ones densely, and no request ever waits on the shared
//! embedder (#696).
//!
//! Without an armed tier (`JACK_TRANSCRIPT_DENSE`, default off) `embed_one` returns `None` and the
//! ranking is sparse — `jack_dynmem::vector::search`'s documented degradation path. Sparse-only
//! recall is *a* working recall, not a stub.
//!
//! [#235]: https://example.invalid/jack/-/issues/235

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jack_dynmem::{
    add_chunk, chunk_candidate, classify_edges, open_vector_store, search_scoped, set_vector,
    Chunk, Edge, Link, QueryVector, RecallDeps, RecallProvenance, RecallSource, RecalledItem,
    VectorStore, EDGE_CANDIDATES,
};
use jack_provider::Message;

use crate::MutexExt;

/// The **recall scope** a reader may draw candidates from (#220 slice 4; ledger #228 row 21, the
/// read-scoping half). Two sessions sharing one cwd and one store must never recall each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeMode {
    /// Only the current session's chunks (its `sessionId` tag) plus any live ids — the **default**.
    #[default]
    Session,
    /// The whole store (project / cwd scope): the deployment opt-out.
    Project,
}

impl ScopeMode {
    /// Parse a configured scope value: `"project"` selects [`ScopeMode::Project`]; anything else
    /// (including absent/empty) keeps the session-scoped default. Case-insensitive and trimmed.
    #[must_use]
    pub fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("project") => Self::Project,
            _ => Self::Session,
        }
    }
}

/// Resolve the recall scope from the process environment (`JACK_DYNMEM_SCOPE`, the deployment
/// opt-out). Absent → the session-scoped default. Jack's own env name (#153 class 2).
#[must_use]
pub fn scope_mode_from_env() -> ScopeMode {
    ScopeMode::from_config(jack_config::env_first_set(jack_config::DYNMEM_SCOPE_KEYS).as_deref())
}

/// Parse a declared **context window** value. Absent, unparsable or zero → `None`; the caller then
/// keeps the shipped assumption (`jack_dynmem::DEFAULT_CONTEXT_WINDOW`). Split out from the env
/// read so the parse path is testable without mutating process env.
#[must_use]
pub fn context_window_from_config(value: Option<&str>) -> Option<usize> {
    value
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|window| *window > 0)
}

/// Resolve the model's **context window** from the process environment (`JACK_CONTEXT_WINDOW`),
/// which the fold's in-turn limits are derived from (#385). This is the knob a deployment whose
/// model is narrower than the shipped assumption sets; no code path measures a window.
#[must_use]
pub fn context_window_from_env() -> Option<usize> {
    context_window_from_config(jack_config::env_first_set(&["JACK_CONTEXT_WINDOW"]).as_deref())
}

/// Parse a declared **output token cap** value. Absent, unparsable or zero → `None`, and the
/// caller then keeps [`crate::AgentConfig::DEFAULT_MAX_TOKENS`]. Split out from the env read so the
/// parse path is testable without mutating process env, exactly as
/// [`context_window_from_config`] is.
///
/// A negative value, a float, and anything else that is not a positive integer all land on `None`
/// rather than being coerced: a cap Jack cannot read is not a cap Jack should guess at, and the
/// shipped default is the honest answer for an unreadable declaration.
#[must_use]
pub fn max_output_tokens_from_config(value: Option<&str>) -> Option<u32> {
    value
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|cap| *cap > 0)
}

/// Resolve the provider **output token cap** from the process environment
/// (`JACK_MAX_OUTPUT_TOKENS`, #680 Lever A). Unset (or blank, unparsable, zero) → `None`, and the
/// caller keeps [`crate::AgentConfig::DEFAULT_MAX_TOKENS`].
///
/// This is the `max_tokens` Jack sends on every request AND the max-output reservation the fold's
/// engagement ruler is computed against
/// ([`fold_limits_with_threshold`]), so it is read once per run rather than derived twice.
#[must_use]
pub fn max_output_tokens_from_env() -> Option<u32> {
    max_output_tokens_from_config(
        jack_config::env_first_set(jack_config::MAX_OUTPUT_TOKENS_KEYS).as_deref(),
    )
}

/// The §5.1 threshold as a **percentage of the effective window** (#573).
///
/// The absolute form (`effective − 13_000`) is unusable for this call site: at the Jetson's pinned
/// 60k window it yields 7k, and at 32k it goes **negative**, which would fold a fresh session on
/// its first turn and destroy the "byte-identical below the budget" invariant. The percentage form
/// is a sanctioned §5.1 tuning knob and scales sanely at every window size.
///
/// 50% of the effective window lands at 90k on the shipped 200k window — **10% earlier** than the
/// `window / 2 = 100k` it replaces, which is the direction #573 asks for.
const FOLD_THRESHOLD_PERCENT: u32 = 50;

/// The most rows the dense backfill queue holds before `record` stops adding to it (#706).
///
/// Bounded so a long-lived session pointed at a dead embedder cannot grow the queue without limit.
/// It is a **multiple** of one backfill request
/// ([`crate::transcript_dense::MAX_BACKFILL_INPUTS`]), so a healthy worker draining a full queue
/// empties it in a handful of batches rather than leaving a residue every later write re-queues.
const BACKFILL_QUEUE_CAP: usize = 4 * crate::transcript_dense::MAX_BACKFILL_INPUTS;

/// The dynmem fold's limits for a model, with the **engagement point** taken from the §5.1
/// threshold ruler in `jack-context` (#573) instead of a bare fraction of the window.
///
/// Only the *trigger* moves. The verbatim tail keeps `window / 4` from
/// [`jack_dynmem::FoldLimits::for_window`], because that number is **measured** — #385's ~20k
/// working set, pinned by `a_twenty_k_working_set_survives_the_window_scaled_cap` — while §5.1 has
/// no verbatim-tail concept at all. Inventing one from `BLOCKING_BUFFER` would cut 50k to 3k.
///
/// **The trigger is adopted only when it can actually free something.** A fold engages above the
/// trigger and keeps the tail verbatim, so a trigger *below* the tail cap can never shrink the
/// request it fires on: the fold would re-fire every request and release nothing. That is not
/// hypothetical — at a 32k window the percentage form yields 6k against an 8k tail. In that case
/// the window-derived budget stands, and the caller keeps today's behaviour rather than a spinner.
#[must_use]
pub fn fold_limits_with_threshold(window: usize, model_max_output: u32) -> jack_dynmem::FoldLimits {
    let base = jack_dynmem::FoldLimits::for_window(window);
    // `for_window` already resolves 0 to the shipped assumption; use the same resolved number so
    // the two derivations cannot disagree about which window they are talking about.
    let window = if window == 0 {
        jack_dynmem::DEFAULT_CONTEXT_WINDOW
    } else {
        window
    };
    let Ok(window_i) = i64::try_from(window) else {
        return base;
    };
    let thresholds = jack_context::Thresholds::with_overrides(
        window_i,
        i64::from(model_max_output),
        jack_context::Overrides {
            threshold_percent: Some(FOLD_THRESHOLD_PERCENT),
            ..Default::default()
        },
    );
    // `auto_compact_threshold` is the trigger; `warning_at`/`error_at` are deliberately unused
    // here — they carry §5.1's refusal bands, and #573 adds no refusal behaviour.
    usize::try_from(thresholds.auto_compact_threshold)
        .ok()
        .filter(|trigger| *trigger > base.tail_token_cap && *trigger < window)
        .map_or(base, |budget| jack_dynmem::FoldLimits { budget, ..base })
}

/// The candidate filter for one recall: a session id (plus always-recallable live ids), or the
/// whole store.
#[derive(Debug, Clone, Default)]
pub struct RecallScope {
    mode: ScopeMode,
    session_id: Option<String>,
    live_ids: HashSet<String>,
}

impl RecallScope {
    /// Session scope: only chunks tagged with `session_id`, plus any live ids added later.
    #[must_use]
    pub fn session(session_id: impl Into<String>) -> Self {
        Self {
            mode: ScopeMode::Session,
            session_id: Some(session_id.into()),
            live_ids: HashSet::new(),
        }
    }

    /// Project scope: the whole store — the deployment opt-out.
    #[must_use]
    pub fn project() -> Self {
        Self {
            mode: ScopeMode::Project,
            session_id: None,
            live_ids: HashSet::new(),
        }
    }

    /// Pin "live ids": chunk ids that must always be recallable whatever their session tag — the
    /// chunks of the current live turn/context. The write seam tags every chunk with its session, so
    /// this is the escape hatch for an untagged (or foreign-id) chunk that is nevertheless part of
    /// the live context.
    #[must_use]
    pub fn with_live_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.live_ids = ids.into_iter().map(Into::into).collect();
        self
    }

    /// Whether `chunk` is an eligible recall candidate under this scope.
    #[must_use]
    pub fn permits(&self, chunk: &Chunk) -> bool {
        match self.mode {
            ScopeMode::Project => true,
            ScopeMode::Session => {
                if self.live_ids.contains(&chunk.id) {
                    return true;
                }
                match (self.session_id.as_deref(), chunk_session_id(chunk)) {
                    (Some(want), Some(got)) => want == got,
                    _ => false,
                }
            }
        }
    }

    /// This scope's mode.
    #[must_use]
    pub fn mode(&self) -> ScopeMode {
        self.mode
    }
}

/// Every typed edge a chunk's `meta.edges` carries, unfiltered. Absent or malformed `meta.edges`
/// yields an empty list — fail-open, never an error.
fn stored_edges(chunk: &Chunk) -> Vec<Edge> {
    chunk
        .meta
        .as_ref()
        .and_then(|meta| meta.get("edges"))
        .and_then(|value| serde_json::from_value::<Vec<Edge>>(value.clone()).ok())
        .unwrap_or_default()
}

/// The typed edges a chunk **carries** whose other endpoint was also recalled (#303 S4, §13.7).
///
/// An edge applies only when both endpoints are in the recalled set; the filter is also the
/// access-control rule that keeps an edge from naming a chunk this reader may not see.
fn carried_links(chunk: &Chunk, returned: &HashSet<String>) -> Vec<Link> {
    stored_edges(chunk)
        .into_iter()
        .filter(|edge| edge.to != chunk.id && returned.contains(&edge.to))
        .map(|edge| Link {
            rel: edge.rel,
            to: edge.to,
            incoming: false,
        })
        .collect()
}

/// The annotations **other** recalled chunks' stored edges point at this item with (#303 S4, note
/// 15730 item 2). A row is written on the newer chunk only, so without this pass the older member
/// of a recalled pair renders nothing; deriving the reverse side keeps the store one-directional
/// (no already-written chunk is rewritten) while both members get their badge.
fn incoming_links(hits: &[&Chunk], returned: &HashSet<String>) -> HashMap<String, Vec<Link>> {
    let mut inbound: HashMap<String, Vec<Link>> = HashMap::new();
    for &chunk in hits {
        for edge in stored_edges(chunk) {
            if edge.to == chunk.id || !returned.contains(&edge.to) {
                continue;
            }
            inbound.entry(edge.to).or_default().push(Link {
                rel: edge.rel,
                to: chunk.id.clone(),
                incoming: true,
            });
        }
    }
    inbound
}

/// The `sessionId` a chunk was tagged with (by [`DynmemStore::record`]), or `None` if untagged.
fn chunk_session_id(chunk: &Chunk) -> Option<&str> {
    chunk
        .meta
        .as_ref()
        .and_then(|m| m.get("sessionId"))
        .and_then(|v| v.as_str())
}

/// The workspace (folder) a chunk was stamped with (by
/// [`DynmemStore::with_workspace`]), or `None` when the writer armed none — the pre-#407 case.
fn chunk_workspace(chunk: &Chunk) -> Option<&str> {
    chunk
        .meta
        .as_ref()
        .and_then(|m| m.get("workspace"))
        .and_then(|v| v.as_str())
}

/// A [`RecallDeps`] backed by the on-disk transcript store, using the sparse ranking path and a
/// [`RecallScope`] — **fused with the dense tier when one is armed** (#706).
#[derive(Debug, Clone)]
pub struct StoreRecall {
    store: Arc<Mutex<VectorStore>>,
    scope: RecallScope,
    /// The dense tier that embeds this reader's cues (#706), or `None` when the switch is off — which
    /// is the default, and in which case every method takes the sparse path it always took.
    ///
    /// This is the read half of the tier. It is an `Arc` so one tier is shared with the write seam
    /// ([`DynmemStore`]): a cue embedded for the reader and a chunk embedded for the writer must come
    /// from the same model, or the query vector and the row vectors would live in different spaces
    /// (#227).
    dense: Option<Arc<crate::transcript_dense::TranscriptDense>>,
    /// Whether `JACK_TRANSCRIPT_DENSE` is on, resolved **once** at construction (#714).
    ///
    /// Separate from `dense` because the two answer different questions. `dense: None` covers both
    /// "the switch is off" (the shipped default, silent) and "the switch is on but no embedder
    /// knobs resolved" (a misconfiguration that must be visible). Without this field the reader
    /// could not tell them apart, and the armed-but-inert case — the whole point of the exit line —
    /// would read as the default.
    dense_armed: bool,
}

impl StoreRecall {
    /// Open (or create) the transcript store at `dir` and recall the **whole** store (project
    /// scope). The session-scoped path is built by [`DynmemStore::recall_deps`]. A missing directory
    /// or a corrupt line yields an empty / partial store rather than an error (the store's own
    /// contract).
    #[must_use]
    pub fn open(dir: impl AsRef<Path>) -> Self {
        Self::from_shared(
            Arc::new(Mutex::new(open_vector_store(dir))),
            RecallScope::project(),
        )
    }

    /// Recall over a store **shared with the write seam** (slice 3), under `scope` (slice 4): a
    /// chunk written this session is recallable in the same process, without reopening the file.
    ///
    /// The dense tier is **not** armed here; a caller that has one attaches it with
    /// [`StoreRecall::with_dense`]. That keeps this constructor's contract unchanged for every
    /// existing caller: no tier means sparse-only, exactly as before #706.
    ///
    /// `JACK_TRANSCRIPT_DENSE` is resolved here rather than left to the caller, because `dense:
    /// None` alone cannot answer the question the debug line asks: with no field for it, a reader
    /// built this way could not tell "the switch is off" from "the tier exists but answered no
    /// vector", and the two need different words (#714).
    #[must_use]
    pub fn from_shared(store: Arc<Mutex<VectorStore>>, scope: RecallScope) -> Self {
        Self {
            store,
            scope,
            dense: None,
            dense_armed: crate::transcript_dense::dense_enabled(),
        }
    }

    /// Attach a dense tier to this reader (#706). The seam a caller holding the shared tier uses so
    /// the read and write halves embed through the same model.
    ///
    /// Also marks the reader armed (#714): an explicitly attached tier IS the switch, so the exit
    /// line must not suppress it just because the process env knob is unset.
    #[must_use]
    pub fn with_dense(mut self, dense: Arc<crate::transcript_dense::TranscriptDense>) -> Self {
        self.dense = Some(dense);
        self.dense_armed = true;
        self
    }

    /// The dense tier's counters, if one is armed — the one line that makes an armed-but-inert tier
    /// visible rather than a mystery (#322).
    ///
    /// `None` when no tier is armed at all. [`StoreRecall::dense_exit_summary`] is the session-exit
    /// form, which also speaks for an armed switch that could not build a tier.
    #[must_use]
    pub fn dense_summary(&self) -> Option<String> {
        self.dense.as_ref().map(|dense| dense.summary())
    }

    /// Carry the store's switch state onto this reader without attaching a tier (#714).
    ///
    /// Used when the switch is on but [`crate::transcript_dense::TranscriptDense::from_env`] could
    /// not build one — an armed switch with unresolved embedder knobs. That state is a
    /// misconfiguration, and the whole point of the exit line is that it stop being invisible.
    #[must_use]
    pub fn with_dense_armed(mut self, armed: bool) -> Self {
        self.dense_armed = armed;
        self
    }

    /// The **session-exit** line: the counters when the switch is on, else `None` (#714).
    ///
    /// `None` is the whole contract under the default — the caller emits nothing at all rather than
    /// a row of zeroes, so "the tier is off" is told by the line's absence, not by reading numbers.
    ///
    /// With the switch ON but no tier built the counters are reported as the true zeroes they are
    /// (`looks=0 …`): an armed process that never embedded is exactly the armed-but-inert signature
    /// this line exists for, and it must not be quiet.
    #[must_use]
    pub fn dense_exit_summary(&self) -> Option<String> {
        exit_summary(self.dense_armed, self.dense.as_deref())
    }
}

/// The one shape both [`StoreRecall`] and [`DynmemStore`] report an exit line with (#714).
///
/// A free function so the armed-but-inert zero row cannot drift between the two handles: with the
/// switch off there is no line, and with it on there is always one. Spell the zero row out from
/// [`crate::transcript_dense::DenseStats::default`] rather than hand-writing the fields, so adding
/// a counter cannot leave the inert arm describing a shape the live one no longer has.
fn exit_summary(
    armed: bool,
    tier: Option<&crate::transcript_dense::TranscriptDense>,
) -> Option<String> {
    if !armed {
        return None;
    }
    Some(
        tier.map(crate::transcript_dense::TranscriptDense::summary)
            .unwrap_or_else(|| crate::transcript_dense::DenseStats::default().summary()),
    )
}

/// Emits the dense exit line **at most once per session** (#714).
///
/// The session-end site can legitimately run twice for one process (a `quit` path and a
/// terminal-error path both reach it), and a summary repeated N times is noise an operator has to
/// de-duplicate by eye. One guard held for the session makes the "exactly once" half of the
/// contract structural rather than a property of the call site staying single.
///
/// A second call is a no-op **even when the first wrote nothing** — with the switch off the answer
/// cannot change mid-session, and re-asking would only re-prove it.
#[derive(Debug, Default)]
pub struct DenseExitLine {
    emitted: AtomicBool,
}

impl DenseExitLine {
    /// Write `summary` to the debug channel unless this session already reported, returning whether
    /// a line was written.
    ///
    /// `None` (the switch off) is silent but still consumes the once-guard. `jack_provider::debug`
    /// is itself a no-op when `--debug` is not installed, so this costs nothing on a normal run.
    pub fn emit_once(&self, summary: Option<String>) -> bool {
        // AcqRel/Acquire: the winner has finished storing before the loser reads `true`, though
        // there is no data under the flag today — the ordering is the habit, not a requirement.
        if self
            .emitted
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        match summary {
            Some(line) => {
                jack_provider::debug::log(&line);
                true
            }
            None => false,
        }
    }
}

impl RecallDeps for StoreRecall {
    fn embed_one(&self, text: &str) -> Option<Vec<f32>> {
        // #706: the dense tier, when armed. `embed_cue` **never blocks** — it answers from the cache
        // when this cue was the one the last refresh computed, and otherwise starts one background
        // refresh and answers `None`. So the synchronous seam carries the async embedder without ever
        // spending the request's wall clock on it (#696), and a cold tier degrades to the sparse
        // ranking below for one request rather than stalling.
        self.dense.as_ref()?.embed_cue(text)
    }

    /// #706: warm this cue so the later [`Self::embed_one`] look hits. `embed_cue` is itself the
    /// prepare — on a miss it starts the one background refresh and returns `None`; the answer is
    /// parked in the cache. Discarding that `None` is the point: the caller is asking for the embed to
    /// be *started*, not for a vector it cannot have yet.
    fn prepare_cue(&self, cue: &str) {
        if let Some(dense) = self.dense.as_ref() {
            let _ = dense.embed_cue(cue);
        }
    }

    fn search_transcript(
        &self,
        query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem> {
        // #714: count this search by which half ranked it. The tier is armed by the time this runs —
        // with the switch off there is no tier at all and this is a no-op, which is what keeps the
        // counters meaningful (they only climb when the tier was asked).
        if let Some(dense) = self.dense.as_ref() {
            dense.note_search(query_vec.is_some());
        }
        let store = self.store.lock_ok();
        let scope = &self.scope;
        // #706: a vector is only rankable when the model that produced it is *known*, because the
        // namespace it may draw from is what keeps cosine from comparing two embedding spaces
        // (#227). Without an armed tier there is no model name, so a stray vector is ignored and the
        // ranking stays sparse — the fail-open direction, never a cross-space comparison.
        let query = self.dense.as_ref().and_then(|dense| {
            query_vec.map(|vec| QueryVector {
                vec,
                model: dense.model(),
            })
        });
        // Scoped ranking: only this session's chunks (plus live ids) are candidates, while the BM25
        // corpus statistics stay store-wide (see the module doc / #220 slice 4).
        let hits = search_scoped(&store, query, query_text, k, |chunk| scope.permits(chunk));
        // §13.7's read-path reasoner applies an edge only when **both** endpoints are in the recalled
        // set — which is also what makes the annotation access-control-safe. The reader therefore
        // needs the whole returned id set before it can decide which stored edges survive.
        let returned: HashSet<String> = hits.iter().map(|hit| hit.id().to_string()).collect();
        // The edge passes read only a hit's resident fields (`meta`), never its text.
        let chunks: Vec<&Chunk> = hits.iter().map(|hit| hit.chunk).collect();
        let mut inbound = incoming_links(&chunks, &returned);
        hits.into_iter()
            .map(|hit| {
                let chunk = hit.chunk;
                let mut links = carried_links(chunk, &returned);
                if let Some(mut reverse) = inbound.remove(&chunk.id) {
                    links.append(&mut reverse);
                }
                RecalledItem {
                    id: chunk.id.clone(),
                    // #574: the text was fetched from disk for this returned hit alone — it is
                    // moved into the recalled item here and not retained by the store.
                    text: hit.text.into_owned(),
                    source: RecallSource::Transcript,
                    // The write seam records only text-bearing **user** turns
                    // (`Agent::record_transcript`), so every transcript chunk is a stored prompt
                    // (#407). Carrying that fact lets the renderer label it as history rather than
                    // letting the text read as current guidance.
                    is_prompt: true,
                    // #407: name the session and folder the turn was written under, so a prompt
                    // from another session or workspace cannot read as this session's own. Both
                    // are the recorded values; an old chunk with no workspace tag carries none.
                    provenance: RecallProvenance {
                        session: chunk_session_id(chunk).map(str::to_string),
                        workspace: chunk_workspace(chunk).map(str::to_string),
                        agent: None,
                    },
                    links,
                }
            })
            .collect()
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        // The first-class decisions tier (`sage://decisions`) does not exist yet; an empty tier
        // simply contributes nothing to the merged recall.
        Vec::new()
    }
}

/// Vectors a background backfill has computed but not yet applied: `(chunk id, vector)` (#706).
///
/// Named rather than inlined because the field is a `Arc<Mutex<…>>` around it: the triple nesting
/// is what clippy's `type_complexity` rejects, and the name also says what the pairs mean at the
/// drain site in [`DynmemStore::record`].
type PendingVectors = Vec<(String, Vec<f32>)>;

/// The dynmem store **handle** (#220 slice 3, #235) — the write seam and the recall source over one
/// shared on-disk store.
///
/// A running session must recall what it just wrote (see the module doc), so the reader and writer
/// share one [`VectorStore`] behind a lock. Arm an [`crate::Agent`] with
/// [`crate::Agent::with_dynmem_store`] to wire both; the agent supplies the recall
/// [`RecallScope`] (session-scoped by default) at that point.
///
/// Store writes are **main-thread only** (invariant 1): the caller ([`crate::Agent`]) refuses a
/// sub-agent by construction, so a child that shares the session id never writes the user's store.
#[derive(Debug, Clone)]
pub struct DynmemStore {
    store: Arc<Mutex<VectorStore>>,
    dir: PathBuf,
    /// The workspace (folder) stamped on every chunk this store writes (#407); `None` when the
    /// caller did not arm one.
    workspace: Option<String>,
    /// The dense tier that embeds this store's rows (#706), or `None` when
    /// `JACK_TRANSCRIPT_DENSE` is off — which is the default, and in which case every write is the
    /// sparse-only write it has always been.
    dense: Option<Arc<crate::transcript_dense::TranscriptDense>>,
    /// Whether `JACK_TRANSCRIPT_DENSE` is on, resolved once at construction (#714). `dense: None`
    /// alone cannot say why there is no tier, and the two reasons need different words: unarmed is
    /// the shipped default and must stay quiet, armed-with-no-endpoint is a misconfiguration that
    /// must be visible.
    dense_armed: bool,
    /// At most one backfill in flight. Shared with the worker thread so a turn that writes many
    /// chunks queues one backfill rather than one per chunk.
    backfilling: Arc<AtomicBool>,
    /// Vectors a background backfill has **computed but not yet applied** (#706): `(id, vector)`.
    ///
    /// The worker never touches the store. Invariant 1 keeps every store mutation on the thread that
    /// owns it, so a backfill earns its vector off the turn path and parks it here; the next
    /// main-thread [`DynmemStore::record`] drains this list into [`set_vector`], which is a local
    /// append-and-index-update with no network on it.
    pending: Arc<Mutex<PendingVectors>>,
    /// Rows written sparsely and **awaiting** a vector, as `(id, text)`, drained by the backfill
    /// worker ([`DynmemStore::kick_backfill`]).
    ///
    /// The queue is what lets one request carry a whole turn's writes: `record` is called per chunk,
    /// but the worker takes up to [`crate::transcript_dense::MAX_BACKFILL_INPUTS`] at a time, so a
    /// turn that writes six chunks costs one round trip rather than six.
    queued: Arc<Mutex<Vec<(String, String)>>>,
}

impl DynmemStore {
    /// Open (or create) the store under `<config_home>/dynmem` — the same directory
    /// [`store_recall`] reads.
    #[must_use]
    pub fn open(config_home: impl AsRef<Path>) -> Self {
        let dir = config_home.as_ref().join("dynmem");
        Self {
            store: Arc::new(Mutex::new(open_vector_store(&dir))),
            dir,
            workspace: None,
            // #706: default off. An unarmed switch is "no dense tier", not a misconfiguration —
            // the store then writes and recalls exactly as it did before this field existed.
            dense: crate::transcript_dense::TranscriptDense::from_env().map(Arc::new),
            dense_armed: crate::transcript_dense::dense_enabled(),
            backfilling: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(Vec::new())),
            queued: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Arm the dense tier explicitly, bypassing `JACK_TRANSCRIPT_DENSE`. The seam the tests use to
    /// drive a stub embedder through the real write path, and the one a caller holding its own
    /// config would use.
    #[must_use]
    pub fn with_dense(mut self, dense: Arc<crate::transcript_dense::TranscriptDense>) -> Self {
        self.dense = Some(dense);
        // An explicitly attached tier IS the switch, whatever the process env said: the seam exists
        // precisely to bypass it (the tests use it), so leaving `dense_armed` false here would make
        // an armed store look unarmed on its exit line (#714).
        self.dense_armed = true;
        self
    }

    /// The dense tier's counters as one line — the raw form, without the switch consulted.
    #[must_use]
    pub fn dense_summary(&self) -> Option<String> {
        self.dense.as_ref().map(|dense| dense.summary())
    }

    /// The **session-exit** line for this store (#714) — see [`StoreRecall::dense_exit_summary`].
    ///
    /// This is the form the session-end site calls and logs: `None` (no line at all) with
    /// `JACK_TRANSCRIPT_DENSE` off, the counters with it on. It honours the switch whether or not a
    /// tier was built, so an armed switch that resolved no embedder reports its honest zeroes
    /// instead of nothing.
    #[must_use]
    pub fn dense_exit_summary(&self) -> Option<String> {
        exit_summary(self.dense_armed, self.dense.as_deref())
    }

    /// Tag every chunk this store **writes** with the workspace (folder) it was produced in, so
    /// recall can name it (#407). Additive: a store armed without one records none, and every
    /// chunk already on disk keeps rendering without an origin tag.
    #[must_use]
    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    /// A recall source over **this** store (shares the writer's in-memory chunks), scoped by
    /// `scope`. Pass [`RecallScope::session`] to recall only this session's chunks, or
    /// [`RecallScope::project`] for the whole store.
    #[must_use]
    pub fn recall_deps(&self, scope: RecallScope) -> Box<dyn RecallDeps + Send + Sync> {
        // #706: the reader shares this store's dense tier, so a cue the reader embeds and a row the
        // writer backfills are in the same model's namespace (#227). Without an armed tier the
        // reader takes the sparse path, byte-for-byte as before.
        let reader = StoreRecall::from_shared(Arc::clone(&self.store), scope);
        match self.dense.as_ref() {
            Some(dense) => Box::new(reader.with_dense(Arc::clone(dense))),
            // #714: the reader still needs the switch, even with no tier to attach. The session
            // exit line is built from a reader, and an armed switch whose embedder knobs did not
            // resolve must read as an inert tier rather than as the default.
            None => Box::new(reader.with_dense_armed(self.dense_armed)),
        }
    }

    /// The store directory (`<config_home>/dynmem`).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Persist one transcript chunk, tagged with its `session` (ledger #228 row 21).
    ///
    /// Only text clearing [`jack_dynmem::MIN_CHUNK_CHARS`] is recorded ([`chunk_candidate`]);
    /// dedupe is by chunk id, and a chunk already in the store keeps the edges it was born with.
    ///
    /// **#303 S4 write side:** before the chunk is stored, [`classify_edges`] compares it with its
    /// top same-session recall candidates and writes the determinable typed relations into
    /// `meta.edges` (`{"rel": "...", "to": "<id>"}`). The read path then needs the warm store only,
    /// never the network. The heuristic never mints `supersedes` (that needs the §13.7 judge), and
    /// an empty edge list leaves `meta` exactly as before. **Fail-open**: a write error is
    /// swallowed, never failing the turn.
    pub fn record(&self, session: &str, id: &str, text: &str) {
        let Some((id, text)) = chunk_candidate(id, text) else {
            return;
        };
        let mut store = self.store.lock_ok();
        // #706: apply whatever a finished backfill computed BEFORE this write, on this thread. The
        // worker never touches the store (invariant 1), so this is the only point a vector joins the
        // resident rows, and it is a local append with no network on it. A no-op without a tier.
        self.drain_pending(&mut store);
        // Re-recording is the transcript loop's normal case (every request replays the history).
        // A chunk keeps its original edges; reclassifying later would let a newer turn rewrite an
        // older turn's relations.
        if store.chunks.iter().any(|chunk| chunk.id.as_str() == id) {
            return;
        }
        let edges = {
            let candidates = search_scoped(&store, None, text, EDGE_CANDIDATES, |chunk| {
                chunk_session_id(chunk) == Some(session)
            });
            // #574: the candidate text is fetched for this classification pass alone — the store
            // does not retain it, so the pairs are borrowed from the hits held only for this scope.
            classify_edges(
                text,
                candidates.iter().map(|hit| (hit.id(), hit.text.as_ref())),
            )
        };
        let mut meta = serde_json::json!({ "sessionId": session });
        if let Some(workspace) = self.workspace.as_deref() {
            meta["workspace"] = serde_json::Value::from(workspace);
        }
        if !edges.is_empty() {
            if let Ok(rows) = serde_json::to_value(&edges) {
                meta["edges"] = rows;
            }
        }
        // #574: a new chunk is built *pending* — `add_chunk` writes the text and replaces it with
        // the byte range it landed at, so the writer does not need a resident text field either.
        //
        // #706: the row is written **sparse first** even when the dense tier is armed. The embed is
        // a network round trip and `record` runs on the turn thread, so writing the vector inline
        // would put the shared embedder back on the request's wall clock — the exact cost #696
        // measured. The row lands now and the backfill below supersedes it with a vector when one is
        // ready, which also means an unarmed or broken endpoint degrades to today's behaviour.
        let chunk = Chunk::new(
            id,
            text,
            Vec::new(),
            // Sparse-only write: no embedder produced a vector for this chunk (#227).
            None,
            // …and so nothing to attribute (#475).
            None,
            Some(meta),
        );
        let _ = add_chunk(&mut store, chunk);
        drop(store);
        // Queue the row for a vector and start (or join) the worker. Both are no-ops without a dense
        // tier, so an unarmed store takes neither branch and stays byte-for-byte as before.
        self.queue_for_backfill(id, text);
    }

    /// Park one row for the backfill worker and start it if it is not already running (#706).
    ///
    /// Per-row and cheap: the queue is the only shared state touched here, and the worker coalesces
    /// whatever it finds into one batch. Without an armed tier this returns before doing anything.
    fn queue_for_backfill(&self, id: &str, text: &str) {
        if self.dense.is_none() {
            return;
        }
        if let Ok(mut queued) = self.queued.lock() {
            // Bounded so a long-lived session with a dead endpoint cannot grow this without limit.
            // The cap is a multiple of one batch, so a healthy worker drains the whole queue.
            if queued.len() < BACKFILL_QUEUE_CAP {
                queued.push((id.to_string(), text.to_string()));
            }
        }
        self.kick_backfill();
    }

    /// Start one background backfill, if none is in flight (#706).
    ///
    /// The same one-at-a-time discipline the dense reader uses (#434): a swap that finds the guard
    /// already set means a worker is running, and this call joins it instead of queueing a second
    /// embed of the same shared endpoint. The worker drains the queue, parks the vectors in
    /// `pending`, and clears the guard on **every** exit path.
    fn kick_backfill(&self) {
        let Some(dense) = self.dense.as_ref().map(Arc::clone) else {
            return;
        };
        if self.backfilling.swap(true, Ordering::AcqRel) {
            return;
        }
        let queued = Arc::clone(&self.queued);
        let pending = Arc::clone(&self.pending);
        let guard = Arc::clone(&self.backfilling);
        let spawned = std::thread::Builder::new()
            .name("jack-transcript-backfill".to_string())
            .spawn(move || {
                // Take one batch. A store that grew a long queue is handled by the next `record`
                // kicking again — holding the guard across many batches would starve this session
                // of the same endpoint the reader needs.
                let batch: Vec<(String, String)> = match queued.lock() {
                    // The bound is read BEFORE `drain` borrows the queue mutably: `rows.len()`
                    // inside the `drain` argument would be an immutable borrow of the same value
                    // the call is already borrowing mutably (E0502).
                    Ok(mut rows) => {
                        let take = rows.len().min(crate::transcript_dense::MAX_BACKFILL_INPUTS);
                        rows.drain(..take).collect()
                    }
                    Err(_) => Vec::new(),
                };
                if !batch.is_empty() {
                    let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
                    if let Some(vectors) = dense.embed_batch(&texts) {
                        if let Ok(mut slots) = pending.lock() {
                            for ((id, _), vector) in batch.iter().zip(vectors) {
                                slots.push((id.clone(), vector));
                            }
                        }
                    }
                }
                // Reset on every path, including a failed embed and a poisoned lock: a guard left
                // set would wedge the tier forever.
                guard.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            // A failed spawn must not leave the guard set, exactly as the reader's refresh must not.
            self.backfilling.store(false, Ordering::Release);
        }
    }

    /// Apply every vector a finished backfill computed (#706) — **main-thread only**.
    ///
    /// Called at the top of [`DynmemStore::record`] so the store is only ever mutated by the thread
    /// that owns it (invariant 1). `set_vector` appends a superseding line and updates the resident
    /// row in place, so the text's statistics do not move and the vector is recallable at once.
    fn drain_pending(&self, store: &mut VectorStore) {
        let Some(dense) = self.dense.as_ref() else {
            return;
        };
        let ready: Vec<(String, Vec<f32>)> = match self.pending.lock() {
            Ok(mut slots) => std::mem::take(&mut *slots),
            Err(_) => return,
        };
        for (id, vector) in ready {
            // A missing row is a no-op, not an error: the worker runs off the turn path against a
            // store that may have moved on. `set_vector` reports that as `Ok(false)`.
            let _ = set_vector(store, &id, &vector, dense.model());
        }
    }

    /// Number of chunks currently in the store (diagnostics / tests).
    #[must_use]
    pub fn size(&self) -> usize {
        self.store.lock_ok().chunks.len()
    }
}

/// Arm the fold with a recall source rooted at the session's config home, recalling the **whole**
/// store (project scope).
///
/// A convenience over [`DynmemStore`] for a recall-only caller that has no session id to scope by.
/// A session-scoped reader (and the write side) needs the shared handle — [`DynmemStore::open`] +
/// [`DynmemStore::recall_deps`] + [`crate::Agent::with_dynmem_store`].
#[must_use]
pub fn store_recall(config_home: impl AsRef<Path>) -> Box<dyn RecallDeps + Send + Sync> {
    Box::new(StoreRecall::open(config_home.as_ref().join("dynmem")))
}

/// #277: bound the **resident** conversation's memory. The fold shrinks the wire with a copy; the
/// live `Vec<Message>` keeps every past tool result (text, a Read tool's base64 image, a document
/// Read's transcript-only binary) until the process exits, so RSS climbs per turn. This releases
/// old payloads to small stubs in place — and since #545 layer 2 each stub carries a recall id that
/// redeems its original, so a release is recoverable rather than merely small — and is called at the
/// top of every **run** ([`crate::Agent::run_with`]), after the previous run
/// was persisted and before this run adds anything, so no on-disk record is ever stubbed.
///
/// Per **run**, not per turn, is deliberate: the interactive driver persists only the messages a
/// run ADDED, after the run returns (`interactive.rs` `start = history.len()` … `history =
/// result.messages`), so a mid-run stub would be written to the transcript. In the REPL one run is
/// one user prompt, so the release bounds retained state **across prompts**.
///
/// The budget is **bytes** ([`jack_dynmem::DEFAULT_RESIDENT_BUDGET_BYTES`]), not tokens: the token
/// ruler prices an image at a flat 2 000 tokens by design (spec §15.6), which is why the token-based
/// fold trigger is size-blind and could not be the release's gate.
pub fn release_resident(messages: &mut [Message]) -> jack_dynmem::ResidentStats {
    release_resident_with(messages, jack_dynmem::ResidentLimits::default())
}

/// [`release_resident`] with an explicit policy — the seam the `--resident-stats` witness uses to
/// lower the budget so the release is reachable in a bounded number of prompts.
///
/// **Measurement seam, not the live path.** It mints a throwaway RAM store, so what it sheds cannot
/// be redeemed afterwards; that is the right trade for a witness run (it must not litter a spool)
/// and the wrong one for a turn, which uses [`release_resident_into`] with the agent's own store.
pub fn release_resident_with(
    messages: &mut [Message],
    limits: jack_dynmem::ResidentLimits,
) -> jack_dynmem::ResidentStats {
    jack_dynmem::evict_resident_payloads(messages, limits, &jack_dynmem::RecallStore::new())
}

/// The model-facing name of the resolver (#545 layer 3). The stub text names it, so the two must
/// come from one constant rather than two literals that can drift.
pub const RECALL_SHED_TOOL_NAME: &str = jack_dynmem::RECALL_TOOL_NAME;

/// The resolver as advertised to the model (#545 layer 3).
///
/// Layer 2 made every shed stub name a recall id; without this tool the id is a citation of
/// something unreachable — the same defect the old "session transcript" stub had, only dressed as a
/// handle. The description carries the contract the model must not violate: the result is the
/// original **verbatim**, and an unknown id errors rather than returning nothing.
#[must_use]
pub fn recall_shed_tool_definition() -> jack_provider::ToolDefinition {
    jack_provider::ToolDefinition {
        name: RECALL_SHED_TOOL_NAME.into(),
        description: format!(
            "Redeem a recall id from a shed tool result. When an old tool result has been \
             replaced by a stub naming a recall id (`{prefix}…`), call this tool with that id to \
             get the original content back *verbatim*. The result is the exact bytes that were \
             shed — never a summary. An id this turn never shed is an error naming it, not an \
             empty result: do not read a failure as 'the original was empty'. Redeem only when \
             you need the full content; the stub plus the original query usually suffices.",
            prefix = jack_dynmem::RECALL_ID_PREFIX
        ),
        input_schema: serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "id": {
                    "description": "The recall id exactly as it appears in the stub.",
                    "type": "string"
                }
            },
            "required": ["id"],
            "additionalProperties": false
        }),
    }
}

/// Redeem a recall id against the session's shed store, verbatim (#545 layer 3).
///
/// Returns the [`ToolOutput`] the model sees. The success path hands back the original bytes behind
/// a one-line locator; the failure paths are loud and say which failure it is, because "unknown id",
/// "malformed id" and "spool unreadable" need different recoveries from the model.
///
/// This lives in core rather than the CLI because the dispatch seam is here
/// ([`crate::Agent::run_tool_guarded`]) and the store belongs to the agent; the CLI therefore needs
/// no second wiring path, which is what keeps the resolver working on every launch surface (one-shot,
/// interactive, and sub-agent) for free.
#[must_use]
pub fn recall_shed_tool_output(
    store: &jack_dynmem::RecallStore,
    input: &serde_json::Value,
) -> crate::ToolOutput {
    let Some(id) = input.get("id").and_then(serde_json::Value::as_str) else {
        return crate::ToolOutput {
            content: format!(
                "InputValidationError: `{RECALL_SHED_TOOL_NAME}` needs a string `id` — the recall \
                 id printed in the shed stub."
            ),
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
        };
    };
    let id = id.trim();
    if !jack_dynmem::looks_like_handle(id) {
        return crate::ToolOutput {
            content: jack_dynmem::malformed_id_message(id),
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
        };
    }
    match jack_dynmem::redeem_recall(store, id) {
        Ok(redeemed) => crate::ToolOutput {
            content: jack_dynmem::render_redeemed(&redeemed),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        },
        Err(error) => crate::ToolOutput {
            content: format!("{RECALL_SHED_TOOL_NAME}: {error}"),
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
        },
    }
}

/// [`release_resident_into`] against a **caller-owned** store (#545 layer 2).
///
/// The release banks every original it sheds, and the handle the model reads must resolve for as
/// long as the stub sits in the history — which is the session, not the call. So the live turn keeps
/// the store and hands it here on every pass, and the resolver tool redeems through that same
/// handle. The convenience form above mints a throwaway RAM store; it stays for callers that only
/// measure (the `--resident-stats` witness), not for the turn that must be able to redeem.
pub fn release_resident_into(
    messages: &mut [Message],
    limits: jack_dynmem::ResidentLimits,
    recall: &jack_dynmem::RecallStore,
) -> jack_dynmem::ResidentStats {
    jack_dynmem::evict_resident_payloads(messages, limits, recall)
}

/// The per-process run counter the witness line carries, so one interactive session's samples are
/// numbered across prompts (`turn=1`, `turn=2`, …).
static RESIDENT_STATS_TURN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The `--resident-stats` witness line, or `None` when the flag is absent — which is what keeps
/// every existing run byte-identical (no sampling output at all).
///
/// Format: `RESIDENT-STATS turn=<n> pre=<bytes> post=<bytes> rss_kb=<n|na> budget_kib=<n>`. The
/// `RESIDENT-STATS` prefix is load-bearing: an unanchored `turn=` read out of a pty stream is the
/// same confound as an unanchored `ok:` grep.
pub fn resident_stats_line(enabled_kib: Option<usize>, pre: usize, post: usize) -> Option<String> {
    let budget_kib = enabled_kib?;
    let turn = RESIDENT_STATS_TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let rss = rss_kb().map_or_else(|| "na".to_string(), |k| k.to_string());
    Some(format!(
        "RESIDENT-STATS turn={turn} pre={pre} post={post} rss_kb={rss} budget_kib={budget_kib}"
    ))
}

/// This process's resident set size in KiB, from `/proc/self/status` (`VmRSS:`), or `None` where
/// that file does not exist. Diagnostic only — nothing in the turn path depends on it.
#[must_use]
pub fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod resident_growth_tests {
    //! #277's CI measurement: drive N turns whose tool results carry a large text payload **and** a
    //! base64 image, record the retained payload bytes per turn, and assert growth is bounded. The
    //! control arm runs the same driver with the release disabled and must red the same assertion —
    //! otherwise the bound would be vacuously true.

    use super::*;
    use jack_dynmem::{retained_payload_bytes, ResidentLimits};
    use jack_provider::{ContentBlock, Role};
    use serde_json::{json, Value};

    /// Per-turn payloads: 128 KiB of text plus a 512 KiB base64 image (the shape a Read of an image
    /// produces — the exact payload the token ruler underprices).
    const TEXT_BYTES: usize = 128 * 1024;
    const IMAGE_BYTES: usize = 512 * 1024;
    const TURNS: usize = 40;
    const BUDGET: usize = 2 * 1024 * 1024;
    const KEEP_RECENT: usize = 4;

    fn turn_messages(turn: usize) -> [Message; 2] {
        let id = format!("t{turn}");
        [
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.clone(),
                    name: "Read".into(),
                    input: json!({ "file_path": "img.png" }),
                }],
                is_meta: false,
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: Value::Array(vec![
                        json!({ "type": "text", "text": "x".repeat(TEXT_BYTES) }),
                        json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": "image/png",
                                        "data": "A".repeat(IMAGE_BYTES) },
                        }),
                    ]),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
            },
        ]
    }

    /// The shared driver: one turn (a tool call + its heavy result), then the release pass, then a
    /// retained-bytes measurement. `limits` is the only variable between the two arms.
    fn drive(limits: ResidentLimits) -> (Vec<usize>, Vec<Message>) {
        let mut history = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "go".into() }],
            is_meta: false,
        }];
        let mut per_turn = Vec::with_capacity(TURNS);
        for turn in 0..TURNS {
            history.extend(turn_messages(turn));
            jack_dynmem::evict_resident_payloads(
                &mut history,
                limits,
                &jack_dynmem::RecallStore::new(),
            );
            per_turn.push(retained_payload_bytes(&history, limits.stub_head_bytes));
        }
        (per_turn, history)
    }

    /// **The** assertion, evaluated by both arms.
    fn growth_is_bounded(per_turn: &[usize], bound: usize) -> bool {
        per_turn.iter().all(|&bytes| bytes <= bound)
    }

    #[test]
    fn retained_bytes_stay_bounded_across_turns() {
        let limits = ResidentLimits {
            budget_bytes: BUDGET,
            keep_recent: KEEP_RECENT,
            stub_head_bytes: 512,
        };
        let (per_turn, history) = drive(limits);
        assert!(
            growth_is_bounded(&per_turn, BUDGET),
            "retained payload must stay within the byte budget: {per_turn:?}"
        );
        // The release is the reason: without it, the same driver is far over the bound (next test).
        // Structure is preserved: one user message + two per turn, every tool_use still paired.
        assert_eq!(history.len(), 1 + 2 * TURNS);
        for pair in history[1..].chunks(2) {
            let ContentBlock::ToolUse { id, .. } = &pair[0].content[0] else {
                panic!("tool_use preserved in place");
            };
            let ContentBlock::ToolResult { tool_use_id, .. } = &pair[1].content[0] else {
                panic!("tool_result preserved in place");
            };
            assert_eq!(id, tool_use_id, "tool pairing survives the release");
        }
        // The recent window is verbatim: its images are still images.
        let last = history.last().unwrap();
        let ContentBlock::ToolResult { content, .. } = &last.content[0] else {
            panic!("recent result preserved");
        };
        assert_eq!(content[1]["type"], "image", "recent context stays verbatim");
    }

    #[test]
    fn the_same_bound_reds_with_the_release_disabled() {
        // Control arm: identical driver, release disabled. The assertion above must be FALSE here,
        // proving it is measuring the release and not passing vacuously.
        let (per_turn, _) = drive(ResidentLimits::disabled());
        assert!(
            !growth_is_bounded(&per_turn, BUDGET),
            "control must exceed the bound without the release: last = {:?}",
            per_turn.last()
        );
        assert!(
            *per_turn.last().unwrap() > BUDGET,
            "the disabled arm retains every byte"
        );
    }

    /// #277 R1: the **tool-use input body** shape — a `Write` whose `content` is the payload.
    /// Before the ruling `block_payload_bytes` returned 0 for it, so the control arm below would
    /// have passed vacuously and this whole class of growth was invisible to the bound.
    const WRITE_BYTES: usize = 64 * 1024;

    fn write_turn(turn: usize) -> [Message; 2] {
        let id = format!("w{turn}");
        [
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.clone(),
                    name: "Write".into(),
                    input: json!({
                        "file_path": format!("/tmp/out-{turn}.txt"),
                        "content": "w".repeat(WRITE_BYTES),
                    }),
                }],
                is_meta: false,
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: Value::String(format!("wrote {WRITE_BYTES} bytes")),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
            },
        ]
    }

    fn drive_writes(limits: ResidentLimits) -> Vec<usize> {
        let mut history = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "go".into() }],
            is_meta: false,
        }];
        let mut per_turn = Vec::with_capacity(TURNS);
        for turn in 0..TURNS {
            history.extend(write_turn(turn));
            jack_dynmem::evict_resident_payloads(
                &mut history,
                limits,
                &jack_dynmem::RecallStore::new(),
            );
            per_turn.push(retained_payload_bytes(&history, limits.stub_head_bytes));
        }
        per_turn
    }

    #[test]
    fn write_bodies_are_bounded_and_the_count_is_non_vacuous() {
        let bounds = ResidentLimits {
            budget_bytes: BUDGET,
            keep_recent: KEEP_RECENT,
            stub_head_bytes: 512,
        };
        let released = drive_writes(bounds);
        assert!(
            growth_is_bounded(&released, BUDGET),
            "a Write body must be released like any other payload: {released:?}"
        );
        // Non-vacuity: uncounted, this arm would report ~0 and pass too. Counted, it must red.
        let control = drive_writes(ResidentLimits::disabled());
        assert!(
            !growth_is_bounded(&control, BUDGET),
            "control must exceed the bound when Write bodies are counted: last = {:?}",
            control.last()
        );
        assert!(
            *control.last().unwrap() > BUDGET,
            "the disabled arm retains every byte of every Write body"
        );
    }
}

#[cfg(test)]
mod resident_stats_tests {
    //! The `--resident-stats` witness line: absent flag ⇒ NO line at all (the byte-identical
    //! guarantee), present flag ⇒ a prefixed, single-line sample carrying both sides of the release.

    use super::*;

    #[test]
    fn the_flag_being_absent_emits_no_line() {
        assert!(resident_stats_line(None, 10_000, 10_000).is_none());
    }

    #[test]
    fn the_line_is_prefixed_and_carries_both_sides_and_the_budget() {
        let line = resident_stats_line(Some(4_096), 10_000, 2_000).expect("flag on ⇒ a line");
        assert!(
            line.starts_with("RESIDENT-STATS turn="),
            "anchored prefix is load-bearing: {line}"
        );
        assert!(line.contains("pre=10000"), "{line}");
        assert!(line.contains("post=2000"), "{line}");
        assert!(line.contains("budget_kib=4096"), "{line}");
        assert!(line.contains("rss_kb="), "{line}");
    }

    /// #357 A5 on Linux: the `rss_kb=` column must be a *measurement*. The arm above only pins the
    /// literal, which reads the same whether the value is a number or `na`, so it cannot witness the
    /// source at all.
    #[cfg(target_os = "linux")]
    #[test]
    fn rss_kb_is_measured_from_proc_self_status() {
        assert!(rss_kb().is_some(), "/proc/self/status VmRSS must parse");
    }

    /// #357 A5 where no RSS source exists: assert the *declaration of absence* rather than leaving
    /// it silent. This reds the day a platform gains a source, forcing the census cell to be
    /// revisited instead of going quietly obsolete. ABSENT (declared) — not "measured present".
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn rss_kb_declares_absence_where_no_source_exists() {
        assert!(
            rss_kb().is_none(),
            "this platform has no RSS source — declared, not silent"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::ContentBlock;
    use serde_json::json;

    fn chunk(id: &str, session: Option<&str>) -> Chunk {
        Chunk::new(
            id,
            "text long enough to be a chunk",
            Vec::new(),
            None,
            None,
            session.map(|s| json!({ "sessionId": s })),
        )
    }

    #[test]
    fn session_scope_admits_only_its_own_tag_plus_live_ids() {
        let scope = RecallScope::session("sess-A").with_live_ids(["live-1"]);
        assert!(
            scope.permits(&chunk("a1", Some("sess-A"))),
            "own tag admitted"
        );
        assert!(
            !scope.permits(&chunk("b1", Some("sess-B"))),
            "another session refused"
        );
        assert!(!scope.permits(&chunk("n1", None)), "untagged refused");
        assert!(
            scope.permits(&chunk("live-1", Some("sess-B"))),
            "a live id admits its chunk"
        );
    }

    #[test]
    fn project_scope_admits_every_chunk() {
        let scope = RecallScope::project();
        assert_eq!(scope.mode(), ScopeMode::Project);
        assert!(scope.permits(&chunk("a1", Some("sess-A"))));
        assert!(scope.permits(&chunk("b1", Some("sess-B"))));
        assert!(scope.permits(&chunk("n1", None)));
    }

    #[test]
    fn scope_mode_defaults_to_session_and_parses_project() {
        assert_eq!(ScopeMode::default(), ScopeMode::Session);
        assert_eq!(ScopeMode::from_config(None), ScopeMode::Session);
        assert_eq!(ScopeMode::from_config(Some("")), ScopeMode::Session);
        assert_eq!(ScopeMode::from_config(Some("session")), ScopeMode::Session);
        assert_eq!(
            ScopeMode::from_config(Some(" PROJect ")),
            ScopeMode::Project
        );
    }

    #[test]
    fn context_window_parses_a_declared_value_and_ignores_junk() {
        assert_eq!(context_window_from_config(None), None);
        assert_eq!(context_window_from_config(Some("")), None);
        assert_eq!(context_window_from_config(Some("   ")), None);
        assert_eq!(context_window_from_config(Some("0")), None);
        assert_eq!(context_window_from_config(Some("not-a-number")), None);
        assert_eq!(context_window_from_config(Some(" 131072 ")), Some(131_072));
    }

    /// #680 Lever A: the output-cap parse path. Absent/junk/zero keep the shipped default (`None`),
    /// and only a positive integer is a declaration — the same discipline the window parse uses
    /// next door, so an unreadable cap can never be silently coerced into a spend.
    #[test]
    fn max_output_tokens_parses_a_declared_cap_and_ignores_junk() {
        assert_eq!(max_output_tokens_from_config(None), None);
        assert_eq!(max_output_tokens_from_config(Some("")), None);
        assert_eq!(max_output_tokens_from_config(Some("   ")), None);
        assert_eq!(max_output_tokens_from_config(Some("0")), None);
        assert_eq!(max_output_tokens_from_config(Some("not-a-number")), None);
        // A negative or fractional cap is NOT a cap: `u32` refuses both rather than truncating.
        assert_eq!(max_output_tokens_from_config(Some("-1")), None);
        assert_eq!(max_output_tokens_from_config(Some("1.5")), None);
        assert_eq!(max_output_tokens_from_config(Some(" 64000 ")), Some(64_000));
    }

    /// The resolver's unset arm is the shipped default, not zero: a caller may write
    /// `unwrap_or(AgentConfig::DEFAULT_MAX_TOKENS)` and an unset env lands there. Asserted against
    /// the constant itself so the two cannot drift.
    #[test]
    fn an_undeclared_output_cap_keeps_the_shipped_default() {
        let declared = max_output_tokens_from_config(None);
        assert_eq!(
            declared.unwrap_or(crate::AgentConfig::DEFAULT_MAX_TOKENS),
            crate::AgentConfig::DEFAULT_MAX_TOKENS
        );
        assert_eq!(crate::AgentConfig::DEFAULT_MAX_TOKENS, 32_000);
    }

    /// #303 S4 write side: the store, not a fixture, carries the relation the read path will
    /// annotate. A conflicting same-session value change lands as `contradicts`; an unrelated chunk
    /// gains no `edges` key at all (the control that keeps the above from being vacuous).
    #[test]
    fn record_writes_a_typed_edge_into_the_chunk_meta() {
        let dir = std::env::temp_dir().join(format!("jack-dynmem-edges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = DynmemStore::open(&dir);
        store.record("sess-e", "a", "the deploy port is 8080");
        store.record("sess-e", "b", "the deploy port is 9090");
        store.record("sess-e", "c", "please water the plants tomorrow");

        let reopened = open_vector_store(store.dir());
        let b = reopened
            .chunks
            .iter()
            .find(|c| c.id.as_str() == "b")
            .expect("chunk b was not recorded");
        let edges = b
            .meta
            .as_ref()
            .and_then(|meta| meta.get("edges"))
            .expect("the conflicting chunk carries meta.edges");
        assert_eq!(edges, &json!([{ "rel": "contradicts", "to": "a" }]));
        let c = reopened
            .chunks
            .iter()
            .find(|c| c.id.as_str() == "c")
            .expect("chunk c was not recorded");
        assert!(
            c.meta
                .as_ref()
                .is_some_and(|meta| meta.get("edges").is_none()),
            "an unrelated chunk gains no edges key"
        );
    }

    /// #407: recall names where the text came from. The write seam stamps the workspace it was
    /// armed with, and the reader carries both that folder and the session tag — the two fields a
    /// transcript item can honestly say. A store armed with **no** workspace records none, so the
    /// origin stays partial rather than inventing one.
    ///
    /// **What makes this red:** stop stamping `meta.workspace` → the armed assertion fails; read
    /// the reader's own session instead of the chunk's tag → the session assertion fails; default
    /// the workspace to something → the unarmed control fails.
    #[test]
    fn recall_carries_the_session_and_workspace_the_write_seam_recorded() {
        let armed = std::env::temp_dir().join(format!("jack-dynmem-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&armed);
        let store = DynmemStore::open(&armed).with_workspace("/srv/alpha");
        store.record("sess-w", "w1", "the alpha deploy port is 8080");
        let items = store.recall_deps(RecallScope::project()).search_transcript(
            None,
            "alpha deploy port",
            5,
        );
        let item = items
            .iter()
            .find(|item| item.id == "w1")
            .expect("the recorded turn is recallable");
        assert_eq!(item.provenance.session.as_deref(), Some("sess-w"));
        assert_eq!(item.provenance.workspace.as_deref(), Some("/srv/alpha"));
        assert!(
            item.provenance.agent.is_none(),
            "a transcript chunk has no submitting agent"
        );

        let unarmed = std::env::temp_dir().join(format!("jack-dynmem-nows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&unarmed);
        let store = DynmemStore::open(&unarmed);
        store.record("sess-u", "u1", "the beta deploy port is 9090");
        let items = store.recall_deps(RecallScope::project()).search_transcript(
            None,
            "beta deploy port",
            5,
        );
        let item = items
            .iter()
            .find(|item| item.id == "u1")
            .expect("the recorded turn is recallable");
        assert_eq!(item.provenance.session.as_deref(), Some("sess-u"));
        assert!(
            item.provenance.workspace.is_none(),
            "no armed workspace ⇒ no recorded workspace, never an inferred one"
        );
    }

    fn rendered_text(items: &[RecalledItem], tag: &str) -> String {
        let message = crate::agent::attachment_with_header(items, tag);
        let ContentBlock::Text { text } = &message.content[0] else {
            panic!("recall attachment is a text block");
        };
        text.clone()
    }

    /// #303 M1 read side: the badge the model sees comes from the **stored** edge, not a fixture,
    /// and it appears only when §13.7's both-endpoints rule holds.
    ///
    /// Arm 1: `a` and `b` are both recalled, so the stored newer→older `contradicts` reaches `b` and
    /// renders under the trusted-continuity header. Arm 2 (both-endpoints control): recall only the
    /// top item — `b` alone — and its edge to the absent `a` must be filtered out, rendering no
    /// badge. Arm 3 (no-edge control): the recalled `c` carries no stored edge and renders none.
    #[test]
    fn a_stored_edge_renders_a_badge_only_when_both_endpoints_are_recalled() {
        let dir = std::env::temp_dir().join(format!("jack-dynmem-badges-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = DynmemStore::open(&dir);
        store.record("sess-badge", "a", "the deploy port is 8080");
        store.record("sess-badge", "b", "the deploy port is 9090");
        store.record("sess-badge", "c", "please water the plants tomorrow");

        // Arm 1 — both endpoints recalled: the store's edge becomes the item's link and renders.
        let items = store
            .recall_deps(RecallScope::session("sess-badge"))
            .search_transcript(None, "the deploy port is 9090", 12);
        let b = items
            .iter()
            .find(|item| item.id == "b")
            .expect("chunk b is recalled with a");
        assert!(
            b.links.contains(&jack_dynmem::Link {
                rel: jack_dynmem::Relation::Contradicts,
                to: "a".to_string(),
                incoming: false,
            }),
            "the stored contradicts edge reaches the recalled item: {b:?}"
        );
        let with_badge = rendered_text(std::slice::from_ref(b), "recalled-memory");
        assert!(
            with_badge.contains("[⚠ conflicts with another recalled memory]"),
            "the badge renders from stored data: {with_badge}"
        );
        assert!(
            with_badge.contains("trusted continuity"),
            "the trusted header rides the same block: {with_badge}"
        );

        // Arm 1b — ⚠ on BOTH members: the store row lives on `b` only, so `a`'s annotation is the
        // reverse side the reader derives from the recalled set.
        let a = items
            .iter()
            .find(|item| item.id == "a")
            .expect("the older chunk is recalled with b");
        assert!(
            a.links.contains(&jack_dynmem::Link {
                rel: jack_dynmem::Relation::Contradicts,
                to: "b".to_string(),
                incoming: true,
            }),
            "the older member carries the derived reverse annotation: {a:?}"
        );
        assert!(
            rendered_text(std::slice::from_ref(a), "recalled-memory")
                .contains("[⚠ conflicts with another recalled memory]"),
            "the older member renders the same warning from a one-directional store row"
        );

        // Arm 2 — both-endpoints control: only the top item is returned, so `b`'s edge to the
        // absent `a` is filtered and renders nothing.
        let only_top = store
            .recall_deps(RecallScope::session("sess-badge"))
            .search_transcript(None, "the deploy port is 9090", 1);
        assert_eq!(only_top.len(), 1, "k=1 returns exactly one item");
        assert_eq!(
            only_top[0].id, "b",
            "the newer contradictory chunk ranks first"
        );
        assert!(
            only_top[0].links.is_empty(),
            "an edge to an endpoint outside the recalled set is dropped: {:?}",
            only_top[0]
        );
        let no_badge = rendered_text(&only_top, "recalled-memory");
        // The absence check names the badge itself, not "any bracket": a recalled item may
        // legitimately carry a `[recalled: …]` origin tag (#407), which is not a link badge.
        assert!(
            !no_badge.contains("[⚠ conflicts with another recalled memory]")
                && !no_badge.contains("[↓ superseded by a newer memory]"),
            "no badge when the far endpoint is not recalled: {no_badge}"
        );

        // Arm 3 — no-edge control: a recalled chunk whose meta carries no edges renders none.
        let c = items
            .iter()
            .find(|item| item.id == "c")
            .expect("chunk c is recalled");
        assert!(c.links.is_empty(), "chunk c carries no stored edge");
        let no_badge = rendered_text(std::slice::from_ref(c), "recalled-memory");
        assert!(
            !no_badge.contains("[⚠ conflicts with another recalled memory]")
                && !no_badge.contains("[↓ superseded by a newer memory]"),
            "a chunk with no edge renders no badge: {no_badge}"
        );

        eprintln!(
            "WITNESS #303-M1 badges=1 header=trusted endpoints_control=no-badge no_edge_control=no-badge"
        );
    }

    /// #303 S4 acceptance item 2 (note 15730), the two parts split A left open, witnessed over
    /// **stored** edges (no fixture-fed renderer):
    ///
    /// - a stored `supersedes` row renders `↓ superseded by a newer memory` on the **superseded**
    ///   member and ranks it last;
    /// - when one side of a stored `contradicts` pair is itself superseded, that member is demoted
    ///   silently and **no** conflict badge renders on either side (the under-specified case,
    ///   decided: no half-conflict state).
    ///
    /// The row is written straight into the store because `classify_edges` deliberately never mints
    /// `supersedes` (§13.7 reserves the supersede judge; a wrong supersede drops a correct answer).
    #[test]
    fn a_stored_supersedes_row_demotes_last_and_silences_the_conflict_it_touches() {
        let dir =
            std::env::temp_dir().join(format!("jack-dynmem-supersedes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = open_vector_store(&dir);
        let tagged = |id: &str, text: &str, edges: serde_json::Value| {
            Chunk::new(
                id,
                text,
                Vec::new(),
                None,
                None,
                Some(json!({ "sessionId": "sess-sup", "edges": edges })),
            )
        };
        add_chunk(
            &mut store,
            tagged("a", "the deploy port is 8080", json!([])),
        )
        .expect("chunk a");
        add_chunk(
            &mut store,
            tagged(
                "b",
                "the deploy port is 9090",
                json!([{ "rel": "contradicts", "to": "a" }]),
            ),
        )
        .expect("chunk b");
        add_chunk(
            &mut store,
            tagged(
                "c",
                "the deploy port is 8080 and it is final",
                json!([{ "rel": "supersedes", "to": "a" }]),
            ),
        )
        .expect("chunk c");

        let deps = StoreRecall::from_shared(
            Arc::new(Mutex::new(store)),
            RecallScope::session("sess-sup"),
        );
        let items = jack_dynmem::recall_for_request(
            "the deploy port is",
            &deps,
            jack_dynmem::RecallOptions {
                transcript_k: 10,
                decisions_k: 0,
                cap: 8,
                expansion: false,
            },
        );
        let a = items.iter().find(|i| i.id == "a").expect("a recalled");
        let b = items.iter().find(|i| i.id == "b").expect("b recalled");

        // ↓ comes from the stored row, on the superseded member, as an *incoming* annotation.
        assert!(
            a.links.contains(&jack_dynmem::Link {
                rel: jack_dynmem::Relation::Supersedes,
                to: "c".to_string(),
                incoming: true,
            }),
            "the superseded member carries the derived ↓ row: {a:?}"
        );
        // The conflict that touches a superseded partner is silenced on BOTH sides.
        assert!(
            !a.links
                .iter()
                .any(|l| l.rel == jack_dynmem::Relation::Contradicts),
            "no half-conflict on the superseded member: {a:?}"
        );
        assert!(
            !b.links
                .iter()
                .any(|l| l.rel == jack_dynmem::Relation::Contradicts),
            "no ⚠ pointing at a silently demoted partner: {b:?}"
        );
        let ordinal = items.iter().position(|i| i.id == "a").expect("a is ranked");
        assert_eq!(
            ordinal,
            items.len() - 1,
            "the superseded item is kept and ranked last: {:?}",
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>()
        );

        let rendered = rendered_text(&items, "recalled-memory");
        assert!(
            rendered.contains("[↓ superseded by a newer memory]"),
            "↓ renders from the stored supersedes row: {rendered}"
        );
        assert!(
            !rendered.contains("⚠"),
            "the demoted conflict renders no warning on either side: {rendered}"
        );

        eprintln!(
            "WITNESS #303-M1b stored=supersedes badge=superseded-by-newer ordinal={ordinal} of={} conflict_on_either_side=none",
            items.len()
        );
    }

    /// #545 layer 3: the resolver's `ToolOutput` path, not just the pure helpers. A shed payload
    /// redeemed through the dispatch helper comes back `is_error: false` and carries the original
    /// verbatim; an unknown id comes back `is_error: true` with a message — never an empty success.
    #[test]
    fn the_resolver_returns_the_original_verbatim_and_errors_loudly() {
        let store = jack_dynmem::RecallStore::new();
        let original = "the full tool result\nwith  spaces and\na second line";
        let id = store.stash(original);

        let ok = recall_shed_tool_output(&store, &json!({ "id": id }));
        assert!(
            !ok.is_error,
            "a known handle is not an error: {}",
            ok.content
        );
        assert!(
            ok.content.contains(original),
            "the original appears verbatim in the result: {}",
            ok.content
        );

        let unknown = recall_shed_tool_output(&store, &json!({ "id": "rc-0000000000000000" }));
        assert!(unknown.is_error, "an unknown id must be an error");
        assert!(
            !unknown.content.is_empty(),
            "an error is never empty content — that is the silent lie the contract forbids"
        );

        let malformed = recall_shed_tool_output(&store, &json!({ "id": "not-a-handle" }));
        assert!(malformed.is_error);
        assert!(
            malformed.content.contains("16 hex"),
            "the malformed-id message teaches the shape: {}",
            malformed.content
        );

        let missing = recall_shed_tool_output(&store, &json!({}));
        assert!(
            missing.is_error,
            "a missing id is an input-validation error"
        );
        assert!(
            missing.content.contains("InputValidationError"),
            "the failure is named as a schema problem: {}",
            missing.content
        );
    }

    /// The guard that keeps a layer-2 stub honest: everything the release sheds is redeemable
    /// through the resolver, using only the id printed in the stub the model actually receives.
    #[test]
    fn every_shed_payload_in_a_history_resolves_through_the_resolver() {
        let store = jack_dynmem::RecallStore::new();
        let mut history = vec![Message {
            role: jack_provider::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: json!([{ "type": "text", "text": "R".repeat(64 * 1024) }]),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
        }];
        // The pass never touches the last `keep_recent` messages, so a lone payload is always
        // protected however far over budget it is. Trailing traffic past that window is what puts
        // the target in reach — the same shape `resident.rs` uses.
        for turn in 0..jack_dynmem::DEFAULT_RESIDENT_KEEP_RECENT {
            history.push(Message {
                role: jack_provider::Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: format!("t{turn}"),
                    content: json!([{ "type": "text", "text": "x".repeat(1024) }]),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
            });
        }
        let stats = release_resident_into(
            &mut history,
            // A SMALL budget: the shipped default is 64 MiB, which a one-payload history never
            // reaches, so a default-limits test would assert nothing and pass vacuously.
            jack_dynmem::ResidentLimits {
                budget_bytes: 16 * 1024,
                ..jack_dynmem::ResidentLimits::default()
            },
            &store,
        );
        assert!(stats.evicted_bytes > 0, "the payload sheds: {stats:?}");

        let ContentBlock::ToolResult { content, .. } = &history[0].content[0] else {
            panic!("structure preserved");
        };
        let stub = content[0]["text"].as_str().expect("text survives");
        let id = stub
            .split('`')
            .find(|part| jack_dynmem::is_recall_id(part))
            .expect("the stub names a handle");
        let output = recall_shed_tool_output(&store, &json!({ "id": id }));
        assert!(
            !output.is_error,
            "the stub's own id resolves: {}",
            output.content
        );
        assert_eq!(
            output
                .content
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n"),
            "R".repeat(64 * 1024),
            "the redeemed body is the original bytes, behind only the one-line locator"
        );
    }

    /// #573: the trigger comes from the §5.1 ruler, and the **tail does not move** with it.
    ///
    /// At the shipped 200k window with `max_tokens = 32_000`: reserve `min(32_000, 20_000) = 20_000`
    /// leaves an effective `180_000`, and 50% of that is `90_000` — 10k **earlier** than the
    /// `window / 2` this replaces, which is the direction the issue asks for. The tail stays
    /// `50_000` because §5.1 has no verbatim-tail concept and #385's measured working set must
    /// survive.
    #[test]
    fn threshold_sets_the_trigger_and_leaves_the_measured_tail_alone() {
        let limits = fold_limits_with_threshold(200_000, 32_000);
        assert_eq!(limits.budget, 90_000, "50% of the effective 180k window");
        assert_eq!(
            limits.tail_token_cap, 50_000,
            "the tail is still window / 4"
        );
        assert_eq!(
            limits.tail_count,
            jack_dynmem::FoldLimits::for_window(200_000).tail_count,
            "the message floor is unchanged"
        );
        assert!(
            limits.budget < jack_dynmem::FoldLimits::for_window(200_000).budget,
            "the threshold engages EARLIER than the window/2 it replaces"
        );
    }

    /// The Jetson's pinned window: 60k gives a 20k trigger, still above the 15k tail, so it is
    /// adopted rather than falling back.
    #[test]
    fn the_jetson_window_adopts_a_trigger_it_can_actually_satisfy() {
        let limits = fold_limits_with_threshold(60_000, 32_000);
        assert_eq!(limits.budget, 20_000, "50% of the effective 40k window");
        assert_eq!(limits.tail_token_cap, 15_000);
        assert!(
            limits.budget > limits.tail_token_cap,
            "a trigger below the tail can never free anything: {limits:?}"
        );
    }

    /// **The regression this guard exists for.** At a 32k window the percentage form yields
    /// `6_000` against an `8_000` tail — a trigger below the tail cap. Adopting it would engage
    /// the fold on every request while keeping the whole tail verbatim: the request never shrinks,
    /// so the fold re-fires forever and releases nothing. The window-derived budget stands instead.
    #[test]
    fn a_trigger_below_the_tail_falls_back_instead_of_spinning() {
        let base = jack_dynmem::FoldLimits::for_window(32_000);
        let limits = fold_limits_with_threshold(32_000, 32_000);
        assert_eq!(
            limits, base,
            "a threshold the tail cannot fit under is refused, not adopted"
        );
        assert_eq!(limits.budget, 16_000, "today's window/2 policy is kept");
        assert!(
            limits.budget > limits.tail_token_cap,
            "and the budget it keeps is satisfiable"
        );
    }

    /// An unknown window resolves to the shipped assumption in **both** derivations, so the two
    /// cannot disagree about which window they are talking about.
    #[test]
    fn an_unknown_window_uses_the_shipped_assumption_on_both_sides() {
        let limits = fold_limits_with_threshold(0, 32_000);
        assert_eq!(limits.budget, 90_000, "the 200k assumption, thresholded");
        assert_eq!(
            limits.tail_token_cap,
            jack_dynmem::FoldLimits::for_window(0).tail_token_cap,
            "the tail resolves the same way `for_window` does"
        );
    }

    /// Every adopted trigger is a real bound: above the tail it must free, and below the window it
    /// must still leave room to regrow. Anything else is neither.
    #[test]
    fn every_adopted_trigger_is_between_the_tail_and_the_window() {
        for window in [40_000usize, 60_000, 128_000, 200_000, 400_000, 1_000_000] {
            let limits = fold_limits_with_threshold(window, 32_000);
            assert!(
                limits.budget > limits.tail_token_cap,
                "window {window}: trigger {} must exceed tail {}",
                limits.budget,
                limits.tail_token_cap
            );
            assert!(
                limits.budget < window,
                "window {window}: trigger {} must stay below the window",
                limits.budget
            );
        }
    }

    /// #573: **the property this issue exists to protect** — a pinned objective and a tier-B
    /// decision survive a fold.
    ///
    /// `inject_pins_first` already puts standing slots and pins ahead of every recall tier, and
    /// `RecallSource::Decision` orders decisions ahead of transcript, so the attachment the fold
    /// installs as its stable prefix carries both. Nine tests cover that ordering
    /// (`crates/jack-dynmem/src/thread.rs`); **none** asserted it *across a fold*, which is the
    /// moment the transcript those items came from is released. That gap is what this pins.
    ///
    /// **What makes this red:** drop the pin from the composed attachment → the pin assertion
    /// fails; drop the decision → the decision assertion fails; fold the prefix away instead of
    /// keeping it → both fail on the folded request.
    #[test]
    fn a_fold_keeps_the_pinned_objective_and_the_decisions_it_recalled() {
        use jack_dynmem::{
            FoldCache, FoldLimits, FoldOutcome, Pin, PinKind, RecallProvenance, RecallSource,
            RecalledItem, ThreadKey,
        };
        use jack_provider::{ContentBlock, Role};

        const PIN: &str = "PIN-BUILD-THE-WIDGET-573";
        const DECISION: &str = "DECISION-THE-DEPLOY-PORT-IS-9090-573";

        let thread = ThreadKey::main("sess-573");
        // Past any budget set below, with plenty of releasable history: a 40-round tool loop, the
        // shape a long session actually has.
        let text = |role: Role, body: String| Message {
            role,
            content: vec![ContentBlock::Text { text: body }],
            is_meta: false,
        };
        let mut history = vec![text(Role::User, "start the widget work".into())];
        for round in 0..40 {
            history.push(text(Role::Assistant, format!("round {round}")));
            history.push(text(Role::User, format!("result {round}")));
        }
        let estimate = |_: &Message| 1usize;
        let tokens: usize = history.iter().map(&estimate).sum();

        // Compose the attachment exactly as the live path does: pins first, then decisions.
        let pin = Pin {
            id: "t1".into(),
            text: PIN.into(),
            topic: "widget".into(),
            kind: PinKind::Objective,
            acknowledged: false,
            turn: 1,
            touched: 1,
        };
        let recalled = vec![RecalledItem {
            id: "d1".into(),
            text: DECISION.into(),
            source: RecallSource::Decision,
            is_prompt: false,
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }];
        let merged = jack_dynmem::inject_pins_first(
            "widget",
            &[],
            std::slice::from_ref(&pin),
            &[],
            &recalled,
            8,
        );
        assert_eq!(
            merged[0].source,
            RecallSource::Pin,
            "the pin leads the attachment: {merged:?}"
        );
        let attachment = crate::agent::attachment_with_header(&merged, "recalled-memory");

        let limits = FoldLimits {
            budget: tokens / 2,
            tail_count: 4,
            tail_token_cap: tokens / 4,
        };
        let mut cache: FoldCache<Message> = FoldCache::new();
        let out = jack_dynmem::fold_history(
            &thread,
            &history,
            tokens,
            limits,
            estimate,
            Some(attachment),
            &mut cache,
        );

        let (prefix, tail) = match out {
            FoldOutcome::Folded { prefix, tail } => (prefix, tail),
            other => panic!("the fold must engage above the budget: {other:?}"),
        };
        let rendered: String = prefix
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            rendered.contains(PIN),
            "the pinned objective survives the fold: {rendered}"
        );
        assert!(
            rendered.contains(DECISION),
            "the tier-B decision survives the fold: {rendered}"
        );
        assert!(
            !tail.is_empty() && tail.len() < history.len(),
            "the tail is bounded and non-empty: {} of {}",
            tail.len(),
            history.len()
        );
    }

    // ---------------------------------------------------------------------------------------------
    // #714: the dense exit line — emitted once per session, and not at all with the switch off.
    // ---------------------------------------------------------------------------------------------

    /// Serialise the `JACK_TRANSCRIPT_DENSE` tests: `DynmemStore::open` and `StoreRecall::from_shared`
    /// read the **process** environment, which is shared across this binary's threads.
    ///
    /// Held for the whole test, restore included, so the switch cannot be put back under another
    /// test's feet.
    fn dense_env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Put `JACK_TRANSCRIPT_DENSE` wherever a test wants it, restoring the previous value on drop.
    struct SwitchGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl SwitchGuard {
        fn set(value: Option<&str>) -> Self {
            let lock = dense_env_lock();
            let previous = std::env::var_os("JACK_TRANSCRIPT_DENSE");
            match value {
                Some(value) => std::env::set_var("JACK_TRANSCRIPT_DENSE", value),
                None => std::env::remove_var("JACK_TRANSCRIPT_DENSE"),
            }
            Self {
                _lock: lock,
                previous,
            }
        }
    }

    impl Drop for SwitchGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("JACK_TRANSCRIPT_DENSE", value),
                None => std::env::remove_var("JACK_TRANSCRIPT_DENSE"),
            }
        }
    }

    /// (a) Switch OFF ⇒ `dense_exit_summary()` is `None`, so the exit site has nothing to log.
    ///
    /// This is the half that is easy to lose: a row of zeroes would satisfy "a line was emitted"
    /// while telling an operator that a tier they never armed had done nothing. Also proves the
    /// guard still consumes the once-token, so a later call cannot sneak one out either.
    #[test]
    fn the_dense_exit_line_is_absent_with_the_switch_off() {
        let _switch = SwitchGuard::set(None);
        let dir = std::env::temp_dir().join(format!("jack-dynmem-714off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = DynmemStore::open(&dir);
        assert!(!store.dense_armed, "an absent switch is off");
        assert!(
            store.dense_exit_summary().is_none(),
            "the switch being off must produce no line at all"
        );
        assert!(
            store.dense_exit_summary().is_none(),
            "and still none on a second ask"
        );

        // The reader carries the same answer, which is the form the armed case is reported from.
        let reader = StoreRecall::from_shared(
            Arc::new(Mutex::new(open_vector_store(dir.join("dynmem")))),
            RecallScope::project(),
        );
        assert!(
            reader.dense_exit_summary().is_none(),
            "a reader built with the switch off must not speak either"
        );
    }

    /// (a, cont.) An explicit `with_dense` is the switch for the store, whatever the env says — the
    /// seam exists to bypass it, so its line must never be suppressed by an unset knob.
    #[test]
    fn an_explicitly_attached_tier_reports_even_with_the_switch_off() {
        let _switch = SwitchGuard::set(None);
        let dir = std::env::temp_dir().join(format!("jack-dynmem-714arm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tier = crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
            },
            std::sync::Arc::new(crate::lesson_embed::StdHttp),
        );
        let store = DynmemStore::open(&dir).with_dense(std::sync::Arc::new(tier));
        let line = store
            .dense_exit_summary()
            .expect("an attached tier reports regardless of the env switch");
        assert!(line.starts_with("jack-transcript-dense:"), "{line}");
    }

    /// The counters increment where the events actually happen: one `search_transcript` is one
    /// count, and the arm is chosen by whether a vector was supplied.
    ///
    /// A `Some` vector on a tier whose model namespaces the row keeps the search hybrid; `None` is
    /// the BM25 fallback. Both go through the REAL pub-API path, so a counter wired at the wrong
    /// seam (or wired to the writer instead of the reader) shows up here rather than only in a
    /// hand-driven unit test of `note_search`.
    #[test]
    fn a_recall_search_counts_the_half_it_ran_on() {
        let _switch = SwitchGuard::set(None);
        let dir = std::env::temp_dir().join(format!("jack-dynmem-714count-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tier = std::sync::Arc::new(crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
            },
            std::sync::Arc::new(crate::lesson_embed::StdHttp),
        ));
        let store = DynmemStore::open(&dir).with_dense(std::sync::Arc::clone(&tier));
        let reader = store.recall_deps(RecallScope::project());

        // No vector ⇒ the search ran on BM25 alone.
        let _ = reader.search_transcript(None, "alpha deploy port", 5);
        assert_eq!(
            tier.stats().bm25_fallbacks,
            1,
            "a sparse search is a fallback"
        );
        assert_eq!(tier.stats().hybrid_recalls, 0, "and not a hybrid one");

        // A vector ⇒ the dense ranking was fused.
        let _ = reader.search_transcript(Some(&[1.0, 0.0]), "alpha deploy port", 5);
        assert_eq!(tier.stats().hybrid_recalls, 1, "a fused search is hybrid");
        assert_eq!(
            tier.stats().bm25_fallbacks,
            1,
            "the earlier one still counts"
        );
    }

    /// (b) Switch ON ⇒ exactly one line, even when the session-end site runs twice.
    ///
    /// The double end is real (`quit` and `terminal-error` both reach the same site), so "once per
    /// session" cannot rest on the call site staying single.
    #[test]
    fn the_dense_exit_line_is_emitted_exactly_once_even_when_the_session_end_fires_twice() {
        let _switch = SwitchGuard::set(Some("1"));
        let log = crate::test_support::install_debug_sink();
        let dir = std::env::temp_dir().join(format!("jack-dynmem-714once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = DynmemStore::open(&dir);
        assert!(store.dense_armed, "the switch is on");

        // A distinctive stand-in for what the tier would format, so the assertions find THIS test's
        // line and not any other session's in the shared file.
        let marker = format!(
            "jack-transcript-dense: looks=0 hits=0 refreshes=0 failures=0 backfills=0 \
             hybrid_recalls=0 bm25_fallbacks=0 marker=714oncetest-{}",
            std::process::id()
        );
        let line = DenseExitLine::default();
        assert!(line.emit_once(Some(marker.clone())), "the first end writes");
        assert!(
            !line.emit_once(Some(marker.clone())),
            "the second end must write nothing"
        );
        assert!(!line.emit_once(store.dense_exit_summary()), "nor a third");

        let written = std::fs::read_to_string(&log).unwrap_or_default();
        let seen = written
            .matches(&format!("marker=714oncetest-{}", std::process::id()))
            .count();
        assert_eq!(
            seen, 1,
            "the line must appear exactly once in the debug log, saw {seen}"
        );
    }

    /// (b, cont.) A second end is a no-op **even when the first wrote nothing** — with the switch
    /// off the answer cannot change mid-session, and the guard is per session, not per outcome.
    #[test]
    fn the_once_guard_is_spent_by_a_silent_first_end() {
        let line = DenseExitLine::default();
        assert!(!line.emit_once(None), "a silent first end writes nothing");
        assert!(
            !line.emit_once(Some("jack-transcript-dense: late".to_string())),
            "the token is already spent"
        );
    }
}
