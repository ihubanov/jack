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
//! [`jack_dynmem::embed`]'s (`{model, input}` in, `data[].embedding` out), and the deadline is the
//! same [`crate::lesson_embed::EMBED_TIMEOUT`], so the two paths cannot disagree about how long an
//! embedder gets before it counts as failed.
//!
//! The transport being a **trait** is what makes the whole module testable with no socket and no
//! live endpoint: the tests drive it with canned replies, and the live path uses `StdHttp`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use jack_config::{env_first_set, EMBED_API_KEY_KEYS, EMBED_MODEL_KEYS, EMBED_URL_KEYS};
use jack_dynmem::embed::{decode_embeddings, EmbedConfig};
use serde_json::Value;

use crate::lesson_embed::{EmbedTransport, StdHttp, EMBED_TIMEOUT};
use crate::MutexExt;

/// Jack's own knob for the dense transcript tier (`JACK_TRANSCRIPT_DENSE`), **default off**.
///
/// Jack's own name, never one shared with another product or tool (#153 class 2). The default is
/// off because arming a dense tier changes what recall returns, and a change of that size ships
/// behind a switch that an A/B can hold constant.
pub const TRANSCRIPT_DENSE_KEYS: &[&str] = &["JACK_TRANSCRIPT_DENSE"];

/// The most texts one backfill request carries.
///
/// A write-side backfill embeds the chunks a single turn produced. Under this cap the batch is one
/// round trip; past it the caller is refused rather than allowed to build a request whose response
/// the [`crate::lesson_embed::MAX_RESPONSE_BYTES`] cap could not legally describe.
pub const MAX_BACKFILL_INPUTS: usize = 32;

/// Read the dense switch from a caller-supplied key getter — the pure, testable core of
/// [`dense_enabled`], so no test mutates the process environment.
#[must_use]
pub fn dense_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    get(TRANSCRIPT_DENSE_KEYS).is_some_and(|value| truthy(&value))
}

/// Whether the dense transcript tier is armed in this process. **Default off.**
#[must_use]
pub fn dense_enabled() -> bool {
    dense_enabled_from(env_first_set)
}

/// The one truthiness spelling Jack's switches share: `1`, `true`, `yes`, `on`, case-insensitive and
/// trimmed. Anything else — including an absent knob — is off.
fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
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
/// Jetson and failed the same commit in CI).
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
        Self {
            config,
            timeout: EMBED_TIMEOUT,
            transport,
            cache: Arc::new(DenseCache::default()),
            stats: Arc::new(DenseStats::default()),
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
    /// way so a broken endpoint is visible.
    #[must_use]
    pub fn embed_now(&self, cue: &str) -> Option<Vec<f32>> {
        if cue.trim().is_empty() {
            return None;
        }
        match embed_once(&self.config, self.timeout, self.transport.as_ref(), cue) {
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

    /// Embed a batch of texts for the **write** side, in one round trip.
    ///
    /// Returns one vector per input, in input order, or `None` if anything failed. A write-side
    /// embed is what makes the store hold vectors at all: fixing only the reader would fuse against
    /// an empty column (#706).
    ///
    /// An empty batch is an empty success (nothing to send). A batch past [`MAX_BACKFILL_INPUTS`] is
    /// refused rather than split here — the caller chose the batch, so the caller decides how to
    /// bound it.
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
        let Some(vectors) = embed_many(&self.config, self.timeout, self.transport.as_ref(), texts)
        else {
            self.stats
                .failures
                .fetch_add(texts.len() as u64, Ordering::Relaxed);
            return None;
        };
        self.stats
            .backfills
            .fetch_add(vectors.len() as u64, Ordering::Relaxed);
        self.stats
            .embeds
            .fetch_add(vectors.len() as u64, Ordering::Relaxed);
        Some(vectors)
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
fn embed_once(
    config: &EmbedConfig,
    timeout: Duration,
    transport: &dyn EmbedTransport,
    text: &str,
) -> Option<Vec<f32>> {
    let mut vectors = embed_many(config, timeout, transport, &[text.to_string()])?;
    if vectors.len() != 1 {
        return None;
    }
    let vector = vectors.pop()?;
    usable(&vector).then_some(vector)
}

/// One blocking embedding round trip for every text in `texts`, or `None` on any failure.
///
/// The body is `jack-dynmem`'s wire exactly: `{model, input}` with the whole batch in one `input`
/// array, so a backfill costs one round trip rather than one per chunk.
fn embed_many(
    config: &EmbedConfig,
    timeout: Duration,
    transport: &dyn EmbedTransport,
    texts: &[String],
) -> Option<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "model": &config.model,
        "input": texts,
    }))
    .ok()?;

    // #475: the key is used ONLY on the wire. It is a `Secret`, so the header value is built here
    // and nothing below can put it into a returned value — every failure arm is `None`, and there is
    // no error string on this path to leak it into.
    let headers: Vec<(&'static str, String)> =
        match config.api_key.as_ref().filter(|key| !key.is_empty()) {
            Some(key) => vec![("Authorization", format!("Bearer {}", key.expose()))],
            None => Vec::new(),
        };

    let reply = transport
        .post_json(&config.url, &headers, &body, timeout)
        .ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let value: Value = serde_json::from_slice(&reply.body).ok()?;
    let vectors = decode_embeddings(&value)?;
    // One vector per input. A short answer paired a text with the wrong vector, which would still
    // look like a dense tier — the exact silent corruption this returns `None` to avoid.
    if vectors.len() != texts.len() {
        return None;
    }
    // A vector with no dimensions, or with a value that is not a number, cannot be compared to
    // anything: `cosine` would answer the no-signal value for it and call it a match.
    if !vectors.iter().all(|vector| usable(vector)) {
        return None;
    }
    Some(vectors)
}

