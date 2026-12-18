//! The **dense transcript tier**'s off-path embedding worker (#706).
//!
//! # The gap this closes
//!
//! Jack's local transcript recall is structurally **sparse**. Every [`crate::dynmem`] read path
//! ranks by BM25 token overlap, because the one seam that could carry a vector
//! ([`jack_dynmem::RecallDeps`]) is **synchronous** while the embedder
//! ([`jack_dynmem::embed::embed_texts`]) is **async**. So the token ledger records
//! `recall_path=keyword_only` for every folded request — the honest name for what actually ran, not
//! a fallback that misfired (#703).
//!
//! This module is the missing middle: a place to compute a vector **without** the request thread
//! waiting for it. It owns no ranking decision and no store; it turns text into a vector, on a
//! worker thread, and hands the last answer to whoever asks next.
//!
//! # The two budgets (#696)
//!
//! The embedder is the expensive part of recall and it is shared across lanes, so a lane's embed
//! queues behind other lanes' work — the measured cause of the decisions tier's 464 timeouts in 564
//! requests (#434). The rule is therefore **not** "make the embed faster" but "never spend the
//! request's wall clock on it":
//!
//! * [`TranscriptDense::embed_cue`] **never blocks**. It answers from the cache when the cue is the
//!   one the last refresh computed, and otherwise starts **at most one** background refresh and
//!   answers `None`, which the caller documents as its BM25 degradation path.
//! * The refresh runs on its own named thread and outlives the call that spawned it. A wedged or
//!   loaded endpoint costs a future request nothing.
//!
//! A cold tier therefore misses once per cue and hits thereafter. That is the same discipline the
//! decisions tier uses ([`crate::MutexExt`] and the `refreshing` flag are the same shape), applied
//! to the transcript instead of `sage://decisions`.
//!
//! # Fail-open, and never silently (#322)
//!
//! Every failure — the switch off, a knob unset, a refused connection, a timeout, a non-2xx, a body
//! that is not an embeddings response, a count mismatch, a non-finite value — yields `None`. The
//! caller then ranks by the sparse signal, exactly as it did before this module existed, so arming
//! this cannot make a turn worse.
//!
//! `None` is *not* the same as "quietly broken", though. Every counter in [`DenseStats`] is
//! reported, and [`DenseStats::summary`] names all of them, so a tier that is armed but producing
//! nothing is visible as `failures`/`refreshes` rather than as a mystery. That is the #322 lesson:
//! a broken tier and an empty store must not look alike.
//!
//! # Reuse, not a second client
//!
//! The wire is **not** invented here. The transport is
//! [`crate::lesson_embed::EmbedTransport`] — the blocking HTTP/1.1 client over `std::net` this crate
//! already ships for the lesson-ranking instrument check — whose live implementation
//! [`crate::lesson_embed::StdHttp`] carries the egress guard
//! ([`jack_provider::check_inference`]), the total-deadline read, and the byte cap that module
//! documented. The request body and the response decoder are
//! [`jack_dynmem::embed`]'s (`{model, input}` in, `data[].embedding` out).
//!
//! # Two budgets, because there are two paths (#810)
//!
//! The interactive deadline [`crate::lesson_embed::EMBED_TIMEOUT`] (20 s) is sized for the lesson
//! ranking's nine inputs on the turn path. It is the **wrong** budget for the off-path drain: a
//! full [`MAX_BACKFILL_INPUTS`] batch of long chunks measured **71 s** against it, so every full
//! batch timed out. The bulk path therefore scales its own deadline by input count
//! ([`bulk_timeout`] — the measurement and the arithmetic are on that constant), and the
//! interactive path keeps `EMBED_TIMEOUT` unchanged.
//!
//! # A bulk failure carries its cause (#810)
//!
//! The interactive path may collapse a failure to `None`, because its caller's answer is "rank
//! sparsely" either way. The bulk drain cannot: the operator has to be told *why* the run stopped,
//! and "failed" for 1 643 rows tells them nothing. [`EmbedFailure`] names the failure — a status
//! with a redacted body excerpt, the transport's own timeout text, a decode or count mismatch —
//! and [`TranscriptDense::embed_bulk`] returns it. [`TranscriptDense::embed_batch`] and
//! [`TranscriptDense::embed_now`] stay `Option` on top of the same seam, so no interactive caller
//! changes.
//!
//! The transport being a **trait** is what makes the whole module testable with no socket and no
//! live endpoint: the tests drive it with canned replies, and the live path uses `StdHttp`.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use jack_config::{
    env_first_set, EMBED_API_KEY_KEYS, EMBED_MAX_TOKENS_KEYS, EMBED_MODEL_KEYS, EMBED_URL_KEYS,
};
use jack_dynmem::embed::{decode_embeddings, EmbedConfig, DEFAULT_EMBED_MAX_TOKENS};
use serde_json::Value;

use crate::lesson_embed::{EmbedTransport, StdHttp, EMBED_TIMEOUT};
use crate::redact::redact_for_log;
use crate::MutexExt;

/// Jack's own knob for the dense transcript tier (`JACK_TRANSCRIPT_DENSE`), **default on** (#76).
///
/// Jack's own name, never one shared with another product or tool (#153 class 2). The tier is
/// promoted because it has run on in the operator's sessions; an explicit falsy value (`0`, `false`,
/// `no`, `off`) is the opt-out an A/B arm sets to hold the sparse path constant.
pub const TRANSCRIPT_DENSE_KEYS: &[&str] = &["JACK_TRANSCRIPT_DENSE"];

/// The most texts one backfill request carries.
///
/// This is the batch the write-side drain embeds in one round trip, and it is the **widest**
/// request the tenant of this socket can send — which is why
/// [`crate::lesson_embed::MAX_RESPONSE_BYTES`] is sized from it rather than from the nine-input
/// lesson call (#810). Three independent budgets have to agree with it and now do:
///
/// * the response cap, which must describe a full batch at 3584 dims plus framing — it did not,
///   and refused full batches on their size;
/// * the deadline, which must be the bulk one ([`bulk_timeout`]) rather than the interactive
///   `EMBED_TIMEOUT`, which measured 71 s against a 32-input batch;
/// * the queue and sweep bounds in [`crate::dynmem`], which pace requests this size.
///
/// A caller past the cap is refused rather than half-sent.
pub const MAX_BACKFILL_INPUTS: usize = 32;

/// The per-input budget for a **bulk** batch, in seconds.
///
/// From the #810 measurement: a full [`MAX_BACKFILL_INPUTS`] (32) batch of long chunks against
/// gte-Qwen2-1.5B took **71 s**, i.e. 2.2 s per input, and that run had every batch fail at the
/// 20 s interactive deadline. Three seconds per input is the measured rate with headroom, so a full
/// batch gets 96 s — longer than the 71 s it needs and still short enough that a wedge is caught.
pub const BULK_SECONDS_PER_INPUT: u64 = 3;

/// The least a bulk batch is allowed, so a one-row retry is not given a sliver of a deadline.
///
/// A single row is retried precisely because something was flaky, and the interactive 20 s is the
/// right order for one input; 30 s leaves the retry some room without turning a dead endpoint into
/// a long wait.
const BULK_TIMEOUT_FLOOR: Duration = Duration::from_secs(30);

/// The most a bulk batch is allowed, however large the batch.
///
/// Five minutes: past this the row is not coming back on this attempt, and a `--limit` sized run
/// should fail loudly and resume from the cursor rather than hang on one request.
const BULK_TIMEOUT_CEILING: Duration = Duration::from_secs(300);

/// The deadline for a bulk batch of `inputs` texts: [`BULK_SECONDS_PER_INPUT`] each, clamped to
/// [`BULK_TIMEOUT_FLOOR`]..[`BULK_TIMEOUT_CEILING`].
///
/// Scaling by the input count is what makes the deadline describe the work: the embedder's cost is
/// per input, so a fixed budget is either far too short for a full batch (the measured 71 s / 20 s
/// defect) or far too long for the one-row retry the batch policy halves down to.
#[must_use]
pub fn bulk_timeout(inputs: usize) -> Duration {
    let wanted = (inputs.max(1) as u64).saturating_mul(BULK_SECONDS_PER_INPUT);
    Duration::from_secs(wanted.clamp(BULK_TIMEOUT_FLOOR.as_secs(), BULK_TIMEOUT_CEILING.as_secs()))
}

/// Read the dense switch from a caller-supplied key getter — the pure, testable core of
/// [`dense_enabled`], so no test mutates the process environment.
#[must_use]
pub fn dense_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    get(TRANSCRIPT_DENSE_KEYS).is_none_or(|value| promoted(&value))
}

/// Whether the dense transcript tier is armed in this process. **Default on** (#76).
#[must_use]
pub fn dense_enabled() -> bool {
    dense_enabled_from(env_first_set)
}

/// Is the value ON? Only an explicit falsy spelling opts out, so an absent knob — and every
/// unrecognised value — stays on (#76).
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// The counters a lane reports so a tier that is armed but inert is visible, not mysterious.
///
/// They are read as a group by [`DenseStats::summary`], and the summary names **every** one of them:
/// a line that printed only the interesting counter would be the inert-consult failure again (#640),
/// where a tier that did nothing looked identical to a tier that had nothing to do.
#[derive(Debug, Default)]
pub struct DenseStats {
    /// [`TranscriptDense::embed_cue`] calls — every look at the tier.
    looks: AtomicU64,
    /// Looks answered from the cache, i.e. the looks the tier actually saved a round trip on.
    hits: AtomicU64,
    /// Background refreshes started (at most one in flight at a time).
    refreshes: AtomicU64,
    /// Refreshes that produced no vector — the fail-open arm, counted so it cannot hide.
    failures: AtomicU64,
    /// Vectors produced for the **write** side (a backfill batch), the other half of a dense tier.
    backfills: AtomicU64,
    /// Transcript searches that fused a vector into the ranking — the read half's counterpart to
    /// `backfills`, incremented in [`TranscriptDense::note_search`] (#714).
    hybrid_recalls: AtomicU64,
    /// Transcript searches that ran on BM25 alone because the tier answered no vector — the same
    /// call site, so counts here stay scarce exactly when the tier went inert (#714).
    bm25_fallbacks: AtomicU64,
    /// Embeddings actually **completed** — cue vectors and backfilled rows both (#714).
    ///
    /// Distinct from `looks` (cue asks, cache hits included) and from `refreshes` (a refresh is
    /// *started*, and may still fail). This is the one counter that moves on success alone, so it is
    /// what "the tier did work" means; `looks` far above `embeds` is the armed-but-inert signature.
    embeds: AtomicU64,
}

impl DenseStats {
    /// The counters as a point-in-time value, for a debug line or a test.
    #[must_use]
    pub fn snapshot(&self) -> DenseSnapshot {
        DenseSnapshot {
            looks: self.looks.load(Ordering::Relaxed),
            hits: self.hits.load(Ordering::Relaxed),
            refreshes: self.refreshes.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            backfills: self.backfills.load(Ordering::Relaxed),
            hybrid_recalls: self.hybrid_recalls.load(Ordering::Relaxed),
            bm25_fallbacks: self.bm25_fallbacks.load(Ordering::Relaxed),
            embeds: self.embeds.load(Ordering::Relaxed),
        }
    }

