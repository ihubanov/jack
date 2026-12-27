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
//! Without an armed tier `embed_one` returns `None` and the ranking is sparse — the opt-out arm, an
//! explicit falsy `JACK_TRANSCRIPT_DENSE` — `jack_dynmem::vector::search`'s documented degradation
//! path. Sparse-only recall is *a* working recall, not a stub.
//!
//! [#235]: https://example.invalid/jack/-/issues/235

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_dynmem::{
    add_chunk, chunk_candidate, classify_edges, open_vector_store, open_vector_store_with,
    search_scoped, set_vector, Chunk, Edge, Link, QueryVector, RecallDeps, RecallProvenance,
    RecallSource, RecalledItem, VectorStore, EDGE_CANDIDATES,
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
/// The absolute form (`effective − 13_000`) is unusable for this call site: at the fleet host's pinned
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

/// #801: the cap on rows one **idle backlog pass** embeds.
///
/// Deliberately one `embed_batch` at a time and deliberately smaller than the queue cap: the sweep
/// shares the store's one-at-a-time worker with the live write path, so a pass must never be able to
/// monopolise the batch the turn's own new rows need.
const IDLE_BACKFILL_ROWS: usize = crate::transcript_dense::MAX_BACKFILL_INPUTS / 2;

/// The smallest batch bug #810 pins its measurement on, and the point a retry stops halving.
///
/// A retry halves down to this: when a batch of this size still fails, the row is tried alone and,
/// if it fails alone, it is `Poisoned`.
const MIN_BACKFILL_RETRY: usize = 1;

/// #801 follow-up: how many times the live write queue re-offers a row that its worker could not
/// embed.
///
/// A failed live batch used to be **discarded**, and the dedupe early-return in
/// [`DynmemStore::record`] means the row is never offered again — so one failed batch was a set of
/// permanently sparse rows, which is the operator's 21 → 33 creep. Re-queueing is the fix, and this
/// is the bound on it: past three failed attempts a row is genuinely poisoned (the endpoint refuses
/// it alone too) and is left sparse with the `backfill_poisoned` count naming it, because retrying it
/// forever would keep the worker spinning against a dead endpoint.
const LIVE_BACKFILL_ATTEMPTS: u8 = 3;

/// #801 follow-up: how long [`DynmemStore::flush`] waits at the session exit for the worker it
/// started to finish.
///
/// The exit drain used to run immediately, so it raced the thread and took an empty `pending` far
/// more often than not — the vector was then parked into a process that had already left. The wait
/// has to be long enough for one bulk-deadline batch (`bulk_timeout(32)` is 96 s, and that is the
/// measured 71 s case) and short enough that a dead endpoint does not hang the exit. Two minutes is
/// the ceiling plus the queue drain, still short enough to be logged as an exit rather than a hang.
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// #801: how many `record` calls pass between idle backlog passes.
///
/// The trigger is a counter rather than a clock: `record` runs on the turn path and already holds
/// the store lock, so "every Nth turn" costs no timer, no async and no wakeup, while still leaving
/// the majority of turns untouched. A session of fewer than N turns simply never idles into one.
const IDLE_BACKFILL_EVERY: u32 = 3;

/// The `transcript-embed` line prefix (#801 follow-up), on the `[dynmem]` tag every dynmem record
/// carries.
///
/// The gap this closes: the write path worked and logged **nothing**, and no line anywhere said
/// `transcript-embed`, so a live session could not tell "the seam was never reached" from "the seam
/// ran and the endpoint answered" — both read as an absence in the sink. One line per write-path
/// embed makes the seam observable in the only place a TUI session can be read.
fn embed_line(outcome: &str, id: &str, detail: &str) -> String {
    format!("[dynmem] transcript-embed {outcome}: id={id} {detail}")
}

/// The one-time notice for a tier that is **armed but inert** (#801 follow-up).
///
/// `dense_armed` and `dense` are different questions: the first is the operator's switch, the second
/// is whether an embedder actually resolved. Armed-with-nothing-resolved is a misconfiguration that
/// otherwise looks exactly like a switched-off tier — every write sparse, and no reason given.
fn inert_line() -> String {
    format!(
        "[dynmem] transcript-embed inert: JACK_TRANSCRIPT_DENSE is on but no embedder resolved, so \
         every write stays sparse; set {} and {}",
        jack_config::EMBED_URL_KEYS.join("/"),
        jack_config::EMBED_MODEL_KEYS.join("/")
    )
}

/// #801: the persisted resume cursor for the idle backlog backfill, beside the store it walks.
///
/// A plain decimal row index. The store file is **append-only** and a supersede keeps the superseded
/// row's position (#706), so an index is stable across the appends a session makes — the property
/// that lets an interrupted or bounded pass resume where it stopped instead of re-sweeping from zero
/// and re-embedding (and re-billing) the prefix it has already done.
pub const BACKFILL_CURSOR_FILE: &str = "backfill.cursor";

/// #801: the pid holding a sweep right now, beside the cursor. Its presence is how `jack vitals`
/// can say a pass is in flight — the file is the only thing about a running session that another
/// process can observe, since the store lock is process-local.
///
/// A crash leaves it behind, so the reader checks the pid is still alive rather than trusting it.
pub const BACKFILL_ACTIVE_FILE: &str = "backfill.active";

/// Read the persisted resume cursor. Absent, unreadable or junk is `0` — a sweep from the start is
/// always a correct answer, just a more expensive one, so this never fails an open.
fn read_cursor(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join(BACKFILL_CURSOR_FILE))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// Persist the resume cursor. Best-effort: a lost write costs one re-swept batch, never correctness.
fn write_cursor(dir: &Path, cursor: usize) {
    let path = dir.join(BACKFILL_CURSOR_FILE);
    // Write-then-rename so a reader never sees a half-written number.
    let tmp = path.with_extension("cursor.tmp");
    if std::fs::write(&tmp, cursor.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Holds the in-flight marker for as long as the sweep thread lives (#801).
///
/// Removal is in `Drop`, so every way the thread can end — a finished batch, a failed embed, a
/// poisoned lock, a panic unwinding it — clears the marker. That is what makes "a pass is in
/// flight" in `jack vitals` true rather than a flag somebody has to remember to clear.
struct ActiveSweep(PathBuf);

impl Drop for ActiveSweep {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the marker names a process that is still alive (#801).
///
/// A sweep that panics before its `Drop`, or a `SIGKILL`, leaves the file behind; the pid is the
/// only thing that tells a live pass from that wreckage. `/proc` is Linux-only and this is
/// best-effort by design — an unreadable answer just reports the pass as in flight, which is the
/// harmless direction (it is not a gate).
///
/// Public because `jack vitals` is a **separate process** from the session: it has the store
/// directory and nothing else, and this is the one piece of a running pass that crosses a process
/// boundary.
#[must_use]
pub fn sweep_active(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(BACKFILL_ACTIVE_FILE)) else {
        return false;
    };
    // No pid in the file means a writer that could not record one: trust its presence.
    let Ok(pid) = text.trim().parse::<u32>() else {
        return true;
    };
    Path::new(&format!("/proc/{pid}")).exists()
}

/// How much of the backlog the idle backfill has covered — the **N/M** progress an operator reads.
///
/// Reported rather than only returned: the state that made #801 invisible for weeks was a backfill
/// that computed vectors and never said how much of the store it had reached, so a store stuck at 0
/// of 4733 looked identical to a store with nothing to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackfillProgress {
    /// Rows found already carrying a vector — the N.
    pub vectors: usize,
    /// Rows in the store — the M.
    pub chunks: usize,
    /// Rows this process has persisted a vector for.
    pub written: usize,
    /// Whether a pass is in flight right now.
    pub running: bool,
}

impl BackfillProgress {
    /// `"N of M chunk(s) carry a vector; K backfilled by this session"` — a count, no judgement.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut line = format!(
            "{} of {} chunk(s) carry a vector",
            self.vectors, self.chunks
        );
        if self.written > 0 {
            line.push_str(&format!("; {} backfilled by this session", self.written));
        }
        if self.running {
            line.push_str("; a pass is in flight");
        }
        line
    }
}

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

/// Whether the write seam recorded this chunk as the OPERATOR's own words (#656).
///
/// Fail-closed: a chunk with no flag — every chunk written before #656 — is NOT operator-origin,
/// so it can never earn the #575 own-session exemption and its relative named paths still latch.
fn chunk_operator_origin(chunk: &Chunk) -> bool {
    chunk
        .meta
        .as_ref()
        .and_then(|m| m.get("operatorOrigin"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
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
        // The reader has no live write queue, so it can never have dropped a row. The store that
        // owns the queue reports that counter; this handle is the one the exit site calls.
        exit_summary(self.dense_armed, self.dense.as_deref(), 0)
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
    dropped: usize,
) -> Option<String> {
    if !armed {
        return None;
    }
    let mut line = tier
        .map(crate::transcript_dense::TranscriptDense::summary)
        .unwrap_or_else(|| crate::transcript_dense::DenseStats::default().summary());
    // #801 COVERAGE: only when there is something to say, so the armed-but-inert zero row keeps
    // exactly the shape it had. A drop is the one arm that leaves a row sparse with no retry, so
    // it must be visible on the line an operator already reads.
    if dropped > 0 {
        line.push_str(&format!(" live_dropped={dropped}"));
    }
    Some(line)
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
                        // #656: read back the authorship the write seam stamped. Fail-closed:
                        // an untagged chunk is not operator-origin.
                        operator_origin: chunk_operator_origin(chunk),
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
/// One computed vector awaiting application on the owning thread.
///
/// `row` is `Some(index)` only for a vector the **backlog sweep** produced; the index is what lets
/// the drain advance the persisted resume cursor (#801) once the vector is actually on disk. A live
/// write's own vector carries `None` — it is already at the tail of the store and moves no cursor.
#[derive(Debug)]
struct PendingVector {
    row: Option<usize>,
    id: String,
    vector: Vec<f32>,
}

/// One row waiting for a vector on the **live write** path (#801 follow-up).
///
/// `attempts` is what makes a failed batch recoverable: before it existed the tuple was dropped on
/// any failure and the dedupe early-return in [`DynmemStore::record`] never offered the row again,
/// so a failed batch was a set of permanently sparse rows. The worker bumps it, and re-queues the
/// row until [`LIVE_BACKFILL_ATTEMPTS`] is reached.
#[derive(Debug, Clone)]
struct QueuedRow {
    id: String,
    text: String,
    attempts: u8,
}

/// Named rather than inlined because the field is a `Arc<Mutex<…>>` around it: the triple nesting
/// is what clippy's `type_complexity` rejects, and the name also says what the pairs mean at the
/// drain site in [`DynmemStore::record`].
type PendingVectors = Vec<PendingVector>;

/// Persist the vectors a finished pass parked, whenever the session leaves (#801).
///
/// A **drop guard**, because [`DynmemStore::flush`] has to be reached by every way a session ends,
/// and both drivers have a dozen early `return ExitCode` arms after the store exists — a provider
/// that drops mid-run, a refused session write, a schema failure, a panic unwinding the turn. A
/// call written at each one would miss the next path somebody adds, which is exactly how the
/// single-turn drop went unnoticed for so long.
///
/// Cheap and idempotent: `flush` is a lock, an empty `mem::take` and a no-op drain on every exit
/// that had nothing parked, and a store with no dense tier returns before the lock is taken at all.
/// Dropping several clones of one store therefore costs nothing — the parked queue is shared, so
/// the first drop that finds a vector applies it and the rest find it empty.
#[derive(Debug, Clone)]
pub struct DynmemFlush(DynmemStore);

impl DynmemFlush {
    /// Arm the flush for as long as the returned guard lives.
    #[must_use]
    pub fn arm(store: DynmemStore) -> Self {
        Self(store)
    }
}

impl Drop for DynmemFlush {
    fn drop(&mut self) {
        self.0.flush();
    }
}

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
    /// `JACK_TRANSCRIPT_DENSE` is explicitly falsy — the opt-out, and in which case every write is
    /// the sparse-only write it has always been.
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
    /// Rows written sparsely and **awaiting** a vector, drained by the backfill worker
    /// ([`DynmemStore::kick_backfill`]).
    ///
    /// The queue is what lets one request carry a whole turn's writes: `record` is called per chunk,
    /// but the worker takes up to [`crate::transcript_dense::MAX_BACKFILL_INPUTS`] at a time, so a
    /// turn that writes six chunks costs one round trip rather than six.
    queued: Arc<Mutex<Vec<QueuedRow>>>,
    /// #801: how far the **history backlog** sweep has got, as a row index into the store.
    ///
    /// Distinct from `queued`, which only ever carries rows *this* session wrote. The backlog is
    /// everything already on disk when the session starts, and it was never swept at all before
    /// this: a store that arrived fully sparse stayed fully sparse however many turns ran over it.
    /// A row index is a valid cursor because the file is append-only and a supersede keeps the
    /// superseded row's position (#706).
    sweep_cursor: Arc<AtomicUsize>,
    /// #801: vectors **this process** persisted, for the N/M progress line.
    swept_written: Arc<AtomicUsize>,
    /// #801 COVERAGE: sparse rows the live queue was **too full to take**.
    ///
    /// Counted, not swallowed: a drop is the one path where a row gets no vector and no retry, so
    /// it is the number that explains a coverage gap without a manual backfill. It is reported on
    /// the exit line beside the other counters.
    live_dropped: Arc<AtomicUsize>,
    /// #801 COVERAGE: ids that already burned their attempts **alone**, for this process.
    ///
    /// Without this the re-offer in [`DynmemStore::reoffer_sparse`] defeats
    /// [`LIVE_BACKFILL_ATTEMPTS`]: it restarts `attempts` at 0, and the transcript loop replays
    /// every stored row on every request, so a genuinely poisoned row would be retried forever.
    /// The set is per-process, so the next session gives such a row one more chance.
    given_up: Arc<Mutex<HashSet<String>>>,
    /// #810: rows a bulk drain stepped over because they failed **alone**.
    ///
    /// Counted here rather than left for the caller to infer: the CLI would otherwise have to
    /// diff the cursor against the rows it asked for, which cannot tell a poisoned row from an
    /// already-dense one it skipped over.
    poisoned_skipped: Arc<AtomicUsize>,
    /// #801: `record` calls since the last idle sweep — the trigger, in place of a timer.
    ticks: Arc<AtomicU32>,
    /// At most one backlog sweep in flight.
    sweeping: Arc<AtomicBool>,
    /// #801 follow-up: the debug sink the write path reports into, resolved **once** at construction.
    ///
    /// The bug this exists for: the write path worked and said nothing, and `transcript-embed`
    /// appeared in no line at all, so a live session could not tell "never reached" from "reached
    /// and working". Held as one resolved path rather than re-read per embed because the worker
    /// threads may not touch the environment.
    dense_debug: Option<Arc<PathBuf>>,
    /// Set once the first write proves the tier is **inert** — armed, but with no embedder resolved.
    ///
    /// Per-write would be one line per chunk (the transcript loop replays the whole history every
    /// request), so the notice is emitted once and then stays quiet.
    inert_reported: Arc<AtomicBool>,
}

impl DynmemStore {
    /// Open (or create) the store under `<config_home>/dynmem` — the same directory
    /// [`store_recall`] reads.
    #[must_use]
    pub fn open(config_home: impl AsRef<Path>) -> Self {
        Self::open_with(config_home, jack_dynmem::sqlite::Backend::from_env())
    }

    /// [`DynmemStore::open`] with the backend STATED rather than read from `JACK_DYNMEM_STORE`.
    ///
    /// #252 made sqlite the default, so a case that breaks the flat store to provoke a write failure
    /// is only that case while the backend is pinned — on sqlite the same write is one `UPDATE` and
    /// the `chunks.jsonl` it stands in for is never touched.
    #[must_use]
    pub fn open_with(config_home: impl AsRef<Path>, backend: jack_dynmem::sqlite::Backend) -> Self {
        let dir = config_home.as_ref().join("dynmem");
        // #801: the backlog cursor is PERSISTED, so a bounded pass that stops — or a session that
        // exits mid-sweep — resumes where it left off instead of re-embedding (and re-billing) the
        // prefix it already did. Read it before `dir` is moved into the struct below.
        let sweep_cursor = read_cursor(&dir);
        Self {
            store: Arc::new(Mutex::new(open_vector_store_with(&dir, backend))),
            dir,
            workspace: None,
            // #706: unset is ON since #76. An explicit falsy switch is "no dense tier", not a
            // misconfiguration — the store then writes and recalls exactly as it did before this
            // field existed.
            dense: crate::transcript_dense::TranscriptDense::from_env().map(Arc::new),
            dense_armed: crate::transcript_dense::dense_enabled(),
            backfilling: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(Vec::new())),
            queued: Arc::new(Mutex::new(Vec::new())),
            sweep_cursor: Arc::new(AtomicUsize::new(sweep_cursor)),
            swept_written: Arc::new(AtomicUsize::new(0)),
            live_dropped: Arc::new(AtomicUsize::new(0)),
            given_up: Arc::new(Mutex::new(HashSet::new())),
            poisoned_skipped: Arc::new(AtomicUsize::new(0)),
            ticks: Arc::new(AtomicU32::new(0)),
            sweeping: Arc::new(AtomicBool::new(false)),
            dense_debug: jack_dynmem::debug::sink().map(Arc::new),
            inert_reported: Arc::new(AtomicBool::new(false)),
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

    /// Mark the store armed without attaching a tier — the "armed but inert" state.
    ///
    /// `(dense_armed, dense)` is two separate questions, and this is what sets them apart: the
    /// switch can be on while no embedder resolved, which is the misconfiguration the one-time
    /// notice reports.
    #[must_use]
    pub fn with_dense_armed(mut self, armed: bool) -> Self {
        self.dense_armed = armed;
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
        exit_summary(
            self.dense_armed,
            self.dense.as_deref(),
            self.live_dropped.load(Ordering::Relaxed),
        )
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
    /// `operator_origin` is `true` only when the stored text is the OPERATOR's own words (#656).
    /// The write seam ([`crate::agent::Agent::record_transcript`]) computes it from the turn, and
    /// it is stamped into `meta.operatorOrigin` so the #575 own-session latch exemption can require
    /// it: an own-session chunk carrying a peer's or the harness's text must never drop its
    /// relative named paths.
    pub fn record(&self, session: &str, id: &str, text: &str, operator_origin: bool) {
        let Some((id, text)) = chunk_candidate(id, text) else {
            return;
        };
        let mut store = self.store.lock_ok();
        // #706: apply whatever a finished backfill computed BEFORE this write, on this thread. The
        // worker never touches the store (invariant 1), so this is the only point a vector joins the
        // resident rows, and it is a local append with no network on it. A no-op without a tier.
        self.drain_pending(&mut store);
        // #801: while the lock is already held and the store is in hand, let the idle sweep take its
        // next bounded bite of the BACKLOG (everything already on disk). This sits BEFORE the
        // re-record return below on purpose: the transcript loop replays the whole history every
        // request, so most `record` calls exit early and a tick placed after it would barely ever
        // fire. This is the piece that did not exist at all — only rows written by this session were
        // ever queued, so a store that arrived fully sparse (the operator's 4733 rows) was never
        // swept, however many turns ran.
        self.maybe_sweep(&store);
        // Re-recording is the transcript loop's normal case (every request replays the history).
        // A chunk keeps its original edges; reclassifying later would let a newer turn rewrite an
        // older turn's relations.
        if let Some(existing) = store.chunks.iter().find(|chunk| chunk.id.as_str() == id) {
            // #801 COVERAGE: an existing row is normally covered work, but it can still be
            // SPARSE — dropped when the queue was at its cap, left by a batch that failed, or
            // poisoned. Because this early return sits BEFORE the queueing below, nothing ever
            // offered such a row again and it stayed sparse for good; that is the hole that made
            // steady state cover ~12% of new chunks. This call is replayed for the row every
            // request, so it is the natural place to offer it once more.
            if existing.vec.is_empty() {
                self.reoffer_sparse(id, text);
            }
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
        // #656: the turn's AUTHORSHIP, not just its session. Stamped on every write, so a chunk
        // carrying a peer's or harness's words is recorded as NOT operator-origin and can never
        // earn the #575 own-session exemption.
        meta["operatorOrigin"] = serde_json::Value::from(operator_origin);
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
            // Armed but inert: say so ONCE. A switched-off tier stays quiet, so the two reasons for
            // "no tier" are kept distinct here rather than collapsed.
            if self.dense_armed && !self.inert_reported.swap(true, Ordering::Relaxed) {
                let sink = self.dense_debug.as_deref().map(PathBuf::as_path);
                jack_dynmem::debug::emit(sink, &inert_line());
            }
            return;
        }
        let queued = self.push_queued(QueuedRow {
            id: id.to_string(),
            text: text.to_string(),
            attempts: 0,
        });
        if !queued {
            // #801 COVERAGE: the row is on disk sparse and was NOT queued. Count it and name it —
            // this is the primary path the hole ran through, and a silent drop here is what turned
            // new chunks permanently sparse.
            self.live_dropped.fetch_add(1, Ordering::Relaxed);
            let sink = self.dense_debug.as_deref().map(PathBuf::as_path);
            jack_dynmem::debug::emit(sink, &embed_line("dropped", id, "queue at cap"));
            return;
        }
        self.kick_backfill();
    }

    /// Offer a row that already exists but is still **sparse** one more time (#801 COVERAGE).
    ///
    /// Called from the dedupe early-return in [`DynmemStore::record`], which the transcript loop
    /// reaches for every stored turn on every request. A row is skipped while it is already queued,
    /// so the replay cannot inflate the queue with duplicates; a drop at the cap is counted and
    /// logged once per occurrence rather than silently lost.
    ///
    /// `attempts: 0` on purpose: reaching this seam is fresh evidence — the drop was not the
    /// endpoint's fault — so an earlier poison verdict is worth re-trying.
    fn reoffer_sparse(&self, id: &str, text: &str) {
        if self.dense.is_none() {
            return;
        }
        // Already waiting for the worker: offering it again would only lengthen the queue.
        if let Ok(rows) = self.queued.lock() {
            if rows.iter().any(|row| row.id == id) {
                return;
            }
        }
        // Already burned its attempts ALONE this session. Re-offering restarts `attempts` at 0, and
        // the transcript loop replays every row on every request, so without this a genuinely
        // poisoned row would be re-embedded on every single turn forever.
        if let Ok(given_up) = self.given_up.lock() {
            if given_up.contains(id) {
                return;
            }
        }
        let queued = self.push_queued(QueuedRow {
            id: id.to_string(),
            text: text.to_string(),
            attempts: 0,
        });
        if !queued {
            self.live_dropped.fetch_add(1, Ordering::Relaxed);
            // One line per DROP, not per attempt: this only fires at the cap, so it stays rare,
            // and the id it names is the evidence an operator would otherwise have to guess at.
            let sink = self.dense_debug.as_deref().map(PathBuf::as_path);
            jack_dynmem::debug::emit(sink, &embed_line("dropped", id, "queue at cap"));
            return;
        }
        self.kick_backfill();
    }

    /// Append one row to the live queue, honouring [`BACKFILL_QUEUE_CAP`], and say whether it fitted.
    ///
    /// Bounded so a long-lived session with a dead endpoint cannot grow this without limit. The cap
    /// is a multiple of one batch, so a healthy worker drains the whole queue. A **retry** does not
    /// come through here — the worker re-inserts at the front itself, under the same cap, so the
    /// failing rows keep their place ahead of new work rather than falling behind it.
    ///
    /// The `bool` is load-bearing (#801): a dropped row used to vanish **silently**, and because the
    /// dedupe early-return in [`DynmemStore::record`] sits before the queueing, nothing ever offered
    /// it again. That is the coverage hole — a full queue turned new chunks permanently sparse.
    /// Reporting the drop lets the caller count it and say so.
    fn push_queued(&self, row: QueuedRow) -> bool {
        if let Ok(mut queued) = self.queued.lock() {
            if queued.len() < BACKFILL_QUEUE_CAP {
                queued.push(row);
                return true;
            }
        }
        false
    }

    /// Take the next bounded bite of the **backlog**, every [`IDLE_BACKFILL_EVERY`]th `record`
    /// (#801).
    ///
    /// Runs on the main thread with the store lock already held, and only **collects** work: the
    /// batch's texts are read here (the worker may not touch the store — invariant 1) and handed to
    /// a background thread, so the embed itself still costs the turn nothing. An unarmed tier, an
    /// exhausted backlog, a poisoned lock or a pass already in flight all return at once.
    fn maybe_sweep(&self, store: &VectorStore) {
        if self.dense.is_none() {
            return;
        }
        // A counter, not a clock: the common turn pays one atomic add and returns.
        let tick = self.ticks.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if tick % IDLE_BACKFILL_EVERY != 0 {
            return;
        }
        // Taken BEFORE the range is read, so two passes can never fetch the same rows.
        if self.sweeping.swap(true, Ordering::AcqRel) {
            return;
        }
        let start = self.sweep_cursor.load(Ordering::Relaxed);
        if start >= store.chunks.len() {
            self.sweeping.store(false, Ordering::Release);
            return;
        }
        let end = (start + IDLE_BACKFILL_ROWS).min(store.chunks.len());
        let mut batch: Vec<(usize, String, String)> = Vec::new();
        for (row, chunk) in store.chunks.iter().enumerate().take(end).skip(start) {
            // Already dense: covered. It moves no cursor by itself — the next pass steps over it.
            if !chunk.vec.is_empty() {
                continue;
            }
            let Some(text) = store.text(chunk) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            batch.push((row, chunk.id.clone(), text.into_owned()));
        }
        if batch.is_empty() {
            // Nothing embeddable in this range: step over it rather than re-read it every pass.
            self.sweep_cursor.fetch_max(end, Ordering::Relaxed);
            write_cursor(&self.dir, end);
            self.sweeping.store(false, Ordering::Release);
            return;
        }
        let Some(dense) = self.dense.as_ref().map(Arc::clone) else {
            self.sweeping.store(false, Ordering::Release);
            return;
        };
        let pending = Arc::clone(&self.pending);
        let guard = Arc::clone(&self.sweeping);
        let queued = Arc::clone(&self.queued);
        let backfilling = Arc::clone(&self.backfilling);
        let poisoned = Arc::clone(&self.poisoned_skipped);
        let given_up = Arc::clone(&self.given_up);
        let sink = self.dense_debug.as_ref().map(Arc::clone);
        // #801: the in-flight marker, written before the thread starts and removed by its `Drop` on
        // every way out — a finished batch, a failed embed, a panic. `spawn` drops the closure on
        // error, so a failed spawn removes it too. Vitals reads this to say a pass is running.
        let active = ActiveSweep(self.dir.join(BACKFILL_ACTIVE_FILE));
        let _ = std::fs::write(&active.0, std::process::id().to_string());
        let spawned = std::thread::Builder::new()
            .name("jack-transcript-sweep".to_string())
            .spawn(move || {
                let _active = active;
                let texts: Vec<String> = batch.iter().map(|(_, _, text)| text.clone()).collect();
                // #801 follow-up: the isolating embed, so one poisoned row cannot lose the rows
                // beside it. Its leaf is also a single row, so a full pass still costs a bounded
                // number of requests.
                let outcomes = dense.embed_isolating(&texts);
                if let Ok(mut slots) = pending.lock() {
                    for ((row, id, _), outcome) in batch.iter().zip(&outcomes) {
                        if let crate::transcript_dense::RowOutcome::Landed(vector) = outcome {
                            slots.push(PendingVector {
                                row: Some(*row),
                                id: id.clone(),
                                vector: vector.clone(),
                            });
                        }
                    }
                }
                // A row the endpoint could not take ALONE is re-offered on the live queue: the drain
                // advances the cursor past an unlanded row (it moves to `highest + 1`), so without
                // this the row would be stranded sparse by the very pass that should have covered
                // it. The live queue is where a bounded retry lives — and it needs a WORKER, or the
                // rows would sit there until some later `record` happened to kick one, which a
                // finished session may never make.
                let mut re_queued = false;
                if let Ok(mut rows) = queued.lock() {
                    for ((_, id, text), outcome) in batch.iter().zip(&outcomes) {
                        if matches!(outcome, crate::transcript_dense::RowOutcome::Poisoned(_)) {
                            rows.push(QueuedRow {
                                id: id.clone(),
                                text: text.clone(),
                                attempts: 0,
                            });
                            re_queued = true;
                        }
                    }
                }
                if re_queued {
                    spawn_backfill_worker(
                        backfilling,
                        Arc::clone(&queued),
                        Arc::clone(&pending),
                        poisoned,
                        given_up,
                        dense,
                        sink,
                    );
                }
                // Reset on every path: a guard left set would wedge the sweep forever.
                guard.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.sweeping.store(false, Ordering::Release);
        }
    }

    /// Spawn the one backfill worker, unless one is already in flight (#706).
    ///
    /// The same one-at-a-time discipline the dense reader uses (#434): a swap that finds the guard
    /// already set means a worker is running, and this call joins it instead of queueing a second
    /// embed of the same shared endpoint. The worker drains the queue, parks the vectors in
    /// `pending`, and clears the guard on **every** exit path.
    fn kick_backfill(&self) {
        let Some(dense) = self.dense.as_ref().map(Arc::clone) else {
            return;
        };
        spawn_backfill_worker(
            Arc::clone(&self.backfilling),
            Arc::clone(&self.queued),
            Arc::clone(&self.pending),
            Arc::clone(&self.poisoned_skipped),
            Arc::clone(&self.given_up),
            dense,
            self.dense_debug.as_ref().map(Arc::clone),
        );
    }
}

/// Start the one backfill worker (#706), if none is in flight.
///
/// Free rather than a method so the idle **sweep** can start a worker for the rows it re-queues: it
/// runs on its own thread and holds no `&DynmemStore` (a worker may not touch the store — invariant
/// 1), so it needs only these handles.
///
/// The guard is the only thing bounding concurrency, so every exit path clears it — a failed spawn
/// here, and the `Drop`-free explicit store at the end of the closure. The closure cannot unwind
/// without reaching its clear because the only panics possible are a poisoned lock, which the
/// `.ok()`/`Err(_)` arms turn into an empty batch.
fn spawn_backfill_worker(
    guard: Arc<AtomicBool>,
    queued: Arc<Mutex<Vec<QueuedRow>>>,
    pending: Arc<Mutex<PendingVectors>>,
    poisoned: Arc<AtomicUsize>,
    given_up: Arc<Mutex<HashSet<String>>>,
    dense: Arc<crate::transcript_dense::TranscriptDense>,
    sink: Option<Arc<PathBuf>>,
) {
    if guard.swap(true, Ordering::AcqRel) {
        return;
    }
    let busy = Arc::clone(&guard);
    let spawned = std::thread::Builder::new()
        .name("jack-transcript-backfill".to_string())
        .spawn(move || {
            // Rounds of one batch each while there is work, so the retry a failed row goes back
            // into is actually run by THIS thread instead of waiting for a later `record` that a
            // single-turn session may never make. Bounded: every round takes at most
            // `MAX_BACKFILL_INPUTS` rows and only failures come back, so a dead endpoint costs at
            // most `LIVE_BACKFILL_ATTEMPTS` rounds per row and then stops.
            for _ in 0..=LIVE_BACKFILL_ATTEMPTS {
                // Take one batch. The bound is read BEFORE `drain` borrows the queue mutably:
                // `rows.len()` inside the `drain` argument would be an immutable borrow of the same
                // value the call is already borrowing mutably (E0502).
                let batch: Vec<QueuedRow> = match queued.lock() {
                    Ok(mut rows) => {
                        let take = rows.len().min(crate::transcript_dense::MAX_BACKFILL_INPUTS);
                        rows.drain(..take).collect()
                    }
                    Err(_) => Vec::new(),
                };
                if batch.is_empty() {
                    break;
                }
                let texts: Vec<String> = batch.iter().map(|row| row.text.clone()).collect();
                // #801 follow-up: the ISOLATING embed, not `embed_batch`. `embed_batch` is the
                // interactive shape — one 20 s deadline, no halving, no retry — and a full batch of
                // long chunks measured 71 s against it (#810), so every full live batch timed out
                // and was dropped with its vectors. This is the live-write half of the same defect
                // #810 fixed for the bulk drain.
                let outcomes = dense.embed_isolating(&texts);
                let mut retry: Vec<QueuedRow> = Vec::new();
                let mut slots = pending.lock().ok();
                for (row, outcome) in batch.iter().zip(&outcomes) {
                    match outcome {
                        crate::transcript_dense::RowOutcome::Landed(vector) => {
                            if let Some(slots) = slots.as_mut() {
                                slots.push(PendingVector {
                                    row: None,
                                    id: row.id.clone(),
                                    vector: vector.clone(),
                                });
                            }
                            // #801 follow-up: the landed half of the per-embed record. Emitted here
                            // rather than at the drain because this is the seam that actually
                            // reached the endpoint — the drain only applies what this returned.
                            jack_dynmem::debug::emit(
                                sink.as_deref().map(PathBuf::as_path),
                                &embed_line("landed", &row.id, &format!("dims={}", vector.len())),
                            );
                        }
                        // A row the endpoint could not take ALONE. There is no cursor here to skip
                        // it with, so the only way it does not stay sparse forever is to offer it
                        // again — the dedupe early-return in `record` never does so on its own.
                        // Bounded, so a genuinely poisoned row cannot spin forever.
                        crate::transcript_dense::RowOutcome::Poisoned(cause) => {
                            let retryable = row.attempts < LIVE_BACKFILL_ATTEMPTS;
                            jack_dynmem::debug::emit(
                                sink.as_deref().map(PathBuf::as_path),
                                &embed_line(
                                    if retryable { "retry" } else { "poisoned" },
                                    &row.id,
                                    &format!("attempt={} {cause}", row.attempts + 1),
                                ),
                            );
                            if retryable {
                                retry.push(QueuedRow {
                                    attempts: row.attempts + 1,
                                    ..row.clone()
                                });
                            } else {
                                // The counters an operator's exit line already prints, because this
                                // is the one arm that leaves the row sparse for good.
                                poisoned.fetch_add(1, Ordering::Relaxed);
                                // And remember the id: `reoffer_sparse` restarts `attempts`, so the
                                // bound above only holds if this session stops offering it.
                                if let Ok(mut done) = given_up.lock() {
                                    done.insert(row.id.clone());
                                }
                            }
                        }
                    }
                }
                drop(slots);
                // Prepended, so the retries keep their relative order ahead of anything a concurrent
                // `record` queued while this round ran.
                if let Ok(mut rows) = queued.lock() {
                    for row in retry.into_iter().rev() {
                        if rows.len() < BACKFILL_QUEUE_CAP {
                            rows.insert(0, row);
                        }
                    }
                }
            }
            // Reset on every path, including a failed embed and a poisoned lock: a guard left set
            // would wedge the tier forever.
            busy.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        // A failed spawn must not leave the guard set, exactly as the reader's refresh must not.
        guard.store(false, Ordering::Release);
    }
}

// Re-opened rather than moved: `spawn_backfill_worker` is free so the sweep thread can call it, and
// splitting the type's methods across two blocks is how the free function sits between them.
impl DynmemStore {
    /// Apply every vector a finished backfill computed (#706) — **main-thread only**.
    ///
    /// Called at the top of [`DynmemStore::record`] and again at the session exit
    /// ([`DynmemStore::flush`]) so the store is only ever mutated by the thread that owns it
    /// (invariant 1). `set_vector` appends a superseding line and updates the resident row in place,
    /// so the text's statistics do not move and the vector is recallable at once.
    fn drain_pending(&self, store: &mut VectorStore) {
        let Some(dense) = self.dense.as_ref() else {
            return;
        };
        let ready: Vec<PendingVector> = match self.pending.lock() {
            Ok(mut slots) => std::mem::take(&mut *slots),
            Err(_) => return,
        };
        // `ready` was `mem::take`n above, so a `break` out of the loop would drop every slot it had
        // not reached yet — the vectors are already paid for by an embed round trip, so losing them
        // again is exactly the #801 bug one level down. The untouched remainder is re-parked below.
        let mut applied = 0usize;
        let mut highest_row = None;
        for (index, slot) in ready.iter().enumerate() {
            // The two "not written" arms are NOT the same case and are handled differently:
            //
            //   * `Ok(false)` — the row is gone from the store, so nothing can ever be written for
            //     it. It is stepped over and dropped: re-parking it would retry a row that cannot
            //     come back. The cursor does not stop on it, because there is nothing there to
            //     cover.
            //   * `Err` — the row exists but its text could not be read back (a truncated or
            //     replaced file), which may well recover. The drain STOPS here, so the cursor stays
            //     at that row and the next pass retries it, and the slot is re-parked.
            match set_vector(store, &slot.id, &slot.vector, dense.model()) {
                Ok(true) => {
                    applied = index + 1;
                    self.swept_written.fetch_add(1, Ordering::Relaxed);
                    // #801: a swept row is only *covered* once its vector is on disk. Advancing
                    // past a row whose write failed would strand it forever, so the cursor moves
                    // only here.
                    if let Some(row) = slot.row {
                        highest_row = Some(highest_row.map_or(row, |held: usize| held.max(row)));
                    }
                }
                Ok(false) => applied = index + 1,
                Err(_) => break,
            }
        }
        if applied < ready.len() {
            // Re-park the untouched remainder — live-write slots (`row: None`) included, since they
            // belong to the same drained queue. Prepended so the retry keeps its original order.
            if let Ok(mut slots) = self.pending.lock() {
                let mut rest: Vec<PendingVector> = ready.into_iter().skip(applied).collect();
                rest.append(&mut *slots);
                *slots = rest;
            }
        }
        if let Some(row) = highest_row {
            let next = row + 1;
            self.sweep_cursor.fetch_max(next, Ordering::Relaxed);
            write_cursor(&self.dir, next);
        }
    }

    /// Persist whatever vectors a finished pass left parked, right now, on this thread (#801).
    ///
    /// The drain in [`DynmemStore::record`] only runs when a **later** request arrives, which is why
    /// a single-turn session used to compute its vectors, log them, and then discard them: the turn
    /// ended and nothing called `record` again. The session-exit site calls this so the process's
    /// last turn reaches disk. Returns how many vectors were applied.
    pub fn flush(&self) -> usize {
        if self.dense.is_none() {
            return 0;
        }
        // #801 follow-up: wait, BOUNDED, for the worker before draining. Without this the exit drain
        // races the thread it just started: `flush` would take an empty `pending` and the vector
        // would be parked a moment later, into a process that is already leaving. That race is the
        // single-turn half of this bug, and the retry loop above makes the worker live longer, so
        // the wait is now load-bearing rather than incidental.
        //
        // The bound is a real deadline and not "spin until quiet": a dead endpoint must not turn a
        // session exit into a hang, so whatever has not landed by then is simply left (the row stays
        // sparse, and the credential-free bulk drain is still the recovery path).
        //
        // A queue with nobody working it is exactly the state a sweep's re-queue can leave, and also
        // what a failed spawn leaves, so the loop re-kicks rather than only waiting: without that a
        // kill between spawn and start would burn the whole deadline for nothing.
        let deadline = std::time::Instant::now() + FLUSH_WAIT;
        loop {
            if self.backfilling.load(Ordering::Acquire) || self.sweeping.load(Ordering::Acquire) {
                // A worker or a sweep is mid-flight: its vectors land in `pending` shortly.
            } else if self
                .queued
                .lock()
                .map(|rows| !rows.is_empty())
                .unwrap_or(false)
            {
                self.kick_backfill();
            } else {
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let before = self.swept_written.load(Ordering::Relaxed);
        let mut store = self.store.lock_ok();
        self.drain_pending(&mut store);
        self.swept_written.load(Ordering::Relaxed) - before
    }

    /// N/M progress over the vector backlog (#801), as `jack vitals` reports it.
    ///
    /// Counts the way the store holds the rows: a duplicate id is one row (last wins), exactly as
    /// [`jack_dynmem::open_vector_store`] collapses it.
    #[must_use]
    pub fn backfill_progress(&self) -> BackfillProgress {
        let store = self.store.lock_ok();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut chunks = 0usize;
        let mut vectors = 0usize;
        for chunk in &store.chunks {
            if !seen.insert(chunk.id.as_str()) {
                continue;
            }
            chunks += 1;
            if !chunk.vec.is_empty() {
                vectors += 1;
            }
        }
        BackfillProgress {
            vectors,
            chunks,
            written: self.swept_written.load(Ordering::Relaxed),
            // The two in-process guards cover THIS process; the marker covers a pass started by
            // another one, which is the only case a separate `jack vitals` can ever see.
            running: self.sweeping.load(Ordering::Relaxed)
                || self.backfilling.load(Ordering::Relaxed)
                || sweep_active(&self.dir),
        }
    }

    /// The persisted resume cursor, as the next bulk batch would read it (#801 follow-up).
    ///
    /// Read under no lock: it is an atomic mirror of `<dir>/backfill.cursor`, and a report that is
    /// one row stale is a report, not a correctness input.
    #[must_use]
    pub fn backfill_cursor(&self) -> usize {
        self.sweep_cursor.load(Ordering::Relaxed)
    }

    /// How many rows this process has **poisoned** — stepped over because they failed alone (#810).
    ///
    /// A cumulative count for the run's summary, because [`BatchOutcome::Poisoned`] says only that
    /// *this* batch poisoned one. The alternative is for the caller to diff the cursor against the
    /// rows it asked for, which cannot tell a skipped poisoned row from a dense one it passed over.
    #[must_use]
    pub fn backfill_poisoned(&self) -> usize {
        self.poisoned_skipped.load(Ordering::Relaxed)
    }

    /// Put the cursor back to `row` so a later pass re-covers rows it had already stepped over.
    ///
    /// A poisoned row is stepped over and **stays sparse**, and the cursor never returns to it on
    /// its own — so without a rewind the operator's 5 rows (§811, cursors 3207–4179) would sit
    /// vector-less forever even once the chunk-window fix makes them embeddable.
    ///
    /// Only ever moves **back**: a forward value would skip the rows in between. Re-covering is
    /// cheap and correct because a row that already has a vector is passed over without a request.
    pub fn rewind_backfill(&self, row: usize) {
        let row = row.min(self.store.lock_ok().chunks.len());
        // `fetch_min` rather than a plain store, for the same reason as the narrowest window wins:
        // of two concurrent rewinds the earlier row is the one that re-covers the most.
        self.sweep_cursor.fetch_min(row, Ordering::Relaxed);
        write_cursor(&self.dir, row);
    }

    /// Take ONE bounded batch of the backlog and land it, **on this thread** (#801 follow-up).
    ///
    /// This is the bulk path `jack transcript backfill` drives: unlike [`DynmemStore::maybe_sweep`]
    /// it is not counter-triggered, it takes the batch size the caller asked for, and it embeds and
    /// applies in the same call, so the caller sees a durable cursor move rather than a parked
    /// vector that only a later `record` would ever drain.
    ///
    /// The two properties the idle sweep already has are deliberately preserved:
    ///
    /// * the batch is read from the **persisted** cursor, so an interrupted bulk run resumes rather
    ///   than re-embedding (and re-billing) the prefix;
    /// * the cursor advances **only past a row whose vector actually landed** — through
    ///   [`set_vector`]'s own `Ok(true)` — so a failed write strands the row for the next pass
    ///   instead of stepping over it. [`DynmemStore::drain_pending`] is not reused directly because
    ///   it drains a queue shared with the live write path; the semantics are.
    ///
    /// # A failed request halves and retries (#810)
    ///
    /// A request the endpoint can finish is a request that finishes, but a batch that is too big for
    /// the box in front of it never will. So a failed request is retried at half the size, from the
    /// **same start row**, and halving continues down to a single row. The start row is unchanged,
    /// so a halved retry re-embeds no row a wider attempt had not already failed on — the prefix the
    /// wider attempt covered is simply the same prefix, and nothing is skipped or paid for twice.
    ///
    /// A single row that still fails alone is **poisoned**: it moves the cursor PAST it so the
    /// backlog does not wedge on it forever (1 643 rows sat behind one such row at cursor 3207 on
    /// the operator's store). The cause is returned so the run can say what it was.
    ///
    /// `limit` is clamped to [`crate::transcript_dense::MAX_BACKFILL_INPUTS`], which is what one
    /// request is: the caller paces **requests**, so a larger `--limit` is a larger loop, not a
    /// larger request.
    pub fn backfill_batch(&self, limit: usize) -> BatchOutcome {
        let Some(dense) = self.dense.as_ref().map(Arc::clone) else {
            return BatchOutcome::Unarmed;
        };
        let mut store = self.store.lock_ok();
        let start = self.sweep_cursor.load(Ordering::Relaxed);
        if start >= store.chunks.len() {
            return BatchOutcome::Exhausted;
        }
        let end = start
            .saturating_add(limit.min(crate::transcript_dense::MAX_BACKFILL_INPUTS))
            .min(store.chunks.len());
        // Collected while the lock is held: the texts are read by seek here, never by the embedder.
        let mut batch: Vec<(usize, String, String)> = Vec::new();
        for (row, chunk) in store.chunks.iter().enumerate().take(end).skip(start) {
            if !chunk.vec.is_empty() {
                continue;
            }
            let Some(text) = store.text(chunk).map(std::borrow::Cow::into_owned) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            batch.push((row, chunk.id.clone(), text));
        }
        if batch.is_empty() {
            // Nothing embeddable in this range: step the cursor over it so the next batch is not a
            // re-read of the same rows. This is the same answer `maybe_sweep` gives.
            self.sweep_cursor.fetch_max(end, Ordering::Relaxed);
            write_cursor(&self.dir, end);
            return BatchOutcome::Skipped { cursor: end };
        }

        // Halve and retry (#810). `take` is the size of the NEXT attempt; it shrinks by half after
        // every failure and stops at one row, so this loop is at most `log2(batch.len())` wide and
        // the final attempt is always a single row.
        let mut take = batch.len();
        loop {
            let texts: Vec<String> = batch
                .iter()
                .take(take)
                .map(|(_, _, text)| text.clone())
                .collect();
            match dense.embed_bulk(&texts) {
                Ok(vectors) => {
                    // A halved batch covers fewer rows, so the cursor stops at the last one it
                    // actually landed rather than at the full range it asked for.
                    return self.land(&mut store, &batch[..take], vectors, start);
                }
                Err(cause) => {
                    if take > MIN_BACKFILL_RETRY {
                        // `(take + 1) / 2` rather than `take / 2` so the halving always makes
                        // progress on an odd size (7 -> 4 -> 2 -> 1) instead of stalling at 1.
                        take = take.div_ceil(2);
                        continue;
                    }
                    // One row, alone, and it still failed: skip it so the drain can continue past
                    // it. The cursor moves one row on and the cause rides back to the caller.
                    let next = batch[0].0 + 1;
                    self.sweep_cursor.fetch_max(next, Ordering::Relaxed);
                    write_cursor(&self.dir, next);
                    self.poisoned_skipped.fetch_add(1, Ordering::Relaxed);
                    return BatchOutcome::Poisoned {
                        cursor: next,
                        cause: cause.to_string(),
                    };
                }
            }
        }
    }

    /// Land `vectors` against the first rows of `batch` and move the cursor past what landed.
    ///
    /// Split out of [`DynmemStore::backfill_batch`] so the halved-retry loop there stays about the
    /// retry policy and not about the write. `start` is the cursor the batch began at, which is also
    /// what a batch that lands nothing reports.
    fn land(
        &self,
        store: &mut VectorStore,
        batch: &[(usize, String, String)],
        vectors: Vec<Vec<f32>>,
        start: usize,
    ) -> BatchOutcome {
        let Some(dense) = self.dense.as_ref() else {
            return BatchOutcome::Unarmed;
        };
        let mut covered = 0usize;
        // Where the cursor may go. Every arm sets it, so it cannot be forgotten: a landed vector
        // and a vanished row are both stepped over, and a failed WRITE stays ON the row so the
        // retry lands there rather than past it.
        let mut next = start;
        let mut write_error: Option<std::io::Error> = None;
        for ((row, id, _), vector) in batch.iter().zip(vectors) {
            match set_vector(store, id, &vector, dense.model()) {
                Ok(true) => {
                    covered += 1;
                    self.swept_written.fetch_add(1, Ordering::Relaxed);
                    next = row + 1;
                }
                // The row is gone from the store, so nothing can ever be written for it. It is
                // stepped over exactly as `drain_pending` does — an all-gone batch therefore ends
                // at `end` rather than being re-read forever.
                Ok(false) => next = row + 1,
                // The row exists but could not be written: the drain stops here and the cursor
                // stays ON it, so the next batch retries it instead of skipping a sparse row.
                Err(err) => {
                    write_error = Some(err);
                    next = *row;
                    break;
                }
            }
        }
        self.sweep_cursor.fetch_max(next, Ordering::Relaxed);
        write_cursor(&self.dir, next);
        if let Some(err) = write_error {
            // A write failure is a different thing from the request failure `Poisoned` names, and
            // it must keep the cursor ON the row — but it still carries its cause (#810).
            return BatchOutcome::Failed {
                cursor: next,
                cause: format!("the vector could not be written to the store: {err}"),
            };
        }
        if covered == 0 && next == start {
            // Nothing landed and the cursor could not move: reporting this as "covered" would let
            // the caller loop without visible progress.
            return BatchOutcome::Failed {
                cursor: start,
                cause: "the batch held no row that could be written".to_string(),
            };
        }
        BatchOutcome::Covered {
            covered,
            cursor: next,
        }
    }

    /// Number of chunks currently in the store (diagnostics / tests).
    #[must_use]
    pub fn size(&self) -> usize {
        self.store.lock_ok().chunks.len()
    }
}

/// What one [`DynmemStore::backfill_batch`] did (#801 follow-up).
///
/// Reported rather than collapsed into a count because the caller has to tell the outcomes apart to
/// say anything honest: an unarmed tier is a refusal, an exhausted store is a finished job, a
/// skipped range is progress that covered nothing, a failure must not read as progress at all, and a
/// poisoned row is progress that also has to be named.
///
/// `Clone` but not `Copy`: [`Self::Failed`] and [`Self::Poisoned`] carry the cause as a `String`
/// (#810), which is the whole point of the arm — a caller that only saw a marker could not tell an
/// operator anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchOutcome {
    /// No dense tier is attached, so no row can be embedded.
    Unarmed,
    /// The cursor is already at (or past) the end of the store.
    Exhausted,
    /// The range held nothing embeddable; the cursor was stepped over it. No request was made.
    Skipped {
        /// Where the cursor now stands.
        cursor: usize,
    },
    /// `covered` rows carry a vector that landed; the cursor is `cursor`.
    Covered {
        /// Rows this batch persisted a vector for.
        covered: usize,
        /// Where the next batch resumes.
        cursor: usize,
    },
    /// The embed failed; no row was written and the cursor did not move.
    ///
    /// This arm now carries the **cause** (#810). It used to be a bare marker, which left the CLI
    /// able to say only that something had failed — no status, no timeout, no body, nothing an
    /// operator could act on.
    Failed {
        /// The unchanged cursor.
        cursor: usize,
        /// Why, already redacted.
        cause: String,
    },
    /// One row failed **alone**, after the batch had been halved down to it, so the cursor was
    /// advanced PAST it (#810).
    ///
    /// This is the difference between a poisoned row and a failed one, and it is what unsticks a
    /// drain: 1 643 rows sat behind a single row that could not be embedded at cursor 3207. The row
    /// is not retried by this run — the cursor has gone by — but it is still sparse, so a later run
    /// after the cause is fixed will reach it once the backlog ahead of it is drained and the cursor
    /// is reset or the store re-swept from the start.
    Poisoned {
        /// Where the cursor now stands: one past the skipped row.
        cursor: usize,
        /// Why the row failed, already redacted.
        cause: String,
    },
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
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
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
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: jack_dynmem::malformed_id_message(id),
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
        };
    }
    match jack_dynmem::redeem_recall(store, id) {
        Ok(redeemed) => crate::ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: jack_dynmem::render_redeemed(&redeemed),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        },
        Err(error) => crate::ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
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
    use jack_provider::Origin;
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
                origin: Origin::Legacy,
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
                origin: Origin::ToolRound,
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
            origin: Origin::Legacy,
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
                origin: Origin::Legacy,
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
                origin: Origin::ToolRound,
            },
        ]
    }

    fn drive_writes(limits: ResidentLimits) -> Vec<usize> {
        let mut history = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "go".into() }],
            is_meta: false,
            origin: Origin::Legacy,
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
    use jack_provider::{ContentBlock, Origin};
    use serde_json::json;
    use std::time::Duration;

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
        store.record("sess-e", "a", "the deploy port is 8080", true);
        store.record("sess-e", "b", "the deploy port is 9090", true);
        store.record("sess-e", "c", "please water the plants tomorrow", true);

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
        store.record("sess-w", "w1", "the alpha deploy port is 8080", true);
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
        store.record("sess-u", "u1", "the beta deploy port is 9090", true);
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
        store.record("sess-badge", "a", "the deploy port is 8080", true);
        store.record("sess-badge", "b", "the deploy port is 9090", true);
        store.record("sess-badge", "c", "please water the plants tomorrow", true);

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
            with_badge.contains("retrieved from a memory store"),
            "the recalled-memory frame rides the same block: {with_badge}"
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
            origin: Origin::ToolRound,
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
                origin: Origin::ToolRound,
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

    /// The fleet host's pinned window: 60k gives a 20k trigger, still above the 15k tail, so it is
    /// adopted rather than falling back.
    #[test]
    fn the_fleet_window_adopts_a_trigger_it_can_actually_satisfy() {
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
            origin: Origin::Legacy,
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
            FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail),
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
        let _switch = SwitchGuard::set(Some("0"));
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
        let _switch = SwitchGuard::set(Some("0"));
        let dir = std::env::temp_dir().join(format!("jack-dynmem-714arm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tier = crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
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
                max_tokens: None,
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

    // ---- #801: the exit drain, the re-park, the cursor and the backlog sweep -------------------

    /// A transport that answers every request with one fixed-width vector per input.
    ///
    /// It touches no socket, so the sweep and the drain are driven deterministically; it is
    /// deliberately permissive about the input count because the sweep decides the batch size.
    struct Echo(usize);

    impl crate::lesson_embed::EmbedTransport for Echo {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: std::time::Duration,
        ) -> Result<crate::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs = request["input"].as_array().map_or(0, Vec::len);
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|i| {
                    let mut vector = vec![0.0_f64; self.0];
                    vector[i % self.0] = 1.0;
                    json!({ "embedding": vector })
                })
                .collect();
            Ok(crate::lesson_embed::Reply {
                status: 200,
                body: json!({ "data": data }).to_string().into_bytes(),
            })
        }
    }

    fn dense() -> Arc<crate::transcript_dense::TranscriptDense> {
        Arc::new(crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            Arc::new(Echo(4)),
        ))
    }

    /// A scratch config home whose name is unique per test, already created on disk.
    ///
    /// It is a **config home**, not a store dir: [`DynmemStore::open`] appends `dynmem`, and the
    /// cursor tests write beside it.
    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-dynmem-801-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Seed `rows` as sparse rows on disk, so a later open reads them as `OnDisk`.
    fn seed(home: &Path, rows: &[(&str, &str)]) -> DynmemStore {
        seed_on(home, rows, jack_dynmem::sqlite::Backend::from_env())
    }

    /// [`seed`] with the backend stated: for a case whose premise is about ONE store's own file.
    fn seed_on(
        home: &Path,
        rows: &[(&str, &str)],
        backend: jack_dynmem::sqlite::Backend,
    ) -> DynmemStore {
        let mut raw = open_vector_store_with(home.join("dynmem"), backend);
        for (id, text) in rows {
            let chunk = Chunk::new(*id, *text, Vec::new(), None, None, None);
            add_chunk(&mut raw, chunk).expect("seed row");
        }
        drop(raw);
        DynmemStore::open_with(home, backend)
    }

    /// Drive `maybe_sweep` until it actually fires.
    ///
    /// The sweep is counter-triggered (`IDLE_BACKFILL_EVERY`), so a single call from a fresh store
    /// is a no-op at any tick but the right one. Called with the store lock already held, exactly as
    /// [`DynmemStore::record`] calls it.
    fn sweep_now(store: &DynmemStore) {
        let guard = store.store.lock_ok();
        for _ in 0..IDLE_BACKFILL_EVERY {
            store.maybe_sweep(&guard);
        }
    }

    /// Wait, bounded, until the sweep thread has parked at least one vector.
    fn wait_for_parked(store: &DynmemStore) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if store
                .pending
                .lock()
                .map(|slots| !slots.is_empty())
                .unwrap_or(false)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the sweep thread parked nothing within the deadline");
    }

    /// A live-write-style slot, the shape `kick_backfill` parks.
    fn parked(id: &str, row: Option<usize>, vector: Vec<f32>) -> PendingVector {
        PendingVector {
            row,
            id: id.to_string(),
            vector,
        }
    }

    /// **The primary #801 bug.** A single-turn session parks a vector at exit and nothing ever calls
    /// `record` again, so before the flush seam the vector was computed, logged and dropped. The
    /// guard is that the row carries its vector after the session's last moment.
    #[test]
    fn flush_persists_a_parked_vector_with_no_later_record() {
        let dir = scratch("flush");
        let store = seed(&dir, &[("a", "a chunk long enough to be real")]).with_dense(dense());
        if let Ok(mut slots) = store.pending.lock() {
            slots.push(parked("a", None, vec![1.0, 0.0, 0.0, 0.0]));
        }
        assert_eq!(
            store.flush(),
            1,
            "the exit drain must apply the parked vector"
        );
        assert_ne!(
            store.backfill_progress().vectors,
            0,
            "the row must carry a vector after the flush"
        );
    }

    /// A rejected write must not lose the queue. The `Err` arm (here: an empty vector, which
    /// `set_vector` refuses) stops the drain AT that slot; every slot after it — including the
    /// live-write `row: None` ones — has to survive into the next drain.
    #[test]
    fn a_rejected_write_re_parks_the_remainder_instead_of_dropping_it() {
        let dir = scratch("repark");
        let store = seed(&dir, &[("a", "a chunk long enough to be real")]).with_dense(dense());
        if let Ok(mut slots) = store.pending.lock() {
            slots.push(parked("a", Some(0), Vec::new()));
            slots.push(parked("a", None, vec![1.0, 0.0, 0.0, 0.0]));
        }
        store.flush();
        let left = store.pending.lock().map(|slots| slots.len()).unwrap_or(0);
        assert_eq!(
            left, 2,
            "both the failed slot and the one behind it must be re-parked"
        );
        // The cursor must not step past a row whose vector never landed.
        assert_eq!(
            store.sweep_cursor.load(Ordering::Relaxed),
            0,
            "a failed write must leave the cursor at that row"
        );
    }

    /// A row that is simply *gone* cannot ever be written, so it is stepped over rather than
    /// blocking the rest of the queue behind it.
    #[test]
    fn a_missing_row_is_stepped_over_rather_than_re_parked() {
        let dir = scratch("gone");
        let store = seed(&dir, &[("a", "a chunk long enough to be real")]).with_dense(dense());
        if let Ok(mut slots) = store.pending.lock() {
            slots.push(parked("ghost", Some(0), vec![1.0, 0.0, 0.0, 0.0]));
            slots.push(parked("a", None, vec![1.0, 0.0, 0.0, 0.0]));
        }
        store.flush();
        assert_eq!(
            store.pending.lock().map(|slots| slots.len()).unwrap_or(9),
            0,
            "nothing is left to retry: one row was gone, the other was written"
        );
    }

    /// An interrupted pass must resume where it stopped, not re-embed the prefix: the cursor is
    /// persisted beside the store and read back by the next open.
    #[test]
    fn the_cursor_survives_a_reopen() {
        let dir = scratch("cursor");
        write_cursor(&dir, 7);
        assert_eq!(read_cursor(&dir), 7);
        // Junk and absence both fall back to a sweep from the start rather than failing an open.
        std::fs::write(dir.join(BACKFILL_CURSOR_FILE), "not a number").unwrap();
        assert_eq!(read_cursor(&dir), 0);
    }

    /// The sweep has to work on **unescaped** rows, which is the overwhelming majority of any real
    /// store: the text is read back by seek, not held resident.
    #[test]
    fn the_sweep_embeds_rows_whose_text_is_on_disk() {
        let dir = scratch("ondisk");
        // Pinned: `OnDisk` is a locator into `chunks.jsonl`, and only the FLAT writer produces one
        // — the sqlite arm stores a `ChunkText::Rowid` instead (`add_chunk`). The premise was read
        // through `seed`, which takes `Backend::from_env()`, so on the default backend this
        // fixture depended on a PROCESS-GLOBAL the test does not own: it passed alone and redded
        // under `cargo test --all` (#343).
        let store = seed_on(
            &dir,
            &[
                ("a", "a chunk long enough to be real"),
                ("b", "another chunk long enough"),
            ],
            jack_dynmem::sqlite::Backend::Jsonl,
        )
        .with_dense(dense());
        assert!(
            matches!(
                store.store.lock_ok().chunks[0].text,
                jack_dynmem::ChunkText::OnDisk { .. }
            ),
            "the fixture must exercise a seek+read, not a resident string"
        );
        sweep_now(&store);
        wait_for_parked(&store);
        let parked_rows: Vec<Option<usize>> = store
            .pending
            .lock()
            .map(|slots| slots.iter().map(|slot| slot.row).collect())
            .unwrap_or_default();
        assert_eq!(
            parked_rows,
            vec![Some(0), Some(1)],
            "both on-disk rows must be read back and embedded"
        );
    }

    /// One pass is bounded: it must never take more than `IDLE_BACKFILL_ROWS` rows, so a long
    /// backlog converges over turns instead of spending one huge request.
    #[test]
    fn a_pass_takes_a_bounded_bite() {
        let dir = scratch("bounded");
        // Comfortably more rows than one pass is allowed to take.
        let ids: Vec<String> = (0..IDLE_BACKFILL_ROWS * 2)
            .map(|i| format!("c{i}"))
            .collect();
        let rows: Vec<(&str, &str)> = ids
            .iter()
            .map(|id| (id.as_str(), "a chunk long enough to be real"))
            .collect();
        let store = seed(&dir, &rows).with_dense(dense());
        sweep_now(&store);
        wait_for_parked(&store);
        let parked = store.pending.lock().map(|slots| slots.len()).unwrap_or(0);
        assert_eq!(
            parked, IDLE_BACKFILL_ROWS,
            "one pass takes exactly one bounded bite"
        );
    }

    /// The bulk batch (#801 follow-up) covers rows on this thread and persists the cursor, so a
    /// caller that owns the store sees a durable move without a later `record` draining anything.
    #[test]
    fn a_bulk_batch_covers_rows_and_persists_the_cursor() {
        let dir = scratch("bulk");
        // `scratch` is a CONFIG HOME; `open` appends `dynmem` and the cursor lives beside the rows.
        let store_dir = dir.join("dynmem");
        let store = seed(
            &dir,
            &[
                ("a", "a chunk long enough to be real"),
                ("b", "another chunk long enough"),
                ("c", "a third chunk long enough"),
            ],
        )
        .with_dense(dense());
        let outcome = store.backfill_batch(2);
        assert_eq!(
            outcome,
            BatchOutcome::Covered {
                covered: 2,
                cursor: 2
            },
            "the batch covers exactly the two rows it was asked for"
        );
        assert_eq!(
            read_cursor(&store_dir),
            2,
            "the cursor must be PERSISTED, not merely remembered in memory"
        );
        assert_eq!(
            store.backfill_progress().vectors,
            2,
            "both covered rows must actually carry a vector"
        );
        // Resume: the next batch picks up at row 2 rather than re-embedding the prefix.
        assert_eq!(
            store.backfill_batch(2),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 3
            },
            "the second batch resumes at the cursor and takes only the one row left"
        );
        assert_eq!(read_cursor(&store_dir), 3);
        // And once the store is exhausted it says so instead of re-reporting work.
        assert_eq!(store.backfill_batch(2), BatchOutcome::Exhausted);
        assert_eq!(
            read_cursor(&store_dir),
            3,
            "an exhausted batch moves nothing"
        );
    }

    /// A transport that fails on batches wider than `max` and answers below it, recording each
    /// request's width **and the deadline it was handed**.
    ///
    /// This is the #810 shape in one object: the box in front of the endpoint cannot finish a wide
    /// batch in time, so the batch policy has to halve down to something it can. Recording the
    /// deadline as well as the width lets one test prove both halves of the defect — that the retry
    /// halves at all, and that the budget it gets is the bulk one scaled by width rather than the
    /// interactive constant (#810).
    struct Shrinking {
        max: usize,
        seen: std::sync::Mutex<Vec<(usize, std::time::Duration)>>,
    }

    impl Shrinking {
        fn new(max: usize) -> Self {
            Self {
                max,
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<(usize, std::time::Duration)> {
            self.seen
                .lock()
                .map(|seen| seen.clone())
                .unwrap_or_default()
        }
    }

    impl crate::lesson_embed::EmbedTransport for Shrinking {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            timeout: Duration,
        ) -> Result<crate::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs = request["input"].as_array().map_or(0, Vec::len);
            if let Ok(mut seen) = self.seen.lock() {
                seen.push((inputs, timeout));
            }
            if inputs > self.max {
                // The interactive wording, so the test can tell a timeout from a transport fault.
                return Err(format!("the request timed out on {inputs} inputs"));
            }
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|_| serde_json::json!({ "embedding": [1.0, 0.0, 0.0, 0.0] }))
                .collect();
            Ok(crate::lesson_embed::Reply {
                status: 200,
                body: json!({ "data": data }).to_string().into_bytes(),
            })
        }
    }

    /// A transport that fails whenever one specific text is in the batch.
    ///
    /// Every other batch answers, so the only way to make progress is to halve down to the
    /// poisoned row, fail on it alone, and step over it (#810).
    struct Poisoned(&'static str);

    impl crate::lesson_embed::EmbedTransport for Poisoned {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: std::time::Duration,
        ) -> Result<crate::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs: Vec<&str> = request["input"]
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.as_str()).collect())
                .unwrap_or_default();
            if inputs.contains(&self.0) {
                return Err("the endpoint answered 500 on this row".to_string());
            }
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .map(|_| serde_json::json!({ "embedding": [1.0, 0.0, 0.0, 0.0] }))
                .collect();
            Ok(crate::lesson_embed::Reply {
                status: 200,
                body: json!({ "data": data }).to_string().into_bytes(),
            })
        }
    }

    /// Build a tier over an arbitrary transport, so a test can drive the batch policy.
    fn tier_over(
        transport: Arc<dyn crate::lesson_embed::EmbedTransport + Send + Sync>,
    ) -> Arc<crate::transcript_dense::TranscriptDense> {
        Arc::new(crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            transport,
        ))
    }

    /// A request too wide for the box is halved until it fits, and the rows that then land are
    /// covered with a cursor past them (#810).
    ///
    /// The measured failure was every 32-row batch timing out at 20 s; halving is what turns that
    /// from "the drain never moves" into "it moves at whatever width the endpoint can take".
    #[test]
    fn a_batch_the_endpoint_cannot_take_in_one_go_is_halved_until_it_lands() {
        let dir = scratch("bulk-halve");
        // `scratch` is a CONFIG HOME; the cursor lives beside the rows, under `dynmem`.
        let store_dir = dir.join("dynmem");
        let transport = Arc::new(Shrinking::new(2));
        let store = seed(
            &dir,
            &[
                ("a", "a chunk long enough to be real"),
                ("b", "another chunk long enough"),
                ("c", "a third chunk long enough"),
                ("d", "a fourth chunk long enough"),
            ],
        )
        .with_dense(tier_over(Arc::clone(&transport) as Arc<_>));

        let outcome = store.backfill_batch(4);
        let seen = transport.seen();
        let widths: Vec<usize> = seen.iter().map(|(width, _)| *width).collect();
        assert_eq!(
            widths,
            vec![4, 2],
            "the batch halves once, from the full width to one the endpoint answers"
        );
        // Both halves of the #810 defect, on the same requests: the deadline is the BULK one,
        // scaled by the width it is handed, and never the 20 s interactive constant that timed out.
        for (width, timeout) in &seen {
            assert_eq!(
                *timeout,
                crate::transcript_dense::bulk_timeout(*width),
                "{width} inputs must get the scaled bulk deadline"
            );
            assert_ne!(*timeout, crate::lesson_embed::EMBED_TIMEOUT);
        }
        assert_eq!(
            outcome,
            BatchOutcome::Covered {
                covered: 2,
                cursor: 2
            },
            "the rows the halved retry could land are covered, cursor past them"
        );
        assert_eq!(
            read_cursor(&store_dir),
            2,
            "and the cursor is persisted there"
        );
        // The two landed rows really carry vectors, so halving is not just a smaller cursor move.
        assert_eq!(store.backfill_progress().vectors, 2);
    }

    /// A row that fails even ALONE is poisoned: the cursor steps past exactly that row and the
    /// drain continues with the rows behind it (#810, the 1 643-rows-behind-one-row wedge).
    #[test]
    fn a_row_that_fails_alone_is_poisoned_and_the_drain_continues() {
        let dir = scratch("bulk-poison");
        // `scratch` is a CONFIG HOME; the cursor lives beside the rows, under `dynmem`.
        let store_dir = dir.join("dynmem");
        let store = seed(
            &dir,
            &[
                ("a", "a chunk long enough to be real"),
                ("b", "the poisoned chunk"),
                ("c", "a third chunk long enough"),
            ],
        )
        .with_dense(tier_over(Arc::new(Poisoned("the poisoned chunk"))));

        // Batch 1: 3 fails (b is in it), 2 fails (b still is), 1 lands "a". Cursor stops at 1.
        assert_eq!(
            store.backfill_batch(3),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 1
            },
            "the halving reaches the one good row ahead of the poisoned one"
        );
        assert_eq!(read_cursor(&store_dir), 1);

        // Batch 2: 2 fails (b is first), 1 fails alone on b ⇒ poisoned, cursor steps PAST b.
        let BatchOutcome::Poisoned { cursor, cause } = store.backfill_batch(3) else {
            panic!("a row that fails alone must be reported as poisoned");
        };
        assert_eq!(cursor, 2, "the cursor moves exactly one past the bad row");
        assert!(
            cause.contains("500"),
            "the poison carries the cause, got {cause:?}"
        );
        assert_eq!(read_cursor(&store_dir), 2, "and it is persisted");
        assert_eq!(store.backfill_poisoned(), 1, "the skip is counted");

        // Batch 3: the row BEHIND the poisoned one still embeds — this is what used to wedge.
        assert_eq!(
            store.backfill_batch(3),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 3
            },
            "the drain continues past the poisoned row"
        );
        assert_eq!(store.backfill_batch(3), BatchOutcome::Exhausted);
        assert_eq!(
            store.backfill_progress().vectors,
            2,
            "only the poisoned row is left sparse"
        );
    }

    /// A transport that refuses for LENGTH above `cap` inputs, with the endpoint's own wording.
    ///
    /// A token is one char here — denser than the `DENSE_BYTES_PER_TOKEN` = 2 rate the send side
    /// budgets at, so a cut sized at that rate still overshoots and the shrink has to do real work.
    /// Every accepted length is recorded so a test can prove the request that LANDED was under the
    /// cap rather than lucky (#811).
    struct LengthCap {
        cap: usize,
        sent: std::sync::Mutex<Vec<usize>>,
    }

    impl LengthCap {
        fn new(cap: usize) -> Self {
            Self {
                cap,
                sent: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn sent(&self) -> Vec<usize> {
            self.sent
                .lock()
                .map(|sent| sent.clone())
                .unwrap_or_default()
        }
    }

    impl crate::lesson_embed::EmbedTransport for LengthCap {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: std::time::Duration,
        ) -> Result<crate::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs: Vec<&str> = request["input"]
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.as_str()).collect())
                .unwrap_or_default();
            let longest = inputs.iter().map(|input| input.len()).max().unwrap_or(0);
            if let Ok(mut sent) = self.sent.lock() {
                sent.push(longest);
            }
            if longest > self.cap {
                // WORD FOR WORD what llama.cpp/gte-Qwen2 answer, which is what `learned_window`
                // reads: a paraphrase would test the fake rather than the tier.
                return Ok(crate::lesson_embed::Reply {
                    status: 400,
                    body: format!(
                        r#"{{"error":{{"message":"This model's maximum context length is {} tokens"}}}}"#,
                        self.cap
                    )
                    .into_bytes(),
                });
            }
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .map(|_| serde_json::json!({ "embedding": [1.0, 0.0, 0.0, 0.0] }))
                .collect();
            Ok(crate::lesson_embed::Reply {
                status: 200,
                body: json!({ "data": data }).to_string().into_bytes(),
            })
        }
    }

    /// A ~`chars`-long chunk of the shape the operator's store actually holds: a minified JSON tool
    /// result, or base64. Both are far denser than prose, which is the whole point — prose is what a
    /// 4-bytes-per-token estimate survives.
    fn dense_row(kind: &str, chars: usize) -> String {
        let mut out = String::with_capacity(chars + 64);
        let mut i = 0u64;
        while out.len() < chars {
            match kind {
                "base64" => out.push_str(
                    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg",
                ),
                _ => out.push_str(&format!(
                    r#"{{"path":"crates/jack-core/src/file_{i}.rs","line":{i},"text":"fn f{i}() -> usize {{ {i} }}"}},"#
                )),
            }
            i += 1;
        }
        out
    }

    /// #811 on the BACKFILL path: a row far past the endpoint's window must be SHRUNK until it fits
    /// and land, not poisoned.
    ///
    /// This is the reported `--from` shape. The batch halving halves the row COUNT, so a row too
    /// long is re-offered unchanged down to a batch of one and then poisoned — which is exactly 1 643
    /// rows sitting behind one bad row, five of them re-skipped every run.
    #[test]
    fn an_over_length_row_is_shrunk_and_lands_on_the_backfill_path() {
        for kind in ["base64", "json"] {
            let dir = scratch(&format!("bulk-shrink-{kind}"));
            let store_dir = dir.join("dynmem");
            let cap = 32_768;
            let transport = Arc::new(LengthCap::new(cap));
            let long = dense_row(kind, 200_000);
            assert!(long.len() > 190_000, "the row is genuinely huge");
            let store = seed(
                &dir,
                &[("a", "a chunk long enough"), ("b", &long), ("c", "third")],
            )
            .with_dense(tier_over(Arc::clone(&transport) as Arc<_>));

            // The batch is offered, refused, halved, refused again, and finally shrunk to fit.
            let outcome = store.backfill_batch(3);
            assert_eq!(
                outcome,
                BatchOutcome::Covered {
                    covered: 3,
                    cursor: 3
                },
                "{kind}: every row lands and the cursor passes them"
            );

            // The row really carries a vector — landing is a write, not just a cursor move.
            assert_eq!(
                store.backfill_progress().vectors,
                3,
                "{kind}: the over-length row is dense, not skipped"
            );

            // And the request that LANDED was under the cap. A cut sized at the counting rate
            // (4 bytes/token) would be 131072 chars here and be refused forever.
            let sent = transport.sent();
            let landed = *sent.last().expect("a request");
            assert!(
                landed <= cap,
                "{kind}: the accepted request was {landed} chars against a {cap} cap"
            );
            assert!(
                landed > crate::transcript_dense::MIN_SHRINK_BYTES,
                "{kind}: it did not shrink all the way to the floor"
            );
            assert_eq!(store.backfill_poisoned(), 0, "{kind}: nothing was poisoned");
            assert_eq!(read_cursor(&store_dir), 3, "{kind}: cursor persisted");
        }
    }

    /// The learned window is paid ONCE: after a refusal teaches the endpoint's real size, the next
    /// batch's first cut already fits, so the second row costs no refused request (#811).
    #[test]
    fn a_learned_window_makes_the_next_batch_fit_on_its_first_try() {
        let dir = scratch("bulk-learn-once");
        let transport = Arc::new(LengthCap::new(32_768));
        let store = seed(
            &dir,
            &[
                ("a", &dense_row("base64", 200_000)),
                ("b", &dense_row("base64", 200_000)),
            ],
        )
        .with_dense(tier_over(Arc::clone(&transport) as Arc<_>));

        assert_eq!(
            store.backfill_batch(1),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 1
            },
            "the first row shrinks and lands"
        );
        let after_first = transport.sent().len();
        assert!(
            after_first > 1,
            "the first row was refused at least once and had to shrink"
        );

        assert_eq!(
            store.backfill_batch(1),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 2
            },
            "the second row lands too"
        );
        assert_eq!(
            transport.sent().len(),
            after_first + 1,
            "the second row fit on its FIRST request: the window was learned, not re-paid"
        );
    }

    /// A row that cannot fit even at the floor still poisons and the cursor still advances, so the
    /// shrink cannot wedge the drain (#811).
    #[test]
    fn a_row_that_cannot_fit_even_at_the_floor_is_still_poisoned() {
        let dir = scratch("bulk-shrink-floor");
        let store_dir = dir.join("dynmem");
        // A cap below `MIN_SHRINK_BYTES` (128), at this fake's one-char-per-token rate.
        let store = seed(&dir, &[("a", &dense_row("json", 20_000)), ("b", "second")])
            .with_dense(tier_over(Arc::new(LengthCap::new(100)) as Arc<_>));

        let BatchOutcome::Poisoned { cursor, cause } = store.backfill_batch(2) else {
            panic!("a row that cannot fit at the floor must still poison");
        };
        assert_eq!(cursor, 1, "the cursor steps past exactly that row");
        assert!(cause.contains("400"), "the cause rides back: {cause:?}");
        assert_eq!(read_cursor(&store_dir), 1, "and it is persisted");
        assert_eq!(
            store.backfill_batch(2),
            BatchOutcome::Covered {
                covered: 1,
                cursor: 2
            },
            "the drain continues past it"
        );
    }

    /// A dead endpoint still reports a cause even once every row has been poisoned through.
    ///
    /// Every row fails alone in turn, so the store ends exhausted with all rows skipped — the run
    /// is not wedged and each skip says why.
    #[test]
    fn a_dead_endpoint_poisons_every_row_and_still_reports_its_cause() {
        struct Dead;
        impl crate::lesson_embed::EmbedTransport for Dead {
            fn post_json(
                &self,
                _url: &str,
                _headers: &[(&'static str, String)],
                _body: &[u8],
                _timeout: std::time::Duration,
            ) -> Result<crate::lesson_embed::Reply, String> {
                Err("no endpoint".to_string())
            }
        }
        let dir = scratch("bulk-fail");
        let store_dir = dir.join("dynmem");
        let store = seed(&dir, &[("a", "a chunk long enough to be real")])
            .with_dense(tier_over(Arc::new(Dead)));

        let BatchOutcome::Poisoned { cursor, cause } = store.backfill_batch(4) else {
            panic!("a dead embedder poisons the row it cannot embed");
        };
        assert_eq!(cursor, 1);
        assert!(
            cause.contains("no endpoint"),
            "the failure must carry the transport's own cause, got {cause:?}"
        );
        assert_eq!(
            read_cursor(&store_dir),
            1,
            "the cursor steps past the poisoned row"
        );
        assert_eq!(store.backfill_poisoned(), 1, "and the skip is counted");
        assert_eq!(store.backfill_batch(4), BatchOutcome::Exhausted);
    }

    /// A vector that cannot be WRITTEN stops the drain ON its row, so a later pass retries it.
    ///
    /// The distinction from a failed embed is the whole point of the arm: a failed embed lands
    /// nothing and retries the batch, while a failed write has already spent the request, so the
    /// cursor stepping past the row would strand it sparse forever.
    #[test]
    fn a_failed_write_stops_the_cursor_on_its_own_row() {
        let dir = scratch("bulk-write-fail");
        let store_dir = dir.join("dynmem");
        // Each text carries a quote. `serde_json` escapes it, so the bytes in the file are not the
        // bytes of the string and the row is addressed RESIDENT — its text is then readable from
        // memory with no file access. That is what lets the file be taken away entirely and still
        // leave the batch able to read its rows and only fail on the WRITE.
        let store = seed_on(
            &dir,
            &[
                ("a", "a \"chunk\" long enough to be real"),
                ("b", "another \"chunk\" long enough"),
                ("c", "a third \"chunk\" long enough"),
            ],
            // Pinned: the failure below is the FLAT store's, so the premise needs jsonl. On the
            // default sqlite backend these rows would be written with one `UPDATE` to
            // `index.sqlite` and `chunks.jsonl` would never be opened, so unlinking it would land
            // every vector and the test would pass by accident (#252).
            jack_dynmem::sqlite::Backend::Jsonl,
        )
        .with_dense(dense());
        // Rows are readable but the file cannot be appended to, so every `set_vector` errors.
        // A `0444` alone is NOT a failure when the tests run as root (CI, `rust:1-bookworm`): root
        // appends to a read-only file anyway, which is how this passed locally and redded on the
        // runner. `open` on a DIRECTORY fails with `EISDIR` for every user. The rows' texts are
        // resident, so nothing needs the real file back while the stand-in is there.
        let file = store_dir.join("chunks.jsonl");
        let saved = std::fs::read(&file).expect("read the store file");
        std::fs::remove_file(&file).expect("unlink the store file");
        std::fs::create_dir(&file).expect("stand a directory in its place");

        let outcome = store.backfill_batch(3);
        let BatchOutcome::Failed { cursor, cause } = outcome else {
            panic!("nothing landed, so the batch reports failure at the row it stopped on: {outcome:?}");
        };
        assert_eq!(cursor, 0);
        assert!(
            cause.contains("could not be written"),
            "a write failure names itself rather than reading as an embed failure, got {cause:?}"
        );
        assert_eq!(
            read_cursor(&store_dir),
            0,
            "and the persisted cursor stays ON that row: stepping past it would strand it sparse"
        );

        // Restore, and the very same batch now covers all three: the retry lands where it stopped.
        std::fs::remove_dir(&file).expect("remove the stand-in directory");
        std::fs::write(&file, &saved).expect("restore the store file byte for byte");
        assert_eq!(
            store.backfill_batch(3),
            BatchOutcome::Covered {
                covered: 3,
                cursor: 3
            },
            "the retried batch covers the rows the failed one left behind"
        );
        assert_eq!(read_cursor(&store_dir), 3);
    }

    /// An unarmed store says so rather than reporting an empty success.
    #[test]
    fn an_unarmed_store_reports_unarmed() {
        let dir = scratch("bulk-unarmed");
        let store_dir = dir.join("dynmem");
        let store = seed(&dir, &[("a", "a chunk long enough to be real")]);
        assert_eq!(store.backfill_batch(4), BatchOutcome::Unarmed);
        assert_eq!(read_cursor(&store_dir), 0);
    }

    /// A transport that answers every request with one canned vector.
    struct AlwaysEmbed;

    impl crate::lesson_embed::EmbedTransport for AlwaysEmbed {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            _body: &[u8],
            _timeout: Duration,
        ) -> Result<crate::lesson_embed::Reply, String> {
            Ok(crate::lesson_embed::Reply {
                status: 200,
                body: br#"{"data":[{"embedding":[0.5,0.5]}]}"#.to_vec(),
            })
        }
    }

    /// A write-path embed leaves a `transcript-embed` record in the sink (#801 follow-up).
    ///
    /// This is the observability the bug turned on: the seam worked and said nothing, and no line
    /// anywhere carried `transcript-embed`, so a live session could not tell "never reached" from
    /// "reached and fine". The test drives the REAL `record` path through a stub transport and
    /// asserts on the sink file, so a line wired to the wrong seam (or dropped again) reds here.
    #[test]
    fn a_write_path_embed_writes_a_transcript_embed_line() {
        let _switch = SwitchGuard::set(Some("1"));
        let dir = scratch("embed-line");
        let sink = dir.join("debug.log");
        // SAFETY: the guard is held, and no other test reads this key concurrently.
        std::env::set_var(jack_config::DYN_MEM_DEBUG_FILE_KEYS[0], &sink);
        let tier = std::sync::Arc::new(crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            std::sync::Arc::new(AlwaysEmbed),
        ));
        let store = DynmemStore::open(&dir).with_dense(tier);
        store.record(
            "sess",
            "sess:u0",
            "a chunk long enough to be a real one",
            true,
        );
        assert_eq!(store.flush(), 1, "the vector reaches disk");
        std::env::remove_var(jack_config::DYN_MEM_DEBUG_FILE_KEYS[0]);
        let logged = std::fs::read_to_string(&sink).expect("sink written");
        assert!(
            logged.contains("transcript-embed landed: id=sess:u0 dims=2"),
            "one landed line per write-path embed: {logged}"
        );
    }

    /// A sparse row that already exists is **re-offered**, and a dense one is not (#801 COVERAGE).
    ///
    /// This is the hole the coverage number came from. The dedupe early-return in `record` sits
    /// before the queueing, so a row whose first offer was dropped (queue at cap, failed batch) was
    /// never offered again — it stayed sparse for good while the transcript loop replayed it every
    /// single request.
    ///
    /// The row is SEEDED sparse rather than written by `record`, so no worker is in flight when the
    /// replay happens and the assertion is about the re-offer alone. The assertion accepts either
    /// outcome of the race that follows (still queued, or already embedded): both prove the row was
    /// offered again, and the old code left it neither queued nor dense.
    #[test]
    fn a_replayed_sparse_row_is_offered_again_but_a_dense_one_is_not() {
        let _switch = SwitchGuard::set(Some("1"));
        let dir = scratch("reoffer");
        let tier = std::sync::Arc::new(crate::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            std::sync::Arc::new(AlwaysEmbed),
        ));
        let store =
            seed(&dir, &[("sess:u0", "a chunk long enough to be a real one")]).with_dense(tier);

        // The replay: the row exists but is sparse, so `record` takes the dedupe return — which
        // must offer it again rather than walking past it.
        store.record(
            "sess",
            "sess:u0",
            "a chunk long enough to be a real one",
            true,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut offered = false;
        while std::time::Instant::now() < deadline {
            // Offered means the row reached ANY of the three states the offer can put it in, and
            // the third one is what made this flaky. The worker takes its batch off `queued` and
            // parks the vector in `pending`; `pending` is only applied by a LATER `record` or by
            // `flush`, so for a window the queue is empty and the row is still sparse — neither of
            // the old two probes sees anything, and the loop burned all 10 s and failed. It failed
            // ~1 run in 3 whichever branch it ran on, since the poll narrows with the worker's
            // speed rather than with the code under test.
            let queued = !store.queued.lock_ok().is_empty();
            let parked = !store.pending.lock_ok().is_empty();
            let dense = store
                .store
                .lock_ok()
                .chunks
                .iter()
                .any(|chunk| chunk.id == "sess:u0" && !chunk.vec.is_empty());
            if queued || parked || dense {
                offered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(offered, "a still-sparse row is offered again");

        // Drain whatever is left, so the row is on disk dense.
        store.flush();

        // Once it is dense, the same replay is a true no-op: nothing is queued for it.
        store.queued.lock_ok().clear();
        store.record(
            "sess",
            "sess:u0",
            "a chunk long enough to be a real one",
            true,
        );
        assert!(
            store.queued.lock_ok().is_empty(),
            "a dense row costs no further embed"
        );
    }

    /// An armed-but-inert store says so **once**, and an unarmed one stays quiet.
    ///
    /// The two reasons for "no tier" need different words: a switched-off tier must not disturb a
    /// normal sink, while armed-with-no-embedder is a misconfiguration that otherwise looks exactly
    /// like it — every write sparse, no reason given.
    #[test]
    fn an_armed_but_inert_store_says_so_once_and_an_unarmed_one_is_silent() {
        // Unarmed is an explicit falsy switch now, not an absent one (#76): unset means ON.
        let _switch = SwitchGuard::set(Some("0"));
        // Clear the endpoint keys: "armed with no embedder" is exactly this state, and a process
        // that happens to have JACK_EMBED_URL exported would otherwise resolve a real tier.
        let saved: Vec<Option<std::ffi::OsString>> = jack_config::EMBED_URL_KEYS
            .iter()
            .map(std::env::var_os)
            .collect();
        for key in jack_config::EMBED_URL_KEYS {
            std::env::remove_var(key);
        }
        let dir = scratch("inert-line");
        let sink = dir.join("debug.log");
        // SAFETY: the guard is held.
        std::env::set_var(jack_config::DYN_MEM_DEBUG_FILE_KEYS[0], &sink);

        // Unarmed: no tier and no switch — no line.
        let unarmed = DynmemStore::open(&dir);
        unarmed.record(
            "sess",
            "sess:a",
            "a chunk long enough to be a real one",
            true,
        );
        assert!(
            !sink.exists()
                || !std::fs::read_to_string(&sink)
                    .unwrap()
                    .contains("transcript-embed"),
            "the unarmed default must stay quiet"
        );

        // Armed with no embedder: one line, and only one however many writes follow.
        let armed = DynmemStore::open(&dir).with_dense_armed(true);
        armed.record(
            "sess",
            "sess:b",
            "a chunk long enough to be a real one",
            true,
        );
        armed.record(
            "sess",
            "sess:c",
            "another chunk long enough to be real",
            true,
        );
        // Restore the environment BEFORE asserting, so a failing assertion cannot leak the cleared
        // keys into another test.
        for (key, value) in jack_config::EMBED_URL_KEYS.iter().zip(saved) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        std::env::remove_var(jack_config::DYN_MEM_DEBUG_FILE_KEYS[0]);
        let logged = std::fs::read_to_string(&sink).expect("sink written");
        assert_eq!(
            logged.matches("transcript-embed inert").count(),
            1,
            "the notice is once per session, not once per chunk: {logged}"
        );
        assert!(
            logged.contains("JACK_EMBED_URL"),
            "and it names the missing key"
        );
    }
}