/// Whether a vector can be compared at all: non-empty and every element finite.
fn usable(vector: &[f32]) -> bool {
    !vector.is_empty() && vector.iter().all(|value| value.is_finite())
}

/// The knobs this module reads, named for an operator debugging an armed-but-inert tier.
///
/// The list is a constant rather than a doc-only sentence so a test can pin it: the switch name is
/// part of the public surface (#153 class 2), and a typo in it would arm nothing while looking armed.
#[must_use]
pub fn knob_names() -> [&'static str; 4] {
    [
        TRANSCRIPT_DENSE_KEYS[0],
        EMBED_URL_KEYS[0],
        EMBED_MODEL_KEYS[0],
        EMBED_API_KEY_KEYS[0],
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
    fn the_switch_is_default_off_and_reads_only_truthy_spellings() {
        // Absent -> off. This is the shipping state.
        assert!(!dense_enabled_from(|_| None));
        for on in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert!(
                dense_enabled_from(|keys| {
                    (keys == TRANSCRIPT_DENSE_KEYS).then(|| on.to_string())
                }),
                "{on:?} must arm the tier"
            );
        }
        for off in ["0", "false", "no", "off", "", "  "] {
            assert!(
                !dense_enabled_from(|keys| {
                    (keys == TRANSCRIPT_DENSE_KEYS).then(|| off.to_string())
                }),
                "{off:?} must not arm the tier"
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
                "JACK_EMBED_API_KEY"
            ]
        );
    }

    #[test]
    fn from_env_is_none_with_the_switch_off_even_when_the_embedder_is_configured() {
        // Both embedder knobs present, but the switch absent: no tier. Default off means off.
        let tier = TranscriptDense::from_env_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("m".into()),
            _ => None,
        });
        assert!(tier.is_none(), "the switch is off by default");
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
        assert!(tier.embed_now("cue a").is_none());
        assert!(
            tier.embed_cue("cue a").is_none(),
            "a broken endpoint never yields a vector"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while tier.stats().failures == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let snapshot = tier.stats();
        assert_eq!(
            snapshot.failures, 1,
            "the failed refresh is counted: {snapshot:?}"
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
}