    /// One line naming every counter, for `jack_provider::debug::log`.
    #[must_use]
    pub fn summary(&self) -> String {
        let s = self.snapshot();
        format!(
            "jack-transcript-dense: looks={} hits={} refreshes={} failures={} backfills={} \
             hybrid_recalls={} bm25_fallbacks={} embeds={}",
            s.looks,
            s.hits,
            s.refreshes,
            s.failures,
            s.backfills,
            s.hybrid_recalls,
            s.bm25_fallbacks,
            s.embeds
        )
    }
}

/// A copy of [`DenseStats`]' counters at one instant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DenseSnapshot {
    /// [`TranscriptDense::embed_cue`] calls.
    pub looks: u64,
    /// Looks served from the cache.
    pub hits: u64,
    /// Background refreshes started.
    pub refreshes: u64,
    /// Refreshes that produced no vector.
    pub failures: u64,
    /// Vectors produced for the write side.
    pub backfills: u64,
    /// Transcript searches that fused a vector (the read half of `backfills`, #714).
    pub hybrid_recalls: u64,
    /// Transcript searches that ran on BM25 alone (#714).
    pub bm25_fallbacks: u64,
    /// Embeddings actually completed, cue and backfill alike (#714).
    pub embeds: u64,
}

/// The counters of the session's live tier, if one registered (#714).
///
/// The in-session `vitals` watch lives in another crate and must be able to read the tier's
/// counters *while* the session runs — a per-session value in the store handle is unreachable from
/// there, so the tier parks a handle here when the CLI builds it.
static LIVE_STATS: std::sync::Mutex<Option<Arc<DenseStats>>> = std::sync::Mutex::new(None);

/// A snapshot of the live tier's counters for the in-session `vitals` watch (#714).
///
/// `None` when no tier has registered: with the switch off there is nothing to watch, and the watch
/// row then SKIPs rather than reporting a healthy-looking zero.
#[must_use]
pub fn live_stats() -> Option<DenseSnapshot> {
    LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|stats| stats.snapshot())
}

/// Forget the live handle. Test-only: a unit test points it at its own tier, and one process runs
/// several cases, whereas a real session registers exactly once.
#[cfg(test)]
pub fn clear_live_stats() {
    *LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// How many cue vectors the tier remembers at once.
///
/// More than one, because the tier serves **two callers with different cues inside the same turn**:
/// the fold asks with its cue (the last user text) and the mid-turn recall asks with the tool
/// batch's tail. With a single slot those two evict each other, so whether the FOLD found its
/// vector depended on which background refresh happened to finish last — the folded request was
/// dense only *sometimes*, which is the intermittency #705 exists to remove (it passed on the
/// fleet host and failed the same commit in CI).
///
/// A handful of slots keeps both live without unbounded growth: one turn's cue set is small.
const DENSE_CACHE_CUES: usize = 4;

/// The vectors recent refreshes computed, newest first, and the one-at-a-time guard (#434's shape).
///
/// Interior mutability so [`TranscriptDense::embed_cue`] can read the cache and start a refresh
/// through `&self` — the sync [`jack_dynmem::RecallDeps`] seam hands out shared references only, so
/// a mutation through `&mut self` would be unreachable from the call site that needs it.
#[derive(Debug, Default)]
struct DenseCache {
    /// The cue text beside each vector it produced. Storing the text is what lets a hit be exact: a
    /// vector from a *different* cue is not a cached answer, it is a stale one, and serving it would
    /// rank the candidates against the wrong query.
    recent: std::sync::Mutex<Vec<(String, Vec<f32>)>>,
    /// At most one refresh in flight. Reset on every exit path, including a failed spawn — a flag
    /// left set would wedge the tier forever, and a wedged tier reports `refreshes=1` forever.
    refreshing: AtomicBool,
}

impl DenseCache {
    /// Remember `vector` for `cue`, newest first, dropping the oldest past [`DENSE_CACHE_CUES`].
    ///
    /// A repeat cue is moved to the front rather than duplicated, so the bound counts distinct cues.
    fn remember(&self, cue: String, vector: Vec<f32>) {
        let mut recent = self.recent.lock_ok();
        recent.retain(|(c, _)| c != &cue);
        recent.insert(0, (cue, vector));
        recent.truncate(DENSE_CACHE_CUES);
    }

    /// The vector this tier already computed for exactly `cue`, if it still remembers it.
    fn lookup(&self, cue: &str) -> Option<Vec<f32>> {
        let recent = self.recent.lock_ok();
        recent
            .iter()
            .find(|(c, _)| c == cue)
            .map(|(_, v)| v.clone())
    }
}

/// The dense transcript tier: a background worker over Jack's existing embedder.
///
/// Build one from the environment with [`TranscriptDense::from_env`], which is the default-off
/// entry point, or from an explicit config and transport with [`TranscriptDense::new`] (what the
/// tests do).
///
/// `Debug` is written by hand, not derived: the transport is a `dyn` trait object with no `Debug`
/// bound, and — the reason it matters — a derived impl would have to print `config`, which is the
/// one field whose key must never be printable (#475). The hand impl prints the config through its
/// own redacting `Debug` and names the transport only by type erasure.
pub struct TranscriptDense {
    config: EmbedConfig,
    timeout: Duration,
    transport: Arc<dyn EmbedTransport + Send + Sync>,
    cache: Arc<DenseCache>,
    stats: Arc<DenseStats>,
    /// The embedder's window in tokens, held so the `400` that TEACHES it (#811) is paid once.
    ///
    /// Seeded from `JACK_EMBED_MAX_TOKENS` when set, otherwise from
    /// [`jack_dynmem::embed::DEFAULT_EMBED_MAX_TOKENS`], and narrowed for the rest of the process by
    /// the first over-length refusal. Shared across the `Arc`ed tier, so the worker and the turn
    /// path cannot learn different numbers.
    window: Arc<AtomicUsize>,

    /// The **byte** budget a text is cut to before a request, held so the refusal that teaches the
    /// real density (#811) is paid once rather than once per row.
    ///
    /// [`Self::window`] alone cannot do this. It is in TOKENS and the cut applies a bytes-per-token
    /// rate to it; an endpoint that refuses at its own stated window teaches the same number the
    /// tier already holds, so the window changes by nothing and every row would pay the refusal
    /// again. This is the rate applied, learned directly: seeded at [`dense_bytes_for`] of the
    /// starting window and narrowed by `fetch_min` on every refusal, so a denser store converges
    /// once instead of once per row. Shared across the `Arc`ed tier with the window.
    cut_at: Arc<AtomicUsize>,
}

impl std::fmt::Debug for TranscriptDense {
    /// Never derived: `config` is the field holding the API key, and the point of printing the tier
    /// at all is a debug line that cannot leak it. `EmbedConfig`'s own `Debug` redacts the `Secret`;
    /// naming the transport as `dyn` keeps this impl valid without a `Debug` bound on the trait.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptDense")
            .field("config", &self.config)
            .field("timeout", &self.timeout)
            .field("transport", &"dyn EmbedTransport")
            .finish_non_exhaustive()
    }
}

impl TranscriptDense {
    /// Build the tier over a resolved config and an explicit transport.
    ///
    /// The transport is an `Arc` rather than a `Box` because a refresh **moves** it onto the worker
    /// thread while the caller keeps using the tier.
    #[must_use]
    pub fn new(config: EmbedConfig, transport: Arc<dyn EmbedTransport + Send + Sync>) -> Self {
        // #811: the window starts at what the operator pinned, else the recorded default until the
        // endpoint names its own on a 400.
        let window = config.max_tokens.unwrap_or(DEFAULT_EMBED_MAX_TOKENS);
        Self {
            config,
            timeout: EMBED_TIMEOUT,
            transport,
            cache: Arc::new(DenseCache::default()),
            stats: Arc::new(DenseStats::default()),
            window: Arc::new(AtomicUsize::new(window)),
            cut_at: Arc::new(AtomicUsize::new(dense_bytes_for(window))),
        }
    }

    /// The **default-off** live entry point: the tier when `JACK_TRANSCRIPT_DENSE` is truthy *and*
    /// the embedder knobs resolve, otherwise `None`.
    ///
    /// Both halves are required. An armed switch with no endpoint is "no dense tier", not a
    /// misconfiguration to fail on: the caller keeps its sparse path, which is a working recall.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        // Registered here rather than in `from_env_with`: that one is the pure core the unit tests
        // call with a hand-supplied getter, and registering from there would have every test case
        // claim the process handle. This is the one entry a live session builds its tier through.
        let tier = Self::from_env_with(env_first_set)?;
        tier.register_live_stats();
        Some(tier)
    }

    /// The pure, testable core of [`Self::from_env`]: the caller supplies the key getter, so no test
    /// reads the process environment.
    #[must_use]
    pub fn from_env_with(get: impl Fn(&[&str]) -> Option<String> + Copy) -> Option<Self> {
        if !dense_enabled_from(get) {
            return None;
        }
        let config = jack_dynmem::embed::embed_config_with(get)?;
        Some(Self::new(config, Arc::new(StdHttp)))
    }

    /// The counters, for a debug line.
    #[must_use]
    pub fn stats(&self) -> DenseSnapshot {
        self.stats.snapshot()
    }

    /// Register this tier's counters as the process's live ones for the in-session `vitals` watch
    /// (#714).
    ///
    /// A session builds **one** tier and the watch is a different crate, so the counters need a
    /// process-wide handle to be reachable at all. Last writer wins rather than first: a lane that
    /// rebuilds a store gets the newer tier's numbers instead of a stale one's, and a unit test can
    /// point the handle at its own tier just by constructing it.
    pub fn register_live_stats(&self) {
        let mut live = LIVE_STATS.lock().unwrap_or_else(|p| p.into_inner());
        *live = Some(Arc::clone(&self.stats));
    }

    /// The one-line summary naming every counter.
    #[must_use]
    pub fn summary(&self) -> String {
        self.stats.summary()
    }

    /// Count one transcript search this tier just answered, by which half ranked it (#714).
    ///
    /// The split is **`Some`/`None`, not a second judgement of quality**: the caller is
    /// [`crate::dynmem::StoreRecall::search_transcript`], whose `query_vec` is exactly what
    /// [`Self::embed_cue`] returned, so `Some` means a vector really was fused into that ranking and
    /// `None` means the search ran on BM25 alone. Nothing else has to agree.
    ///
    /// Called only when a tier is armed. An unarmed store therefore emits no line at all rather than
    /// a row of zeroes that would read as "the tier ran and did nothing".
    ///
    /// The pair is the **narrow** signal the exit line exists for: `looks` climbs on every cue
    /// whether or not the embedder answers, but `hybrid_recalls` can only climb when a vector was
    /// actually there — so an armed tier that has gone inert shows `looks` far above
    /// `hybrid_recalls` (with `failures`/`refreshes` naming why) instead of a healthy-looking count.
    pub fn note_search(&self, fused: bool) {
        if fused {
            self.stats.hybrid_recalls.fetch_add(1, Ordering::Relaxed);
        } else {
            self.stats.bm25_fallbacks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Embed `cue` for the dense transcript search — **never blocking on the embedder**.
    ///
    /// A hit is the vector this tier already computed **for this exact text**. A miss returns
    /// `None` and starts (or joins) at most one background refresh; the caller then ranks by the
    /// sparse signal alone, which is the documented degradation path of
    /// [`jack_dynmem::RecallDeps::embed_one`].
    ///
    /// That means the first request for a new cue is served sparsely and a later one densely. It is
    /// a deliberate trade: a cold tier costs one sparse request, and no request ever waits on the
    /// shared embedder (#696).
    #[must_use]
    pub fn embed_cue(&self, cue: &str) -> Option<Vec<f32>> {
        if cue.trim().is_empty() {
            return None;
        }
        self.stats.looks.fetch_add(1, Ordering::Relaxed);
        if let Some(vector) = self.cache.lookup(cue) {
            self.stats.hits.fetch_add(1, Ordering::Relaxed);
            return Some(vector);
        }
        self.kick_refresh(cue);
        None
    }

    /// Embed `cue` on **this** thread and cache it. The blocking form, for a caller that is already
    /// off the request path (a backfill thread, a test).
    ///
    /// `None` on any failure — the same fail-open contract as [`Self::embed_cue`], counted the same
    /// way so a broken endpoint is visible. The interactive [`crate::lesson_embed::EMBED_TIMEOUT`]
    /// applies: one cue is one input, not a bulk batch.
    #[must_use]
    pub fn embed_now(&self, cue: &str) -> Option<Vec<f32>> {
        if cue.trim().is_empty() {
            return None;
        }
        match embed_once(&self.config, EMBED_TIMEOUT, self.transport.as_ref(), cue) {
            Some(vector) => {
                self.stats.embeds.fetch_add(1, Ordering::Relaxed);
                self.cache.remember(cue.to_string(), vector.clone());
                Some(vector)
            }
            // Counted, not just returned: a caller switching from the worker to this path must not
            // make a broken endpoint invisible (#322).
            None => {
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Embed a batch of texts for the **write** side, in one round trip, on the **interactive**
    /// deadline.
    ///
    /// Returns one vector per input, in input order, or `None` if anything failed. A write-side
    /// embed is what makes the store hold vectors at all: fixing only the reader would fuse against
    /// an empty column (#706).
    ///
    /// An empty batch is an empty success (nothing to send). A batch past [`MAX_BACKFILL_INPUTS`] is
    /// refused rather than split here — the caller chose the batch, so the caller decides how to
    /// bound it.
    ///
    /// This is the live-write path, whose batches are one turn's worth of chunks and whose caller
    /// only wants `Some`/`None`. The **bulk drain** uses [`Self::embed_bulk`] instead, which scales
    /// the deadline and hands back the cause (#810).
    ///
    /// A **failed** batch is counted as a failure, not merely returned as `None`: this is the write
    /// side, and an armed switch whose every backfill fails is exactly the #322 shape — the store
    /// keeps receiving vector-less rows and nothing anywhere says why. Counting it makes
    /// `failures` climb where `backfills` stands still, which is the signature to look for.
    #[must_use]
    pub fn embed_batch(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Some(Vec::new());
        }
        if texts.len() > MAX_BACKFILL_INPUTS {
            return None;
        }
        self.embed_fitted(EMBED_TIMEOUT, texts).ok()
    }

    /// Embed a **bulk** batch for the off-path drain: [`bulk_timeout`] scaled by the input count,
    /// and the failure cause rather than `None` (#810).
    ///
    /// The other half of the same call as [`Self::embed_batch`]. It exists because the interactive
    /// deadline is sized for nine inputs: a full 32-input batch of long chunks takes 71 s measured,
    /// so reusing `EMBED_TIMEOUT` here timed out every full batch. Failures are counted exactly as
    /// `embed_batch` counts them, so a broken endpoint is equally visible.
    ///
    /// # Errors
    ///
    /// [`EmbedFailure`], naming the status, the timeout, the decode or the count mismatch. The
    /// message is already redacted and safe to put in front of an operator.
    pub fn embed_bulk(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedFailure> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if texts.len() > MAX_BACKFILL_INPUTS {
            return Err(EmbedFailure::TooMany {
                got: texts.len(),
                want: MAX_BACKFILL_INPUTS,
            });
        }
        self.embed_fitted(bulk_timeout(texts.len()), texts)
    }

    /// Embed a batch for an **off-path** worker, isolating a row the endpoint cannot take so it
    /// cannot cost the rows around it (#801 follow-up).
    ///
    /// This is the shape both background paths use. It differs from [`Self::embed_bulk`] in what it
    /// returns: one [`RowOutcome`] **per input**, in input order, rather than a whole-batch
    /// `Result`. A worker needs that because its rows are already on disk and must each be answered
    /// for — a single `Err` would make it drop a whole batch it may have partly paid for.
    ///
    /// The batch policy is #810's, unchanged: the **bulk** deadline, halved on failure, down to a
    /// single row. Where #810 stopped at the first row that failed alone, this keeps going, so a
    /// poisoned row at position 3 of 32 does not strand positions 4..32 — the split covers the whole
    /// batch and every leaf gets its own answer. The cost is bounded by the split: a batch that
    /// fails completely makes `2n - 1` requests, every one of them a smaller (and cheap) one.
    ///
    /// A single row that fails ALONE is reported as [`RowOutcome::Poisoned`] rather than retried
    /// forever: the caller decides whether to skip it (the bulk cursor) or re-queue it (the live
    /// queue), because those two callers have different ways to try again.
    ///
    /// #811 rides through [`Self::embed_fitted`] as on every other path, so the window trim applies
    /// to every leaf.
    pub fn embed_isolating(&self, texts: &[String]) -> Vec<RowOutcome> {
        let mut slots: Vec<RowOutcome> = (0..texts.len())
            .map(|_| RowOutcome::Poisoned(EmbedFailure::Poisoned))
            .collect();
        if texts.is_empty() {
            return slots;
        }
        if texts.len() > MAX_BACKFILL_INPUTS {
            // A worker chooses its own width, but a caller past the cap is still refused rather
            // than half-sent — the same contract `embed_bulk` states.
            let cause = EmbedFailure::TooMany {
                got: texts.len(),
                want: MAX_BACKFILL_INPUTS,
            };
            return slots
                .into_iter()
                .map(|_| RowOutcome::Poisoned(cause.clone()))
                .collect();
        }
        self.split_embed(texts, 0, &mut slots);
        slots
    }

    /// Divide-and-conquer half of [`Self::embed_isolating`]: embed `texts[base..base + len]`, and on
    /// failure split it in two until a row is alone.
    ///
    /// Recursion rather than a shrinking prefix is what makes a poisoned row *not* cost the rows
    /// behind it: a shrinking prefix would stop at the first leaf that failed and leave everything
    /// after it answered `Poisoned` without ever being tried.
    fn split_embed(&self, texts: &[String], base: usize, slots: &mut [RowOutcome]) {
        let len = texts.len();
        let outcome = self.embed_fitted(bulk_timeout(len), texts);
        match outcome {
            Ok(vectors) => {
                for (offset, vector) in vectors.into_iter().enumerate() {
                    slots[base + offset] = RowOutcome::Landed(vector);
                }
            }
            // One row alone that still fails is the leaf (#811). Halving the batch brought it here
            // but cannot fix a too-LONG row — only shrinking the text can. Try that before
            // poisoning, so a row the endpoint refused for length still lands.
            Err(cause) if len == 1 => {
                slots[base] = match self.embed_shrunk(bulk_timeout(1), &texts[0], &cause) {
                    Ok(vector) => RowOutcome::Landed(vector),
                    Err(cause) => RowOutcome::Poisoned(cause),
                };
            }
            Err(_) => {
                // `div_ceil` so an odd size advances (7 -> 4 + 3) instead of leaving an empty half.
                let left = len.div_ceil(2);
                self.split_embed(&texts[..left], base, slots);
                self.split_embed(&texts[left..], base + left, slots);
            }
        }
    }

    /// The stats bookkeeping shared by [`Self::embed_batch`] and [`Self::embed_bulk`].
    ///
    /// `inputs` is the batch the caller asked for, not the vectors returned: a failure has to be
    /// counted against the work that did not happen, and there are no vectors to count on that arm.
    ///
    /// #811 rides here because every path already funnels through it: the inputs are cut to the
    /// known window FIRST, and an over-length refusal teaches a smaller window for the rest of the
    /// process so the very next request fits. An operator-pinned `JACK_EMBED_MAX_TOKENS` is never
    /// narrowed — they asked for that number, and a second guess would silently undercut it.
    fn record(
        &self,
        outcome: Result<Vec<Vec<f32>>, EmbedFailure>,
        inputs: usize,
    ) -> Result<Vec<Vec<f32>>, EmbedFailure> {
        match outcome {
            Err(cause) => {
                self.stats
                    .failures
                    .fetch_add(inputs as u64, Ordering::Relaxed);
                Err(cause)
            }
            Ok(vectors) => {
                self.stats
                    .backfills
                    .fetch_add(vectors.len() as u64, Ordering::Relaxed);
                self.stats
                    .embeds
                    .fetch_add(vectors.len() as u64, Ordering::Relaxed);
                Ok(vectors)
            }
        }
    }

    /// Send one batch, cut to the current window (#811).
    ///
    /// Two things make an over-length row recoverable rather than poisoned forever: the texts are
    /// truncated to the window before they are sent, and a `400`/`413` that names a window teaches
    /// the tier a smaller one so the retry (the caller's halving, or the next backfill) fits.
    ///
    /// A **pinned** `JACK_EMBED_MAX_TOKENS` seeds the window but does not freeze it: a refusal is
    /// proof the pin was too high, so narrowing it is the self-healing answer. Only a smaller value
    /// is ever taken, so a pin can never be overridden upward.
    ///
    /// The cut is sized at [`dense_bytes_for`], the send-side rate, for every path — including the
    /// batch backfill of [`Self::embed_bulk`], which is the case #811 reported: the batch halving
    /// shrinks the row COUNT and never the row, so a cut that was too large was re-offered unchanged
    /// down to a batch of one and poisoned. A `400` naming the window the cut was ALREADY sized
    /// from is the same trap, so the refusal re-cuts and re-sends here rather than being handed
    /// back as a row's death sentence.
    ///
    /// The budget that finally fit is remembered in [`Self::cut_at`], so the refusal is paid once
    /// per process rather than once per row — the next call starts from a cut already proven to fit.
    fn embed_fitted(
        &self,
        timeout: Duration,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, EmbedFailure> {
        let mut budget = self.cut_at.load(Ordering::Relaxed);
        loop {
            let fitted: Vec<String> = texts
                .iter()
                .map(|text| cut_bytes(text, budget).to_string())
                .collect();
            let outcome = embed_many(&self.config, timeout, self.transport.as_ref(), &fitted);
            let Err(EmbedFailure::Status { status, excerpt }) = &outcome else {
                // Whatever fit is the new ceiling: `fetch_min` so a concurrent narrower answer wins
                // and a later, shorter request can never widen it back.
                if outcome.is_ok() {
                    self.cut_at.fetch_min(budget, Ordering::Relaxed);
                }
                return self.record(outcome, texts.len());
            };
            if !matches!(*status, 400 | 413) {
                // A bad key or a malformed batch will not be helped by a shorter text.
                return self.record(outcome, texts.len());
            }
            let Some(learned) = learned_window(excerpt) else {
                // A `400` naming no number — the caller's own arms are better than a guess.
                return self.record(outcome, texts.len());
            };
            // The refusal is also a token-window answer, and it seeds any later re-derivation.
            let learned = self
                .window
                .fetch_min(learned, Ordering::Relaxed)
                .min(learned);
            // Bring the held budget under the ceiling the newly-learned window implies, so the two
            // cannot drift: a later window that is tighter must tighten the cut with it.
            let ceiling = dense_bytes_for(learned);
            budget = budget.min(ceiling);
            // Halve below what was just sent, so the re-cut is strictly shorter than the refusal
            // and cannot loop on the same budget. This covers the production shape, where the
            // endpoint names exactly the window the cut was already sized from.
            let next = (budget / 2).max(MIN_SHRINK_BYTES);
            if next >= budget {
                return self.record(outcome, texts.len());
            }
            budget = next;
            // Re-loop on the SAME rows: this is the shrink the batch halving cannot do.
        }
    }

    /// Embed ONE over-length row by shrinking its text until it fits (#811).
    ///
    /// This is the half the batch halving cannot do. `split_embed` halves the number of rows in a
    /// request, but a row that is too long is unchanged by every halving step: it rides down to a
    /// batch of one, is refused again, and is then poisoned forever. That is the reported `--from`
    /// behaviour, where five rows were re-offered and all five were skipped again.
    ///
    /// The first cut comes from the refusal's own number at [`dense_bytes_for`], the send-side
    /// rate, not the rate [`jack_dynmem::embed::truncate_to_window`] uses. That helper cuts at
    /// [`jack_context::DEFAULT_BYTES_PER_TOKEN`], chosen *conservatively for counting* tokens, where
    /// over-counting is safe. Sizing a byte cut wants the opposite direction — bytes-per-token too
    /// high means the budget is too big and the text is not trimmed enough — so at a 32768 window it
    /// cut 131072 bytes, which is ~65k dense tokens and refuses again. Cutting at the dense rate
    /// lands at or under the window for real content in one attempt; the halving loop below is the
    /// safety net for the pathological row, not the normal path.
    ///
    /// Only a refusal that NAMES a window starts this. A `400` naming no number is a bad key or a
    /// malformed batch, and shrinking its text would only make the row shorter for no reason.
    ///
    /// [`Self::embed_fitted`] now re-cuts and re-sends on a refusal by itself, so this exists for
    /// the case it cannot cover: one row, alone, still refused after the batch has been halved all
    /// the way down — where the tier has no smaller batch left to try and only a shorter text helps.
    ///
    /// It starts from [`Self::cut_at`], the budget already proven to fit, rather than from the
    /// refusal's number: by the time a row reaches this leaf every refusal in the batch has narrowed
    /// that, so the first attempt is normally the one that lands.
    ///
    /// The vector returned describes the text that was **sent**, not the row's stored text: the cut
    /// is send-side only, and `set_vector` supersedes the row with its full original text
    /// (`jack_dynmem::vector::set_vector` re-reads it from disk rather than taking it from the
    /// caller), so recall still ranks the row on all of its words through the sparse half.
    ///
    /// # Errors
    ///
    /// The first refusal when it names no window — the caller's own arms are better than a guess —
    /// or the last one after the budget has reached [`MIN_SHRINK_BYTES`].
    fn embed_shrunk(
        &self,
        timeout: Duration,
        text: &str,
        refusal: &EmbedFailure,
    ) -> Result<Vec<f32>, EmbedFailure> {
        let EmbedFailure::Status { excerpt, .. } = refusal else {
            return Err(refusal.clone());
        };
        let Some(window) = learned_window(excerpt) else {
            return Err(refusal.clone());
        };
        // The refusal is a token-window answer too, and it seeds any later re-derivation.
        self.window.fetch_min(window, Ordering::Relaxed);
        // The proven budget first (already narrowed by any earlier refusal), then half on every
        // further refusal, down to the floor.
        let mut budget = self.cut_at.load(Ordering::Relaxed).min(text.len());
        let mut last = refusal.clone();
        loop {
            let cut = cut_bytes(text, budget);
            match embed_many(
                &self.config,
                timeout,
                self.transport.as_ref(),
                &[cut.to_string()],
            ) {
                Ok(vectors) => {
                    self.cut_at.fetch_min(budget, Ordering::Relaxed);
                    return vectors.into_iter().next().ok_or(last);
                }
                // Another over-length refusal: halve and go again, unless at the floor.
                Err(cause @ EmbedFailure::Status { status, .. })
                    if matches!(status, 400 | 413) && budget > MIN_SHRINK_BYTES =>
                {
                    last = cause;
                    budget = (budget / 2).max(MIN_SHRINK_BYTES);
                }
                // A different cause (transport, decode, a 400 naming no window) will not be helped
                // by a shorter text, so it is reported as it is.
                Err(cause) => return Err(cause),
            }
        }
    }

    /// The model name that namespaces the vectors this tier produces — the `model` field a store row
    /// records beside its vector (#227).
    ///
    /// The write side needs it to stamp the row it backfills: a vector without a producing model is
    /// refused by [`jack_dynmem::set_vector`], so the name has to come from the tier that produced
    /// it rather than from a second, drifting copy of the knob.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Start one background refresh for `cue`, if none is in flight.
    fn kick_refresh(&self, cue: &str) {
        // `swap` returns the PREVIOUS value: `true` means a refresh is already running, and this
        // look joins it rather than queueing a second embed of the same shared endpoint.
        if self.cache.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stats.refreshes.fetch_add(1, Ordering::Relaxed);
        let cue = cue.to_string();
        let cache = Arc::clone(&self.cache);
        let stats = Arc::clone(&self.stats);
        let config = self.config.clone();
        let timeout = self.timeout;
        let transport = Arc::clone(&self.transport);
        let spawned = std::thread::Builder::new()
            .name("jack-transcript-dense".to_string())
            .spawn(move || {
                match embed_once(&config, timeout, transport.as_ref(), &cue) {
                    Some(vector) => {
                        stats.embeds.fetch_add(1, Ordering::Relaxed);
                        cache.remember(cue, vector);
                    }
                    // #322: fail open, but count it. A broken endpoint and a cold tier must not
                    // both read as "the store had nothing".
                    None => {
                        stats.failures.fetch_add(1, Ordering::Relaxed);
                    }
                }
                cache.refreshing.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            // A failed spawn must not leave the guard set, or no later look could ever refresh.
            self.cache.refreshing.store(false, Ordering::Release);
        }
    }
}

/// One blocking embedding round trip for a single text. `None` on **any** failure (fail-open).
///
/// The interactive shape, kept on `Option` for its two callers ([`TranscriptDense::embed_now`] and
/// the background refresh) while the cause-carrying [`embed_many`] sits underneath it.
fn embed_once(
    config: &EmbedConfig,
    timeout: Duration,
    transport: &dyn EmbedTransport,
    text: &str,
) -> Option<Vec<f32>> {
    let mut vectors = embed_many(config, timeout, transport, &[text.to_string()]).ok()?;
    if vectors.len() != 1 {
        return None;
    }
    let vector = vectors.pop()?;
    usable(&vector).then_some(vector)
}

/// One blocking embedding round trip for every text in `texts`, with the failure cause (#810).
///
/// The body is `jack-dynmem`'s wire exactly: `{model, input}` with the whole batch in one `input`
/// array, so a backfill costs one round trip rather than one per chunk.
///
/// This used to collapse every arm through `.ok()?`, which threw away the status, the timeout and
/// the body. Every arm is now named in [`EmbedFailure`] instead; `timeout` is the caller's, because
/// the interactive and bulk paths must not share one (see [`bulk_timeout`]).
///
/// # Errors
///
/// [`EmbedFailure`] at every step: the encode, the transport, a non-2xx, the decode, the count, and
/// a vector nothing can compare against.
fn embed_many(
    config: &EmbedConfig,
    timeout: Duration,
    transport: &dyn EmbedTransport,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, EmbedFailure> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "model": &config.model,
        "input": texts,
    }))
    .map_err(|e| {
        EmbedFailure::Decode(format!(
            "the embedding request could not be encoded as JSON: {e}"
        ))
    })?;

    // #475: the key is used ONLY on the wire. It is a `Secret`, so the header value is built here
    // and nothing below can put it into a returned value — every failure arm carries a cause that
    // never includes the key itself.
    let headers: Vec<(&'static str, String)> =
        match config.api_key.as_ref().filter(|key| !key.is_empty()) {
            Some(key) => vec![("Authorization", format!("Bearer {}", key.expose()))],
            None => Vec::new(),
        };

    let reply = transport
        .post_json(&config.url, &headers, &body, timeout)
        .map_err(|cause| EmbedFailure::Transport(redact_for_log(&cause)))?;
    if !(200..300).contains(&reply.status) {
        // The body of an error is the one place a key could plausibly reappear (an endpoint that
        // echoes the request), so it is redacted before it goes anywhere.
        return Err(EmbedFailure::Status {
            status: reply.status,
            excerpt: excerpt(&reply.body),
        });
    }
    let value: Value = serde_json::from_slice(&reply.body).map_err(|e| {
        EmbedFailure::Decode(format!(
            "the embedding endpoint's body was not JSON ({e}): {}",
            excerpt(&reply.body)
        ))
    })?;
    let vectors = decode_embeddings(&value).ok_or_else(|| {
        EmbedFailure::Decode(
            "the embedding endpoint's body was not an embeddings response: it has no \
             `data[].embedding` array of numbers"
                .to_string(),
        )
    })?;
    // One vector per input. A short answer paired a text with the wrong vector, which would still
    // look like a dense tier — the exact silent corruption this refuses.
    if vectors.len() != texts.len() {
        return Err(EmbedFailure::Count {
            got: vectors.len(),
            want: texts.len(),
        });
    }
    // A vector with no dimensions, or with a value that is not a number, cannot be compared to
    // anything: `cosine` would answer the no-signal value for it and call it a match.
    if let Some((index, _)) = vectors
        .iter()
        .enumerate()
        .find(|(_, vector)| !usable(vector))
    {
        let defect = if vectors[index].is_empty() {
            "with no dimensions"
        } else {
            "with a non-finite value"
        };
        return Err(EmbedFailure::Unusable { index, defect });
    }
    Ok(vectors)
}

/// Why one embedding round trip failed — the cause, kept instead of collapsed to `None` (#810).
///
/// The interactive path may answer `None` on any failure, because its caller's next move is "rank
/// sparsely" whatever went wrong. The bulk drain cannot: it reports to an operator, and an operator
/// told only "failed" for 1 643 rows has nothing to act on. Every variant therefore carries the
/// **cause** — a status, the transport's own timeout or connection text, a decode or count mismatch.
///
/// # The API key never reaches a variant
///
/// [`EmbedConfig`]'s key is a [`Secret`](jack_config::Secret) and stays off the wire here: the
/// headers are built locally and dropped. A body excerpt is a different matter — an embedder that
/// echoes the request on a 400 may carry a token — so every excerpt goes through
/// [`crate::redact::redact_for_log`], which scrubs `sk-…`/bearer-shaped tokens *and* truncates at a
/// token boundary so a cut cannot expose half of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedFailure {
    /// The transport itself refused: a bad scheme, a refused connection, a timeout, a cap breach.
    ///
    /// The string is the transport's own text, which already names the failure, and is redacted
    /// again here because a transport is free to quote what a peer said.
    Transport(String),
    /// A non-2xx status, with a redacted excerpt of the body.
    Status {
        /// The status the endpoint answered.
        status: u16,
        /// A single-line, redacted, length-bounded excerpt of the body.
        excerpt: String,
    },
    /// The body was not parseable as an embeddings response.
    Decode(String),
    /// The endpoint answered a number of vectors that is not the number of inputs.
    ///
    /// A short answer pairs a text with the wrong vector and would still look like a dense tier,
    /// which is why it is refused rather than truncated.
    Count {
        /// Vectors the endpoint returned.
        got: usize,
        /// Inputs this batch sent.
        want: usize,
    },
    /// A vector with no dimensions, or with a non-finite element, so nothing can compare against it.
    Unusable {
        /// The position of the offending vector in the batch.
        index: usize,
        /// Which of the two defects — so the operator sees the shape without the numbers.
        defect: &'static str,
    },
    /// The batch was past [`MAX_BACKFILL_INPUTS`].
    TooMany {
        /// Inputs the caller sent.
        got: usize,
        /// The cap.
        want: usize,
    },
    /// A single row that failed **alone**, after the batch around it had been halved away (#801).
    ///
    /// Distinct from the specific causes above: it means "this one row is the problem", which is
    /// what lets a caller isolate it (skip it, or re-queue just it) instead of retrying a whole
    /// batch an endpoint has already refused down to one input.
    Poisoned,
}

impl std::fmt::Display for EmbedFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(cause) => write!(f, "{cause}"),
            Self::Status { status, excerpt } => {
                write!(
                    f,
                    "the embedding endpoint answered HTTP {status}: {excerpt}"
                )
            }
            Self::Decode(cause) => write!(f, "{cause}"),
            Self::Count { got, want } => write!(
                f,
                "the embedding endpoint returned {got} vector(s) for {want} input(s)"
            ),
            Self::Unusable { index, defect } => {
                write!(
                    f,
                    "input {index} came back {defect}, so it cannot be compared"
                )
            }
            Self::TooMany { got, want } => {
                write!(f, "{got} input(s) is past the {want}-input batch cap")
            }
            Self::Poisoned => write!(f, "the row could not be embedded even alone"),
        }
    }
}

impl std::error::Error for EmbedFailure {}

/// What happened to **one input** of an [`TranscriptDense::embed_isolating`] batch (#801).
///
/// One answer per input, in input order, so a worker can commit the rows that landed and act on the
/// ones that did not — rather than a whole-batch `Result` that makes one bad row discard the vectors
/// beside it.
#[derive(Debug, Clone, PartialEq)]
pub enum RowOutcome {
    /// The vector for this input, in the batch's input order.
    Landed(Vec<f32>),
    /// This input could not be embedded alone, so retrying it as part of a wider batch will not
    /// help; the caller decides whether to skip it or re-queue just it.
    Poisoned(EmbedFailure),
}

/// A single-line, redacted, length-bounded excerpt of a failed response body.
///
/// [`crate::redact::redact_for_log`] folds the newlines, truncates at a token boundary and scrubs
/// credentials in one pass, which is exactly the operator-facing surface this needs; its own cap
/// ([`crate::redact::LOG_COMMAND_CAP`]) is the bound.
fn excerpt(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let flat = redact_for_log(text.trim());
    if flat.trim().is_empty() {
        "(empty body)".to_string()
    } else {
        flat
    }
}

/// Whether a vector can be compared at all: non-empty and every element finite.
fn usable(vector: &[f32]) -> bool {
    !vector.is_empty() && vector.iter().all(|value| value.is_finite())
}

/// Read an embedder's own window out of an over-length refusal (#811).
///
/// OpenAI-compatible servers word it as `This model's maximum context length is 32768 tokens`, and
/// the number is the only part worth keeping. `None` when the body names no number, so a 400 for
/// some OTHER reason (a bad key, a malformed batch) does not narrow the window to a guess.
///
/// Deliberately a scan for the phrase's number rather than a full sentence match: the wording is a
/// server's, not a contract, and gte-Qwen2, llama.cpp and vLLM each phrase it a little differently.
fn learned_window(excerpt: &str) -> Option<usize> {
    let at = excerpt
        .to_ascii_lowercase()
        .find("maximum context length")?;
    let tail = &excerpt[at..];
    let digits = tail.find(|c: char| c.is_ascii_digit()).map(|start| {
        tail[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    })?;
    // Zero would cut every chunk to nothing, so it is treated as "no answer".
    digits.parse::<usize>().ok().filter(|value| *value > 0)
}

/// The floor an over-length retry will shrink a row down to, in **bytes** (#811).
///
/// Below this a chunk carries so little text that its vector has stopped describing the row, so
/// shrinking further would "succeed" against a meaningless input. It is also what makes
/// [`TranscriptDense::embed_shrunk`] terminate on the pathological case.
pub(crate) const MIN_SHRINK_BYTES: usize = 128;
/// How many **bytes** `window` tokens may be cut to, on the dense rate (#811).
///
/// [`truncate_to_window`] sizes a cut at [`jack_context::DEFAULT_BYTES_PER_TOKEN`] — 4, the rate
/// chosen *conservatively for counting* tokens, where over-counting is safe. Sizing a byte cut wants
/// the opposite direction: bytes-per-token too high makes the budget too big and the text is not
/// trimmed enough, so a 32768 window cut 131072 bytes, which is ~65k tokens of base64 or minified
/// JSON and is refused again — and the batch halving cannot shorten one row, so that "fit" was the
/// same body re-offered until the row poisoned (#811).
///
/// Only the SEND side uses this. The counting rate is untouched, so the fold and every token
/// estimate still over-count rather than under-count.
fn dense_bytes_for(window: usize) -> usize {
    window.saturating_mul(jack_context::DENSE_BYTES_PER_TOKEN as usize)
}

/// Cut `text` to at most `budget` bytes on a char boundary.
///
/// Bytes rather than chars because the budget is derived from a bytes-per-token rate; the walk back
/// keeps the slice valid UTF-8, so a cut can never produce an unencodable body.
fn cut_bytes(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The knobs this module reads, named for an operator debugging an armed-but-inert tier.
///
/// The list is a constant rather than a doc-only sentence so a test can pin it: the switch name is
/// part of the public surface (#153 class 2), and a typo in it would arm nothing while looking armed.
#[must_use]
pub fn knob_names() -> [&'static str; 5] {
    [
        TRANSCRIPT_DENSE_KEYS[0],
        EMBED_URL_KEYS[0],
        EMBED_MODEL_KEYS[0],
        EMBED_API_KEY_KEYS[0],
        EMBED_MAX_TOKENS_KEYS[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lesson_embed::Reply;
    use jack_config::Secret;

    /// A transport that answers a canned reply and records what it was asked, so the wire body is
    /// asserted rather than assumed.
    ///
    /// It answers **once** by default, which is what the single-embed tests want: a second request
    /// means the cache was bypassed, and failing loudly is how that shows up.
    /// [`Self::answering_repeatedly`] is the mode for the multi-cue tests, which legitimately make
    /// one round trip per distinct cue.
    struct Canned {
        /// The one-shot reply, taken by the first request.
        reply: std::sync::Mutex<Option<Result<Reply, String>>>,
        /// The reply served on **every** request (the repeated mode), or `None` for one-shot.
        always: Option<Result<Reply, String>>,
        sent: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl Canned {
        fn answering(status: u16, body: &str) -> Self {
            Self {
                reply: std::sync::Mutex::new(Some(Ok(Reply {
                    status,
                    body: body.as_bytes().to_vec(),
                }))),
                always: None,
                sent: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// Answer this same reply to every request — for tests that embed more than one cue.
        fn answering_repeatedly(status: u16, body: &str) -> Self {
            Self {
                reply: std::sync::Mutex::new(None),
                always: Some(Ok(Reply {
                    status,
                    body: body.as_bytes().to_vec(),
                })),
                sent: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn broken() -> Self {
            Self {
                reply: std::sync::Mutex::new(Some(Err("connection refused".to_string()))),
                always: None,
                sent: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn sent_body(&self) -> Option<Vec<u8>> {
            self.sent.lock().ok()?.first().map(|(_, body)| body.clone())
        }
    }

    impl EmbedTransport for Canned {
        fn post_json(
            &self,
            url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: Duration,
        ) -> Result<Reply, String> {
            if let Ok(mut sent) = self.sent.lock() {
                sent.push((url.to_string(), body.to_vec()));
            }
            let one_shot = self.reply.lock().ok().and_then(|mut reply| reply.take());
            match (one_shot, self.always.clone()) {
                (Some(reply), _) => reply,
                (None, Some(reply)) => reply,
                (None, None) => Err("the canned transport answers once".to_string()),
            }
        }
    }

    fn config() -> EmbedConfig {
        EmbedConfig {
            url: "http://embed.test/v1/embeddings".into(),
            model: "gte-Qwen2-1.5B-instruct".into(),
            api_key: None,
            max_tokens: None,
        }
    }

    fn tier(transport: Canned) -> (TranscriptDense, Arc<Canned>) {
        // The tier keeps its own `Arc`, and the test needs the recorder back — build one Arc and
        // hand a clone to the tier.
        let shared = Arc::new(transport);
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        (TranscriptDense::new(config(), erased), shared)
    }

    #[test]
    fn the_switch_is_default_on_and_only_an_explicit_falsy_opts_out() {
        // Absent -> ON. This is the shipping state (#76).
        assert!(dense_enabled_from(|_| None));
        for on in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert!(
                dense_enabled_from(|keys| {
                    (keys == TRANSCRIPT_DENSE_KEYS).then(|| on.to_string())
                }),
                "{on:?} must arm the tier"
            );
        }
        for off in ["0", "false", "no", "off"] {
            assert!(
                !dense_enabled_from(|keys| {
                    (keys == TRANSCRIPT_DENSE_KEYS).then(|| off.to_string())
                }),
                "{off:?} must not arm the tier"
            );
        }
        // Empty and every unrecognised value stay ON, like unset.
        for other in ["", "  ", "nonsense"] {
            assert!(
                dense_enabled_from(|keys| {
                    (keys == TRANSCRIPT_DENSE_KEYS).then(|| other.to_string())
                }),
                "{other:?} must leave the tier armed"
            );
        }
    }

    #[test]
    fn the_knob_names_are_jacks_own_and_are_pinned() {
        // #153 class 2: a name shared with another product is the defect. Pinned here so a rename
        // cannot silently arm nothing.
        assert_eq!(
            knob_names(),
            [
                "JACK_TRANSCRIPT_DENSE",
                "JACK_EMBED_URL",
                "JACK_EMBED_MODEL",
                "JACK_EMBED_API_KEY",
                "JACK_EMBED_MAX_TOKENS"
            ]
        );
    }

    #[test]
    fn from_env_is_none_with_the_switch_falsy_even_when_the_embedder_is_configured() {
        // Both embedder knobs present, but the switch explicitly falsy: no tier.
        let tier = TranscriptDense::from_env_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("m".into()),
            k if k == TRANSCRIPT_DENSE_KEYS => Some("0".into()),
            _ => None,
        });
        assert!(
            tier.is_none(),
            "the explicit opt-out beats a configured embedder"
        );
    }

    #[test]
    fn from_env_is_a_tier_with_the_switch_unset_and_the_embedder_configured() {
        // The shipped state since #76: unset is ON, so a configured embedder is a real tier.
        let tier = TranscriptDense::from_env_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("m".into()),
            _ => None,
        });
        assert!(tier.is_some(), "unset must arm the tier");
    }

    #[test]
    fn from_env_is_none_with_the_switch_on_but_no_endpoint() {
        // Armed, but nothing to call. That is "no dense tier", not a failure: the caller keeps its
        // sparse path, which is a working recall.
        let tier = TranscriptDense::from_env_with(|keys| {
            (keys == TRANSCRIPT_DENSE_KEYS).then(|| "1".to_string())
        });
        assert!(
            tier.is_none(),
            "an unset embedder is no tier, not a misconfiguration"
        );
    }

    #[test]
    fn from_env_builds_the_tier_when_the_switch_and_both_knobs_are_set() {
        let tier = TranscriptDense::from_env_with(|keys| match keys {
            k if k == TRANSCRIPT_DENSE_KEYS => Some("on".into()),
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("m".into()),
            _ => None,
        });
        assert!(tier.is_some(), "switched on with an endpoint must arm");
    }

    #[test]
    fn a_cold_cue_returns_none_at_once_and_the_worker_fills_the_cache() {
        // The non-blocking contract, and the one it enables: the NEXT look for the same cue hits.
        let (tier, transport) = tier(Canned::answering(
            200,
            r#"{"data":[{"embedding":[0.1,0.9]}]}"#,
        ));
        assert!(
            tier.embed_cue("what did we decide about the fold?")
                .is_none(),
            "a cold tier must not block the request"
        );
        // Wait for the named worker, bounded, so this test cannot hang a loaded runner.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let hit = loop {
            if let Some(vector) = tier.embed_cue("what did we decide about the fold?") {
                break vector;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the background refresh never filled the cache: {}",
                tier.summary()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(hit, vec![0.1, 0.9]);
        // The request body is `jack-dynmem`'s wire: one input, the cue.
        let body: Value =
            serde_json::from_slice(&transport.sent_body().expect("a request was made")).unwrap();
        assert_eq!(body["model"], "gte-Qwen2-1.5B-instruct");
        assert_eq!(
            body["input"],
            serde_json::json!(["what did we decide about the fold?"])
        );
    }

    #[test]
    fn a_different_cue_is_a_miss_not_a_stale_hit() {
        // The cache stores the cue beside the vector precisely so this cannot pass a stale vector
        // off as an answer for a new query.
        let (tier, _transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        assert!(
            tier.embed_now("cue a").is_some(),
            "the blocking form fills the cache"
        );
        assert_eq!(
            tier.embed_cue("cue a"),
            Some(vec![1.0]),
            "the same cue is a hit"
        );
        assert!(
            tier.embed_cue("cue b").is_none(),
            "a different cue must miss and refresh, never serve cue a's vector"
        );
    }

    #[test]
    fn two_live_cues_are_both_remembered_so_the_fold_cannot_be_evicted() {
        // The defect this pins (#705): the tier serves the FOLD (cue = last user text) and the
        // mid-turn recall (cue = the tool batch's tail) in the same turn. With a single slot those
        // evicted each other, so whether the fold found its vector depended on which background
        // refresh finished last — the folded request came out dense only sometimes, which passed
        // on one runner and failed the same commit on another.
        let (tier, _transport) = tier(Canned::answering_repeatedly(
            200,
            r#"{"data":[{"embedding":[1.0]}]}"#,
        ));
        assert!(tier.embed_now("the fold's cue").is_some());
        assert!(tier.embed_now("the mid-turn tool tail").is_some());
        assert_eq!(
            tier.embed_cue("the fold's cue"),
            Some(vec![1.0]),
            "the fold's cue must survive the mid-turn cue being cached after it"
        );
        assert_eq!(
            tier.embed_cue("the mid-turn tool tail"),
            Some(vec![1.0]),
            "and the mid-turn cue is a hit in its own right"
        );
    }

    #[test]
    fn the_cache_is_bounded_so_a_churning_cue_cannot_grow_it() {
        // The other half of the trade: remembering more than one cue must not mean remembering
        // every cue. Past the bound the oldest is dropped, and a dropped cue is a MISS (a refresh),
        // never a wrong answer — the exactness rule still holds.
        let (tier, _transport) = tier(Canned::answering_repeatedly(
            200,
            r#"{"data":[{"embedding":[1.0]}]}"#,
        ));
        for i in 0..=super::DENSE_CACHE_CUES {
            assert!(tier.embed_now(&format!("cue {i}")).is_some());
        }
        assert!(
            tier.embed_cue("cue 0").is_none(),
            "the oldest cue is dropped once the bound is passed"
        );
        assert_eq!(
            tier.embed_cue(&format!("cue {}", super::DENSE_CACHE_CUES)),
            Some(vec![1.0]),
            "the newest cue is still a hit"
        );
    }

    #[test]
    fn an_empty_cue_is_never_sent_and_never_counted_as_a_look() {
        let (tier, transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        assert!(tier.embed_cue("   ").is_none());
        assert_eq!(tier.stats().looks, 0, "a blank cue is not a look");
        assert!(transport.sent_body().is_none(), "nothing was sent");
    }

    #[test]
    fn a_refused_connection_fails_open_and_is_counted_not_hidden() {
        // #322: the tier must degrade, and the failure must be visible as a number.
        let (tier, _transport) = tier(Canned::broken());
        // The blocking path counts its failure synchronously...
        assert!(tier.embed_now("cue a").is_none());
        // ...and the look MISSES, which starts ONE background refresh that counts a second failure
        // when it dies. Both arms are counted, so the honest total is 2 — not 1.
        assert!(
            tier.embed_cue("cue a").is_none(),
            "a broken endpoint never yields a vector"
        );
        // #552: wait for the *refresh's* bump, not merely for `failures` to be non-zero. The old
        // loop waited for `failures == 0`, which the synchronous bump above had already cleared, so
        // it returned before the worker finished and the snapshot raced it (1 or 2, flaky). The
        // counter is per-instance (`Arc<DenseStats>` in `TranscriptDense::new`), so no parallel
        // test can reach it; the only race was this one, inside the test itself.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while tier.stats().failures < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let snapshot = tier.stats();
        assert_eq!(
            snapshot.failures, 2,
            "both failed embeddings are counted: {snapshot:?}"
        );
        assert_eq!(
            snapshot.refreshes, 1,
            "exactly one background refresh was started: {snapshot:?}"
        );
        assert_eq!(snapshot.backfills, 0);
    }

    #[test]
    fn a_non_2xx_status_fails_open() {
        let (tier, _transport) = tier(Canned::answering(400, r#"{"error":"bad model"}"#));
        assert!(tier.embed_now("cue a").is_none());
    }

    #[test]
    fn a_vector_count_that_does_not_match_the_inputs_is_refused() {
        // Two inputs, one vector: pairing the second text with the first's vector would still look
        // like a dense tier, so it is `None` instead.
        let (tier, _transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        assert!(
            tier.embed_batch(&["a".to_string(), "b".to_string()])
                .is_none(),
            "a short answer must be refused, not truncated"
        );
    }

    #[test]
    fn a_non_finite_or_empty_vector_is_refused() {
        let (tier, _transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[]}]}"#));
        assert!(
            tier.embed_now("cue a").is_none(),
            "a zero-width vector is unusable"
        );
        // JSON cannot spell a non-finite float, so the finiteness guard is exercised directly.
        assert!(!usable(&[f32::NAN]));
        assert!(!usable(&[f32::INFINITY]));
        assert!(!usable(&[]));
        assert!(usable(&[0.0, -1.5]));
    }

    #[test]
    fn a_backfill_batch_is_one_round_trip_and_returns_one_vector_per_text() {
        // The write side: without vectors in the store, fusing on the read side has nothing to add
        // (#706). One request carries the whole batch.
        let (tier, transport) = tier(Canned::answering(
            200,
            r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[0.0,1.0]}]}"#,
        ));
        let vectors = tier
            .embed_batch(&["chunk one".to_string(), "chunk two".to_string()])
            .expect("the batch succeeds");
        assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
        let body: Value =
            serde_json::from_slice(&transport.sent_body().expect("a request was made")).unwrap();
        assert_eq!(
            body["input"],
            serde_json::json!(["chunk one", "chunk two"]),
            "both texts travel in ONE input array"
        );
        assert_eq!(tier.stats().backfills, 2, "both vectors are counted");
    }

    #[test]
    fn an_empty_batch_is_an_empty_success_and_a_giant_one_is_refused() {
        let (tier, transport) = tier(Canned::answering(200, r#"{"data":[]}"#));
        assert_eq!(tier.embed_batch(&[]), Some(Vec::new()));
        assert!(
            transport.sent_body().is_none(),
            "nothing to send, nothing sent"
        );
        let too_many: Vec<String> = (0..=MAX_BACKFILL_INPUTS).map(|i| i.to_string()).collect();
        assert!(
            tier.embed_batch(&too_many).is_none(),
            "a batch past the cap is refused rather than half-sent"
        );
    }

    #[test]
    fn the_summary_names_every_counter_so_an_inert_tier_is_visible() {
        // #640's lesson: a line that omits a counter is how an inert tier hides.
        let (tier, _transport) = tier(Canned::broken());
        let _ = tier.embed_batch(&["a".to_string()]);
        let _ = tier.embed_now("cue a");
        let summary = tier.summary();
        for needle in [
            "looks=",
            "hits=",
            "refreshes=",
            "failures=",
            "backfills=",
            // #714: the read-side pair, and the reason the exit line can tell an inert tier from a
            // working one. Asserted here with the rest so a later edit cannot drop them silently.
            "hybrid_recalls=",
            "bm25_fallbacks=",
            "embeds=",
        ] {
            assert!(
                summary.contains(needle),
                "{needle} missing from {summary:?}"
            );
        }
        assert!(
            summary.starts_with("jack-transcript-dense:"),
            "the marker Part B greps for must lead the line: {summary:?}"
        );
    }

    #[test]
    fn a_search_is_counted_on_the_half_that_actually_ranked_it() {
        // #714: `note_search` is the only writer of the pair, and the argument is the caller's
        // `query_vec.is_some()` — i.e. whether a vector really was fused. Both arms must move their
        // own counter and only their own, or the two would stop distinguishing anything.
        let (tier, _transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        assert_eq!(tier.stats().hybrid_recalls, 0, "a fresh tier has neither");
        assert_eq!(tier.stats().bm25_fallbacks, 0);

        tier.note_search(true);
        tier.note_search(true);
        tier.note_search(false);
        let snapshot = tier.stats();
        assert_eq!(snapshot.hybrid_recalls, 2, "fused searches: {snapshot:?}");
        assert_eq!(snapshot.bm25_fallbacks, 1, "sparse searches: {snapshot:?}");
        // Counting a search is not a look: `looks` is `embed_cue`'s own counter and must not move.
        assert_eq!(snapshot.looks, 0, "note_search must not touch looks");
        assert!(
            tier.summary().contains("hybrid_recalls=2"),
            "the counts reach the line: {}",
            tier.summary()
        );
    }

    #[test]
    fn a_zeroed_summary_names_every_counter_at_zero() {
        // The armed-but-inert row a Part B exit line prints when the switch is on but no tier could
        // be built. It must be the SAME shape as a live line, or Part B would parse two formats.
        let zeroed = DenseStats::default().summary();
        for needle in [
            "hybrid_recalls=0",
            "bm25_fallbacks=0",
            "looks=0",
            "backfills=0",
            "embeds=0",
        ] {
            assert!(zeroed.contains(needle), "{needle} missing from {zeroed:?}");
        }
    }

    #[test]
    fn a_registered_tier_is_reachable_through_the_live_handle() {
        // #714: the in-session `vitals` watch reads the counters through this process-wide handle,
        // because the watch lives in another crate and a per-store value is unreachable from there.
        clear_live_stats();
        assert!(live_stats().is_none(), "a fresh handle has no tier");
        let (tier, _transport) = tier(Canned::broken());
        // Counters an inert-but-armed tier would show, so the handle is proved to carry the LIVE
        // numbers rather than any default.
        let _ = tier.embed_now("cue a");
        tier.note_search(false);
        tier.register_live_stats();
        let seen = live_stats().expect("the registered tier is reachable");
        assert_eq!(seen.bm25_fallbacks, 1, "the live numbers, not a default");
        assert_eq!(seen.hybrid_recalls, 0);

        // Last writer wins: a second tier must not leave the first one's numbers in place. Spelled
        // `self::tier` because the local binding above shadows the helper of the same name.
        let (second, _transport) = self::tier(Canned::broken());
        second.note_search(true);
        second.register_live_stats();
        assert_eq!(live_stats().expect("reachable").hybrid_recalls, 1);
        clear_live_stats();
        assert!(live_stats().is_none(), "clearing leaves nothing behind");
    }

    #[test]
    fn the_api_key_is_never_printable() {
        // #475: the config is a `Debug`-derived struct holding a `Secret`, and the tier's own
        // `Debug` must not become a second way to read the key.
        const KEY: &str = "sk-dense-canary-4e71";
        let shared: Arc<dyn EmbedTransport + Send + Sync> =
            Arc::new(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        let tier = TranscriptDense::new(
            EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: Some(Secret::new(KEY)),
                max_tokens: None,
            },
            shared,
        );
        let rendered = format!("{tier:?}");
        assert!(
            !rendered.contains(KEY),
            "the key must never be printable: {rendered}"
        );
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }

    /// A non-2xx must surface the STATUS and a body excerpt rather than collapsing to "failed".
    ///
    /// This is the #810 operator-facing requirement: "failed" for 1 643 rows told nobody anything,
    /// so the bulk seam carries the cause out to the summary line instead.
    #[test]
    fn a_bulk_failure_carries_the_status_and_the_body() {
        let (tier, _transport) = tier(Canned::answering(
            503,
            "the model is loading, try again in a moment",
        ));
        let cause = tier
            .embed_bulk(&["a chunk".to_string()])
            .expect_err("a 503 is a failure");
        let rendered = cause.to_string();
        assert!(
            rendered.contains("503"),
            "the status must be in the message: {rendered}"
        );
        assert!(
            rendered.contains("model is loading"),
            "and the body must be, so the operator can see what the box said: {rendered}"
        );
    }

    /// A token an error body happens to echo must be scrubbed on the way out.
    ///
    /// An endpoint that reflects the request on a 400 is the realistic case, and this is the one
    /// surface (#475) where a key could otherwise leave the process.
    ///
    /// The key is CONCATENATED from two fragments rather than written as one literal, because the
    /// `ip-publication` scan and the redactor disagree about the same text. Both read the alphabet
    /// `[A-Za-z0-9-]`, but the scan fires at an `sk-ant-` body of **10** characters while the
    /// redactor only masks from **20**. The rule is about the body after the prefix, and only that:
    /// a fragment carrying no `sk-ant-` has no anchor for the scan and is safe at any length.
    ///
    /// So `sk-ant-api03` is chosen for its **5-character body** (`api03`) — under the scan's 10 —
    /// and `abcdefghijklmnopqrstu` (21 chars) is harmless only because it carries no prefix. Joined
    /// the body is 26, clearing the redactor's 20; the full literal is 33.
    ///
    /// The band to stay out of is a body of **10..15**: the two slices are not the same slice — the
    /// scan cuts after `sk-ant-` (7) and the redactor after the bare `sk-` (3), so the redactor
    /// reads `ant-` followed by the body. At 10 the scan fires while the redactor still has only
    /// `4 + n` = 14, under its 20, so the gate reds AND the mask assertion cannot hold. At 16..19
    /// the redactor would mask, but the gate is already red, so no body of 10 or more can be a
    /// lone literal. "Under 10" is the test for the prefixed fragment alone, not its total length.
    #[test]
    fn a_bulk_failure_redacts_a_token_in_the_body() {
        let key = ["sk-ant-api03", "abcdefghijklmnopqrstu"].concat();
        let (tier, _transport) = tier(Canned::answering(
            400,
            &format!("bad request for key {key}"),
        ));
        let rendered = tier
            .embed_bulk(&["a chunk".to_string()])
            .expect_err("a 400 is a failure")
            .to_string();
        // The prefix is kept and the body is not: the operator can still see a key WAS sent.
        assert!(
            rendered.contains("sk-[REDACTED]"),
            "the prefix must survive so the operator sees a key was sent: {rendered}"
        );
        assert!(
            !rendered.contains("abcdefghijklmnopqrstu"),
            "the secret half of the token must be masked: {rendered}"
        );
    }

    /// A transport failure keeps the transport's own text, so a timeout reads as a timeout.
    #[test]
    fn a_bulk_transport_failure_keeps_the_transports_own_text() {
        let (tier, _transport) = tier(Canned::broken());
        let rendered = tier
            .embed_bulk(&["a chunk".to_string()])
            .expect_err("a dead transport is a failure")
            .to_string();
        assert!(
            rendered.contains("connection refused"),
            "the transport's sentence is the cause: {rendered}"
        );
    }

    /// A short answer is refused, and the count mismatch says which way round it was.
    #[test]
    fn a_bulk_count_mismatch_is_refused_with_both_numbers() {
        // One vector for two inputs: pairing them would silently mis-associate the second chunk.
        let (tier, _transport) = tier(Canned::answering(200, r#"{"data":[{"embedding":[1.0]}]}"#));
        let rendered = tier
            .embed_bulk(&["one".to_string(), "two".to_string()])
            .expect_err("a short answer is a failure")
            .to_string();
        assert!(
            rendered.contains('1') && rendered.contains('2'),
            "{rendered}"
        );
        assert!(rendered.contains("vector"), "{rendered}");
    }

    /// The bulk deadline must scale with the batch, which is the #810 defect itself.
    ///
    /// It is asserted on the function rather than through a sleep so the numbers are pinned: a
    /// 32-input batch measured 71 s against the 20 s interactive constant, and `bulk_timeout` has to
    /// clear that with room while a one-input retry does not wait 96 s for it.
    #[test]
    fn the_bulk_deadline_scales_with_the_batch_and_is_clamped() {
        // The measured cost is 2.2 s/input; 3 s/input clears a 32-input batch's 71 s.
        assert!(
            bulk_timeout(MAX_BACKFILL_INPUTS) >= Duration::from_secs(71),
            "a full batch must be given more than the measured 71 s, got {:?}",
            bulk_timeout(MAX_BACKFILL_INPUTS)
        );
        // Strictly increasing once past the floor, so the deadline describes the work. Sizes above
        // 10 are chosen because below that the floor is what answers and every smaller batch ties.
        assert!(bulk_timeout(12) > bulk_timeout(11));
        assert!(bulk_timeout(16) > bulk_timeout(12));
        assert!(bulk_timeout(32) > bulk_timeout(16));
        // The floor keeps a one-row retry from being handed a sliver of a deadline.
        assert_eq!(bulk_timeout(1), BULK_TIMEOUT_FLOOR);
        // And the ceiling bounds it however large the batch.
        assert_eq!(bulk_timeout(10_000), BULK_TIMEOUT_CEILING);
        // Never the interactive constant: that is the whole point of a second budget.
        assert_ne!(bulk_timeout(MAX_BACKFILL_INPUTS), EMBED_TIMEOUT);
    }

    /// The bulk path passes a batch past the interactive input cap, which used to be a refusal point.
    #[test]
    fn embed_bulk_refuses_only_past_the_batch_cap() {
        let body = r#"{"data":[
            {"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]},
            {"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]},
            {"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]},{"embedding":[1.0]}
        ]}"#;
        let texts: Vec<String> = (0..12).map(|i| format!("chunk {i}")).collect();
        let (tier, _transport) = tier(Canned::answering(200, body));
        assert_eq!(
            tier.embed_bulk(&texts).expect("12 inputs is legal").len(),
            12
        );
    }

    /// #811: an over-length input is CUT to the window before it is sent, so the endpoint no longer
    /// refuses a row the chunker let through.
    ///
    /// The window is pinned small so the effect is visible in bytes: 4 tokens is a
    /// [`dense_bytes_for`] budget of 8. The budget is the SEND-side rate, deliberately tighter than
    /// [`jack_context::DEFAULT_BYTES_PER_TOKEN`], which is chosen for counting.
    #[test]
    fn an_over_length_input_is_truncated_before_it_is_sent() {
        let body = r#"{"data":[{"embedding":[1.0]}]}"#;
        let shared = Arc::new(Canned::answering(200, body));
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        let mut cfg = config();
        cfg.max_tokens = Some(4);
        let tier = TranscriptDense::new(cfg, erased);

        let long = "x".repeat(100);
        assert!(
            tier.embed_batch(std::slice::from_ref(&long)).is_some(),
            "the row now embeds"
        );

        let body = shared.sent_body().expect("a request was made");
        let sent: Value = serde_json::from_slice(&body).expect("the body is JSON");
        let input = sent["input"][0].as_str().expect("an input string");
        assert_eq!(
            input.len(),
            super::dense_bytes_for(4),
            "cut to 4 tokens at the dense send-side rate: {input:?}"
        );
    }

    /// A row already inside the window is sent UNCHANGED — truncation is not a re-write.
    #[test]
    fn a_row_inside_the_window_is_untouched() {
        let body = r#"{"data":[{"embedding":[1.0]}]}"#;
        let shared = Arc::new(Canned::answering(200, body));
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        let mut cfg = config();
        cfg.max_tokens = Some(1000);
        let tier = TranscriptDense::new(cfg, erased);

        let text = "a short chunk".to_string();
        assert!(tier.embed_batch(std::slice::from_ref(&text)).is_some());

        let body = shared.sent_body().expect("a request was made");
        let sent: Value = serde_json::from_slice(&body).expect("the body is JSON");
        assert_eq!(sent["input"][0].as_str(), Some(text.as_str()));
    }

    /// #811: the endpoint's own 400 teaches the window, so the NEXT request fits without an operator
    /// having to know the number.
    ///
    /// This is the half that makes the fix work on a store already full of over-length rows: the
    /// first one refills the window, and everything after it is truncated to the real value.
    #[test]
    fn an_over_length_refusal_teaches_the_window_once() {
        /// Answer 400 with a named window on the first request, then succeed.
        struct Teaches {
            seen: std::sync::atomic::AtomicUsize,
            sent: std::sync::Mutex<Vec<Vec<u8>>>,
        }

        impl EmbedTransport for Teaches {
            fn post_json(
                &self,
                _url: &str,
                _headers: &[(&'static str, String)],
                body: &[u8],
                _timeout: Duration,
            ) -> Result<Reply, String> {
                if let Ok(mut sent) = self.sent.lock() {
                    sent.push(body.to_vec());
                }
                let n = self.seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n == 0 {
                    return Ok(Reply {
                        status: 400,
                        body: br#"{"error":{"message":"This model's maximum context length is 100 tokens"}}"#
                            .to_vec(),
                    });
                }
                Ok(Reply {
                    status: 200,
                    body: br#"{"data":[{"embedding":[1.0]}]}"#.to_vec(),
                })
            }
        }

        let shared = Arc::new(Teaches {
            seen: std::sync::atomic::AtomicUsize::new(0),
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        // No pin: the tier starts at the default and the 400 narrows it.
        let tier = TranscriptDense::new(config(), erased);

        // The refusal no longer costs the call: the text is re-cut and the SAME call succeeds.
        assert!(
            tier.embed_batch(&["x".repeat(50)]).is_some(),
            "an over-length 400 is recovered inside the call, not handed back as a failure"
        );
        assert_eq!(
            tier.window.load(Ordering::Relaxed),
            100,
            "the refusal's own number becomes the window"
        );

        // And the budget that fit is held, so the next row starts from it rather than re-paying the
        // refusal. A 1000-char row is cut to that budget and goes out on the FIRST request.
        assert!(tier.embed_batch(&["x".repeat(1000)]).is_some());
        let sent = shared.sent.lock().expect("lock");
        let last: Value = serde_json::from_slice(sent.last().expect("a request")).expect("JSON");
        assert!(
            last["input"][0].as_str().map_or(usize::MAX, str::len) < 1000,
            "the proven cut is reused, so this row is cut rather than sent whole"
        );
    }

    /// An endpoint that refuses anything over `cap` tokens and accepts anything under (#811).
    ///
    /// Tokens are counted at ONE char each — denser than the `DENSE_BYTES_PER_TOKEN`=2 rate the tier
    /// cuts by, so the tier's own first budget is still over the cap and the shrink is what has to
    /// earn the row. (At 3 chars/token the tier's `window x 2` bytes would be `window x 0.67` tokens
    /// and would fit by construction, testing nothing.) A refusal names the cap, as a real
    /// over-length 400 does.
    struct Capped {
        cap: usize,
        sent: std::sync::Mutex<Vec<Vec<u8>>>,
    }

    impl Capped {
        fn new(cap: usize) -> Self {
            Self {
                cap,
                sent: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl EmbedTransport for Capped {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: Duration,
        ) -> Result<Reply, String> {
            if let Ok(mut sent) = self.sent.lock() {
                sent.push(body.to_vec());
            }
            let value: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
            let inputs = value["input"].as_array().cloned().unwrap_or_default();
            let tokens: usize = inputs
                .iter()
                .map(|input| input.as_str().map_or(0, str::len))
                .sum();
            if tokens > self.cap {
                return Ok(Reply {
                    status: 400,
                    body: format!(
                        r#"{{"error":{{"message":"This model's maximum context length is {} tokens"}}}}"#,
                        self.cap
                    )
                    .into_bytes(),
                });
            }
            let data: Vec<Value> = inputs
                .iter()
                .map(|_| serde_json::json!({"embedding": [1.0, 0.0, 0.0]}))
                .collect();
            Ok(Reply {
                status: 200,
                body: serde_json::to_vec(&serde_json::json!({ "data": data }))
                    .map_err(|e| e.to_string())?,
            })
        }
    }

    /// A realistic dense chunk of roughly `chars` characters — serialized tool output, which is what
    /// actually overflows a window. Not `"x".repeat`: a single repeated char does not exercise the
    /// bytes-per-token assumption the cut is built on.
    fn dense_chunk(chars: usize) -> String {
        let mut out = String::with_capacity(chars + 64);
        let mut i = 0u64;
        while out.len() < chars {
            out.push_str(&format!(
                r#"{{"path":"crates/jack-core/src/file_{i}.rs","line":{i},"text":"fn f{i}() -> usize {{ {i} }}"}},"#
            ));
            i += 1;
        }
        out
    }

    /// #811, the production shape: the endpoint names a window EQUAL to the one already in force.
    ///
    /// This is the case the naive fix misses. `fetch_min` learns 32768 and the window was already
    /// 32768, so nothing changes and the next request is byte-identical — the row was refused again
    /// and skipped, five times running. Only shrinking the TEXT recovers it, and after shrinking the
    /// row must LAND rather than poison.
    #[test]
    fn an_over_length_row_is_shrunk_and_lands_when_the_named_window_is_already_in_force() {
        let shared = Arc::new(Capped::new(DEFAULT_EMBED_MAX_TOKENS));
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        let tier = TranscriptDense::new(config(), erased);
        assert_eq!(
            tier.window.load(Ordering::Relaxed),
            DEFAULT_EMBED_MAX_TOKENS,
            "the window already equals what the refusal will name"
        );

        // ~200k chars: far past 32768 tokens at this fake's one-char-per-token rate, and past the
        // tier's own first cut of `window x DENSE_BYTES_PER_TOKEN` = 65536 bytes.
        let outcomes = tier.embed_isolating(&[dense_chunk(200_000)]);
        assert!(
            matches!(outcomes[0], RowOutcome::Landed(_)),
            "the row must land after shrinking, not be poisoned: {:?}",
            outcomes[0]
        );

        // And the request that finally succeeded was genuinely under the cap.
        let sent = shared.sent.lock().expect("lock");
        let last: Value = serde_json::from_slice(sent.last().expect("a request")).expect("JSON");
        let len = last["input"][0].as_str().map_or(0, str::len);
        assert!(
            len <= DEFAULT_EMBED_MAX_TOKENS,
            "the accepted request was {len} chars = {len} tokens, over the cap"
        );
        // One halving from the tier's own first cut lands it, so this is not the floor doing the
        // work.
        assert!(len > MIN_SHRINK_BYTES, "shrank all the way to the floor");
    }

    /// The shrink halves down to the floor, and a row that still will not fit at the floor is
    /// poisoned rather than retried forever.
    #[test]
    fn a_row_that_cannot_fit_even_at_the_floor_is_poisoned() {
        // A cap below what the FLOOR can reach at this fake's one-char-per-token rate: the floor is
        // `MIN_SHRINK_BYTES` = 128 chars = 128 tokens, so a cap of 100 can never be satisfied and
        // the halving has to run all the way down before giving up.
        let shared = Arc::new(Capped::new(100));
        let erased: Arc<dyn EmbedTransport + Send + Sync> = shared.clone();
        let tier = TranscriptDense::new(config(), erased);

        let outcomes = tier.embed_isolating(&[dense_chunk(5000)]);
        assert!(
            matches!(outcomes[0], RowOutcome::Poisoned(_)),
            "a row that cannot fit at the floor is poisoned: {:?}",
            outcomes[0]
        );
    }

    /// A pinned window seeds the tier, and a refusal still narrows it — a `400` is proof the pin was
    /// too high, so the smaller value is taken. Never the other way: a pin is not raised.
    #[test]
    fn a_pinned_window_seeds_the_tier_and_a_refusal_narrows_it() {
        struct Refuses;
        impl EmbedTransport for Refuses {
            fn post_json(
                &self,
                _url: &str,
                _headers: &[(&'static str, String)],
                _body: &[u8],
                _timeout: Duration,
            ) -> Result<Reply, String> {
                Ok(Reply {
                    status: 400,
                    body: b"maximum context length is 100 tokens".to_vec(),
                })
            }
        }
        let mut cfg = config();
        cfg.max_tokens = Some(777);
        let tier = TranscriptDense::new(cfg, Arc::new(Refuses));

        assert_eq!(tier.window.load(Ordering::Relaxed), 777, "the pin seeds it");
        assert!(tier.embed_batch(&["x".repeat(10)]).is_none());
        assert_eq!(
            tier.window.load(Ordering::Relaxed),
            100,
            "the lower number the endpoint named wins"
        );
    }

    /// A `400` that names a window HIGHER than the pin does not raise it.
    #[test]
    fn a_refusal_above_the_pin_does_not_raise_it() {
        struct Refuses;
        impl EmbedTransport for Refuses {
            fn post_json(
                &self,
                _url: &str,
                _headers: &[(&'static str, String)],
                _body: &[u8],
                _timeout: Duration,
            ) -> Result<Reply, String> {
                Ok(Reply {
                    status: 400,
                    body: b"maximum context length is 9999 tokens".to_vec(),
                })
            }
        }
        let mut cfg = config();
        cfg.max_tokens = Some(777);
        let tier = TranscriptDense::new(cfg, Arc::new(Refuses));

        assert!(tier.embed_batch(&["x".repeat(10)]).is_none());
        assert_eq!(tier.window.load(Ordering::Relaxed), 777);
    }

    /// The refusal's number is read out of the usual wordings, and a 400 that names no number leaves
    /// the window alone (a bad key must not be mistaken for an over-length row).
    #[test]
    fn a_window_is_learned_only_from_a_body_that_names_one() {
        assert_eq!(
            learned_window("This model's maximum context length is 32768 tokens"),
            Some(32_768)
        );
        assert_eq!(
            learned_window(r#"{"error":{"message":"maximum context length: 512 tokens"}}"#),
            Some(512)
        );
        // Case-insensitive: the wording is the server's, not ours.
        assert_eq!(learned_window("Maximum Context Length 901"), Some(901));
        // No number at all, and the degenerate zero, are both "no answer".
        assert_eq!(learned_window("incorrect api key provided"), None);
        assert_eq!(learned_window("maximum context length is 0 tokens"), None);
    }

    /// The knob list stays pinned to the real spelling: a typo would pin nothing while looking set.
    #[test]
    fn the_window_knob_is_named() {
        assert_eq!(EMBED_MAX_TOKENS_KEYS[0], "JACK_EMBED_MAX_TOKENS");
        assert!(knob_names().contains(&EMBED_MAX_TOKENS_KEYS[0]));
    }
}
