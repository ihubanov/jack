//! The **virtualization half** of the dynamic-memory tier (#220): fold the middle of the history
//! away behind a stable recalled-memory attachment and keep a bounded verbatim tail, so the request
//! stops growing monotonically as a session lengthens.
//!
//! The storage-and-ranking half it sits on already exists ([`crate::vector`] / [`crate::hybrid`] /
//! [`crate::embed`]); this module is
//! **additive**.
//!
//! # Fail-open, by construction
//!
//! Every function here is pure and network-free: callers pass vectors and recalled items in, so the
//! module is fully unit-testable with fixture data. The three safety invariants of the live wiring
//! (`virtualizeWiring.ts`) are expressed as policy here:
//!
//! 1. **Byte-identical below the budget** — [`should_virtualize`] is `false` until the history
//!    exceeds [`DEFAULT_BUDGET`], so a short session is untouched.
//! 2. **Fail-open** — [`recall_for_request`] returns an empty vector on any missing input; a caller
//!    that gets nothing back keeps the full history rather than sending a crippled request.
//! 3. **Never drop history without a replacement** — the live wiring must only replace `older` when
//!    [`recall_for_request`] returned a non-empty list (see the caller's contract below).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// The **context window** the in-turn limits are derived from when the caller does not declare one
/// (#385). Nothing in Jack measures a model's window today, so this is a shipped **assumption**,
/// not an observation: a deployment whose model is narrower sets `AgentConfig::context_window`
/// (the CLI reads `JACK_CONTEXT_WINDOW`), and `0` — "unknown" — also lands here.
pub const DEFAULT_CONTEXT_WINDOW: usize = 200_000;

/// History-token budget above which the fold engages: **half the context window**
/// ([`DEFAULT_CONTEXT_WINDOW`]/2), so a folded request still has room to regrow before the next
/// fold and across a long session the request does not add up turn on turn.
pub const DEFAULT_BUDGET: usize = DEFAULT_CONTEXT_WINDOW / 2;

/// The **minimum** number of recent messages the verbatim tail keeps (#434). This is a floor, not
/// the binding bound: the tail is sized by [`DEFAULT_TOKEN_CAP`], and only a burst of *tiny*
/// messages (a tool loop that reads one line at a time) can hit this count before the token cap.
/// Before #434 it was the ceiling, which fixed the tail at 16-17 messages and made every long turn
/// forget its own recent rounds; the `#333`/`#339` protection had to fight it instead of extending
/// past it.
pub const DEFAULT_TAIL: usize = 16;

/// Dense/sparse transcript recall depth (tier A).
pub const DEFAULT_TRANSCRIPT_K: usize = 6;

/// First-class decisions recall depth (tier B).
pub const DEFAULT_DECISIONS_K: usize = 4;

/// Size of the merged, de-duplicated recall list injected as the attachment.
pub const DEFAULT_CAP: usize = 8;

/// The verbatim tail's **token cap** (#220): **a quarter of the context window**
/// ([`DEFAULT_CONTEXT_WINDOW`]/4), so the turn in flight keeps a working set the model can hold —
/// the measured four-file, ~20k-token case (#385) — rather than evicting it and being re-read.
/// **Not** the same quantity as [`DEFAULT_CAP`] (which caps the merged recall list at 8 *items*);
/// the two are the issue's `CAP = 8000` and `combined cap 8` respectively and are deliberately
/// kept distinct.
pub const DEFAULT_TOKEN_CAP: usize = DEFAULT_CONTEXT_WINDOW / 4;

/// A chunk shorter than this is not worth storing — the operator's `min-chunk 16 chars`.
pub const MIN_CHUNK_CHARS: usize = 16;

/// The fold's three knobs, so the trigger (`budget`), the count **floor** (`tail_count`) and the
/// **hard token cap** (`tail_token_cap`) travel together. [`Default`] is the shipped policy
/// ([`DEFAULT_BUDGET`]/[`DEFAULT_TAIL`]/[`DEFAULT_TOKEN_CAP`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldLimits {
    /// History tokens above which the fold engages ([`DEFAULT_BUDGET`]).
    pub budget: usize,
    /// The verbatim tail's message-count **floor** ([`DEFAULT_TAIL`]): the tail keeps at least this
    /// many recent messages. Not a ceiling — the tail may hold many more when the token cap allows
    /// it, which is what makes the bound a token bound (#434). When `tail_token_cap` is `0` (the
    /// token bound disabled) this count *is* the bound, as it was before #434.
    pub tail_count: usize,
    /// The verbatim tail's **token** ceiling (§220) — the hard cap the count alone cannot
    /// enforce, because a handful of tool results can carry most of the window. Derived from the
    /// context window by [`FoldLimits::for_window`] (`window / 4`). `0` disables the token trim.
    pub tail_token_cap: usize,
}

impl FoldLimits {
    /// The **in-turn limits for a model whose context window is `window` tokens** (#385): the
    /// verbatim tail is trimmed at **a quarter** of the window and the fold engages at **half**, so
    /// a wide-window model keeps a working turn coherent instead of folding its own recent reads
    /// away, while a narrow-window model still folds tightly. `0` means "unknown" and uses
    /// [`DEFAULT_CONTEXT_WINDOW`].
    ///
    /// The cross-turn bound is unchanged: whatever the window, the request after a fold is the
    /// recalled attachment plus at most a quarter-window tail, so a long session does not add up
    /// turn on turn. The count ([`DEFAULT_TAIL`]) is a message **floor**, not a token bound, and
    /// the token cap is the bound that binds (#434) — so a tail of many small rounds grows to the
    /// cap instead of being cut at 16 messages.
    #[must_use]
    pub fn for_window(window: usize) -> Self {
        let window = if window == 0 {
            DEFAULT_CONTEXT_WINDOW
        } else {
            window
        };
        Self {
            budget: window / 2,
            tail_count: DEFAULT_TAIL,
            tail_token_cap: window / 4,
        }
    }
}

impl Default for FoldLimits {
    fn default() -> Self {
        Self::for_window(DEFAULT_CONTEXT_WINDOW)
    }
}

/// Which tier a recalled item came from. Ordering matters: decisions outrank transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallSource {
    /// Tier B — a promoted decision (`sage://decisions`), highest salience.
    Decision,
    /// Tier A — a transcript slice (`vec://transcript`).
    Transcript,
    /// The **active-thread tier's standing slots** (#221, ledger #228 row `3ccec48`) — the session's
    /// identity and standing-rules slots. Injected **first of all**, ahead of the live pins, and
    /// never superseded, retired or evicted: they are the durable frame the rest of the thread is
    /// read against.
    Standing,
    /// The **active-thread tier** (#221) — the user's own objective-defining turns, injected
    /// **first**, ahead of every recall tier, so the live thread is never diluted by stale memory.
    Pin,
    /// The active-thread tier's **done ledger** (#221) — the asks the reply already resolved,
    /// injected **after** the live pins as one item (`thread://done`), framed as delivered so it is
    /// neither re-chased as pending nor denied.
    Resolved,
}

/// Where a recalled item came from (#407) — the origin a producer actually **stored**, so the
/// injection boundary can say which session/workspace/agent the text belongs to instead of
/// implying it is the reader's own.
///
/// Every field is the recorded value, never an inference: `None` means "this producer does not
/// record that", not "it is the current session". A transcript chunk carries the `sessionId` it was
/// written under and, once the write seam records one, the workspace folder; a SAGE memory carries
/// the submitting agent and no session or workspace (the wire has no such field).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecallProvenance {
    /// The session id the text was written under (transcript chunks carry `sessionId`).
    pub session: Option<String>,
    /// The workspace (folder) the text was written in, when the write seam recorded one.
    pub workspace: Option<String>,
    /// The agent that submitted the record (a SAGE memory carries `submitting_agent`).
    pub agent: Option<String>,
    /// #656: the write seam recorded this text as the OPERATOR's own words — no harness-injected
    /// block (a `<peer-message>`, a `[peer inbox]`, a monitor digest) carried by the same turn.
    ///
    /// An inbound peer message is a non-meta user turn (#464), so it is stored under this session
    /// exactly like the operator's ask; only this flag tells the two apart. `false` for every
    /// chunk written before the flag existed, which is the fail-closed direction: no exemption.
    pub operator_origin: bool,
}

impl RecallProvenance {
    /// Nothing recorded: the renderer appends no origin tag, so a hand-built item renders
    /// byte-identically to the pre-#407 shape.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.session.is_none() && self.workspace.is_none() && self.agent.is_none()
    }
}

/// One piece of recalled memory to inject as a synthetic attachment before the tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecalledItem {
    /// Stable id — the dedupe key that stops a decision re-appearing as its own transcript chunk.
    pub id: String,
    /// The recalled text.
    pub text: String,
    /// Which tier produced it.
    pub source: RecallSource,
    /// Whether this item's `text` is a **stored user prompt** — a historical ask, carried verbatim
    /// from a user turn — rather than a decision/fact, a standing rule, or a derived ledger (#407).
    ///
    /// The producers set this from what they actually stored, so the renderer never has to infer it
    /// from the text. Prompt text may still be recalled, but the injection boundary labels it as
    /// **history**, never as the current instruction or as guidance.
    pub is_prompt: bool,
    /// Where the text came from — the session/workspace/agent the producer recorded (#407). Empty
    /// when the producer records no origin; the renderer then appends no origin tag.
    pub provenance: RecallProvenance,
    /// Typed-link annotations derived from stored edges (#303 S4, §13.7, note 15730 item 2); empty
    /// when the chunk has no row whose **both** endpoints were recalled. A stored row is written on
    /// the newer chunk only, so the reader contributes the reverse side itself: a carried row is
    /// `incoming == false`, a row another recalled member carries toward this item is
    /// `incoming == true` (see [`crate::edges::Link`]).
    pub links: Vec<crate::edges::Link>,
}

/// Virtualize only once the history is big enough to be worth it, so short sessions stay
/// byte-identical to today. A non-positive budget disables the fold entirely.
#[must_use]
pub fn should_virtualize(history_tokens: usize, budget_tokens: usize) -> bool {
    budget_tokens > 0 && history_tokens > budget_tokens
}

/// Split a message list into `{older, tail}`, keeping the last `keep_tail` items verbatim (the count
/// is clamped to `[0, len]`). `older` is what the fold may replace; `tail` is always sent as-is.
#[must_use]
pub fn split_tail<T: Clone>(messages: &[T], keep_tail: usize) -> (Vec<T>, Vec<T>) {
    let n = messages.len();
    let keep = keep_tail.min(n);
    let cut = n - keep;
    (messages[..cut].to_vec(), messages[cut..].to_vec())
}

/// Merge the two recall tiers into one ordered, de-duplicated, capped list. Decisions come **first**
/// (highest salience), then transcript slices; dedupe by id so a decision promoted from a turn does
/// not also appear as a transcript chunk. The output stops at `cap` items.
#[must_use]
pub fn combine_recall(
    decisions: &[RecalledItem],
    transcript: &[RecalledItem],
    cap: usize,
) -> Vec<RecalledItem> {
    let mut out: Vec<RecalledItem> =
        Vec::with_capacity(cap.min(decisions.len() + transcript.len()));
    let mut seen: Vec<&str> = Vec::new();
    for it in decisions.iter().chain(transcript.iter()) {
        if seen.contains(&it.id.as_str()) {
            continue;
        }
        seen.push(it.id.as_str());
        out.push(it.clone());
        if out.len() >= cap {
            break;
        }
    }
    out
}

/// Resolve the **both-sides** rule and the **superseded-last** order over a recalled set (#303 S4
/// acceptance item 2, note 15730). A stored row is written on the newer chunk only; [`RecalledItem`]
/// already carries the derived reverse annotation (`incoming`), and this pass applies the two
/// consequences that only make sense over the whole set:
///
/// 1. **A conflict badge never points at a silently demoted partner.** Note 15730: "⚠ … on both
///    sides (unless one side is itself superseded: then that side is demoted silently, no conflict
///    badge)". When one side of a contradicted pair is superseded the conflict annotation is
///    dropped on **both** members and the superseded member keeps only its `↓` — there is no
///    half-conflict state.
/// 2. **A superseded item is kept and ranked last.** The partition is stable, so the surviving
///    order (decisions first, then transcript rank) is otherwise unchanged.
///
/// A set with no superseded member is returned untouched: the common path allocates nothing and
/// cannot reorder. Ordering is applied *after* the cap, so a superseded item is demoted within the
/// injected list rather than dropped from it.
#[must_use]
pub fn annotate_and_rank(items: Vec<RecalledItem>) -> Vec<RecalledItem> {
    let superseded: HashSet<String> = items
        .iter()
        .filter(|item| {
            item.links
                .iter()
                .any(|link| link.incoming && link.rel == crate::edges::Relation::Supersedes)
        })
        .map(|item| item.id.clone())
        .collect();
    if superseded.is_empty() {
        return items;
    }
    let mut items = items;
    for item in &mut items {
        let self_superseded = superseded.contains(item.id.as_str());
        item.links.retain(|link| {
            !(link.rel == crate::edges::Relation::Contradicts
                && (self_superseded || superseded.contains(link.to.as_str())))
        });
    }
    let mut kept = Vec::with_capacity(items.len());
    let mut demoted = Vec::new();
    for item in items {
        if superseded.contains(item.id.as_str()) {
            demoted.push(item);
        } else {
            kept.push(item);
        }
    }
    kept.extend(demoted);
    kept
}

/// Recall depths and result cap. `Default` yields the operator's shipped values
/// ([`DEFAULT_TRANSCRIPT_K`] / [`DEFAULT_DECISIONS_K`] / [`DEFAULT_CAP`]).
#[derive(Debug, Clone, Copy)]
pub struct RecallOptions {
    /// Tier-A transcript depth.
    pub transcript_k: usize,
    /// Tier-B decisions depth.
    pub decisions_k: usize,
    /// Cap on the merged list.
    pub cap: usize,
    /// **Query expansion** (#222). When on, the transcript tier is
    /// searched once per query — the live cue **plus each pinned objective** ([`recall_for_request_anchored`]'s
    /// `anchors`) — and the hits are unioned, de-duped by id, best-first. Strictly **additive**: it
    /// can only add transcript hits; decisions recall stays on the live cue. Off is byte-identical to
    /// the pre-#222 path.
    pub expansion: bool,
}

impl RecallOptions {
    /// Set the query-expansion switch ([`RecallOptions::expansion`]).
    #[must_use]
    pub fn with_expansion(mut self, expansion: bool) -> Self {
        self.expansion = expansion;
        self
    }
}

impl Default for RecallOptions {
    fn default() -> Self {
        Self {
            transcript_k: DEFAULT_TRANSCRIPT_K,
            decisions_k: DEFAULT_DECISIONS_K,
            cap: DEFAULT_CAP,
            // The shipped default is ON (the operator's flag is default ON); the wiring site reads
            // the env switch ([`qexpand_enabled`]) so a deployment can opt out.
            expansion: true,
        }
    }
}

/// Resolve the **query-expansion** switch (#222) through a caller-supplied key getter — the pure
/// core of [`qexpand_enabled`]. **Default ON**, mirroring the operator's default:
/// absent/empty enables expansion, only an explicit falsy value opts out.
#[must_use]
pub fn qexpand_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(jack_config::DYN_MEM_QEXPAND_KEYS) {
        Some(v) if !v.trim().is_empty() => !crate::thread::falsy(Some(v.as_str())),
        _ => true,
    }
}

/// Resolve the query-expansion switch from the process environment (default ON).
#[must_use]
pub fn qexpand_enabled() -> bool {
    qexpand_enabled_from(jack_config::env_first_set)
}

/// Resolve the **cue-less bound** switch (#707) through a caller-supplied key getter — the pure core
/// of [`cuelless_bound_enabled`]. **Default ON** (#76): unset, empty and every unrecognised value
/// leave it on, and only an explicit falsy spelling — `0`, `false`, `no`, `off`, trimmed and
/// case-insensitive — is the opt-out. An A/B arm sets one of those to hold the pre-#707 request
/// shape constant.
#[must_use]
pub fn cuelless_bound_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    !get(jack_config::DYN_MEM_CUELESS_BOUND_KEYS)
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Resolve the cue-less bound switch from the process environment (default ON).
#[must_use]
pub fn cuelless_bound_enabled() -> bool {
    cuelless_bound_enabled_from(jack_config::env_first_set)
}

/// The injected dependencies of a recall — a trait so the pure policy is testable with no network,
/// mirroring `VirtualizeDeps` in the operator's module. Each method is **fail-open**: an
/// unavailable endpoint / unreadable store / absent SAGE must yield `None` or an empty vector, never
/// an error, so a miss degrades recall rather than failing the turn.
pub trait RecallDeps {
    /// Embed the cue text for the dense transcript search. `None` when the embedding is unavailable
    /// (the caller then ranks by the sparse signal alone — the documented degradation path).
    fn embed_one(&self, text: &str) -> Option<Vec<f32>>;
    /// Warm the dense tier for the cue a request is **about to** use (#706) — the seam an async
    /// caller uses to move the embed off the request-assembly path entirely.
    ///
    /// Where [`RecallDeps::embed_one`] is a *look* that may miss on a cold tier, this is the
    /// *prepare*: the caller knows the cue before it assembles the request, so it can start the
    /// embed now and let the later look hit. It returns nothing because there is nothing useful to
    /// return yet — the answer arrives in the cache, or it does not, and either way the look that
    /// follows degrades exactly as it always did.
    ///
    /// **Default: a no-op.** A recall source with no dense tier (every source before #706, and every
    /// one with the switch off) has nothing to warm, so adding this seam changes no existing impl and
    /// no existing behaviour. It is fail-open by construction: no return value, nothing to fail.
    fn prepare_cue(&self, _cue: &str) {}
    /// Tier A: hybrid search the on-disk transcript store. `query_vec = None` degrades to
    /// token-overlap; an empty store yields an empty vector.
    fn search_transcript(
        &self,
        query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem>;
    /// Tier B: recall the first-class decisions tier (`sage://decisions`).
    fn recall_decisions(&self, cues: &str, k: usize) -> Vec<RecalledItem>;
}

/// A shared recall source is itself a recall source (#699 stage 1).
///
/// The memory prefetch hands the deps to a worker thread that **outlives the call that spawned it**
/// (the handle is dropped, never joined), so the worker must own a handle rather than borrow one.
/// `Arc` is the cheapest way to say "the same source", and this impl keeps it a *delegation*: the
/// prefetch runs the identical methods against the identical object the sync path uses, which is
/// what makes its answer admissible at all.
impl<T: RecallDeps + ?Sized> RecallDeps for std::sync::Arc<T> {
    fn embed_one(&self, text: &str) -> Option<Vec<f32>> {
        (**self).embed_one(text)
    }

    /// Forwarded, **not** left to the default: the prefetch hands out `Arc<dyn RecallDeps>`, so a
    /// default here would silently drop every prepare on the one path that exists to use it.
    fn prepare_cue(&self, cue: &str) {
        (**self).prepare_cue(cue);
    }

    fn search_transcript(
        &self,
        query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem> {
        (**self).search_transcript(query_vec, query_text, k)
    }

    fn recall_decisions(&self, cues: &str, k: usize) -> Vec<RecalledItem> {
        (**self).recall_decisions(cues, k)
    }
}

/// A recall source with **nothing** in either tier.
///
/// The neutral base for [`WithDecisions`] when no transcript store is armed: a session can still
/// inject cross-session decisions while the warm store is empty (#201).
pub struct NoRecall;

impl RecallDeps for NoRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<RecalledItem> {
        Vec::new()
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        Vec::new()
    }
}

/// A **composite** recall source (#201): the transcript tiers are answered by `base`, the
/// decisions tier by `decisions`.
///
/// `jack-core` must not depend on `jack-sage`, so the cross-session decisions producer (the CLI's
/// `SageSurface`) arrives as an opaque [`RecallDeps`] and is spliced in here. The split is strict:
/// `decisions` never sees the transcript path and cannot remove a `base` hit.
pub struct WithDecisions {
    base: Box<dyn RecallDeps + Send + Sync>,
    decisions: Box<dyn RecallDeps + Send + Sync>,
}

impl WithDecisions {
    /// Wrap `base`'s transcript tiers with `decisions`' tier B.
    #[must_use]
    pub fn new(
        base: Box<dyn RecallDeps + Send + Sync>,
        decisions: Box<dyn RecallDeps + Send + Sync>,
    ) -> Self {
        Self { base, decisions }
    }
}

impl RecallDeps for WithDecisions {
    fn embed_one(&self, text: &str) -> Option<Vec<f32>> {
        self.base.embed_one(text)
    }

    /// The prepare belongs to the **transcript** half, like [`Self::embed_one`] and
    /// [`Self::search_transcript`]: `decisions` cannot warm a transcript tier, and the split here is
    /// strict so a decisions source can never shape the transcript path.
    fn prepare_cue(&self, cue: &str) {
        self.base.prepare_cue(cue);
    }

    fn search_transcript(
        &self,
        query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem> {
        self.base.search_transcript(query_vec, query_text, k)
    }

    fn recall_decisions(&self, cues: &str, k: usize) -> Vec<RecalledItem> {
        self.decisions.recall_decisions(cues, k)
    }
}

/// Which recall path a request actually took (#675) — whether the memory block was produced by the
/// dense+sparse hybrid or by the sparse fallback alone.
///
/// Recorded because "recall ran" and "recall ran with a working embedding endpoint" are different
/// claims, and only the second is evidence about the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallPath {
    /// At least one transcript query embedded, so the dense ranking contributed.
    Hybrid,
    /// Recall ran and every query fell back to the sparse signal.
    KeywordOnly,
    /// Recall was attempted but raised.
    ///
    /// **Reserved:** [`RecallDeps`] is fail-open by construction (no method returns a `Result`), so
    /// nothing produces this today. It stays in the vocabulary so a future error channel does not
    /// have to renumber the values.
    Failed,
    /// Recall was not attempted — an empty cue.
    None,
}

impl RecallPath {
    /// The stable wire name recorded in the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::KeywordOnly => "keyword_only",
            Self::Failed => "failed",
            Self::None => "none",
        }
    }
}

/// Recall the memory to inject for this request: tier B (decisions) + tier A (transcript), merged.
///
/// **Fail-open:** an empty/blank cue, or an empty result from either tier, yields a list that may be
/// empty — in which case the caller MUST keep the full history (invariant 3), never send a crippled
/// request. This function itself never panics and never errors.
#[must_use]
pub fn recall_for_request(
    cues: &str,
    deps: &dyn RecallDeps,
    opts: RecallOptions,
) -> Vec<RecalledItem> {
    recall_for_request_anchored(cues, &[], deps, opts)
}

/// Recall the memory to inject, **anchored** on the resolved thread (#222): the live cue, plus —
/// when [`RecallOptions::expansion`] is on — each `anchors` entry (the active-thread tier's pinned
/// objectives, the *resolved* objective, not just the literal last user text).
///
/// The transcript tier is searched once per query (the cue first, then each non-blank anchor that is
/// not a duplicate of the cue), and the per-query hits are **unioned best-first and de-duped by id**
/// — the live cue's own hits keep their ranking, and an anchor may only **add** a hit the cue would
/// not have surfaced. Strictly additive: an empty `anchors` (or expansion off) is byte-identical to
/// [`recall_for_request`], and decisions recall stays on the live cue. Still fail-open on every path.
#[must_use]
pub fn recall_for_request_anchored(
    cues: &str,
    anchors: &[String],
    deps: &dyn RecallDeps,
    opts: RecallOptions,
) -> Vec<RecalledItem> {
    recall_for_request_anchored_traced(cues, anchors, deps, opts).0
}

/// The same recall as [`recall_for_request_anchored`], also reporting **which path it took**
/// (#675).
///
/// The ledger records `hybrid` versus `keyword_only` per request, because "recall ran" and "recall
/// ran with a working embedding endpoint" are different claims and only the second is evidence
/// about the endpoint. Reporting it from here, rather than inferring it later, is what makes the
/// distinction a measurement: this is the only place that sees whether `embed_one` answered.
#[must_use]
pub fn recall_for_request_anchored_traced(
    cues: &str,
    anchors: &[String],
    deps: &dyn RecallDeps,
    opts: RecallOptions,
) -> (Vec<RecalledItem>, RecallPath) {
    let q = cues.trim();
    if q.is_empty() {
        return (Vec::new(), RecallPath::None);
    }
    // Decisions stay on the live cue — expansion is a transcript-tier concern only (#222).
    let decisions = deps.recall_decisions(q, opts.decisions_k);

    // The query set: the live cue first, then each anchor (deduped, and never re-adding the cue).
    let mut queries: Vec<&str> = vec![q];
    if opts.expansion {
        for a in anchors {
            let a = a.trim();
            if !a.is_empty() && !queries.contains(&a) {
                queries.push(a);
            }
        }
    }

    // One transcript search per query; union the hits, de-duped by id, preserving first-seen order
    // so the live cue's own ranking leads and anchors can only append.
    let mut seen: HashSet<String> = HashSet::new();
    let mut transcript: Vec<RecalledItem> = Vec::new();
    // The dense half contributed if ANY query embedded. One embedded query is enough to call the
    // path hybrid, because the ranking it produced is present in the merged result.
    let mut embedded = false;
    for query in queries {
        let qv = deps.embed_one(query);
        embedded |= qv.is_some();
        for it in deps.search_transcript(qv.as_deref(), query, opts.transcript_k) {
            if !seen.insert(it.id.clone()) {
                continue;
            }
            transcript.push(it);
        }
    }
    let path = if embedded {
        RecallPath::Hybrid
    } else {
        RecallPath::KeywordOnly
    };
    (
        annotate_and_rank(combine_recall(&decisions, &transcript, opts.cap)),
        path,
    )
}

/// Chunk a message's text for the transcript store: `id` keyed, and only when the text clears
/// [`MIN_CHUNK_CHARS`] (the operator's min-chunk guard). Returns `None` for an id-less or too-short
/// message. Pairs with [`crate::vector::add_chunk`] at the WRITE seam.
#[must_use]
pub fn chunk_candidate<'a>(id: &'a str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let t = text.trim();
    if id.is_empty() || t.len() < MIN_CHUNK_CHARS {
        return None;
    }
    Some((id, t))
}

// ---------------------------------------------------------------------------------------------------
// The fold core (#220): thread attribution, tool-pair safety, the stable prefix, and cue survival.
// ---------------------------------------------------------------------------------------------------

/// The **thread** a fold or a store write is attributable to.
///
/// Keying by session id alone is WRONG: Agent-tool sub-agents and agent-type hooks run in the same
/// process under the **same session id** (found live in the operator's fleet, !187). Every
/// cache entry and every store write must be attributable to the thread that produced it. A
/// [`ThreadKey`] therefore carries the session id *and* the agent id: [`ThreadKey::main`] is the
/// user-facing thread, and [`ThreadKey::sub_agent`] is a child that shares the session id but has
/// its **own** cache entries.
///
/// #346: a sub-agent thread folds and caches under its own key — a long sub-agent run must not
/// outgrow the provider's window. What stays main-only is every seam that would write the user's
/// **store**, the **pins/done ledger**, or the shared mid-turn memo: those are session-scoped
/// state, not per-thread request shaping.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThreadKey {
    session_id: String,
    agent_id: Option<String>,
}

impl ThreadKey {
    /// The main (user-facing) thread of a session.
    #[must_use]
    pub fn main(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            agent_id: None,
        }
    }

    /// A sub-agent (or agent-type hook) thread that shares the session id but carries its own agent
    /// id. Its fold caches are namespaced under this key, so it can never see or clobber the main
    /// thread's; its pins, store rows and mid-turn memo stay main-only by the wiring above this.
    #[must_use]
    pub fn sub_agent(session_id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            agent_id: Some(agent_id.into()),
        }
    }

    /// Whether this is the main (user-facing) thread — the thread the session-scoped seams act on:
    /// store writes, the pin/done tier, and the shared mid-turn memo. Request **shaping** (the fold)
    /// runs for every thread, under that thread's own key (#346).
    #[must_use]
    pub fn is_main(&self) -> bool {
        self.agent_id.is_none()
    }

    /// The session id (shared by the main thread and all its sub-agents).
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The agent id, or `None` for the main thread.
    #[must_use]
    pub fn agent_id(&self) -> Option<&str> {
        self.agent_id.as_deref()
    }
}

/// The minimal view the fold needs of one history item, so `jack-dynmem` stays independent of the
/// provider's concrete `Message` type (the real `Message` lives in `jack-provider`; the adapter impl
/// is behind the `provider-msg` feature). The id accessors are what make **tool-pair safety** exact
/// — a `tool_use` and the `tool_result` that answers it are matched by id, not merely by adjacency —
/// and [`HistoryItem::user_text`] supplies the recall cue. The three boolean predicates the design
/// named are provided here in terms of the id accessors.
pub trait HistoryItem {
    /// Ids of any `tool_use` blocks in this item (empty for a plain message).
    fn tool_use_ids(&self) -> Vec<&str>;
    /// Ids of any `tool_result` blocks in this item (empty for a plain message).
    fn tool_result_ids(&self) -> Vec<&str>;

    /// The **payloads** of any `tool_result` blocks in this item, in block order (#834).
    ///
    /// Deliberately not the same thing as [`Self::tool_result_ids`]. A repeat loop re-issues the
    /// same call, so every round carries a FRESH id while the output — a `cell_status` block, a
    /// directory listing, a passing test log — is byte-identical. Keying a dedup on the id would
    /// therefore dedup nothing; the payload is the only honest key, and "same content" must mean
    /// an equal payload rather than an equal tool name (two `cell_status` calls on different cells
    /// are different reads and must both survive).
    ///
    /// The default is empty, so an adapter that has not taught this is never "equal" to anything
    /// and keeps the pre-#834 behaviour (nothing is deduped).
    fn tool_result_payloads(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether this item is a user turn.
    fn is_user_turn(&self) -> bool;

    /// Readable text of this item **whatever its role** (#962) — the assistant side is what tells a
    /// turn boundary apart from the turn still running, because a `user_text` on an assistant row is
    /// empty by contract. Defaults to [`Self::user_text`], so an adapter that has not taught it
    /// keeps the old (boundary-blind) behaviour rather than lying.
    fn item_text(&self) -> Cow<'_, str> {
        self.user_text()
    }
    /// Best-effort readable text of a user turn; empty (`Cow::Borrowed("")`) when the turn carries
    /// no text (e.g. a tool-result-only user message). A single text block is borrowed, several are
    /// joined with a space.
    fn user_text(&self) -> Cow<'_, str>;

    /// Whether this item is a **synthetic/meta** user message rather than the user's own words
    /// (ledger #228 row `a93727b`): a folded background report, a resume note, the report-back
    /// nudge, or the recalled-memory attachment itself. A meta message is still sent to the model,
    /// but it is **never** a recall cue and never a pin candidate — otherwise Jack's own meta
    /// feedback would define (and later recall) the user's objective.
    fn is_meta(&self) -> bool {
        false
    }

    /// **Did the operator write this row?** (#962) — the one predicate the live-ask selection, the
    /// recall cue and the pin all read.
    ///
    /// `is_meta` answers *"is this Jack talking"*, not *"who wrote it"*, and the gap is the defect:
    /// a `<hook_context …>`, a system reminder, a report and a peer message are every one of them
    /// non-meta, text-bearing and free of tool results, so each satisfied the old predicate and
    /// could become the live ask — while the operator's own brief, older than all of them, lost the
    /// pin and was folded out of the request. An implementation over a typed row answers from the
    /// origin its writer recorded.
    ///
    /// The default is the pre-#962 rule, so an adapter that has not taught this keeps its old
    /// behaviour, and `!is_meta()` is also what the legacy marker fallback refines for a transcript
    /// written before the origin field existed.
    fn is_operator_origin(&self) -> bool {
        !self.is_meta()
    }

    /// **Did a writer RECORD this row as the operator's?** (#962) — the stricter half of
    /// [`Self::is_operator_origin`], used where a row may be a tool round.
    ///
    /// `is_operator_origin` is deliberately generous on a `Legacy` row (nobody wrote the origin
    /// down, so the text decides). That generosity is right for a text-only row, but a
    /// results-bearing row is a tool ROUND, and a `[recovery]` notice riding it must not become the
    /// ask. A recorded operator origin is unambiguous, so it settles the question without a guess.
    ///
    /// The default `false` keeps an adapter that has not taught this on the old rule ("a round is
    /// never the ask").
    fn is_operator_written(&self) -> bool {
        false
    }

    /// Whether this item contains a `tool_use` block.
    fn is_tool_use(&self) -> bool {
        !self.tool_use_ids().is_empty()
    }
    /// Whether this item contains a `tool_result` block.
    fn is_tool_result(&self) -> bool {
        !self.tool_result_ids().is_empty()
    }

    /// A copy of this row carrying the operator's **text and images only**, with the identity of the
    /// row it copies (#962).
    ///
    /// A results-bearing ask (the queued-prompt seam appends the new prompt to the newest user
    /// message, which in a tool loop is the last round's `tool_result` row) was copied whole by the
    /// pin and by the restore. At the head of the tail there is no `tool_use` above it, so its
    /// results are orphans — and while the round is still in the tail its `tool_use_id`s stand
    /// twice. Nothing behind it repairs pairs (`a_queued_prompt_riding_a_tool_result_never_orphans_
    /// that_result`, #417).
    ///
    /// So a copy never carries a `ToolResult` block. It keeps `Origin::OperatorCut(at)` — the index
    /// of the row it copies — so every presence check still counts it as that row, though its text
    /// is unchanged and would compare equal anyway.
    fn ask_copy(&self, _at: usize) -> Self
    where
        Self: Sized + Clone,
    {
        self.clone()
    }

    /// A copy of this row with its text cut to a head and a tail and the cut marked (#962 v2
    /// HIGH 2) — how the pin keeps an operator row that no longer fits its bound visible as one
    /// line instead of dropping it.
    ///
    /// `at` is the row's **history index**, and an adapter that can record it should: it is what
    /// lets a later seam recognise this copy as that row ([`Self::cut_from`]) instead of comparing
    /// the cut text.
    ///
    /// Like [`Self::ask_copy`], only the operator's text and images survive: the `ToolResult` blocks
    /// of a round would be orphaned at the head of the tail.
    ///
    /// The default keeps the row unchanged and the pin then simply carries it whole, so an adapter
    /// that has not taught this overruns the bound as it did before rather than losing text.
    /// `head`/`tail` are for an adaptive cut; [`PIN_CUT_CHARS`] and `0` are the one-line form.
    #[must_use]
    fn cut_row(&self, _head: usize, _tail: usize, _at: usize) -> Self
    where
        Self: Sized + Clone,
    {
        self.clone()
    }

    /// The harness frame that must stand **directly above** a copy of this row (#962), or `None`
    /// when the adapter has no such frame.
    ///
    /// The pin re-inserts an ask it found missing. In the delivered shape the ask is re-delivered
    /// with the adapter's "already delivered" note above it, so an ask put back by the pin without
    /// that note reads as a brand-new instruction (the #470 loop, one layer down). The frame is
    /// therefore part of the delivery and travels with the copy: never a frame alone, never an ask
    /// without one, never two.
    fn ask_frame(&self) -> Option<Self>
    where
        Self: Sized + Clone,
    {
        None
    }

    /// The history index this item is a **cut copy** of, or `None` when it is not one (#962).
    ///
    /// A cut row's text can never equal the ask it stands for, so a seam that recognises the ask by
    /// its text treats the pin's own copy as absent — the pin's presence scan inserts it a second
    /// time and `reseat_live_ask` restores the whole ask underneath it. The index is the row's
    /// identity, so the copy is recognised by what it IS; matching the mark's own words would let
    /// any row that quotes the mark pass for a cut row.
    fn cut_from(&self) -> Option<usize> {
        None
    }
}

/// The per-session caches the fold reuses between folds, **keyed by thread** (never by session id
/// alone), so a sub-agent cannot see or clobber the main thread's state.
///
/// - `prefixes` holds the one attachment built at the last fold, reused *verbatim* so the request
///   prefix stays prompt-cache-hot.
/// - `cues` holds the last resolved cue, the fallback that survives a fold which leaves no
///   text-bearing user message in the tail.
///
/// #346: isolation is by **namespacing**, not by refusing. Every entry is keyed by the full
/// [`ThreadKey`], so a sub-agent's prefix, cue, fold counter and rendered pin ids live under its
/// own agent id and can be neither read nor clobbered by another thread. Every accessor therefore
/// accepts any key; a missing entry is `None` / `0` / empty, exactly as for a fresh thread.
#[derive(Debug, Clone)]
pub struct FoldCache<T> {
    prefixes: HashMap<ThreadKey, T>,
    cues: HashMap<ThreadKey, String>,
    /// How many folds this thread has performed — the `#<n>` in the debug FOLD line (#225).
    folds: HashMap<ThreadKey, usize>,
    /// The **fold boundary** this thread is anchored to (#434, #431): the history span(s) the
    /// emitted tail is drawn from, and the transcript length when the anchor was set. The boundary
    /// is reused while the tail it defines stays under the fold budget, so a long tool loop folds
    /// far rarer than it steps and consecutive requests share one prefix. A transcript that shrank
    /// below the recorded length (a rewrite, never an append) invalidates the anchor.
    tail_anchors: HashMap<ThreadKey, TailAnchor>,
    /// The ids of the pin-sourced items rendered into `prefixes` (#303 S4). The same-turn pin
    /// delta is `current pins − this set`, so the delta is derived from the same prefix build.
    pin_ids: HashMap<ThreadKey, Vec<String>>,
    /// #807: the thread's correction ledger — the live self-corrections, newest subject last. Kept
    /// in the cache rather than re-derived from the folded transcript, which is exactly the thing
    /// that loses them: a correction inside a folded range is gone by the next fold. Bounded by
    /// [`crate::corrections::MAX_SUBJECTS`], so it cannot grow with the session.
    corrections: HashMap<ThreadKey, crate::corrections::CorrectionLedger>,
}

impl<T> Default for FoldCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FoldCache<T> {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prefixes: HashMap::new(),
            cues: HashMap::new(),
            folds: HashMap::new(),
            tail_anchors: HashMap::new(),
            pin_ids: HashMap::new(),
            corrections: HashMap::new(),
        }
    }

    /// How many folds `thread` has performed so far (`0` for a thread that never folded).
    #[must_use]
    pub fn folds(&self, thread: &ThreadKey) -> usize {
        self.folds.get(thread).copied().unwrap_or(0)
    }

    /// Record one performed fold for `thread`. Returns `true` once the entry is stored.
    pub fn note_fold(&mut self, thread: &ThreadKey) -> bool {
        *self.folds.entry(thread.clone()).or_insert(0) += 1;
        true
    }

    /// The fold boundary anchored for `thread` (#434, #431). `None` for a thread that has not
    /// folded.
    #[must_use]
    pub fn tail_anchor(&self, thread: &ThreadKey) -> Option<TailAnchor> {
        self.tail_anchors.get(thread).copied()
    }

    /// Anchor `thread`'s fold boundary. Returns `true` once the entry is stored.
    pub fn set_tail_anchor(&mut self, thread: &ThreadKey, anchor: TailAnchor) -> bool {
        self.tail_anchors.insert(thread.clone(), anchor);
        true
    }

    /// The stable prefix stored for `thread`, or `None` when that thread has none.
    #[must_use]
    pub fn stable_prefix(&self, thread: &ThreadKey) -> Option<&T> {
        self.prefixes.get(thread)
    }

    /// Store the stable prefix for `thread`. Returns `true` once the entry is stored.
    pub fn set_stable_prefix(&mut self, thread: &ThreadKey, prefix: T) -> bool {
        self.prefixes.insert(thread.clone(), prefix);
        true
    }

    /// The pin-item ids rendered into the stable prefix for `thread`, or `None` when no prefix was
    /// built.
    #[must_use]
    pub fn rendered_pin_ids(&self, thread: &ThreadKey) -> Option<&[String]> {
        self.pin_ids.get(thread).map(Vec::as_slice)
    }

    /// Record the pin-item ids rendered into the stable prefix for `thread` (#303 S4). Returns
    /// `true` once the entry is stored.
    pub fn set_rendered_pin_ids(&mut self, thread: &ThreadKey, ids: Vec<String>) -> bool {
        self.pin_ids.insert(thread.clone(), ids);
        true
    }

    /// #807: the thread's correction ledger, or `None` when it has recorded no correction.
    #[must_use]
    pub fn corrections(&self, thread: &ThreadKey) -> Option<&crate::corrections::CorrectionLedger> {
        self.corrections.get(thread)
    }

    /// #807: the thread's correction ledger, created empty on first use.
    pub fn corrections_mut(
        &mut self,
        thread: &ThreadKey,
    ) -> &mut crate::corrections::CorrectionLedger {
        self.corrections.entry(thread.clone()).or_default()
    }

    /// The cached cue for `thread`, or `None` when that thread has none.
    #[must_use]
    pub fn cue(&self, thread: &ThreadKey) -> Option<&str> {
        self.cues.get(thread).map(String::as_str)
    }

    /// Store the cue for `thread`. Returns `true` once the entry is stored.
    pub fn set_cue(&mut self, thread: &ThreadKey, cue: impl Into<String>) -> bool {
        self.cues.insert(thread.clone(), cue.into());
        true
    }

    /// Drop all cached state for `thread` (e.g. on `/clear`) — and only that thread's.
    pub fn clear(&mut self, thread: &ThreadKey) {
        self.prefixes.remove(thread);
        self.cues.remove(thread);
        self.folds.remove(thread);
        self.tail_anchors.remove(thread);
        self.pin_ids.remove(thread);
        self.corrections.remove(thread);
    }
}

/// Does this text open with a **marker** some harness writer prefixes? (#962, legacy only)
///
/// Read only for a row whose origin was not recorded. The origin field is the authority; this is
/// how a transcript written before it existed is still read honestly. The list lives here rather
/// than in the writer so the fold carries no dependency on jack-core, and it is deliberately the
/// **opening frame** of a machine row rather than a word anywhere in the text — a brief that merely
/// mentions a marker must stay the operator's.
#[must_use]
pub fn is_legacy_harness_text(text: &str) -> bool {
    const OPENERS: &[&str] = &[
        "<hook_context",
        "<system-reminder",
        "<peer-message",
        "<cross-session-message",
        "<agent-report",
        "<task-notification",
        "[schedule",
        "[recovery]",
        "[continue]",
        "[memory]",
        "[teams-ended]",
        "[language]",
    ];
    let trimmed = text.trim_start();
    // The list is written with real angle brackets; text that reached the fold already
    // HTML-escaped spells them `&lt;`. Compare unescaped, so either spelling matches — a missed
    // match would hand the very frame this exists for back to the operator (#962 L1).
    let plain = trimmed.replace("&lt;", "<");
    OPENERS
        .iter()
        .any(|opener| plain.starts_with(opener.trim_end_matches('<').trim_end()))
}

/// The index of the **live ask** — the message that opened the turn in flight: the newest user item
/// that carries text, is not meta, and is not a tool round. Scans from the end, skipping text-less
/// user turns (a tool-result-only user message is a user turn with no text), **meta turns**
/// (ledger #228 row `a93727b`: a folded report or a reminder is not the user's ask, so it can never
/// become the recall cue or an objective pin) and **tool rounds**.
///
/// #360: a tool-result user message can carry Jack-injected text — the #640 `[recovery]` steer and
/// the #680 stall warning ride the round as a `Text` block appended after the results, and the
/// message stays non-meta so the pair travels intact. `user_text()` then reads that notice, so a
/// newest-wins scan made the notice the live ask: `reseat_live_ask` skipped it as results-bearing
/// and the real brief was folded away with no carry-forward. A turn carrying `tool_result` blocks
/// is a round of tool traffic, never the operator's ask, so the scan skips it and finds the brief
/// underneath — one predicate for the cue, the pin and the re-seat, as #337 requires.
///
/// #337: this is also the item [`fold_history`] re-inserts into the folded tail, so the ask whose
/// text becomes the cue is exactly the ask the request carries verbatim — one predicate, never two
/// that can disagree.
///
/// #962: the predicate is now [`HistoryItem::is_operator_origin`] — *who wrote the row* — instead
/// of `!is_meta()` plus "no tool results". Those gave a hook frame, a system reminder, a report and
/// a peer message the same standing as the operator's brief, and the newest of them took the seat
/// while the brief was folded out. The tool-round skip stays: a round is not a row the operator
/// wrote, whatever origin the round is tagged with.
///
/// #962 v4: **`!is_meta()` is back as a second, independent term — belt and braces, not the rule.**
/// The origin field is the rule; `is_meta` is the older encoding of the same fact, and the two
/// disagreeing is a row that contradicts itself. That happened for real: `peek_queued_prompts`
/// defaulted its bucket instead of storing the prompt's own class, so a schedule went out
/// `is_meta: true, origin: Operator` and took the operator's seat (#966 CI). A row is the ask only
/// if BOTH agree, so neither alone can seat machinery.
#[must_use]
pub fn live_ask_index<T: HistoryItem>(items: &[T]) -> Option<usize> {
    items.iter().rposition(|m| {
        m.is_user_turn()
            && m.is_operator_origin()
            && !m.is_meta()
            // #962: a WRITTEN operator row is the ask even when it rides a tool round. The queued
            // prompt arrives exactly that way — appended to the round's `tool_result` message
            // (#417) — so the old blanket rule "a results-bearing row is never the ask" stepped
            // over the brief and resolved to the PREVIOUS, already finished task. That is the
            // reported defect: the lane went back to the merged #933 worktree. A machinery row on
            // the same round is `Legacy`, so it is still skipped and #360's `[recovery]` notice
            // cannot take the seat.
            && (m.tool_result_ids().is_empty() || m.is_operator_written())
            && !m.user_text().trim().is_empty()
    })
}

/// #962: whether the turn had already DELIVERED the ask at `ask` — whether any row **behind** it
/// shows that a request went out after it.
///
/// The one evidence that counts is the lead answering: an assistant row (with text, with a call, or
/// empty) or a tool result. Those are the only rows that can exist because a request carrying the
/// ask already went out. Every other row — the operator's own, a hook frame, a report, a peer
/// message, a schedule entry — says nothing about whether the ask has been sent, because each of
/// them can stand behind an ask that has never left the process; counting them framed a first
/// delivery as a repetition, which is the #402 fault this frame exists to prevent, mirrored.
///
/// Read of the whole rows behind, never of a band to the previous ask, and with no "only the newest
/// ask" special case. A band asked the wrong question twice over: the newest ask of a run of two — a
/// correction typed under a brief, which is how nearly every brief arrives — was called undelivered
/// however much work stood behind it, so it read as a brand-new message in every request after the
/// trim. And an operator row counted as delivery, framing a message no request had yet carried.
///
/// A queued ask that rides a tool result is not its own evidence: the scan starts at `ask + 1`, so
/// only what stands behind the row is read.
///
/// One helper for both seams that put an ask back — the pin here and the net's `fit_request_to_window`
/// — so the two cannot drift apart on the same question.
#[must_use]
pub fn delivered_after<T: HistoryItem>(items: &[T], ask: usize) -> bool {
    items[ask + 1..]
        .iter()
        .any(|item| !item.is_user_turn() || !item.tool_result_ids().is_empty())
}

/// Every operator row of the **running turn**, in document order (newest last) — the set the pin
/// carries and [`live_ask_index`] seeds — as `(index, already delivered)`, the flag from
/// [`delivered_after`].
///
/// #962 item 2: one turn can carry several operator messages (a brief, then a correction typed
/// while it runs) and pinning only the newest made the brief "not part of the ask": the correction
/// arrived, everything else about the task went with the older rows. All of them are the operator
/// talking in the turn in flight, so all of them are carried, in order, the newest last.
///
/// The walk stops at the turn boundary: an assistant row with text and no `tool_use` is the lead
/// answering to rest, so anything before it belongs to an earlier turn. Machinery rows (a hook
/// frame, a report, a peer message) and tool rounds are stepped over, never collected.
#[must_use]
pub fn live_ask_run<T: HistoryItem>(items: &[T]) -> Vec<(usize, bool)> {
    let Some(newest) = live_ask_index(items) else {
        return Vec::new();
    };
    let mut run = vec![(newest, delivered_after(items, newest))];
    for idx in (0..newest).rev() {
        let item = &items[idx];
        if item.is_user_turn() && item.is_operator_origin() {
            if !item.user_text().trim().is_empty() {
                run.push((idx, delivered_after(items, idx)));
            }
            continue;
        }
        if item.is_user_turn() {
            // A tool round or machinery: stepped over, the turn continues across it.
            continue;
        }
        if !item.tool_use_ids().is_empty() {
            // The lead is still calling: mid-turn even where it also wrote something.
            continue;
        }
        // Not a user turn and no call: the lead had come to rest, so the turn is over. #962 M3:
        // *any* such row ends it, not only one carrying text — an empty or thinking-only
        // assistant row is exactly that, and the old text-only test walked straight past it into
        // the previous turn and pinned that turn's operator rows too.
        break;
    }
    // Document order, oldest first. Each row is judged by what stands behind it and nothing else:
    // an older row of a run is a re-show for the same reason as the newest one is — the lead has
    // gone on to a request, or has not.
    run.reverse();
    run
}

/// The most recent user turn's text ([`live_ask_index`]), or the empty string when no user turn
/// carries any.
#[must_use]
pub fn last_user_text<T: HistoryItem>(history: &[T]) -> String {
    live_ask_index(history).map_or_else(String::new, |i| history[i].user_text().trim().to_string())
}

/// Resolve this request's cue: the last text-bearing user turn's text **first**; only when no such
/// turn remains (the fold evicted it into `older` and the tail is pure tool traffic) does it fall
/// back to the per-thread cue cache. A fresh cue refreshes the cache; a cache miss yields `""`.
///
/// This is the fix for the fold destroying its own cue: without it the sequence is FOLD, FOLD, then
/// `FAILOPEN no-cue` forever, with history climbing monotonically.
pub fn resolve_cue<T: HistoryItem>(
    history: &[T],
    thread: &ThreadKey,
    cache: &mut FoldCache<T>,
) -> String {
    let fresh = last_user_text(history);
    if !fresh.is_empty() {
        cache.set_cue(thread, fresh.clone());
        return fresh;
    }
    match cache.cue(thread) {
        Some(c) => c.to_string(),
        None => String::new(),
    }
}

/// Where the **step in flight** starts: the newest assistant-authored item (the `tool_use` request)
/// and everything after it — the results that next request is about to consume.
///
/// #333: this is the boundary a fold may never move history across. A result after this index is
/// evidence the model has just produced and has not yet acted on; evicting it makes the next request
/// look as if the read never happened, so the model re-reads the same file — and with a tail cap
/// smaller than one file read, that loop never converges (the live repro grew a transcript from
/// 18 MB to 27 MB in 30 minutes and never wrote an answer).
///
/// The floor is the **step**, not the whole user turn, and the difference is load. Once a result has
/// been answered by a newer assistant item, it is settled: the model has seen it, and folding it
/// into the summary is the fold's job. Pinning the whole turn instead starves the fold on exactly
/// the workload it exists for — one ask driving a long tool loop — so `older` stays empty, no fold
/// happens, and the request grows unsummarised until the context window overflows. The re-read loop
/// needs only the *unanswered* result protected.
///
/// Returns `None` when no assistant item exists yet (nothing has been acted on, so nothing needs
/// protecting).
#[must_use]
pub fn live_step_start<T: HistoryItem>(items: &[T]) -> Option<usize> {
    items.iter().rposition(|m| !m.is_user_turn())
}

/// #339: how many of the most recent **tool rounds** a fold keeps verbatim, the round in flight
/// included. The number matches the micro-compaction policy in `docs/AGENTIC_HARNESS_SPEC.md` §5 —
/// "replace all but the most-recent N (5) bulky results" — so Jack keeps that working set.
///
/// #333 protected only the round in flight: the result the *next* request consumes. That is not
/// enough for the read-then-write turn the live repro ran. Each new read settles the previous one,
/// so a two-file batch — the live prompt's own "write after every two files" — never has both
/// files in view: reading file 2 evicts file 1, the model re-reads file 1, which evicts file 2, and
/// the turn cycles through the same files (7 report files, 21 reads, no write in ~25 minutes).
/// A **bounded window** of recent rounds keeps the working set both files belong to. It stays
/// bounded: five rounds is not the whole turn, and older settled rounds still fold.
pub const TOOL_ROUND_WINDOW: usize = 5;

/// Where the verbatim **tool-round window** starts: the newest [`TOOL_ROUND_WINDOW`] rounds, or the
/// earliest round when fewer exist. `None` when the tail carries no `tool_use` at all.
///
/// A "round" starts at an assistant item that requests tool calls; its result(s) follow. Only
/// `tool_use` items are counted — plain assistant text and meta turns cannot be a read the model
/// needs back.
#[must_use]
pub fn tool_round_window_start<T: HistoryItem>(items: &[T]) -> Option<usize> {
    let starts: Vec<usize> = (0..items.len())
        .filter(|&i| !items[i].is_user_turn() && !items[i].tool_use_ids().is_empty())
        .collect();
    let keep_from = starts.len().saturating_sub(TOOL_ROUND_WINDOW);
    starts.get(keep_from).copied()
}

/// Drop **whole repeated tool rounds** from the tail, returning how many items were removed (#834).
///
/// The measured defect: a lane that starts repeating itself re-issues the call it just made, so the
/// tail fills with rounds whose `tool_use` id is fresh and whose `tool_result` payload is
/// byte-identical to the round before it (the incident carried one `cell_status` block twice). The
/// verbatim tail is what a repeat loop costs most, and the second copy of an identical payload buys
/// a model that is already looping exactly nothing — so removing it is free information and real
/// context, and the request shrinks even when the fold's other rules would have kept the round.
///
/// Rules, each of which only ever removes something:
///
/// * **The unit is the round**, not the result: a `tool_result` is never dropped without the
///   `tool_use` that answers it, so pair safety is preserved by construction. The run of answers
///   must be contiguous — an answer further down the tail cannot be dropped as one unit, which is
///   the same refusal [`trim_tail_to_cap`] makes.
/// * **Only pure tool-result items** are candidates: an item carrying user text is left alone,
///   because that item can be the live ask (#417 — the queued-prompt seam appends the operator's
///   words to the newest result).
/// * **Equality is the payload, never the tool name** (#834): two `cell_status` calls on different
///   cells are different reads and must both survive. The `HistoryItem` default returns no
///   payloads, so an adapter that has not taught [`HistoryItem::tool_result_payloads`] dedups
///   nothing and keeps the pre-#834 request byte for byte.
/// * **The first copy is the one kept**, and the newer copy is dropped: the scan carries one set of
///   payloads already seen in the tail, so a round survives exactly when nothing earlier in the tail
///   carried its payload. The set is not split by the #333/#339 floor — a floor that slides one
///   round per request made the same pair a repeat on one request and a fresh round on the next,
///   which rewrote already-sent bytes (#431). A repeat is dropped on the round it appears, the
///   newest included: the earlier copy is already in the set, so the tail is never emptied.
///
/// Runs **before** the cap trim, so the rounds it releases are ones the trim no longer has to
/// evict, and so a request that dedup shrinks still counts as released.
pub fn dedup_tool_outputs<T: HistoryItem>(tail: &mut Vec<T>) -> usize {
    dedup_tool_outputs_ranges(tail)
        .iter()
        .map(|(start, end)| end - start)
        .sum()
}

/// The same scan as [`dedup_tool_outputs`], returning the **ranges** it removed (ascending,
/// non-overlapping, in the pre-dedup tail's index space) so a caller can map a surviving position
/// back to the original tail — [`fold_history`]'s anchor needs that to name a history index rather
/// than count list positions (#483).
fn dedup_tool_outputs_ranges<T: HistoryItem>(tail: &mut Vec<T>) -> Vec<(usize, usize)> {
    dedup_tool_outputs_ranges_after(&[], tail)
}

/// [`dedup_tool_outputs_ranges`] with the payloads of `head` treated as **already seen** (#431).
/// The continued arm promotes a stable head ahead of the dedup so the cap trim cannot rewrite the
/// bytes right behind the cached prefix — and a repeat whose first copy now sits in that head must
/// still be dropped, or the promoted head hides the repeat from #834 and the duplicate rides the
/// request forever.
fn dedup_tool_outputs_ranges_after<T: HistoryItem>(
    head: &[T],
    tail: &mut Vec<T>,
) -> Vec<(usize, usize)> {
    // Fewer than three items is one round at most — nothing can be a repeat of nothing. An earlier
    // copy in `head` is a valid answer to "repeat of what?", so the guard applies only without one.
    if tail.len() < 3 && head.is_empty() {
        return Vec::new();
    }
    // An item's content key: its payloads joined in block order. Empty for anything that is not a
    // pure tool result, which is also the "not a candidate" test.
    let key = |item: &T| -> Option<String> {
        if !item.user_text().trim().is_empty() {
            return None;
        }
        let payloads = item.tool_result_payloads();
        if payloads.is_empty() {
            return None;
        }
        Some(payloads.join("\u{1f}"))
    };
    // The payloads already seen in this slice. ONE set, not one per side of the protected-window
    // floor: that floor slides one round per request, so a per-side guard let the same pair be a
    // repeat on one request and a fresh round on the next, and a round the request had already
    // carried came back or vanished mid-tail — a prompt-cache miss on every round (#431). With one
    // set the decision is a function of the slice alone: a round is dropped whenever an earlier
    // copy of its payload is in the tail, and it stays dropped for as long as that copy is there.
    let mut kept: std::collections::HashSet<String> = std::collections::HashSet::new();
    // #431: a payload whose first copy already sits in the promoted `head` is a repeat, not a fresh
    // round — seed the set from the head so the duplicate is dropped on this request rather than
    // riding the tail forever.
    for item in head {
        if let Some(key) = key(item) {
            kept.insert(key);
        }
    }
    // Marked ranges, ascending; removed from the back so the indices stay valid.
    let mut doomed: Vec<(usize, usize)> = Vec::new();
    let mut index = 0;
    while index < tail.len() {
        let use_ids = tail[index].tool_use_ids();
        if use_ids.is_empty() || !tail[index].user_text().trim().is_empty() {
            index += 1;
            continue;
        }
        // The contiguous run of items answering this call.
        let mut end = index + 1;
        while end < tail.len()
            && tail[end]
                .tool_result_ids()
                .iter()
                .any(|id| use_ids.contains(id))
        {
            end += 1;
        }
        // Every answer must be present, pure, and a repeat of an earlier copy in this slice — the
        // earliers of the run are seeded before the round is judged.
        let mut every_answer_is_a_repeat = end > index + 1;
        for item in &tail[index + 1..end] {
            let Some(key) = key(item) else {
                every_answer_is_a_repeat = false;
                break;
            };
            if !kept.contains(&key) {
                every_answer_is_a_repeat = false;
                break;
            }
        }
        // Drop the repeat on the round it appears, including when it is the newest round. The
        // surviving copy is already in `kept`, so the tail can never be emptied; deferring the drop
        // to the round that follows made the duplicate ride one request and then vanish from it,
        // so the same slot's bytes changed between consecutive requests (#431).
        if every_answer_is_a_repeat {
            doomed.push((index, end));
            index = end;
        } else {
            for item in &tail[index + 1..end] {
                if let Some(key) = key(item) {
                    kept.insert(key);
                }
            }
            index = end.max(index + 1);
        }
    }
    for (start, end) in doomed.iter().copied().rev() {
        tail.drain(start..end);
    }
    doomed
}

/// Map a position in the **post-dedup** tail back to its index in the pre-dedup tail, given the
/// ascending ranges [`dedup_tool_outputs_ranges`] removed (#483). `position` counts surviving
/// items, so each removed range before it shifts it by that range's length.
fn pre_dedup_index(doomed: &[(usize, usize)], position: usize) -> usize {
    let mut index = position;
    for &(start, end) in doomed {
        if start <= index {
            index += end - start;
        } else {
            break;
        }
    }
    index
}

/// Split a message list into `{older, tail}` with **tool-pair safety** and **turn retention**,
/// keeping the last `keep_tail` items verbatim as a starting point.
///
/// Three corrections are applied to the naive count cut:
///
/// 1. **Never evict the final user turn.** The last user-role item (the newest user-side input —
///    the current request, or the current turn's tool result) must stay in `tail`; if the count cut
///    would move it into `older`, the cut moves back so it stays.
/// 2. **Never separate a `tool_use` from its `tool_result`.** Pull the cut left until every
///    `tool_result` in the tail has the `tool_use` that answers it also in the tail.
/// 3. **Never split the step in flight** (#333). The cut also moves left to [`live_step_start`], so
///    the newest `tool_use` and the results that answer it stay in the tail even when they land more
///    than `keep_tail` messages behind the end (a burst of reads followed by an injected meta turn).
///    The count ceiling is a steady-state bound, not a licence to forget the step in flight. Settled
///    rounds are *not* protected here — they fold normally, so a long tool loop still folds.
///
/// All corrections only move the cut **left** (more into the tail), so they compose; the result is
/// a superset of the count tail and satisfies every invariant.
#[must_use]
pub fn split_tail_safe<T: HistoryItem + Clone>(
    messages: &[T],
    keep_tail: usize,
) -> (Vec<T>, Vec<T>) {
    let n = messages.len();
    let keep = keep_tail.min(n);
    split_at_safe(messages, n - keep)
}

/// [`split_tail_safe`] from an explicit **cut index** instead of a kept count — the shape #434
/// needs, because the tail's start is now chosen by the token cap (it may hold hundreds of small
/// rounds, so a count cannot name it). The three corrections are identical: they only ever move
/// the cut **left**, so `messages[..cut]` and `messages[cut..]` are always a superset-safe split
/// of the count cut, and every invariant holds for whatever boundary the caller passes.
#[must_use]
pub fn split_at_safe<T: HistoryItem + Clone>(messages: &[T], cut: usize) -> (Vec<T>, Vec<T>) {
    let mut cut = cut.min(messages.len());

    // (1) Keep the final user turn (the newest user-side input) in the tail.
    if let Some(last_user) = messages.iter().rposition(|m| m.is_user_turn()) {
        cut = cut.min(last_user);
    }

    // (3) Keep the step in flight whole (#333) — see `live_step_start`.
    if let Some(start) = live_step_start(messages) {
        cut = cut.min(start);
    }

    // (2) Tool-pair safety: no `tool_result` may sit in the tail without its `tool_use`.
    loop {
        let tail_use_ids: Vec<&str> = messages[cut..]
            .iter()
            .flat_map(|m| m.tool_use_ids())
            .collect();
        let mut move_to: Option<usize> = None;
        for (idx, m) in messages.iter().enumerate().skip(cut) {
            for rid in m.tool_result_ids() {
                if tail_use_ids.contains(&rid) {
                    continue;
                }
                if let Some(uidx) = messages[..idx]
                    .iter()
                    .rposition(|x| x.tool_use_ids().contains(&rid))
                {
                    move_to = Some(move_to.map_or(uidx, |c: usize| c.min(uidx)));
                }
            }
        }
        match move_to {
            Some(uidx) if uidx < cut => cut = uidx,
            _ => break,
        }
    }

    (messages[..cut].to_vec(), messages[cut..].to_vec())
}

/// The index where a **token-bounded** verbatim tail starts: walking from the end, the earliest
/// boundary whose suffix sums to at most `cap` ([`FoldLimits::tail_token_cap`]). Always keeps the
/// final item, even when it alone exceeds the cap — a later trim has the real floor
/// ([`trim_tail_to_cap`]'s `#333`/`#339` protection), and an empty tail is never a request.
///
/// `0` when the whole history fits in the cap (nothing to trim) and when `cap == 0` (the token
/// bound is disabled).
#[must_use]
pub fn tail_cut_for_tokens<T>(messages: &[T], cap: usize, estimate: impl Fn(&T) -> usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let mut cut = messages.len();
    let mut total = 0usize;
    while cut > 0 {
        let next = total.saturating_add(estimate(&messages[cut - 1]));
        if next > cap {
            break;
        }
        total = next;
        cut -= 1;
    }
    cut
}

/// The **natural** fold boundary (#434): the largest suffix within the token cap, but never fewer
/// than `limits.tail_count` messages. Taking the `min` of the two indices picks the *earlier* start
/// — the larger tail — so the token cap decides the size and the message count is only a floor.
/// With the token cap disabled (`0`) the count is the bound, exactly as before #434, which is what
/// the fixtures that dial `tail_count` explicitly rely on.
fn natural_cut<T: HistoryItem>(
    history: &[T],
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
) -> usize {
    let floor = history.len().saturating_sub(limits.tail_count);
    if limits.tail_token_cap == 0 {
        return floor;
    }
    tail_cut_for_tokens(history, limits.tail_token_cap, estimate).min(floor)
}

/// Enforce the tail's **hard token cap** (#220; `window / 4` by [`FoldLimits::for_window`]) by
/// moving the oldest tail items into `older`. Returns how many items were trimmed.
///
/// #407/#431: the trim is **hysteretic**. The cap is the trigger, not the target: a tail at or
/// under the cap is left untouched, and one that crosses it is released down to a low-water mark
/// (three quarters of the cap). Trimming only to the cap moved the head by one round per continued
/// request, and the provider's prompt cache (a byte-prefix match) missed on every one of those
/// requests; stopping below the cap lets the head stand still for a run of requests and then move
/// in one large step. The tail therefore crosses the cap and is trimmed well below it — it is never
/// left *above* the cap it can legally trim (the #333/#339 protection is the only overtake).
///
/// The trim is monotone and pair-safe: a leading item carrying a `tool_use` is evicted **together
/// with the tail items that answer it**, as one unit (a pair never straddles the trim boundary, so
/// no `tool_result` is left behind without its `tool_use`), and the last item is never dropped (the
/// final user turn stays — [`split_tail_safe`] already kept it, and a tail of `1` is the floor).
/// The pair is ONE eviction on purpose: an alternating tool loop's tail always *starts* on the
/// `tool_use`, so a per-item refusal would leave the cap unenforced (`trimmed == 0`) on every
/// tool-heavy request. `estimate` is the caller's token ruler, so `jack-dynmem` stays free of a
/// tokenizer dependency.
///
/// #333: the cap is a **target, not a licence**. Nothing at or after [`live_step_start`] is ever
/// evicted — the newest `tool_use` unit and the results that answer it. #339: the same protection
/// extends back over the [`TOOL_ROUND_WINDOW`] most recent tool rounds, so a read-then-write batch
/// keeps the file it just read *and* the one before it (the two-file working set); beyond that
/// window settled rounds are evicted normally, so the cap still bounds a long tool loop. The tail
/// may end a call above the cap by the window held verbatim, and [`kept_tail_tokens`] reports that
/// overtake so the wiring can name it in `--debug`. Keeping a recent read verbatim is always
/// cheaper than dropping it and having the model read the same file again.
pub fn trim_tail_to_cap<T: HistoryItem>(
    tail: &mut Vec<T>,
    tail_token_cap: usize,
    estimate: impl Fn(&T) -> usize,
) -> usize {
    if tail_token_cap == 0 {
        return 0;
    }
    let mut total: usize = tail.iter().map(&estimate).sum();
    // #407/#431: **hysteresis**. The cap is the trigger, not the target. Once the tail has crossed
    // the cap, the trim releases whole rounds down to a low-water mark (three quarters of the cap)
    // instead of evicting only the single round that happened to overrun it. Trimming exactly to
    // the cap moved the head forward by one round per request, and because the provider's prompt
    // cache matches a byte prefix of the serialized request, every one of those requests missed: the
    // fold kept ~30% of the window cached where a still head holds ~97%. Stopping at the low-water
    // mark keeps the head — and so the cached prefix — still for a run of continued requests, and
    // only then moves it, in one large stable step. Operationally the tail is still bounded by the
    // same cap: it crosses it, and is trimmed well below it, then regrows.
    if total <= tail_token_cap {
        return 0;
    }
    let low_water = tail_token_cap - tail_token_cap / 4;
    let mut trimmed = 0;
    while total > low_water && tail.len() > 1 {
        // The floor the cap may not cross: the step in flight (#333) and the recent read window
        // around it (#339), whichever starts earlier.
        let protect_from = live_step_start(&tail[..])
            .unwrap_or(tail.len())
            .min(tool_round_window_start(&tail[..]).unwrap_or(tail.len()));
        // The eviction unit: the head alone when it carries no `tool_use`, else the head plus the
        // contiguous run of following items that answer it.
        let Some(unit) = front_evictable_unit(tail) else {
            break;
        };
        // Never consume the whole tail: the final item (the user's turn) always survives, and
        // never consume anything the step in flight still needs.
        if unit >= tail.len() || unit > protect_from {
            break;
        }
        for _ in 0..unit {
            total = total.saturating_sub(estimate(&tail[0]));
            tail.remove(0);
            trimmed += 1;
        }
    }
    trimmed
}

/// The size of the front **eviction unit** of `tail` (#431/#834): the head alone when it carries no
/// `tool_use`, else the head plus the contiguous run of following items that answer it. `None` when
/// the head's answer sits further down the tail — evicting it as one unit would drop unrelated
/// history, so the pair-safe refusal stands.
fn front_evictable_unit<T: HistoryItem>(tail: &[T]) -> Option<usize> {
    if tail.is_empty() {
        return None;
    }
    let use_ids = tail[0].tool_use_ids();
    if use_ids.is_empty() {
        return Some(1);
    }
    let mut end = 1;
    while end < tail.len()
        && tail[end]
            .tool_result_ids()
            .iter()
            .any(|id| use_ids.contains(id))
    {
        end += 1;
    }
    let answered_below = tail[end..]
        .iter()
        .any(|m| m.tool_result_ids().iter().any(|id| use_ids.contains(id)));
    if answered_below {
        return None;
    }
    Some(end)
}

/// The token count of the verbatim tail a fold would keep — measured with the caller's ruler, on
/// the same [`natural_cut`] boundary [`fold_history`] uses. Diagnostic input for the re-fold
/// witness line; never a trigger by itself.
pub fn tail_token_count<T: HistoryItem + Clone>(
    history: &[T],
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
) -> usize {
    let (_, tail) = split_at_safe(history, natural_cut(history, limits, &estimate));
    tail.iter().map(&estimate).sum()
}

/// Whether the verbatim tail has to lose items to the **token cap** — the sole trigger for
/// re-running recall on a later fold (#303 S4, note 15730). Uses the same cut and trim as
/// [`fold_history`], so the predicate cannot drift from the fold it predicts. A new cue alone
/// never rebuilds the prefix.
#[must_use]
pub fn tail_overflows<T: HistoryItem + Clone>(
    history: &[T],
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
) -> bool {
    let (_, mut tail) = split_at_safe(history, natural_cut(history, limits, &estimate));
    trim_tail_to_cap(&mut tail, limits.tail_token_cap, &estimate) > 0
}

/// The token count of the tail a fold will **actually keep** — the same cut and trim
/// [`fold_history`] performs, measured after them.
///
/// #333: when this exceeds `limits.tail_token_cap`, the overtake is the live turn being held
/// verbatim — a fold that would otherwise drop a result the model has not yet acted on. The wiring
/// names that condition in `--debug`; it is never treated as a trigger to trim harder.
#[must_use]
pub fn kept_tail_tokens<T: HistoryItem + Clone>(
    history: &[T],
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
) -> usize {
    let (_, mut tail) = split_at_safe(history, natural_cut(history, limits, &estimate));
    let _ = trim_tail_to_cap(&mut tail, limits.tail_token_cap, &estimate);
    tail.iter().map(estimate).sum()
}

/// The **cue-less bound** (#707): the tail for an over-budget request whose cue resolved empty.
///
/// A fold needs a recalled attachment to put where `older` was, and a recall needs a cue, so with an
/// empty cue the request is exactly the history and grows to the window — the one growth path no
/// branch bounds. This caps that tail to the **same** token cap a fold uses and drops the rest,
/// keeping the fold's floors intact: [`split_at_safe`] keeps the live ask and the step in flight
/// whole, and [`trim_tail_to_cap`] never evicts past them (#333/#339), so the model loses old settled
/// history and nothing it is currently acting on.
///
/// Returns `None` when nothing would be released — the natural cut is already the whole history, or
/// the cap could trim nothing — so the caller can send the history unchanged and say so. When it
/// returns `Some`, the request is genuinely shorter and the caller owns the decision to send it.
///
/// This is `[.., tail]` and not `[prefix, ..tail]`: there is no attachment to be had, and inventing
/// an empty one would spend a message saying nothing. The live ask is deliberately not re-inserted
/// above the tail ([`pin_live_ask`]) — it is already in it, and nothing is being put in front of it.
#[must_use]
pub fn bound_without_cue<T: HistoryItem + Clone>(
    history: &[T],
    history_tokens: usize,
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
) -> Option<Vec<T>> {
    if !should_virtualize(history_tokens, limits.budget) {
        return None;
    }
    let cut = natural_cut(history, limits, &estimate);
    let (_, mut tail) = split_at_safe(history, cut);
    let trimmed = trim_tail_to_cap(&mut tail, limits.tail_token_cap, &estimate);
    // Either bound releasing something is a shorter request. Both being 0 means the whole history
    // already fits the tail — the bound would bound nothing, so it is not a fold.
    (cut > 0 || trimmed > 0).then_some(tail)
}

/// The outcome of a fold attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum FoldOutcome<T> {
    /// The history is returned **unchanged**: below the budget (byte-identical to today), recall
    /// returned nothing to replace `older` with (invariant 3), or the tail already holds everything.
    Unchanged(Vec<T>),
    /// A **continuing** fold (#434): the thread already has a boundary and a prefix, and the tail
    /// it defines is still within the fold budget, so nothing was re-cut and recall was not re-run.
    /// The request is `[prefix, ...tail]` exactly like [`FoldOutcome::Folded`], but this is not a
    /// new fold: the caller must not count it, log it, or judge it — folds stay far rarer than
    /// steps, and the stable prefix keeps the provider's prompt cache hot.
    ///
    /// #834: this arm still **bounds its own tail** (`deduped`/`trimmed` below). "Continued" was
    /// the unbounded path: a repeat loop grows the tail a step at a time while the regrow allowance
    /// only expires much later, so the duplicates rode every request in between. It reports what it
    /// released the same way [`FoldOutcome::Folded`] does, so the wiring can log it.
    Continued {
        /// The stable attachment (the cache's own bytes).
        prefix: T,
        /// The recent turns kept verbatim, growing with each step.
        tail: Vec<T>,
        /// Items dropped as repeated tool-result payloads by [`dedup_tool_outputs`] (#834).
        deduped: usize,
        /// Items dropped to the tail's token cap by [`trim_tail_to_cap`] (#834).
        trimmed: usize,
    },
    /// The history is folded to `[prefix, ...tail]`, where `prefix` is the stable recalled-memory
    /// attachment (reused verbatim between folds).
    Folded {
        /// The stable attachment to prepend.
        prefix: T,
        /// The recent turns kept verbatim, led by the live ask (#337).
        tail: Vec<T>,
        /// Items dropped as repeated tool-result payloads by [`dedup_tool_outputs`] (#834).
        deduped: usize,
    },
}

/// The fold decision a caller can take **before** rebuilding recall (#434): the boundary this
/// request will fold at and whether that is a new fold. [`fold_history`] takes the same decision,
/// so the recall the caller builds and the fold that consumes it cannot disagree.
/// #434/#431: the fold boundary a thread is anchored to — the **spans** of the live transcript the
/// emitted tail is drawn from.
///
/// Before #431 this was a single `(cut, history_len)` pair, and the emitted tail was
/// `history[cut..]`. That shape can only express a **front** eviction: the cap trim released the
/// oldest item behind the cached prefix and the anchor advanced with it, so the head of the next
/// request was rewritten and the provider's prompt cache (a byte-prefix match) missed — measured on
/// the fleet logs as `cached_tokens` falling from ~76k to ~19k on every trimmed request.
///
/// The anchor now names three spans, so the trim can evict a **middle** run and leave the head
/// byte-stable:
///
/// * `head .. head + head_len` — the **stable head**, kept verbatim (never trimmed, never deduped);
/// * `head + head_len .. tail_start` — the **evicted middle**, re-admitted by nothing;
/// * `tail_start ..` — the **kept tail**, the part the cap trim still bounds.
///
/// The emitted tail is `history[head .. head + head_len]` followed by `history[tail_start ..]`, so
/// with `head_len == 0` and `tail_start == head` it is exactly the pre-#431 `history[cut..]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailAnchor {
    /// History index where the emitted tail begins — the stable head's first item.
    pub head: usize,
    /// How many history items from `head` stay in the emitted tail verbatim.
    pub head_len: usize,
    /// History index where the kept tail resumes after the evicted middle.
    pub tail_start: usize,
    /// Transcript length when the anchor was set; a transcript that shrank invalidates it.
    pub history_len: usize,
}

impl TailAnchor {
    /// The pre-#431 single-index anchor: one contiguous span from `cut`, nothing evicted.
    #[must_use]
    pub fn from_cut(cut: usize, history_len: usize) -> Self {
        Self {
            head: cut,
            head_len: 0,
            tail_start: cut,
            history_len,
        }
    }

    /// The history indices the emitted tail is drawn from, in emitted order: the stable head, then
    /// the kept tail (the evicted middle is the gap between them).
    #[must_use]
    pub fn tail_indices(&self) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        (
            self.head..self.head + self.head_len,
            self.tail_start..self.history_len,
        )
    }
}

/// A fold decision: where the tail starts, whether to rebuild recall, and how big the kept tail is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldPlan {
    /// Index in the live transcript where the verbatim tail starts.
    pub cut: usize,
    /// A **new** fold: the caller must rebuild recall, and the fold is counted, logged and judged.
    pub engage: bool,
    /// This plan **continues** the thread's existing fold (same boundary, same cached prefix).
    pub continued: bool,
    /// Tokens in the tail this plan keeps, measured with the caller's ruler — before any cap trim.
    pub tail_tokens: usize,
}

/// The shared fold decision: reuse the anchored boundary while the tail it defines stays within the
/// fold budget; otherwise cut afresh. Requires the anchored boundary to be valid for this transcript
/// (never past its end, never recorded for a longer transcript than this one) and a cached prefix to
/// continue against.
fn compute_plan<T: HistoryItem>(
    history: &[T],
    limits: FoldLimits,
    cache: &FoldCache<T>,
    thread: &ThreadKey,
    estimate: impl Fn(&T) -> usize,
) -> FoldPlan {
    let n = history.len();
    // The anchored tail may regrow to **three quarters** of the budget before the next fold. The
    // last quarter is headroom for what `request_messages` appends after the fold — the recalled
    // prefix, the read ledger and the memory blocks — so the emitted request stays under the budget
    // while the fold still runs far rarer than the steps do.
    let regrow_limit = limits.budget - limits.budget / 4;
    if let Some(anchor) = cache.tail_anchor(thread) {
        // #431: the tail is the anchored **head** plus the kept tail; the evicted middle between
        // them is counted by neither, so it cannot be re-admitted by this plan.
        let head_end = anchor.head.saturating_add(anchor.head_len);
        if anchor.history_len <= n
            && head_end <= n
            && anchor.tail_start <= n
            && anchor.tail_start >= head_end
            && cache.stable_prefix(thread).is_some()
        {
            let tail_tokens: usize = history[anchor.head..head_end]
                .iter()
                .chain(history[anchor.tail_start..].iter())
                .map(&estimate)
                .sum();
            if tail_tokens <= regrow_limit {
                return FoldPlan {
                    cut: anchor.head,
                    engage: false,
                    continued: true,
                    tail_tokens,
                };
            }
        }
    }
    let cut = natural_cut(history, limits, &estimate);
    FoldPlan {
        cut,
        engage: true,
        continued: false,
        tail_tokens: history[cut..].iter().map(&estimate).sum(),
    }
}

/// [`compute_plan`], public (#434): the caller consults it to decide whether this request must
/// rebuild recall. It reports a plan even below the fold budget (the caller gates on that first).
#[must_use]
pub fn plan_fold<T: HistoryItem>(
    thread: &ThreadKey,
    history: &[T],
    limits: FoldLimits,
    cache: &FoldCache<T>,
    estimate: impl Fn(&T) -> usize,
) -> FoldPlan {
    compute_plan(history, limits, cache, thread, estimate)
}

/// How much of a cut operator row stays visible before the mark (#962 v2 HIGH 2).
///
/// Public because the restore arm in the request assembler must cut a long ask exactly as the pin
/// does (#983's bound): two widths would put two different cuts of one row on the wire.
pub const PIN_CUT_CHARS: usize = 200;

/// #470/#962: the harness frame that stands directly **above** a re-delivered live ask, so the
/// model reads the operator's words as a re-show rather than as a brand-new message and stops
/// reporting the repetition back to the user (#402/#470).
///
/// It lives here rather than only in the request assembler because the **pin** is one of the seams
/// that re-delivers the ask: it puts back a row it found missing, and an ask put back without the
/// frame reads as a first delivery. Wherever the ask is put, the frame goes directly above it — so
/// the two travel as one pair, and neither is ever carried without the other.
pub const ASK_RESENT_FRAME: &str = "[harness] The message directly below is this turn's \
standing instruction, re-seated by the harness so it stays in view. It is not a new message: the \
user has not repeated it, and nothing below is asking again. Do not count how many times an \
instruction appears in a request, and do not report a re-seat back to the user as a repeated ask. \
Keep carrying the instruction out, and report only what has actually changed.";

/// `text` cut to its first `head` and last `tail` characters, with a `… (cut, N characters)` mark
/// between them (#962 v2 HIGH 2). A text that fits is returned whole.
#[must_use]
fn cut_text(text: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = text.trim().chars().collect();
    if head.saturating_add(tail) >= chars.len() {
        return chars.iter().collect();
    }
    let mut out: String = chars[..head].iter().collect();
    out.push_str(&format!(
        "… (cut, {} characters)",
        chars.len() - head - tail
    ));
    if tail > 0 {
        out.push_str(&chars[chars.len() - tail..].iter().collect::<String>());
    }
    out
}

/// The run of the turn's operator rows, **bounded** to half the tail cap (#962 v2 HIGH 2).
///
/// The whole run used to be re-inserted after the cap trim had already run, so a turn with twenty
/// long pastes put back every row the trim had just evicted, on every request of the turn. The
/// bound keeps the order and loses nothing silently:
///
/// - the **newest** row (the live instruction) and the **first** of the turn (usually the brief)
///   are always whole, because losing either is the defect this item is about;
/// - the rows between them are taken whole from new to old only while the whole run stays under
///   the bound; what does not fit is kept as one line each (its first [`PIN_CUT_CHARS`] characters
///   and the mark), so nothing vanishes without a trace;
/// - if the two seats that must stay whole alone exceed the bound, the larger of them is cut to a
///   head and a tail with the same mark, the newest cut last.
fn bounded_run<T: HistoryItem + Clone>(
    history: &[T],
    indices: &[(usize, bool)],
    tail_token_cap: usize,
    estimate: impl Fn(&T) -> usize,
) -> Vec<(T, bool)> {
    let n = indices.len();
    // #962 fs37 point 3: `n <= 2` used to return here, so a turn with TWO operator rows — a brief
    // and one correction, the shape item 2 exists for — went entirely unbounded. Both go through
    // the same bound below now; only an empty or unbounded run is returned as it stands.
    if tail_token_cap == 0 || n == 0 {
        return indices
            .iter()
            .map(|&(i, delivered)| (history[i].clone(), delivered))
            .collect();
    }
    let bound = (tail_token_cap / 2).max(1);
    // Start every row as its cut line, which is where anything not promoted stays.
    let mut out: Vec<(T, bool)> = indices
        .iter()
        .map(|&(i, delivered)| (history[i].cut_row(PIN_CUT_CHARS, 0, i), delivered))
        .collect();
    let mut spent: usize = out.iter().map(|(row, _)| estimate(row)).sum();
    // Newest first, so the live instruction is never the row that ends up cut.
    for p in [n - 1, 0] {
        spent = spent
            .saturating_sub(estimate(&out[p].0))
            .saturating_add(estimate(&history[indices[p].0]));
        out[p].0 = history[indices[p].0].ask_copy(indices[p].0);
    }
    for p in (1..n - 1).rev() {
        let cost = estimate(&history[indices[p].0]);
        if spent.saturating_add(cost) <= bound {
            spent = spent
                .saturating_sub(estimate(&out[p].0))
                .saturating_add(cost);
            out[p].0 = history[indices[p].0].ask_copy(indices[p].0);
        }
    }
    // Still over the bound with both seats whole: give the excess back out of the larger of them,
    // the newest last, so the seat that survives longest is the live instruction.
    if spent > bound {
        for p in if estimate(&history[indices[n - 1].0]) >= estimate(&history[indices[0].0]) {
            [n - 1, 0]
        } else {
            [0, n - 1]
        } {
            if spent <= bound {
                break;
            }
            let idx = indices[p].0;
            let chars = history[idx].user_text().trim().chars().count();
            // #962 fs37 point 3: the excess is a count of TOKENS, so the row is cut until its own
            // estimate has fallen by that much — cutting CHARACTERS by the token excess removed
            // about a quarter of what was needed, and the `PIN_CUT_CHARS` floor could stand above
            // the row's own length. The halves are on the character length only because `cut_row`
            // takes characters; every step is re-measured with `estimate`, so the loop stops the
            // moment the excess is covered and never goes below the floor.
            let target = estimate(&history[idx]).saturating_sub(spent - bound);
            let floor = PIN_CUT_CHARS.min(chars);
            let mut keep = chars;
            let mut row = history[idx].ask_copy(idx);
            while estimate(&row) > target && keep > floor {
                keep = (keep / 2).max(floor);
                row = history[idx].cut_row(keep / 2, keep - keep / 2, idx);
            }
            spent = spent
                .saturating_sub(estimate(&out[p].0))
                .saturating_add(estimate(&row));
            out[p].0 = row;
        }
    }
    out
}

/// #337/#417: put a released live ask back at the head of the folded tail, verbatim and once — see
/// the long rationale in [`fold_history`].
///
/// #962 fs38: **the pin inserts only what is MISSING.** A run row the fold still carries stays
/// exactly where it is — no retain, no hoist — so the request keeps the transcript's order and an
/// answered ask keeps its seat with the answer directly under it (#431, #458; older rounds between
/// the two are what made the model answer again). Only a row the trim RELEASED is put back, in
/// order, at the head of the tail: that is #962 (the ask survives a fold) without #431 turning the
/// pin into a move. Nothing is removed, so a results-bearing round can never be dropped from under
/// its `tool_use` (#417) — its text simply counts as the ask being present.
fn pin_live_ask<T: HistoryItem + Clone>(
    history: &[T],
    mut tail: Vec<T>,
    tail_token_cap: usize,
    estimate: impl Fn(&T) -> usize,
) -> Vec<T> {
    // #962 item 2: the WHOLE run of the turn's operator rows, not only the newest. A brief followed
    // by a mid-turn correction is one turn; pinning only the correction made the brief "not part of
    // the ask" and the task it named went out with the trimmed rows.
    let indices: Vec<(usize, bool)> = live_ask_run(history)
        .into_iter()
        // #962: the same rule as `live_ask_index`, and it must agree with it — a WRITTEN operator
        // row is carried even when it rides a tool round, because that is how a queued brief
        // arrives (#417). Left results-blind here, the pin dropped exactly the ask the resolver had
        // just (correctly) chosen. Insertion is still presence-gated below, so a round the trim
        // kept is never duplicated.
        .filter(|&(idx, _)| {
            history[idx].tool_result_ids().is_empty() || history[idx].is_operator_written()
        })
        .collect();
    if indices.is_empty() {
        return tail;
    }
    // Presence is decided by the row's TEXT under the pin's own predicate — `!is_meta()` alone
    // would let an older, non-operator copy of the same text pass as the ask. A results-bearing
    // round carrying that text counts too: its text is in the request, so the ask is.
    //
    // #962: a row the pin itself CUT is also present, though its text can no longer match — the cut
    // mark sits inside it. It is recognised by the history index it records, never by the mark's
    // words, so a stranger quoting the mark cannot stand for the ask. Without this the pin counted
    // its own cut copy as absent and inserted the row a second time.
    //
    // It is a MULTISET count, not a "seen this text" flag: a turn may hold the same words twice
    // ("continue", or two pasted blocks under one text), and a flag would let one copy in the tail
    // stand for both and lose the other. Newest first, so of several identical rows the one still
    // in the tail is the one counted present.
    let mut cut_carried: Vec<usize> = Vec::new();
    let mut carried: Vec<(String, usize)> = Vec::new();
    for row in &tail {
        if !row.is_user_turn() || !row.is_operator_origin() {
            continue;
        }
        if let Some(from) = row.cut_from() {
            cut_carried.push(from);
            continue;
        }
        let text = row.user_text().trim().to_string();
        match carried.iter_mut().find(|(t, _)| *t == text) {
            Some((_, count)) => *count += 1,
            None => carried.push((text, 1)),
        }
    }
    let mut missing: Vec<(usize, bool)> = Vec::new();
    for &(idx, delivered) in indices.iter().rev() {
        if let Some(at) = cut_carried.iter().position(|&from| from == idx) {
            cut_carried.swap_remove(at);
            continue;
        }
        let row_text = history[idx].user_text();
        let text = row_text.trim();
        if let Some((_, count)) = carried.iter_mut().find(|(t, _)| t == text) {
            if *count > 0 {
                *count -= 1;
                continue;
            }
        }
        missing.push((idx, delivered));
    }
    if missing.is_empty() {
        return tail;
    }
    missing.reverse();
    // Newest LAST: each insert puts one at the head, so the run ends on the live instruction. The
    // bound covers the rows being put in.
    //
    // #962: the adapter's frame goes directly ABOVE each ask put back — an ask re-delivered without
    // it reads as a brand-new message and earns another acknowledgement (the #402 loop, one layer
    // down). Never a frame alone, never two.
    //
    // #962 (this pass): only for an ask the turn already DELIVERED. An ask whose whole band is
    // machinery — hook rows, a report, a peer message, a schedule — has never been in a request, so
    // framing it tells the model "the user has not repeated it" about a message it is seeing for the
    // first time. Put back PLAIN, it is a first delivery and reads as one.
    for (ask, delivered) in bounded_run(history, &missing, tail_token_cap, estimate)
        .into_iter()
        .rev()
    {
        let frame = delivered.then(|| ask.ask_frame()).flatten();
        tail.insert(0, ask);
        if let Some(frame) = frame {
            tail.insert(0, frame);
        }
    }
    tail
}

/// Compose the fold: given the history, its token count, the budget/tail knobs, an optional freshly
/// built attachment (`prefix`), and the per-thread [`FoldCache`], return either the history
/// unchanged or `[stable_prefix, ...tail]`.
///
/// The contract:
///
/// - **Every thread folds under its own key** (#346). A sub-agent shares the session id but has its
///   own caches, cue and fold counter, so its request is bounded by the same rule as the lead's.
/// - **Byte-identical below the budget** — [`should_virtualize`] gates the fold.
/// - **Cue survival** — [`resolve_cue`] runs first (fresh user text, else the cache), so a second
///   fold over a tool-only tail still resolves its cue.
/// - **Stable prefix** — once set, the cached prefix is reused **verbatim**, ignoring a freshly
///   built `prefix`; only the first fold adopts (and stores) the passed `prefix`.
/// - **Invariant 3** — with no cached prefix and no `prefix` supplied (recall returned nothing),
///   the history is returned unchanged rather than crippled.
/// - **The live ask is never folded (#337)** — the message that opened the turn is re-inserted
///   verbatim at the head of the folded tail (`live_ask_index`), once, after the cap trim. It is a
///   floor **outside** the token cap, not overflow the cap failed to trim: the cap bounds in-flight
///   tool results, and pinning the ask may leave the request above the nominal budget by one
///   message. That is intended.
pub fn fold_history<T: HistoryItem + Clone>(
    thread: &ThreadKey,
    history: &[T],
    history_tokens: usize,
    limits: FoldLimits,
    estimate: impl Fn(&T) -> usize,
    prefix: Option<T>,
    cache: &mut FoldCache<T>,
) -> FoldOutcome<T> {
    if !should_virtualize(history_tokens, limits.budget) {
        return FoldOutcome::Unchanged(history.to_vec());
    }
    if resolve_cue(history, thread, cache).is_empty() {
        // No cue → no recall → nothing to fold against.
        return FoldOutcome::Unchanged(history.to_vec());
    }
    let plan = compute_plan(history, limits, cache, thread, &estimate);
    if plan.continued {
        // #434: a continuing fold — the boundary and the prefix are unchanged, the tail has only
        // grown with the last steps. No re-cut and no recall. This is the arm that makes folds far
        // rarer than steps: the request is `[prefix, ...tail]` and stays under the fold budget until
        // the tail outgrows it, then the next request re-cuts. (#834 added the tail's own bounds to
        // this arm — see below; what still does not happen here is the re-cut.)
        let Some(chosen) = cache.stable_prefix(thread).cloned() else {
            return FoldOutcome::Unchanged(history.to_vec());
        };
        // #834: a repeat loop grows the tail faster than the regrow allowance expires, and this arm
        // is precisely the one that returns early rather than re-cutting — so the duplicate rounds
        // pile up in the request for as long as the loop runs. Dedup here too, and bound what is
        // left by the same token cap, or "continued" becomes the unbounded path the operator's
        // 15,899-message session took. Nothing else about the arm changes: no re-cut, no recall, the
        // anchored boundary and the prefix bytes stay put.
        // #431: the emitted tail is the anchored **head** (its bytes stay put across the run) plus
        // the kept tail, with the cap releasing a **middle** run after the head instead of the
        // oldest item behind the cached prefix. A front eviction rewrote the first message after the
        // prefix — msg2/msg3 on the wire — and the provider's byte-prefix prompt cache missed on
        // every trimmed request (`cached_tokens` ~76k → ~19k on the fleet logs).
        let anchor = cache
            .tail_anchor(thread)
            .unwrap_or_else(|| TailAnchor::from_cut(plan.cut, history.len()));
        let head_end = anchor
            .head
            .saturating_add(anchor.head_len)
            .min(history.len());
        let mut head: Vec<T> = history[anchor.head..head_end].to_vec();
        let mut head_tokens: usize = head.iter().map(&estimate).sum();
        let mut tail = history[anchor.tail_start.min(history.len())..].to_vec();
        // Promote a stable head on the run's **first** trim: the front units the trim would have
        // released keep their place — they are the same items the previous request carried right
        // after the prefix — and the cap releases a **middle** run from behind them instead, so
        // every byte up to the end of the head stays put and the provider's cache still matches
        // there. Promoted once, the head never moves again for the rest of the run. It is bounded
        // by a quarter of the cap and by the same live-step/read-window floor the trim respects.
        let mut promoted = 0usize;
        if anchor.head_len == 0 && limits.tail_token_cap > 0 {
            let tail_tokens: usize = tail.iter().map(&estimate).sum();
            if head_tokens.saturating_add(tail_tokens) > limits.tail_token_cap {
                let head_budget = limits.tail_token_cap / 4;
                while let Some(unit) = front_evictable_unit(&tail) {
                    let protect_from = live_step_start(&tail[..])
                        .unwrap_or(tail.len())
                        .min(tool_round_window_start(&tail[..]).unwrap_or(tail.len()));
                    if unit >= tail.len() || unit > protect_from {
                        break;
                    }
                    let unit_tokens: usize = tail[..unit].iter().map(&estimate).sum();
                    if head_tokens.saturating_add(unit_tokens) > head_budget {
                        break;
                    }
                    let moved: Vec<T> = tail.drain(..unit).collect();
                    head_tokens = head_tokens.saturating_add(unit_tokens);
                    head.extend(moved);
                    promoted += unit;
                    let rest: usize = tail.iter().map(&estimate).sum();
                    if head_tokens.saturating_add(rest) <= limits.tail_token_cap {
                        break;
                    }
                }
            }
        }
        let doomed = dedup_tool_outputs_ranges_after(&head, &mut tail);
        let deduped: usize = doomed.iter().map(|(start, end)| end - start).sum();
        let trimmed = trim_tail_to_cap(
            &mut tail,
            limits.tail_token_cap.saturating_sub(head_tokens),
            &estimate,
        );
        // #407/#431: re-anchor the boundary at the **post-trim** head. `trim_tail_to_cap` (with the
        // hysteresis above) evicts a whole run of rounds down to the low-water mark, and the anchor
        // has to move with it: left at the old boundary, the next request would read the evicted
        // rounds straight back into the tail — the head would jitter back and forth instead of
        // standing still.
        //
        // #483: the anchor is a **history index**, not a list position. `trim_tail_to_cap` evicts
        // from the front of the post-dedup tail, and `dedup_tool_outputs` may have removed rounds
        // below that boundary on the same request — those removals are not in `trimmed`. Mapping
        // the surviving head's position back through the deduped ranges (`pre_dedup_index`) names
        // the history index the emitted tail actually starts at; counting positions put the anchor
        // short by the deduped count, so the next slice re-admitted the released round.
        cache.set_tail_anchor(
            thread,
            TailAnchor {
                head: anchor.head,
                head_len: anchor.head_len + promoted,
                tail_start: anchor.tail_start + promoted + pre_dedup_index(&doomed, trimmed),
                history_len: history.len(),
            },
        );
        head.extend(tail);
        let tail = pin_live_ask(history, head, limits.tail_token_cap, &estimate);
        return FoldOutcome::Continued {
            prefix: chosen,
            tail,
            deduped,
            trimmed,
        };
    }
    let (older, mut tail) = split_at_safe(history, plan.cut);
    // #834: a repeated tool-result payload buys a looping model nothing, and this tail is what a
    // repeat loop costs most — so the duplicate rounds go before the cap trim has to evict anything
    // it might have kept. Pair-safe by construction (the unit is the whole round), floored at the
    // live step and the read window, and a no-op on a tail with no repeats.
    let doomed = dedup_tool_outputs_ranges(&mut tail);
    let deduped: usize = doomed.iter().map(|(start, end)| end - start).sum();
    // #220's hard cap: the count floor alone lets a few large tool results carry most of the
    // window, so the verbatim tail is also bounded by tokens.
    let trimmed = trim_tail_to_cap(&mut tail, limits.tail_token_cap, &estimate);
    // #434: with a token-bounded cut `older` is empty whenever the whole history fits the cap, but
    // the trim may still have released rounds — fold whenever *either* removed something. The old
    // `older.is_empty()` test refused exactly the shape the token cut now produces.
    if older.is_empty() && trimmed == 0 && deduped == 0 {
        return FoldOutcome::Unchanged(history.to_vec());
    }
    let cached = cache.stable_prefix(thread).cloned();
    let chosen = match cached {
        Some(p) => p,
        None => match prefix {
            Some(p) => {
                cache.set_stable_prefix(thread, p.clone());
                p
            }
            // INVARIANT 3: never drop `older` without a replacement.
            None => return FoldOutcome::Unchanged(history.to_vec()),
        },
    };
    // #337: the live ask is pinned verbatim and never folded. Everything above is what lets a long
    // tool loop fold at all — the turn's **settled** rounds move into `older`, and the cap may trim
    // them — but the message that OPENED the turn must survive that, because once it is gone the
    // only instruction-shaped content left in the request is an older prompt carried by recall, and
    // the model answers that instead (the live symptom).
    //
    // The pin is a **re-insertion**, not a floor on the cut: moving `split_tail_safe`'s floor down
    // to the ask would empty `older` for a long first turn and stop the fold entirely (the
    // starvation the #333 rationale warns about), leaving the request to grow unsummarised until
    // the window overflows. Re-inserting keeps the fold's cut untouched and puts the ask back at the
    // head of the folded tail — so the request carries it above the recalled block that replaced
    // `older`, exactly once (a copy the cut left in the tail is removed first), and below the cap's
    // reach (`trim_tail_to_cap` has already run).
    //
    // #962 v2 HIGH 2: what exceeds the cap is therefore the **run**, not one message, and the
    // expansion is real — the journal holds the expanded paste, not the `[Pasted text #N]` label
    // (#846). `bounded_run` bounds it to half the tail cap: the newest row and the turn's first stay
    // whole, the rows between them are taken whole only while that fits, and the rest stays as one
    // line each with a `… (cut, N characters)` mark. So the tail exceeds `tail_token_cap` by at most
    // half of it, on any length of turn — the contract is a cap over the run, not one free message.
    //
    // #417: a **results-bearing** ask is not movable. The queued-prompt seam
    // (`peek_queued_prompts`) appends the operator's new prompt to the newest user message, which
    // in a tool loop is the message carrying the last round's `tool_result` blocks. That message
    // then IS the live ask (it carries text), so hoisting it to the head — or letting
    // `trim_tail_to_cap` evict its `tool_use` pair while the re-insert keeps the results — sends a
    // `tool_result` above the call that answers it: the request reads as an answer to a call the
    // model never made. The message is the tail's final item and keeps its text, so leaving it in
    // place keeps the ask visible with the pair whole.
    let tail = pin_live_ask(history, tail, limits.tail_token_cap, &estimate);
    // #434: anchor the boundary this fold established at its **post-trim** position (`older.len()`
    // after `split_at_safe`'s corrections, plus the items the cap released), mapped back through the
    // deduped ranges (#483) so the anchor is a history index when dedup fired too: `older.len()` is
    // a position in the pre-dedup tail and `trimmed` counts post-dedup front evictions.
    cache.set_tail_anchor(
        thread,
        TailAnchor::from_cut(
            older.len() + pre_dedup_index(&doomed, trimmed),
            history.len(),
        ),
    );
    // #225: count the fold so the debug FOLD line can number it.
    cache.note_fold(thread);
    FoldOutcome::Folded {
        prefix: chosen,
        tail,
        deduped,
    }
}

/// The provider-`Message` adapter for [`HistoryItem`], behind the default-off `provider-msg`
/// feature so `jack-dynmem` stays independent of the concrete message type by default. `jack-core`
/// enables the feature when it wires the fold (slice 2).
#[cfg(feature = "provider-msg")]
impl HistoryItem for jack_provider::Message {
    fn tool_use_ids(&self) -> Vec<&str> {
        self.content
            .iter()
            .filter_map(|b| match b {
                jack_provider::ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }

    fn tool_result_ids(&self) -> Vec<&str> {
        self.content
            .iter()
            .filter_map(|b| match b {
                jack_provider::ContentBlock::ToolResult { tool_use_id, .. } => {
                    Some(tool_use_id.as_str())
                }
                _ => None,
            })
            .collect()
    }

    /// #834: the result **payloads**, so a repeat loop can be deduped.
    ///
    /// The serialised `content` value is the key, not the tool name and not the id: a looping lane
    /// re-issues the same call with a fresh id, so ids never match and only the bytes do. The
    /// `is_error` flag rides the key too — the same text as a passing run and as a failing one is
    /// two different facts about the file, so they must both survive.
    fn tool_result_payloads(&self) -> Vec<String> {
        self.content
            .iter()
            .filter_map(|b| match b {
                jack_provider::ContentBlock::ToolResult {
                    content, is_error, ..
                } => Some(format!("{}|{is_error}", content)),
                _ => None,
            })
            .collect()
    }

    fn is_user_turn(&self) -> bool {
        self.role == jack_provider::Role::User
    }

    /// #962: role-neutral text, so an assistant row can show it has spoken (the turn boundary).
    /// `user_text` stays user-only by contract.
    fn item_text(&self) -> Cow<'_, str> {
        let mut texts = self.content.iter().filter_map(|b| match b {
            jack_provider::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        });
        match (texts.next(), texts.next()) {
            (None, _) => Cow::Borrowed(""),
            (Some(one), None) => Cow::Borrowed(one),
            (Some(first), Some(second)) => {
                let mut s = String::from(first);
                for t in std::iter::once(second).chain(texts) {
                    s.push(' ');
                    s.push_str(t);
                }
                Cow::Owned(s)
            }
        }
    }

    fn is_meta(&self) -> bool {
        self.is_meta
    }

    /// #962: the harness row the adapter re-delivers an ask behind. The text is the adapter's own,
    /// so it lives in a constant beside the adapter (dynmem only has to know a frame exists).
    fn ask_frame(&self) -> Option<Self> {
        Some(Self {
            role: jack_provider::Role::User,
            content: vec![jack_provider::ContentBlock::Text {
                text: ASK_RESENT_FRAME.to_string(),
            }],
            is_meta: true,
            origin: jack_provider::Origin::HarnessContinuation,
        })
    }

    /// #962 v2 HIGH 2: the row with its text cut and the cut marked. Only the `Text` blocks are
    /// touched, so an image-only row keeps its images beside the shortened label.
    ///
    /// #962: the copy takes `Origin::OperatorCut(at)` — `at` is the history index it is a copy of —
    /// so a later seam recognises it as that row instead of comparing the cut text, which can never
    /// equal the ask and which any stranger quoting the mark could also satisfy.
    /// #962: the operator's text and images only, under the copied row's identity. A `ToolResult`
    /// block stays behind: at the head of the tail there is no `tool_use` above a copy, so the
    /// result would be an orphan — and while its round is still in the tail the id would stand
    /// twice.
    fn ask_copy(&self, at: usize) -> Self {
        let content = self
            .content
            .iter()
            .filter(|b| {
                matches!(
                    b,
                    jack_provider::ContentBlock::Text { .. }
                        | jack_provider::ContentBlock::Image { .. }
                )
            })
            .cloned()
            .collect();
        Self {
            content,
            origin: jack_provider::Origin::OperatorCut(at),
            ..self.clone()
        }
    }

    /// #962 v2 HIGH 2: the row with its text cut and the cut marked. Like [`Self::ask_copy`] only
    /// the operator's text and images are kept, so the cut copy never orphans a tool result.
    fn cut_row(&self, head: usize, tail: usize, at: usize) -> Self {
        let content = self
            .content
            .iter()
            .filter_map(|b| match b {
                jack_provider::ContentBlock::Text { text } => {
                    Some(jack_provider::ContentBlock::Text {
                        text: cut_text(text, head, tail),
                    })
                }
                jack_provider::ContentBlock::Image { .. } => Some(b.clone()),
                _ => None,
            })
            .collect();
        Self {
            content,
            origin: jack_provider::Origin::OperatorCut(at),
            ..self.clone()
        }
    }

    fn cut_from(&self) -> Option<usize> {
        self.origin.cut_from()
    }

    /// #962: answered from the origin the writer recorded, never from the text.
    ///
    /// `Legacy` means nobody wrote it down (a transcript older than the field), so the row falls
    /// back to the marker inference — and, like every non-operator origin, `!is_meta()` alone is
    /// not enough: it is exactly the rule that let a hook frame take the operator's seat.
    fn is_operator_written(&self) -> bool {
        matches!(
            self.origin,
            jack_provider::Origin::Operator | jack_provider::Origin::OperatorCut(..)
        )
    }

    fn is_operator_origin(&self) -> bool {
        match self.origin {
            // #962 M2: a helper's or a hook's own run has no operator; the task it was started
            // with is its ask, so both classes seat there.
            // #962: a cut copy is still the operator's row — only its text is shortened.
            jack_provider::Origin::Operator
            | jack_provider::Origin::OperatorCut(..)
            | jack_provider::Origin::Task => true,
            jack_provider::Origin::Legacy => {
                !self.is_meta && !is_legacy_harness_text(&self.user_text())
            }
            _ => false,
        }
    }

    fn user_text(&self) -> Cow<'_, str> {
        let mut texts = self.content.iter().filter_map(|b| match b {
            jack_provider::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        });
        match (texts.next(), texts.next()) {
            (None, _) => Cow::Borrowed(""),
            (Some(one), None) => Cow::Borrowed(one),
            (Some(first), Some(second)) => {
                let mut s = String::from(first);
                for t in std::iter::once(second).chain(texts) {
                    s.push(' ');
                    s.push_str(t);
                }
                Cow::Owned(s)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, src: RecallSource) -> RecalledItem {
        RecalledItem {
            id: id.into(),
            text: format!("text-{id}"),
            source: src,
            is_prompt: matches!(src, RecallSource::Pin | RecallSource::Transcript),
            provenance: RecallProvenance::default(),
            links: Vec::new(),
        }
    }

    #[test]
    fn short_sessions_are_byte_identical() {
        assert!(!should_virtualize(100, DEFAULT_BUDGET));
        assert!(!should_virtualize(DEFAULT_BUDGET, DEFAULT_BUDGET));
        assert!(should_virtualize(DEFAULT_BUDGET + 1, DEFAULT_BUDGET));
        // a non-positive budget disables the fold
        assert!(!should_virtualize(1_000_000, 0));
    }

    #[test]
    fn split_tail_keeps_the_last_n_verbatim_and_clamps() {
        let msgs: Vec<u32> = (0..20).collect();
        let (older, tail) = split_tail(&msgs, 16);
        assert_eq!(tail, (4..20).collect::<Vec<_>>());
        assert_eq!(older, (0..4).collect::<Vec<_>>());
        // clamp: asking for more than exist keeps everything as tail
        let (o2, t2) = split_tail(&msgs, 999);
        assert!(o2.is_empty());
        assert_eq!(t2.len(), 20);
        // asking for zero keeps everything as older
        let (o3, t3) = split_tail(&msgs, 0);
        assert_eq!(o3.len(), 20);
        assert!(t3.is_empty());
    }

    #[test]
    fn combine_puts_decisions_first_and_dedupes_by_id() {
        let d = [
            item("a", RecallSource::Decision),
            item("b", RecallSource::Decision),
        ];
        let t = [
            item("b", RecallSource::Transcript),
            item("c", RecallSource::Transcript),
        ];
        let out = combine_recall(&d, &t, 8);
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"],
            "decisions first; the 'b' transcript chunk is deduped against the decision"
        );
        assert_eq!(out[0].source, RecallSource::Decision);
        assert_eq!(out[2].source, RecallSource::Transcript);
    }

    #[test]
    fn combine_caps_the_merged_list() {
        let d = [item("a", RecallSource::Decision)];
        let t = [
            item("b", RecallSource::Transcript),
            item("c", RecallSource::Transcript),
            item("d", RecallSource::Transcript),
        ];
        let out = combine_recall(&d, &t, 2);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].id, "a");
        assert_eq!(out[1].id, "b");
    }

    struct StubDeps {
        decisions: Vec<RecalledItem>,
        transcript: Vec<RecalledItem>,
        embed_ok: bool,
    }
    impl RecallDeps for StubDeps {
        fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
            self.embed_ok.then(|| vec![1.0, 0.0])
        }
        fn search_transcript(&self, _qv: Option<&[f32]>, _q: &str, k: usize) -> Vec<RecalledItem> {
            self.transcript.iter().take(k).cloned().collect()
        }
        fn recall_decisions(&self, _cues: &str, k: usize) -> Vec<RecalledItem> {
            self.decisions.iter().take(k).cloned().collect()
        }
    }

    #[test]
    fn recall_for_request_merges_both_tiers() {
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![item("t1", RecallSource::Transcript)],
            embed_ok: true,
        };
        let out = recall_for_request("what did we decide", &deps, RecallOptions::default());
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"]
        );
    }

    #[test]
    fn recall_for_request_is_empty_on_a_blank_cue() {
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![],
            embed_ok: true,
        };
        assert!(recall_for_request("   ", &deps, RecallOptions::default()).is_empty());
    }

    #[test]
    fn recall_for_request_still_returns_decisions_when_embedding_is_unavailable() {
        // The dense tier fails open (embed = None); decisions must still surface.
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![item("t1", RecallSource::Transcript)],
            embed_ok: false,
        };
        let out = recall_for_request("cue", &deps, RecallOptions::default());
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"]
        );
    }

    /// A deps implementation that **records** every prepare, so a test can tell a forwarded prepare
    /// from one a default silently swallowed. `tag` names which half saw the cue.
    struct CountingDeps {
        tag: &'static str,
        prepared: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        transcript: Vec<RecalledItem>,
        decisions: Vec<RecalledItem>,
    }
    impl CountingDeps {
        fn new(
            tag: &'static str,
            prepared: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
            transcript: Vec<RecalledItem>,
            decisions: Vec<RecalledItem>,
        ) -> Self {
            Self {
                tag,
                prepared,
                transcript,
                decisions,
            }
        }
    }
    impl RecallDeps for CountingDeps {
        fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
            Some(vec![1.0, 0.0])
        }
        fn prepare_cue(&self, cue: &str) {
            self.prepared
                .lock()
                .unwrap()
                .push(format!("{}:{cue}", self.tag));
        }
        fn search_transcript(&self, _qv: Option<&[f32]>, _q: &str, k: usize) -> Vec<RecalledItem> {
            self.transcript.iter().take(k).cloned().collect()
        }
        fn recall_decisions(&self, _cues: &str, k: usize) -> Vec<RecalledItem> {
            self.decisions.iter().take(k).cloned().collect()
        }
    }

    /// #706: `prepare_cue`'s **default is a no-op** — the arm every recall source that has no dense
    /// tier inherits, including every source written before the seam existed. A source that does
    /// not override it must still be callable and must not have its recall result changed.
    #[test]
    fn prepare_cue_defaults_to_a_noop() {
        // `StubDeps` deliberately does NOT override `prepare_cue`, so these calls exercise the
        // trait's default arm.
        let deps = StubDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            transcript: vec![item("t1", RecallSource::Transcript)],
            embed_ok: true,
        };
        let before = recall_for_request("cue", &deps, RecallOptions::default());
        // Legal, silent, and idempotent: preparing is not a look and returns nothing to act on.
        deps.prepare_cue("cue");
        deps.prepare_cue("cue");
        let after = recall_for_request("cue", &deps, RecallOptions::default());
        assert_eq!(
            before.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"],
            "the baseline recall must merge both tiers"
        );
        assert_eq!(
            after.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            before.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            "a prepared cue must not alter the recall result on a source with no dense tier"
        );
    }

    /// #706: `Arc<T>` **forwards** the prepare rather than falling to the default. This is the
    /// load-bearing arm: the memory prefetch hands out `Arc<dyn RecallDeps>`, so a default here
    /// would silently drop every prepare on the one path that exists to use it.
    #[test]
    fn arc_forwards_prepare_cue() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let deps: std::sync::Arc<dyn RecallDeps> = std::sync::Arc::new(CountingDeps::new(
            "inner",
            std::sync::Arc::clone(&seen),
            vec![],
            vec![],
        ));
        deps.prepare_cue("warm me");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["inner:warm me"],
            "the prepare must reach the wrapped source, not vanish at the Arc"
        );
    }

    /// #706: the composite sends the prepare to the **transcript** half only. A decisions source
    /// cannot warm a transcript tier, and the split is strict so it can never shape that path.
    #[test]
    fn with_decisions_prepares_the_transcript_half_only() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let deps = WithDecisions::new(
            Box::new(CountingDeps::new(
                "base",
                std::sync::Arc::clone(&seen),
                vec![item("t1", RecallSource::Transcript)],
                vec![],
            )),
            Box::new(CountingDeps::new(
                "decisions",
                std::sync::Arc::clone(&seen),
                vec![],
                vec![item("d1", RecallSource::Decision)],
            )),
        );
        deps.prepare_cue("warm me");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["base:warm me"],
            "only the transcript half may warm, and it must actually warm"
        );
        // The split is a prepare-time rule only: recall still draws both tiers.
        let out = recall_for_request("cue", &deps, RecallOptions::default());
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t1"],
            "forwarding the prepare must not disturb the composite's recall"
        );
    }

    /// The transcript tier answers per **query text** — so an expansion test can prove a pinned
    /// objective surfaced a hit the live cue alone would not have.
    struct PerQueryDeps {
        decisions: Vec<RecalledItem>,
        by_query: Vec<(&'static str, Vec<RecalledItem>)>,
        embed_ok: bool,
    }
    impl RecallDeps for PerQueryDeps {
        fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
            self.embed_ok.then(|| vec![1.0, 0.0])
        }
        fn search_transcript(&self, _qv: Option<&[f32]>, q: &str, k: usize) -> Vec<RecalledItem> {
            self.by_query
                .iter()
                .find(|(key, _)| *key == q)
                .map(|(_, v)| v.iter().take(k).cloned().collect())
                .unwrap_or_default()
        }
        fn recall_decisions(&self, _cues: &str, k: usize) -> Vec<RecalledItem> {
            self.decisions.iter().take(k).cloned().collect()
        }
    }

    /// #222: an anchor (a pinned objective) surfaces a transcript hit the live cue alone misses, and
    /// the live cue's own hit still leads (best-first). Strictly additive over the plain cue.
    #[test]
    fn query_expansion_adds_a_pin_hit_the_live_cue_misses() {
        let deps = PerQueryDeps {
            decisions: vec![],
            by_query: vec![
                ("do that too", vec![item("t_cue", RecallSource::Transcript)]),
                (
                    "ship the widget",
                    vec![item("t_pin", RecallSource::Transcript)],
                ),
            ],
            embed_ok: true,
        };
        // The plain cue (no anchors) sees only its own hit — the pin's slice is unreachable.
        let plain = recall_for_request("do that too", &deps, RecallOptions::default());
        assert_eq!(
            plain.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["t_cue"],
            "the live cue alone must not surface the pin's hit"
        );
        // Anchored on the pin, the same cue now ALSO recalls the pin's slice, cue-first.
        let anchored = recall_for_request_anchored(
            "do that too",
            &["ship the widget".to_string()],
            &deps,
            RecallOptions::default(),
        );
        assert_eq!(
            anchored.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["t_cue", "t_pin"],
            "expansion must be additive and best-first (cue first, then the pin hit)"
        );
    }

    /// #222: the union is de-duped by id — a hit both the cue and a pin return appears once.
    #[test]
    fn query_expansion_dedupes_by_id_across_queries() {
        let deps = PerQueryDeps {
            decisions: vec![],
            by_query: vec![
                ("cue", vec![item("shared", RecallSource::Transcript)]),
                (
                    "pin",
                    vec![
                        item("shared", RecallSource::Transcript),
                        item("only_pin", RecallSource::Transcript),
                    ],
                ),
            ],
            embed_ok: true,
        };
        let out = recall_for_request_anchored(
            "cue",
            &["pin".to_string()],
            &deps,
            RecallOptions::default(),
        );
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["shared", "only_pin"],
            "a hit returned by both queries must appear exactly once"
        );
    }

    /// #222: with the switch OFF the anchors are ignored — byte-identical to the plain cue path.
    #[test]
    fn query_expansion_off_is_the_plain_cue() {
        let deps = PerQueryDeps {
            decisions: vec![],
            by_query: vec![
                ("cue", vec![item("t_cue", RecallSource::Transcript)]),
                ("pin", vec![item("t_pin", RecallSource::Transcript)]),
            ],
            embed_ok: true,
        };
        let plain = recall_for_request("cue", &deps, RecallOptions::default());
        let off = recall_for_request_anchored(
            "cue",
            &["pin".to_string()],
            &deps,
            RecallOptions::default().with_expansion(false),
        );
        assert_eq!(plain, off, "expansion off must equal the plain cue path");
        assert_eq!(
            off.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["t_cue"]
        );
    }

    /// #222: decisions recall stays on the live cue even when expansion adds transcript hits.
    #[test]
    fn query_expansion_leaves_decisions_on_the_live_cue() {
        let deps = PerQueryDeps {
            decisions: vec![item("d1", RecallSource::Decision)],
            by_query: vec![
                ("cue", vec![item("t_cue", RecallSource::Transcript)]),
                ("pin", vec![item("t_pin", RecallSource::Transcript)]),
            ],
            embed_ok: true,
        };
        let out = recall_for_request_anchored(
            "cue",
            &["pin".to_string()],
            &deps,
            RecallOptions::default(),
        );
        assert_eq!(
            out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["d1", "t_cue", "t_pin"],
            "decisions lead (highest salience); transcript expansion is additive behind them"
        );
    }

    /// #222: the switch is default ON and only an explicit falsy value opts out.
    #[test]
    fn qexpand_switch_is_default_on_and_opts_out_on_a_falsy_value() {
        assert!(qexpand_enabled_from(|_| None), "absent ⇒ on");
        assert!(qexpand_enabled_from(|_| Some("".into())), "empty ⇒ on");
        assert!(qexpand_enabled_from(|_| Some("1".into())), "truthy ⇒ on");
        for v in ["0", "false", "no", "off", " OFF "] {
            assert!(
                !qexpand_enabled_from(|_| Some(v.into())),
                "{v:?} must opt out"
            );
        }
    }

    #[test]
    fn chunk_candidate_enforces_min_length_and_nonempty_id() {
        assert_eq!(chunk_candidate("id", "short"), None);
        assert_eq!(chunk_candidate("", "long enough text here"), None);
        assert_eq!(
            chunk_candidate("id", "  a long enough message  "),
            Some(("id", "a long enough message"))
        );
    }

    // ---- the fold core (#220) ------------------------------------------------------------------

    /// A stand-in history item exercising the [`HistoryItem`] contract without the provider crate.
    #[derive(Clone, Debug, PartialEq)]
    enum TItem {
        UserText(&'static str),
        MetaUserText(&'static str),
        AssistantText(&'static str),
        ToolUse(&'static str),
        /// `(id, payload)`. The shorthand `TItem::ToolResult("r0", "r0")` keeps the two equal, but
        /// they are separate fields because the shapes #834 must not reintroduce are exactly the
        /// ones where they disagree: a repeat carries a **fresh id with the same payload** (which
        /// must dedup), and a re-read carries the **same id with a changed payload** (which must
        /// survive, or the dedup hides a real result from the model).
        ToolResult(&'static str, &'static str),
        /// A harness steer (a `hook_context` frame): user row, non-meta, text, no tool result —
        /// and machinery, so never the live ask.
        Harness(&'static str),
        /// A peer message from another session.
        Peer(&'static str),
        /// A folded background report.
        Report(&'static str),
        /// A due schedule firing its stored prompt.
        Schedule(&'static str),
        /// `(result id, text)`: the row the queued seam appends the operator's mid-turn message to,
        /// which in a tool loop is a **results-bearing** round (#962 v3 HIGH 1).
        RoundWithText(&'static str, &'static str),
        /// A row that **contradicts itself**: `is_meta: true` while its origin claims `Operator`.
        /// The two encodings of one fact disagreeing — the ask must refuse it (#962 v4 item 3).
        ContradictoryUserText(&'static str),
        /// **A cut copy of another row, and that row's index** (#962). Every predicate delegates to
        /// the inner row, so only the text is shortened — exactly as production's `OperatorCut`
        /// origin keeps the operator class while replacing the bytes.
        Cut(Box<TItem>, usize),
    }

    impl HistoryItem for TItem {
        fn tool_use_ids(&self) -> Vec<&str> {
            match self {
                TItem::ToolUse(id) => vec![*id],
                TItem::Cut(inner, _) => inner.tool_use_ids(),
                _ => vec![],
            }
        }
        fn tool_result_ids(&self) -> Vec<&str> {
            match self {
                TItem::ToolResult(id, _) | TItem::RoundWithText(id, _) => vec![*id],
                TItem::Cut(inner, _) => inner.tool_result_ids(),
                _ => vec![],
            }
        }
        /// The payload field, NOT the id. Keying on the id would pass the repeat case only
        /// because the shorthand makes the two equal — which is why the case below that gives one
        /// call two different outputs is the one that can tell the two keys apart.
        fn tool_result_payloads(&self) -> Vec<String> {
            match self {
                TItem::ToolResult(_, payload) => vec![(*payload).to_string()],
                _ => vec![],
            }
        }
        fn is_user_turn(&self) -> bool {
            match self {
                TItem::UserText(_)
                | TItem::MetaUserText(_)
                | TItem::ToolResult(_, _)
                | TItem::Harness(_)
                | TItem::Peer(_)
                | TItem::Report(_)
                | TItem::Schedule(_)
                | TItem::RoundWithText(_, _)
                | TItem::ContradictoryUserText(_) => true,
                TItem::Cut(inner, _) => inner.is_user_turn(),
                _ => false,
            }
        }
        fn user_text(&self) -> Cow<'_, str> {
            match self {
                TItem::UserText(t)
                | TItem::MetaUserText(t)
                | TItem::Harness(t)
                | TItem::Peer(t)
                | TItem::Report(t)
                | TItem::Schedule(t)
                | TItem::ContradictoryUserText(t)
                | TItem::RoundWithText(_, t) => Cow::Borrowed(*t),
                TItem::Cut(inner, _) => inner.user_text(),
                _ => Cow::Borrowed(""),
            }
        }

        fn item_text(&self) -> Cow<'_, str> {
            match self {
                TItem::UserText(t)
                | TItem::MetaUserText(t)
                | TItem::AssistantText(t)
                | TItem::Harness(t)
                | TItem::Peer(t)
                | TItem::Report(t)
                | TItem::Schedule(t)
                | TItem::ContradictoryUserText(t)
                | TItem::RoundWithText(_, t) => Cow::Borrowed(*t),
                TItem::Cut(inner, _) => inner.item_text(),
                _ => Cow::Borrowed(""),
            }
        }
        fn is_meta(&self) -> bool {
            match self {
                TItem::MetaUserText(_) | TItem::ContradictoryUserText(_) => true,
                TItem::Cut(inner, _) => inner.is_meta(),
                _ => false,
            }
        }

        /// #962: the whole point — a `hook_context`, a peer message, a report and a schedule are
        /// all non-meta, text-bearing and result-free, and **none** of them is the operator.
        ///
        /// `ContradictoryUserText` claims the operator HERE while reporting `is_meta: true` in
        /// [`Self::is_meta`] — the disagreement the ask's second term exists to catch.
        fn is_operator_origin(&self) -> bool {
            match self {
                TItem::UserText(_)
                | TItem::RoundWithText(_, _)
                | TItem::ContradictoryUserText(_) => true,
                TItem::Cut(inner, _) => inner.is_operator_origin(),
                _ => false,
            }
        }

        /// #962 v2 HIGH 2: the shorthand borrows `&'static str`, so the cut text is leaked. The
        /// test process is short-lived and the cut rows are a few hundred bytes each.
        ///
        /// #962: `at` is recorded on a `Cut` wrapper below so a later seam can recognise this copy
        /// as that row — the same identity a cut row carries in production.
        fn cut_row(&self, head: usize, tail: usize, at: usize) -> Self {
            let cut = |t: &'static str| -> &'static str {
                Box::leak(cut_text(t, head, tail).into_boxed_str())
            };
            let row = match self {
                TItem::UserText(t) => TItem::UserText(cut(t)),
                TItem::RoundWithText(id, t) => TItem::RoundWithText(id, cut(t)),
                TItem::MetaUserText(t) => TItem::MetaUserText(cut(t)),
                TItem::Harness(t) => TItem::Harness(cut(t)),
                TItem::Peer(t) => TItem::Peer(cut(t)),
                TItem::Report(t) => TItem::Report(cut(t)),
                TItem::Schedule(t) => TItem::Schedule(cut(t)),
                other => other.clone(),
            };
            TItem::Cut(Box::new(row), at)
        }

        /// Held on the `Cut` wrapper. The inner row keeps its own class, so `is_meta` and
        /// `is_operator_origin` delegate to it and only the text is shortened.
        fn cut_from(&self) -> Option<usize> {
            match self {
                TItem::Cut(_, at) => Some(*at),
                _ => None,
            }
        }
    }

    fn main_thread() -> ThreadKey {
        ThreadKey::main("sess-1")
    }
    /// #834: a repeated tool round is dropped whole; the `tool_use` goes with its `tool_result`,
    /// so the pair stays safe and the request shrinks. The FIRST copy survives (tail order), and
    /// the live step after the repeats is untouched.
    #[test]
    fn a_repeated_tool_round_is_deduped_whole() {
        let mut tail = vec![
            TItem::UserText("read it again and again"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
            TItem::UserText("now report"),
            // The live step must survive even though it repeats nothing.
            TItem::AssistantText("reporting"),
        ];
        let removed = dedup_tool_outputs(&mut tail);
        assert_eq!(removed, 4, "two whole repeated rounds go, both items each");
        assert_eq!(
            tail,
            vec![
                TItem::UserText("read it again and again"),
                TItem::ToolUse("r0"),
                TItem::ToolResult("r0", "r0"),
                TItem::UserText("now report"),
                TItem::AssistantText("reporting"),
            ],
            "the first copy is the one kept"
        );
    }

    /// **A changed result is not a repeat.** The same call re-issued and answered differently —
    /// the file was edited between the two reads, a re-run now fails, a build broke — is new
    /// INFORMATION, and dropping the later one leaves the model holding the stale version. The
    /// dedup must key on the payload, never on the call (tool name or id).
    ///
    /// This is the case the old fixture could not express: it carried an id only, so the id WAS
    /// the payload and keying on the id passed by accident. Both ids match and both payloads
    /// differ here, so an id-keyed dedup drops round 2 and reds on the count.
    #[test]
    fn a_changed_result_under_the_same_call_is_kept() {
        let mut tail = vec![
            TItem::UserText("edit the file and re-run the tests"),
            // Round 1 and round 2 are the SAME call (`r0`), with different output.
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "3 passed; 1 failed"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "4 passed; 0 failed"),
            TItem::UserText("now report"),
            TItem::AssistantText("reporting"),
        ];
        assert_eq!(
            dedup_tool_outputs(&mut tail),
            0,
            "both answers differ, so nothing is a repeat and nothing goes"
        );
        assert!(
            tail.contains(&TItem::ToolResult("r0", "3 passed; 1 failed")),
            "the earlier output survives"
        );
        assert!(
            tail.contains(&TItem::ToolResult("r0", "4 passed; 0 failed")),
            "and the changed later one survives — the model needs the newer answer"
        );
    }

    /// The complement, so the pair pins the whole rule: the SAME call repeated with a byte-equal
    /// payload is a repeat even though its id is fresh. Ids never match in the real loop, so
    /// keying on the id would dedup nothing at all.
    #[test]
    fn a_repeat_with_a_fresh_call_id_is_still_deduped() {
        let mut tail = vec![
            TItem::UserText("read it again"),
            TItem::ToolUse("call-1"),
            TItem::ToolResult("call-1", "the same bytes"),
            // A fresh `tool_use` id, exactly as a re-issued call gets from the provider.
            TItem::ToolUse("call-2"),
            TItem::ToolResult("call-2", "the same bytes"),
            TItem::UserText("now report"),
            TItem::AssistantText("reporting"),
        ];
        assert_eq!(
            dedup_tool_outputs(&mut tail),
            2,
            "the repeated round goes whole"
        );
        assert!(
            tail.contains(&TItem::ToolResult("call-1", "the same bytes")),
            "the first copy is the one kept"
        );
        assert!(
            !tail.contains(&TItem::ToolResult("call-2", "the same bytes")),
            "the duplicate is gone"
        );
    }

    /// An ordinary turn — every round a different read — is left byte-identical.
    #[test]
    fn distinct_rounds_are_untouched() {
        let mut tail = vec![TItem::UserText("read the three files")];
        for id in ["r0", "r1", "r2"] {
            tail.push(TItem::ToolUse(id));
            tail.push(TItem::ToolResult(id, id));
        }
        let before = tail.clone();
        assert_eq!(dedup_tool_outputs(&mut tail), 0);
        assert_eq!(tail, before, "no repeat means no change");
    }

    /// 200 unique `'static` tool ids for the long-loop fixtures (`HistoryItem` borrows `&'static
    /// str`; a test may leak 200 tiny strings).
    fn ids() -> Vec<&'static str> {
        (0..200)
            .map(|i| &*Box::leak(format!("r{i}").into_boxed_str()))
            .collect()
    }

    /// #434: the tail is bounded by **tokens**, not by a message count. Forty 1,000-token reads
    /// with a 20,000-token cap keep ~20 rounds (~40 messages) — the count floor of 16 messages,
    /// which used to be the ceiling and the live defect (`tail=17` at every fold), is nowhere near
    /// what the token cap allows, and the kept tail lands near the cap.
    #[test]
    fn the_tail_is_bounded_by_tokens_not_a_message_count() {
        let ids = ids();
        let mut history = vec![TItem::UserText("read every report and write one summary")];
        for &id in ids.iter().take(40) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        history.push(TItem::UserText("write the summary now"));
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 20_000,
            tail_count: 16,
            tail_token_cap: 20_000,
        };
        // A count cut would keep 16 messages (~8k tokens); the token cut keeps twice the cap's
        // worth of rounds, and the kept tail sits near the cap.
        let (_, tail) = split_at_safe(&history, natural_cut(&history, limits, estimate));
        assert!(
            tail.len() > 16,
            "the token cap must keep more than the old 16-message ceiling (got {})",
            tail.len()
        );
        let kept = kept_tail_tokens(&history, limits, estimate);
        assert!(
            kept >= 16_000,
            "the kept tail must sit near the 20k cap (got {kept})"
        );
        assert!(
            kept <= 20_000 + 5 * 1_000,
            "and never exceed the cap plus the five-round read window (got {kept})"
        );
    }

    /// #434: once past the budget a long tool loop folds **far rarer than it steps** — the anchored
    /// boundary is reused while the tail it defines regrows to three-quarters of the budget, so
    /// consecutive requests share one prefix and the provider's prompt cache holds.
    #[test]
    fn a_long_tool_loop_folds_far_rarer_than_it_steps() {
        let ids = ids();
        let limits = FoldLimits {
            budget: 20_000,
            tail_count: 16,
            tail_token_cap: 8_000,
        };
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let mut history = vec![TItem::UserText("keep working the reports")];
        let (mut folded, mut continued, mut unchanged) = (0, 0, 0);
        for &id in ids.iter().take(30) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
            let tokens = history.iter().map(&estimate).sum::<usize>();
            match fold_history(
                &main_thread(),
                &history,
                tokens,
                limits,
                estimate,
                Some(TItem::AssistantText("recalled")),
                &mut cache,
            ) {
                FoldOutcome::Folded { .. } => folded += 1,
                FoldOutcome::Continued { .. } => continued += 1,
                FoldOutcome::Unchanged(_) => unchanged += 1,
            }
        }
        let steps = folded + continued + unchanged;
        assert_eq!(steps, 30);
        assert!(
            folded >= 1,
            "the loop must fold at least once (folded={folded}, continued={continued})"
        );
        assert!(
            folded * 3 < steps,
            "folds must be far rarer than steps (folded={folded}, steps={steps})"
        );
        assert!(
            continued > folded,
            "most steps continue the same fold (folded={folded}, continued={continued})"
        );
        assert_eq!(
            cache.folds(&main_thread()),
            folded,
            "the counter counts real folds only"
        );
    }

    /// A fold at `budget`/`tail_count` with the token trim off — the behaviour the policy tests
    /// below assert independently of the #220 hard cap.
    fn limits(budget: usize, tail_count: usize) -> FoldLimits {
        FoldLimits {
            budget,
            tail_count,
            tail_token_cap: 0,
        }
    }

    /// The test ruler: every item costs one token, so a token cap reads as an item count.
    fn unit_estimate(_: &TItem) -> usize {
        1
    }

    #[test]
    fn tail_overflows_is_the_same_trim_the_fold_performs() {
        // #303 S4: the re-fold predicate must agree with `fold_history`'s own tail trim — it is
        // built on the same split/trim, not a second copy of the rule.
        let history = [
            TItem::UserText("u1"),
            TItem::AssistantText("a1"),
            TItem::UserText("u2"),
            TItem::AssistantText("a2"),
            TItem::UserText("u3"),
            TItem::AssistantText("a3"),
            TItem::UserText("u4"),
        ];
        let tight = FoldLimits {
            budget: 1,
            tail_count: 4,
            tail_token_cap: 3,
        };
        assert!(
            tail_overflows(&history, tight, unit_estimate),
            "a 4-item tail under a 3-token cap must report overflow"
        );
        assert_eq!(tail_token_count(&history, tight, unit_estimate), 4);
        let roomy = FoldLimits {
            budget: 1,
            tail_count: 4,
            tail_token_cap: 8,
        };
        assert!(!tail_overflows(&history, roomy, unit_estimate));
        // The shape the real loop produces: an alternating tool history. Pair-unit eviction must
        // make the cap reachable once rounds fall outside the read window — with per-item refusal
        // this arm would report no overflow forever.
        let mut tool_history = vec![TItem::UserText("u1")];
        for id in ["t0", "t1", "t2", "t3", "t4", "t5", "t6"] {
            tool_history.push(TItem::ToolUse(id));
            tool_history.push(TItem::ToolResult(id, id));
        }
        tool_history.push(TItem::UserText("the ask"));
        let tool_limits = FoldLimits {
            budget: 1,
            tail_count: 16,
            tail_token_cap: 2,
        };
        assert!(
            tail_overflows(&tool_history, tool_limits, unit_estimate),
            "a tool-pair tail above the cap must report overflow"
        );
        let (_, mut tail) = split_tail_safe(&tool_history, tool_limits.tail_count);
        // #333/#339: settled pairs are released whole, never orphaning a result; the five-round
        // read window (the newest rounds, `t2`..`t6`) outranks the cap.
        assert_eq!(
            trim_tail_to_cap(&mut tail, tool_limits.tail_token_cap, unit_estimate),
            5,
            "the oldest text item and the settled pairs leave; the read window stays"
        );
        assert_eq!(tail.first(), Some(&TItem::ToolUse("t2")));
        assert_eq!(tail.len(), 11, "five tool rounds plus the ask");
    }

    /// #333/#339: the tail cap may not evict the result of the round **in flight** (#333) nor the
    /// few rounds before it that form the read-then-write working set (#339). A turn that reads
    /// several files larger than the cap must keep the newest rounds verbatim — dropping the file
    /// it just read, or the one it was told to combine with it ("write after every two files"), is
    /// the re-read loop the live repro measured (7 files, 21 reads, no write). Beyond the window,
    /// settled rounds are released normally: pinning the whole turn would leave `older` empty and
    /// stop the fold from engaging at all.
    #[test]
    fn a_fold_keeps_the_recent_read_window_and_releases_older_rounds() {
        const READS: [&str; 7] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6"];
        let mut history = vec![
            TItem::UserText("an earlier ask"),
            TItem::AssistantText("an earlier answer"),
            TItem::UserText("read the seven reports and write one summary"),
        ];
        for id in READS {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        // Each read costs 5,000 tokens: one alone is over half the cap, and two are over it —
        // exactly the field shape (a 20k-char file read against an 8k-token cap).
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 5_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 1,
            tail_count: 16,
            tail_token_cap: 8_000,
        };
        // The count cut keeps the whole burst; the token trim then releases the rounds outside the
        // five-round window and refuses to cross into it.
        let (older, mut tail) = split_tail_safe(&history, limits.tail_count);
        assert_eq!(
            older.len(),
            1,
            "only the earlier ask folds on the count cut"
        );
        assert_eq!(
            trim_tail_to_cap(&mut tail, limits.tail_token_cap, estimate),
            6,
            "the two text items and the two rounds outside the window leave; the read window stays"
        );
        assert_eq!(
            tail.iter()
                .flat_map(|m| m.tool_use_ids())
                .collect::<Vec<_>>(),
            vec!["r2", "r3", "r4", "r5", "r6"],
            "the five newest reads — the working set — reach the model verbatim"
        );
        // The overtake is the window itself, not the whole turn: named here so the `--debug` line
        // and this arm cannot disagree about what an over-cap request means.
        assert!(
            kept_tail_tokens(&history, limits, estimate) > limits.tail_token_cap,
            "the read window outranks the cap (that is the point)"
        );
        // The kept tail is the window's rounds (plus at most one restored one-token ask, #337):
        // a range, not an equality, so the two arms cannot disagree about a single item.
        let kept = kept_tail_tokens(&history, limits, estimate);
        assert!(
            (TOOL_ROUND_WINDOW * 5_000..=TOOL_ROUND_WINDOW * 5_000 + TOOL_ROUND_WINDOW + 1)
                .contains(&kept),
            "the kept tail is the window's rounds, got {kept}"
        );
        // And the fold the agent actually performs keeps both of the last two reads.
        let mut cache = FoldCache::default();
        match fold_history(
            &main_thread(),
            &history,
            1_000_000,
            limits,
            estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ) {
            FoldOutcome::Folded { tail, .. } => {
                assert!(tail.contains(&TItem::ToolResult("r5", "r5")));
                assert_eq!(
                    tail.last(),
                    Some(&TItem::ToolResult("r6", "r6")),
                    "fold_history must keep the round in flight"
                );
            }
            other => panic!("expected a fold, got {other:?}"),
        }
    }

    /// #339: the case that made the loop unbreakable — a **two-file batch**. The live prompt says
    /// "write after every two files", so the working set is the last two reads. #333 kept only the
    /// round in flight, which for two reads is the second one: reading file 2 evicted file 1, and
    /// re-reading file 1 evicted file 2. Both must survive even though they alone exceed the cap.
    #[test]
    fn a_two_file_batch_keeps_both_reads_above_the_cap() {
        let history = [
            TItem::UserText("read two reports, then write"),
            TItem::ToolUse("f1"),
            TItem::ToolResult("f1", "f1"),
            TItem::ToolUse("f2"),
            TItem::ToolResult("f2", "f2"),
        ];
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 5_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 1,
            tail_count: 16,
            tail_token_cap: 8_000,
        };
        let (_, mut tail) = split_tail_safe(&history, limits.tail_count);
        assert_eq!(
            trim_tail_to_cap(&mut tail, limits.tail_token_cap, estimate),
            1,
            "the leading ask may fold; both reads are the working set and neither may be evicted"
        );
        assert!(tail.contains(&TItem::ToolResult("f1", "f1")));
        assert!(tail.contains(&TItem::ToolResult("f2", "f2")));
    }

    /// #407/#431: the trim has **hysteresis**, so consecutive continued requests keep one
    /// byte-identical request prefix until the tail crosses a low-water mark, and only then does the
    /// head move — in one step, rather than one item per request.
    ///
    /// The provider's prompt cache matches a byte prefix of the serialized request. On the shipped
    /// fold every continued request over the cap evicted exactly the item it had just overrun by, so
    /// the head crept one round forward per request and the cache held ~30% instead of ~97%. Trimming
    /// to a low-water mark below the cap (and re-anchoring the boundary there) makes the head stand
    /// still for a run of requests and then jump.
    ///
    /// The assertion is on the **observable request**, not on a constant: consecutive continued
    /// folds must share a byte-identical leading run, and the head must still move at least once (a
    /// fold that never trimmed would keep the prefix hot by blowing the cap).
    #[test]
    fn consecutive_continued_requests_keep_a_stable_prefix_until_low_water() {
        const CAP: usize = 8_000;
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 16_000,
            tail_count: 16,
            tail_token_cap: CAP,
        };
        let ids = ids();
        let thread = main_thread();
        let mut cache = FoldCache::default();
        let mut history = vec![TItem::UserText("read the reports, then write the summary")];
        // Enough settled rounds that the first fold is already over the cap.
        for &id in ids.iter().take(20) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        let mut requests: Vec<Vec<TItem>> = Vec::new();
        let mut heads: Vec<usize> = Vec::new();
        for &id in ids.iter().skip(20).take(9) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
            let tokens: usize = history.iter().map(&estimate).sum();
            let prefix = Some(TItem::AssistantText("recalled attachment"));
            let outcome = fold_history(
                &thread, &history, tokens, limits, estimate, prefix, &mut cache,
            );
            let (chosen, tail) = match outcome {
                FoldOutcome::Folded { prefix, tail, .. }
                | FoldOutcome::Continued { prefix, tail, .. } => (prefix, tail),
                FoldOutcome::Unchanged(messages) => {
                    panic!(
                        "expected a fold, got Unchanged({} messages)",
                        messages.len()
                    )
                }
            };
            // The request the model sees: the stable attachment, then the tail.
            let mut request = vec![chosen];
            request.extend(tail);
            assert!(
                request.len() < history.len(),
                "the fold must bound the request, not pass the history through"
            );
            // Which tool round the request's tail starts at — the *head* the provider's prompt
            // cache has to match against.
            let head = request
                .iter()
                .find_map(|m| match m {
                    TItem::ToolUse(id) => ids.iter().position(|x| *x == *id),
                    _ => None,
                })
                .expect("the tail always begins at a tool round");
            requests.push(request);
            heads.push(head);
        }
        let mut stable_pairs = 0;
        let mut head_moves = 0;
        for pair in requests.windows(2) {
            if pair[1].starts_with(pair[0].as_slice()) {
                stable_pairs += 1;
            } else {
                head_moves += 1;
            }
        }
        for pair in heads.windows(2) {
            if pair[1] != pair[0] {
                assert!(
                    pair[1] >= pair[0] + 2,
                    "a head move must release a run of rounds, not creep one round per request: \
                     the head went from round {} to round {} in a single request",
                    pair[0],
                    pair[1]
                );
            }
        }
        assert!(
            stable_pairs >= 2,
            "consecutive continued requests must keep a byte-identical prefix, but only \
             {stable_pairs} of {} pairs did",
            requests.len() - 1
        );
        assert!(
            head_moves >= 1,
            "the trim must still fire once the low-water mark is crossed; the head never moved \
             over {} requests",
            requests.len()
        );
        eprintln!(
            "WITNESS #407/#431 hysteresis heads={heads:?} stable_pairs={stable_pairs} \
             head_moves={head_moves}"
        );
    }

    /// #483: the continuation anchor must be a **history index**, not a list position, when
    /// `dedup_tool_outputs` and `trim_tail_to_cap` both fire on the same continued request.
    /// `trimmed` counts front evictions in the post-dedup tail; dedup removed rounds from the
    /// settled region below that boundary and those removals are not in `trimmed`. Anchoring at
    /// `plan.cut + trimmed` therefore lands short by the deduped count, so the next slice
    /// `history[cut..]` re-admits the round the trim had just released and the head jitters —
    /// a prompt-cache miss. The anchor must name the history index the emitted tail starts at.
    #[test]
    fn the_continued_anchor_is_a_history_index_when_dedup_and_trim_both_fire() {
        const CAP: usize = 8_000;
        const ASK: &str = "read the reports, then write the summary";
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 16_000,
            tail_count: 16,
            tail_token_cap: CAP,
        };
        let ids = ids();
        let thread = main_thread();
        let mut history = vec![TItem::UserText(ASK)];
        // 20 settled rounds: the whole history is over the 16_000 budget, while the anchored tail
        // (the last 10 rounds) stays inside the 12_000 regrow allowance, so the next fold continues.
        for (i, &id) in ids.iter().take(20).enumerate() {
            // Round 11 repeats round 10's payload under a fresh call id — the settled-region repeat
            // the dedup drops. Round 10 is the tail's first round, so it is the copy that survives.
            let payload = if i == 11 { ids[10] } else { id };
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, payload));
        }
        // The anchored tail is the last 10 rounds: history index 21 is ToolUse("r10").
        let cut = 1 + 2 * 10;
        let n = history.len();
        let mut cache = FoldCache::default();
        cache.set_stable_prefix(&thread, TItem::AssistantText("recalled attachment"));
        cache.set_tail_anchor(&thread, TailAnchor::from_cut(cut, n));
        let tokens: usize = history.iter().map(&estimate).sum();
        assert!(
            tokens > limits.budget,
            "the fixture must be over the fold budget"
        );
        let outcome = fold_history(
            &thread,
            &history,
            tokens,
            limits,
            estimate,
            Some(TItem::AssistantText("recalled attachment")),
            &mut cache,
        );
        let (tail, deduped, trimmed) = match outcome {
            FoldOutcome::Continued {
                tail,
                deduped,
                trimmed,
                ..
            } => (tail, deduped, trimmed),
            other => panic!("expected a Continued fold, got {other:?}"),
        };
        assert!(deduped > 0, "the fixture must dedup a settled round");
        assert!(trimmed > 0, "the fixture must trim the cap");
        // The emitted tail opens with the pinned ask (#337); the item after it is the verbatim head
        // the anchor names.
        let head = tail
            .iter()
            .find(|m| **m != TItem::UserText(ASK))
            .cloned()
            .expect("the tail carries a surviving head");
        let head_index = history
            .iter()
            .position(|m| *m == head)
            .expect("the head is a history item");
        let anchor = cache
            .tail_anchor(&thread)
            .expect("the fold anchors the thread");
        assert_eq!(anchor.history_len, n);
        assert_eq!(
            anchor.head, head_index,
            "the anchor must be the HISTORY index of the emitted tail's head ({head_index}), not \
             a list position ({}): with dedup={deduped} and trimmed={trimmed} both fired, \
             `plan.cut + trimmed` lands short by the deduped count",
            anchor.head
        );
        // Append one round and fold again: the boundary the anchor names must hold, so the head
        // stands still and the round the trim released does not come back.
        history.push(TItem::ToolUse(ids[20]));
        history.push(TItem::ToolResult(ids[20], ids[20]));
        let tokens: usize = history.iter().map(&estimate).sum();
        let outcome = fold_history(
            &thread,
            &history,
            tokens,
            limits,
            estimate,
            Some(TItem::AssistantText("recalled attachment")),
            &mut cache,
        );
        let next_tail = match outcome {
            FoldOutcome::Continued { tail, .. } | FoldOutcome::Folded { tail, .. } => tail,
            FoldOutcome::Unchanged(messages) => {
                panic!(
                    "expected a fold, got Unchanged({} messages)",
                    messages.len()
                )
            }
        };
        let next_head = next_tail
            .iter()
            .find(|m| **m != TItem::UserText(ASK))
            .cloned()
            .expect("the tail carries a surviving head");
        assert_eq!(
            next_head, head,
            "the head must stand still across the continuation — the anchor re-admitted the \
             round the trim released"
        );
    }

    /// #483: the **Folded** arm anchors at a history index too. The Continued arm's test above
    /// covers `plan.cut + pre_dedup_index(&doomed, trimmed)`; this arm is the one that **re-cuts**
    /// (`older.len()` after `split_at_safe`), and it carries the same `pre_dedup_index` mapping.
    /// `trimmed` counts front evictions in the *post-dedup* tail while dedup removed rounds from
    /// the settled region below that boundary, so `older.len() + trimmed` lands short by the
    /// deduped count: the next slice `history[cut..]` re-admits the round the trim released and
    /// the prompt-cache prefix breaks. The anchor must name the history index the emitted tail
    /// starts at, and a following fold must continue from it — the slice's head does not move.
    #[test]
    fn the_folded_anchor_is_a_history_index_when_dedup_and_trim_both_fire() {
        // 6_500: the count floor (16 items) decides the cut, the post-dedup 7 rounds (7_007
        // tokens) cross the cap so the trim fires and releases the two oldest rounds, and the
        // next fold's 6 rounds (6_006) sit back under the cap so its head stands still.
        const CAP: usize = 6_500;
        const ASK: &str = "read the reports, then write the summary";
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 16_000,
            tail_count: 16,
            tail_token_cap: CAP,
        };
        let ids = ids();
        let thread = main_thread();
        let mut history = vec![TItem::UserText(ASK)];
        // 20 settled rounds: the history is over the 16_000 budget, the token cap allows a 14-item
        // suffix and the 16-item count floor cuts earlier, so the tail is the last 8 rounds
        // (history index 25 = round 12's `tool_use`). Round 13 repeats round 12's payload under a
        // fresh call id — the settled-region repeat the dedup drops, below the #339 protected
        // window (the newest 5 rounds) so its surviving twin sits on the same side of that floor.
        for (i, &id) in ids.iter().take(20).enumerate() {
            let payload = if i == 13 { ids[12] } else { id };
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, payload));
        }
        let n = history.len();
        let tokens: usize = history.iter().map(&estimate).sum();
        assert!(
            tokens > limits.budget,
            "the fixture must be over the fold budget"
        );
        // A fresh cache: no anchor, so `compute_plan` re-cuts and this is the **Folded** arm.
        let mut cache = FoldCache::default();
        let outcome = fold_history(
            &thread,
            &history,
            tokens,
            limits,
            estimate,
            Some(TItem::AssistantText("recalled attachment")),
            &mut cache,
        );
        let (tail, deduped) = match outcome {
            FoldOutcome::Folded { tail, deduped, .. } => (tail, deduped),
            other => panic!("expected a Folded fold, got {other:?}"),
        };
        assert!(deduped > 0, "the fixture must dedup a settled repeat round");
        // The emitted tail opens with the pinned ask (#337); the item after it is the verbatim
        // head the anchor names.
        let head = tail
            .iter()
            .find(|m| **m != TItem::UserText(ASK))
            .cloned()
            .expect("the tail carries a surviving head");
        let head_index = history
            .iter()
            .position(|m| *m == head)
            .expect("the head is a history item");
        let anchor = cache
            .tail_anchor(&thread)
            .expect("the fold anchors the thread");
        assert_eq!(anchor.history_len, n);
        assert_eq!(
            head_index, 31,
            "the trim releases the two rounds before the head (history indices 25..31 once the \
             deduped round 13 is counted), so the emitted head is round 15's tool_use at history \
             index 31"
        );
        assert_eq!(
            anchor.head, head_index,
            "the anchor must be the HISTORY index of the emitted tail's head ({head_index}), not \
             a list position ({}): with dedup={deduped} and the trim both fired, \
             `older.len() + trimmed` lands short by the deduped count (29, not 31) and the next \
             slice re-admits the round the trim released",
            anchor.head
        );
        // Append one round and fold again: the boundary the anchor names must hold, so the slice's
        // head stands still and the round the trim released does not come back.
        history.push(TItem::ToolUse(ids[20]));
        history.push(TItem::ToolResult(ids[20], ids[20]));
        let tokens: usize = history.iter().map(&estimate).sum();
        let outcome = fold_history(
            &thread,
            &history,
            tokens,
            limits,
            estimate,
            Some(TItem::AssistantText("recalled attachment")),
            &mut cache,
        );
        let next_tail = match outcome {
            FoldOutcome::Continued { tail, .. } | FoldOutcome::Folded { tail, .. } => tail,
            FoldOutcome::Unchanged(messages) => {
                panic!(
                    "expected a fold, got Unchanged({} messages)",
                    messages.len()
                )
            }
        };
        let next_head = next_tail
            .iter()
            .find(|m| **m != TItem::UserText(ASK))
            .cloned()
            .expect("the tail carries a surviving head");
        assert_eq!(
            next_head, head,
            "the head must stand still across the continuation — the anchor re-admitted the \
             round the trim released"
        );
    }

    /// #431: a **mid-turn trim** must not rewrite the messages right behind the cached prefix.
    ///
    /// The provider's prompt cache matches a byte prefix of the serialized request, so the request
    /// the model sees must keep its leading messages byte-identical from one continued fold to the
    /// next — even on the request where the cap trim fires. With the pre-#431 single-index anchor
    /// the trim evicted from the **front** of the tail, which is exactly msg2/msg3 of the outgoing
    /// request (msg0/msg1 being the system/tools slots and the stable prefix), and every trimmed
    /// request missed the cache (~76k cached tokens falling to ~19k on the fleet logs).
    ///
    /// The assertion is on the **observable request**: the leading run after the prefix must be
    /// byte-identical across consecutive folds, including the fold that trims.
    #[test]
    fn a_mid_turn_trim_does_not_rewrite_the_messages_behind_the_prefix() {
        const CAP: usize = 8_000;
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let limits = FoldLimits {
            budget: 16_000,
            tail_count: 16,
            tail_token_cap: CAP,
        };
        let ids = ids();
        let thread = main_thread();
        let mut cache = FoldCache::default();
        let mut history = vec![TItem::UserText("read the reports, then write the summary")];
        for &id in ids.iter().take(20) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        let mut requests: Vec<Vec<TItem>> = Vec::new();
        let mut trims: Vec<usize> = Vec::new();
        let mut continued: Vec<bool> = Vec::new();
        for &id in ids.iter().skip(20).take(9) {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
            let tokens: usize = history.iter().map(&estimate).sum();
            let prefix = Some(TItem::AssistantText("recalled attachment"));
            let outcome = fold_history(
                &thread, &history, tokens, limits, estimate, prefix, &mut cache,
            );
            let (chosen, tail, trimmed, cont) = match outcome {
                FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail, 0, false),
                FoldOutcome::Continued {
                    prefix,
                    tail,
                    trimmed,
                    ..
                } => (prefix, tail, trimmed, true),
                FoldOutcome::Unchanged(messages) => {
                    panic!(
                        "expected a fold, got Unchanged({} messages)",
                        messages.len()
                    )
                }
            };
            let mut request = vec![chosen];
            request.extend(tail);
            requests.push(request);
            trims.push(trimmed);
            continued.push(cont);
        }
        // A mid-turn trim = a continued fold whose cap trim fired. Only those pairs are asserted on:
        // a re-cut (`Folded`) is a new fold and may legitimately place the tail's head elsewhere.
        let mut trim_pairs = 0;
        for (i, pair) in requests.windows(2).enumerate() {
            if !continued[i + 1] || trims[i + 1] == 0 {
                continue;
            }
            trim_pairs += 1;
            // The request on the wire is `[prefix, pinned ask, ...tail]`, so msg2/msg3 are the next
            // two items behind the cached prefix.
            let common = pair[0]
                .iter()
                .zip(pair[1].iter())
                .take_while(|(a, b)| a == b)
                .count();
            assert!(
                common >= 4,
                "request {} → {} shares only {common} leading message(s) with the previous one \
                 (trimmed={}): a mid-turn trim rewrote msg2/msg3 behind the cached prefix instead \
                 of releasing a middle run",
                i,
                i + 1,
                trims[i + 1]
            );
        }
        assert!(
            trim_pairs >= 1,
            "the fixture must trim at least once on a continued fold: trims={trims:?} \
             continued={continued:?}"
        );
        eprintln!("WITNESS #431 trims={trims:?} continued={continued:?} trim_pairs={trim_pairs}");
    }

    /// #407/#431: hysteresis may not raise the cap. Whatever the trim releases, it does so to a
    /// target **below** the cap: after the trim the tail fits the cap whenever the protected read
    /// window fits it, a tail already inside the cap is left byte-identical (that is what keeps the
    /// cached prefix intact), and a disabled cap (`0`) bounds nothing.
    #[test]
    fn the_trim_never_leaves_the_tail_above_the_cap() {
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 1_000,
            _ => 1,
        };
        let ids = ids();
        // The protected window is the newest TOOL_ROUND_WINDOW rounds (5 × ~1,000 tokens) plus the
        // leading ask that opens the turn, so the smallest cap the trim can be held to is one
        // token above that window. Any cap at or above this must be enforced exactly.
        let floor = TOOL_ROUND_WINDOW * 1_001 + 1;
        for cap in [floor, floor + 1, 8_000, 12_000, 32_000] {
            for rounds in [1usize, TOOL_ROUND_WINDOW, TOOL_ROUND_WINDOW + 1, 12, 40] {
                let mut tail = vec![TItem::UserText("read the reports")];
                for &id in ids.iter().take(rounds) {
                    tail.push(TItem::ToolUse(id));
                    tail.push(TItem::ToolResult(id, id));
                }
                trim_tail_to_cap(&mut tail, cap, estimate);
                let total: usize = tail.iter().map(&estimate).sum();
                assert!(
                    total <= cap,
                    "cap {cap}: a trimmed tail of {rounds} rounds still holds {total} tokens"
                );
            }
        }
        // Below the cap nothing moves — the trim is not a per-request step.
        let before = vec![
            TItem::UserText("read the reports"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
        ];
        let mut tail = before.clone();
        assert_eq!(trim_tail_to_cap(&mut tail, 8_000, estimate), 0);
        assert_eq!(tail, before, "a tail inside the cap is left byte-identical");
        // A disabled cap bounds nothing.
        let mut tail = before.clone();
        assert_eq!(trim_tail_to_cap(&mut tail, 0, estimate), 0);
        assert_eq!(tail, before);
    }

    /// #385: the in-turn limits scale with the model's **context window** — the verbatim tail is
    /// trimmed at **a quarter** of it and the fold engages at **half**. The old shipped pair
    /// (16k budget / 8k cap) is this rule at a 32k window, so the fix generalises the constants
    /// instead of replacing one guess with another.
    #[test]
    fn fold_limits_scale_with_the_context_window() {
        let wide = FoldLimits::for_window(200_000);
        assert_eq!(wide.budget, 100_000, "the fold engages at half the window");
        assert_eq!(
            wide.tail_token_cap, 50_000,
            "the tail is trimmed at a quarter"
        );
        assert_eq!(
            wide.tail_count, DEFAULT_TAIL,
            "the message bound does not scale"
        );

        let reference = FoldLimits::for_window(32_000);
        assert_eq!(
            reference.budget, 16_000,
            "the old fixed budget is the 32k case"
        );
        assert_eq!(
            reference.tail_token_cap, 8_000,
            "the old fixed cap is the 32k case"
        );

        assert_eq!(
            FoldLimits::for_window(0),
            FoldLimits::default(),
            "an unknown window falls back to the shipped one"
        );
        assert_eq!(
            FoldLimits::default(),
            FoldLimits::for_window(DEFAULT_CONTEXT_WINDOW)
        );
    }

    /// #385: a turn holding a ~20k-token working set keeps it **verbatim** under the window-scaled
    /// cap; the same turn under the old 8k cap releases its oldest settled rounds. The live repro
    /// (`sid e8ab8dc8`) held four files — 1,925 unique lines ≈ 20k tokens — in a tail measured at
    /// 8,010–22,553 tokens against the 8,000 cap, so every new result evicted the oldest protected
    /// one and the same reads were re-read 5.7×.
    #[test]
    fn a_twenty_k_working_set_survives_the_window_scaled_cap() {
        const READS: [&str; 8] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7"];
        let mut history = vec![
            TItem::UserText("an earlier ask"),
            TItem::AssistantText("an earlier answer"),
        ];
        for _ in 0..20 {
            history.push(TItem::AssistantText("settled work"));
        }
        history.push(TItem::UserText(
            "read the eight reports and write one summary",
        ));
        for id in READS {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        // 2,500 tokens per read: the eight-round turn is ~20k, the working set the live turn held.
        // The twenty settled rounds before it carry 25k each under the same ruler, so the
        // transcript genuinely stands past the budget once the fold measures it — #434 sizes the
        // cut by tokens, and a history that fits the cap in full is kept whole by design.
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 2_500,
            TItem::AssistantText("settled work") => 25_000,
            _ => 1,
        };
        let history_tokens: usize = history.iter().map(estimate).sum();
        let window_limits = FoldLimits::default();
        assert!(
            !tail_overflows(&history, window_limits, estimate),
            "a 20k tail is below a quarter of the shipped window and must not be trimmed"
        );
        let kept = kept_tail_tokens(&history, window_limits, estimate);
        assert!(kept >= 20_000, "the whole working set is kept, got {kept}");

        let mut cache = FoldCache::default();
        match fold_history(
            &main_thread(),
            &history,
            history_tokens,
            window_limits,
            estimate,
            Some(TItem::AssistantText("attachment")),
            &mut cache,
        ) {
            FoldOutcome::Folded { tail, .. } => {
                for id in READS {
                    assert!(
                        tail.contains(&TItem::ToolResult(id, id)),
                        "read {id} must reach the model verbatim"
                    );
                }
            }
            other => panic!("expected a fold, got {other:?}"),
        }

        // The control: the same turn under the old fixed pair (cap 8k) still trims its oldest
        // rounds — the defect #385 measured, reproducible on demand.
        let old_pair = FoldLimits::for_window(32_000);
        assert!(
            tail_overflows(&history, old_pair, estimate),
            "the 8k cap trims a 20k working set (the control must stay red)"
        );
        assert!(
            kept_tail_tokens(&history, old_pair, estimate) < 20_000,
            "the old cap cannot hold the working set"
        );
    }

    /// #385: whatever the window, the request must not add up turn on turn. Twenty turns of a long
    /// session — each carrying a 4k-token tool round — fold to a request bounded by the fold
    /// budget, not by the transcript: once the fold engages, the size is periodic and shows no
    /// upward drift with the turn number (#434 lets the tail regrow between cuts so folds stay
    /// rare). This is the operator's standing bound, and it is the arm a "pin the whole turn" fix
    /// would red.
    #[test]
    fn a_twenty_turn_session_does_not_grow_turn_on_turn() {
        const IDS: [&str; 20] = [
            "t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t10", "t11", "t12", "t13",
            "t14", "t15", "t16", "t17", "t18", "t19",
        ];
        let limits = FoldLimits::for_window(80_000); // budget 40k, tail cap 20k
        let estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 4_000,
            _ => 100,
        };
        let thread = main_thread();
        let mut cache = FoldCache::default();
        let mut transcript: Vec<TItem> = Vec::new();
        let mut sizes: Vec<usize> = Vec::new();
        let mut first_folded = None;
        for (turn, id) in IDS.iter().enumerate() {
            transcript.push(TItem::UserText("keep going"));
            transcript.push(TItem::AssistantText("working"));
            transcript.push(TItem::ToolUse(id));
            transcript.push(TItem::ToolResult(id, id));
            let tokens: usize = transcript.iter().map(estimate).sum();
            let (request_tokens, folded) = match fold_history(
                &thread,
                &transcript,
                tokens,
                limits,
                estimate,
                Some(TItem::AssistantText("attachment")),
                &mut cache,
            ) {
                FoldOutcome::Folded { prefix, tail, .. } => (
                    estimate(&prefix) + tail.iter().map(estimate).sum::<usize>(),
                    true,
                ),
                // A continuing fold (#434) is the same `[prefix, ...tail]` request but is not a
                // new fold: it must not count toward `first_folded`.
                FoldOutcome::Continued { prefix, tail, .. } => (
                    estimate(&prefix) + tail.iter().map(estimate).sum::<usize>(),
                    false,
                ),
                FoldOutcome::Unchanged(items) => (items.iter().map(estimate).sum(), false),
            };
            if folded && first_folded.is_none() {
                first_folded = Some(turn);
            }
            sizes.push(request_tokens);
        }
        let first_folded =
            first_folded.expect("a 20-turn session must fold once history passes the budget");
        let folded_sizes = &sizes[first_folded..];
        let max = *folded_sizes.iter().max().unwrap();
        // #434: after the first fold the request is bounded by the budget and **periodic**. A
        // continued fold deliberately lets the tail regrow (that is what makes folds rare and the
        // provider cache hot) and the next cut returns it to the tail cap, so "does not add up turn
        // on turn" is a bound plus no drift across the cycles — not the flat line the pre-#434
        // per-step fold bought by throwing the turn's own progress away.
        assert!(
            max <= limits.budget,
            "the folded request stays under the budget: {max} > {}",
            limits.budget
        );
        let half = folded_sizes.len() / 2;
        let early_max = *folded_sizes[..half].iter().max().unwrap();
        let late_max = *folded_sizes[half..].iter().max().unwrap();
        assert!(
            late_max <= early_max,
            "the request must not grow turn on turn: sizes {sizes:?}"
        );
        let transcript_tokens: usize = transcript.iter().map(estimate).sum();
        assert!(
            sizes.last().copied().unwrap() < transcript_tokens,
            "the folded request must be smaller than the full transcript"
        );
    }

    /// #337 — **inverts** `split_tail_safe_never_splits_the_round_in_flight` (the `:1551` test whose
    /// contract was "the settled rounds of the turn, ask included, may fold"): the cut still folds
    /// the turn, because pinning the whole turn would leave `older` empty and stop a long loop from
    /// folding at all (see `live_step_start`), but the **fold** must put the message that opened the
    /// turn back at the head of the tail, verbatim and exactly once. Before #337 the ask left with
    /// the settled rounds and the request carried only recalled copies of older prompts — which is
    /// the reported defect.
    /// The folded tail, whichever fold arm produced it — a fresh cache folds outright, so
    /// `Continued` here is the belt to that brace, not a case under test.
    fn expect_folded(outcome: FoldOutcome<TItem>) -> Vec<TItem> {
        match outcome {
            FoldOutcome::Folded { tail, .. } | FoldOutcome::Continued { tail, .. } => tail,
            FoldOutcome::Unchanged(_) => panic!("the fixture must fold"),
        }
    }

    /// #962 RED: the operator's words are the ask, and machinery behind them is not.
    ///
    /// A `hook_context` frame is user-row, non-meta, text-bearing and result-free — every clause of
    /// the old predicate — so it took the seat from the brief and the brief folded away. With the
    /// origin recorded, twenty of them behind the brief change nothing: the brief is pinned.
    #[test]
    fn twenty_hook_frames_after_the_brief_do_not_take_the_ask() {
        let mut history = vec![TItem::UserText("the brief")];
        for _ in 0..20 {
            history.push(TItem::Harness(
                "<hook_context source=\"hooks\">reminder</hook_context>",
            ));
        }
        for id in ["r0", "r1", "r2", "r3", "r4", "r5"] {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        assert_eq!(
            live_ask_index(&history),
            Some(0),
            "the brief, not the newest hook frame, is the live ask"
        );
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 4,
                tail_token_cap: 5,
            },
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        assert_eq!(
            tail.first(),
            Some(&TItem::UserText("the brief")),
            "the brief must lead the folded tail, above the recalled block"
        );
        assert_eq!(
            tail.iter()
                .filter(|m| **m == TItem::UserText("the brief"))
                .count(),
            1,
            "exactly one copy"
        );
        assert!(
            !tail.contains(&TItem::Harness(
                "<hook_context source=\"hooks\">reminder</hook_context>"
            )),
            "a hook frame is machinery and is not carried as the ask"
        );
    }

    /// The same, with the other three machinery writers behind the brief: a peer message, a folded
    /// report and a schedule. Each one used to be able to win the seat.
    #[test]
    fn peer_report_and_schedule_behind_the_brief_do_not_take_the_ask() {
        let history = vec![
            TItem::UserText("the brief"),
            TItem::Peer("<peer-message from=s1>ping</peer-message>"),
            TItem::Report("<agent-report>done</agent-report>"),
            TItem::Schedule("<schedule>tick</schedule>"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
        ];
        assert_eq!(
            live_ask_index(&history),
            Some(0),
            "none of the three machinery writers is the operator"
        );
        assert_eq!(
            live_ask_run(&history),
            vec![(0, true)],
            "only the brief is carried — delivered, a tool round stands behind it"
        );
    }

    /// #962 v4 item 3, the belt and braces: a row whose two encodings of one fact **disagree** —
    /// `is_meta: true` while its origin claims `Operator` — is refused even though the origin alone
    /// says it is the ask.
    ///
    /// This is not hypothetical: `peek_queued_prompts` defaulted its bucket tuple instead of storing
    /// the prompt's own class, so a due schedule went out exactly this way and took the seat from
    /// the brief (#966 CI, `a_400_schedule_prompt_is_meta_and_never_the_live_ask`). The fix is in the
    /// writer, and this is the second, independent term that means neither encoding can seat
    /// machinery alone.
    #[test]
    fn a_row_that_claims_the_operator_but_is_meta_is_refused() {
        let history = vec![
            TItem::UserText("the brief"),
            TItem::ContradictoryUserText("[schedule every 420m] refactor the parser"),
        ];
        assert_eq!(
            live_ask_index(&history),
            Some(0),
            "`is_meta: true` refutes the claimed `Operator` origin, so the brief keeps the seat"
        );
        assert_eq!(
            live_ask_run(&history),
            vec![(0, false)],
            "only the brief is carried — PLAIN, because the contradicting row is another operator \
             row and no request has gone out yet: an operator row says nothing about delivery"
        );

        // Neither term alone is the rule: drop the contradiction and it IS the ask.
        let coherent = vec![
            TItem::UserText("the brief"),
            TItem::UserText("[schedule every 420m] refactor the parser"),
        ];
        assert_eq!(
            live_ask_index(&coherent),
            Some(1),
            "a non-meta operator row still wins on its own"
        );
    }

    /// Item 2: several operator messages in ONE running turn are all carried, newest last — a
    /// brief, then a correction. Pinning only the newest is what lost the task the brief named.
    #[test]
    fn a_brief_and_a_correction_in_one_turn_are_both_carried_newest_last() {
        let history = vec![
            TItem::UserText("the brief"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
            TItem::UserText("the correction"),
            TItem::ToolUse("r1"),
            TItem::ToolResult("r1", "r1"),
        ];
        assert_eq!(
            live_ask_run(&history),
            vec![(0, true), (3, true)],
            "both operator rows of the turn, in document order — both delivered, because a tool \
             round stands behind each of them"
        );
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 2,
                tail_token_cap: 3,
            },
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        // Both were delivered, so each comes back under its own frame: the pair is frame, ask,
        // frame, ask — the brief first and the newest last.
        let texts: Vec<&TItem> = tail
            .iter()
            .filter(
                |m| matches!(m, TItem::UserText(t) if *t == "the brief" || *t == "the correction"),
            )
            .collect();
        assert_eq!(
            texts,
            vec![
                &TItem::UserText("the brief"),
                &TItem::UserText("the correction")
            ],
            "both are pinned, the brief first and the newest last"
        );
        assert_eq!(
            tail.last(),
            Some(&TItem::ToolResult("r1", "r1")),
            "the round in flight still closes the tail"
        );
    }

    /// #962 v3 HIGH 1: the dedup must keep the pin's own predicate, results included.
    ///
    /// The queued seam appends the operator's mid-turn message to the **newest user row**, which in
    /// a tool loop is a results-bearing round. Re-issuing the same word ("continue", "go on") then
    /// matched that round and the unpredicated `retain` deleted it — results and all — leaving the
    /// `tool_use` above unanswered, the very #417 pair the pin exists to protect. A results-bearing
    /// row is never re-inserted (it stays where it is), so it must not be removed either.
    #[test]
    fn a_results_bearing_row_with_the_same_text_survives_the_dedup() {
        let history = vec![
            TItem::UserText("continue"),
            TItem::ToolUse("r0"),
            TItem::RoundWithText("r0", "continue"),
            TItem::ToolUse("r1"),
            TItem::ToolResult("r1", "r1"),
        ];
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 2,
                tail_token_cap: 3,
            },
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        assert!(
            tail.iter()
                .any(|m| matches!(m, TItem::RoundWithText(_, t) if *t == "continue")),
            "the results-bearing round was deleted by the dedup: {tail:?}"
        );
        for id in tail.iter().flat_map(TItem::tool_use_ids) {
            assert!(
                tail.iter().any(|m| m.tool_result_ids().contains(&id)),
                "`{id}` is left dangling: {tail:?}"
            );
        }
    }

    /// #962 v3 HIGH 2: the pin is **bounded** to the run, not the whole of it at full length.
    ///
    /// The run is re-inserted after `trim_tail_to_cap` has already run, so re-inserting every row
    /// whole put back exactly what the trim had evicted, on every request of the turn — twenty
    /// pasted messages were a second fold budget per round. The bound: the first and newest rows are
    /// always whole, and every row that cannot be promoted stays as **one line** (its first
    /// [`PIN_CUT_CHARS`] characters and the mark). Nothing vanishes, nothing is carried whole
    /// twice.
    #[test]
    fn the_pinned_run_is_bounded_to_one_line_per_row() {
        let long: &'static str = Box::leak("x".repeat(1_000).into_boxed_str());
        let history: Vec<TItem> = (0..8)
            .flat_map(|_| {
                [
                    TItem::UserText(long),
                    TItem::ToolUse("r"),
                    TItem::ToolResult("r", "r"),
                ]
            })
            .collect();
        // Measured in CHARACTERS, not items: the bound is a size bound, and `unit_estimate` would
        // let eight 1000-char rows count as eight tokens and never trigger a cut.
        let chars_of = |m: &TItem| m.user_text().chars().count();
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 4,
                tail_token_cap: 2_000,
            },
            chars_of,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        // #962: a row the pin cut is a `Cut` wrapper now, so the run's rows are told by that (or by
        // being a whole `UserText`), never by the variant alone.
        let pinned: Vec<&TItem> = tail
            .iter()
            .filter(|m| matches!(m, TItem::UserText(_)) || m.cut_from().is_some())
            .collect();
        assert_eq!(pinned.len(), 8, "no row of the run vanishes: {tail:?}");
        // fs38: the bound covers the rows the pin PUTS IN. A row the transcript still carries is
        // left exactly as it is and is not charged to the bound — that is the point of the rule, the
        // request must not grow again by what it already held. So the rows still in the tail (whole,
        // 1 000 characters) are told from the ones the pin had to put back (one line, with the mark)
        // by their own length.
        for row in &pinned {
            let chars = row.user_text().chars().count();
            assert!(
                chars == 1_000
                    || (chars <= PIN_CUT_CHARS + 40 && row.user_text().contains("… (cut,")),
                "a row the pin puts in is one line, a row already carried is left alone: \
                 {chars} chars, {row:?}"
            );
        }
        // The END of the run is the live instruction and is never the row that ends up cut.
        let live = pinned.last().expect("eight rows");
        assert_eq!(
            live.user_text().chars().count(),
            1_000,
            "the live row is carried whole: {live:?}"
        );
    }

    /// #962 fs37 point 3: the bound is in TOKENS, and it holds even when both seats that must stay
    /// whole are far larger than it.
    ///
    /// The first and the newest row are each 40 000 tokens against a bound of 4 000 (half of an
    /// 8 000 cap). The old code cut the EXCESS — a token count — off the character LENGTH, about
    /// four times too little, and its `PIN_CUT_CHARS` floor could stand above the row's own length.
    /// Each seat is now cut until its own ESTIMATE has fallen by the excess, and the run ends
    /// within the bound.
    #[test]
    fn a_run_of_huge_rows_is_cut_until_it_fits_the_bound_in_tokens() {
        // 160 000 characters at 4 characters a token is the 40 000-token row the order names.
        let huge: &'static str = Box::leak("y".repeat(160_000).into_boxed_str());
        // Only a tool round between the two operator rows: a resting `AssistantText` would be the
        // turn boundary and the first row would belong to an earlier turn (one seat, not two).
        let history = vec![
            TItem::UserText(huge),
            TItem::ToolUse("r"),
            TItem::ToolResult("r", "r"),
            TItem::UserText(huge),
        ];
        let tokens = |m: &TItem| m.user_text().chars().count() / 4;
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 2,
                tail_token_cap: 8_000,
            },
            tokens,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        // #962: the released first row comes back as a `Cut` wrapper, the whole newest row does not,
        // so the run's rows are told by either shape — never by the variant alone.
        let pinned: Vec<&TItem> = tail
            .iter()
            .filter(|m| matches!(m, TItem::UserText(_)) || m.cut_from().is_some())
            .collect();
        assert_eq!(
            pinned.len(),
            2,
            "both operator rows are still carried: {tail:?}"
        );
        // fs38: the NEWEST row is still in the tail, so it keeps whatever length it had and is no
        // longer charged to the bound. The FIRST row was released by the cut, so it is the pin's own
        // charge and must come back within half the cap — that is what `bounded_run` bounds now.
        let live = pinned.last().expect("two rows");
        assert_eq!(
            live.user_text().chars().count(),
            160_000,
            "the live row is carried whole"
        );
        let released = pinned[0];
        let spent = tokens(released);
        assert!(
            spent <= 4_000,
            "a row the pin puts back must be within half the cap, got {spent} tokens: {tail:?}"
        );
        // …and the floor kept it a readable line rather than nothing at all.
        assert!(
            released.user_text().chars().count() >= PIN_CUT_CHARS,
            "a cut seat keeps at least the floor: {} chars",
            released.user_text().chars().count()
        );
    }

    /// Item 3 control: a FINISHED turn's ask is not the running turn's, and is not pinned again.
    /// The lead came to rest (`AssistantText`, no tool call), so the walk stops there.
    #[test]
    fn an_ask_of_a_finished_turn_is_not_pinned_again() {
        let history = vec![
            TItem::UserText("the finished ask"),
            TItem::AssistantText("the finished answer"),
            TItem::UserText("the new ask"),
            TItem::ToolUse("r0"),
            TItem::ToolResult("r0", "r0"),
        ];
        assert_eq!(live_ask_index(&history), Some(2), "the newest ask");
        assert_eq!(
            live_ask_run(&history),
            vec![(2, true)],
            "the boundary is the assistant row: the finished ask stays out; the new ask is \
             delivered, a tool round stands behind it"
        );
        let mut cache = FoldCache::default();
        let tail = expect_folded(fold_history(
            &main_thread(),
            &history,
            1_000_000,
            FoldLimits {
                budget: 1,
                tail_count: 2,
                tail_token_cap: 3,
            },
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ));
        assert_eq!(
            tail.first(),
            Some(&TItem::UserText("the new ask")),
            "only the running turn's ask leads"
        );
        assert_eq!(
            tail.iter()
                .filter(|m| **m == TItem::UserText("the finished ask"))
                .count(),
            0,
            "the finished ask is not re-seated"
        );
    }

    #[test]
    fn fold_reinserts_the_live_ask_when_the_cut_folds_it() {
        const READS: [&str; 12] = [
            "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11",
        ];
        let mut history = vec![
            TItem::UserText("an earlier ask"),
            TItem::AssistantText("an earlier answer"),
            TItem::UserText("the live ask"),
        ];
        for id in READS {
            history.push(TItem::ToolUse(id));
            history.push(TItem::ToolResult(id, id));
        }
        // Precondition, unchanged by #337: the cut lands on a round boundary and the opened turn
        // moves into `older`. A fix that moved this floor would starve the fold.
        let (older, tail) = split_tail_safe(&history, 4);
        assert_eq!(
            tail.as_slice(),
            &[
                TItem::ToolUse("r10"),
                TItem::ToolResult("r10", "r10"),
                TItem::ToolUse("r11"),
                TItem::ToolResult("r11", "r11"),
            ],
            "the cut lands on a round boundary; the pair in flight is whole"
        );
        assert!(
            older.contains(&TItem::UserText("the live ask")),
            "the settled rounds of the turn fold — the pin is a re-insertion, not a floor on the cut"
        );
        // ...and the fold the agent performs puts the ask back, first and once.
        let mut cache = FoldCache::default();
        match fold_history(
            &main_thread(),
            &history,
            1_000_000,
            limits(1, 4),
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ) {
            FoldOutcome::Folded { tail, .. } => {
                assert_eq!(
                    tail.first(),
                    Some(&TItem::UserText("the live ask")),
                    "the live ask must lead the folded tail, above the recalled block"
                );
                assert_eq!(
                    tail.iter()
                        .filter(|m| **m == TItem::UserText("the live ask"))
                        .count(),
                    1,
                    "exactly one copy of the ask in the folded tail"
                );
                assert_eq!(
                    tail.last(),
                    Some(&TItem::ToolResult("r11", "r11")),
                    "the round in flight still closes the tail"
                );
            }
            other => panic!("expected a fold, got {other:?}"),
        }
        // The other side of the same rule: a cut that leaves the ask IN the tail must not duplicate
        // it. `tail_count` 25 cuts at index 2 — `older` is the two earlier turns, and the ask is the
        // tail's own first item.
        let mut cache = FoldCache::default();
        match fold_history(
            &main_thread(),
            &history,
            1_000_000,
            limits(1, 25),
            unit_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ) {
            FoldOutcome::Folded { tail, .. } => {
                assert_eq!(
                    tail.iter()
                        .filter(|m| **m == TItem::UserText("the live ask"))
                        .count(),
                    1,
                    "a cut that already kept the ask must not add a second copy"
                );
            }
            other => panic!("expected a fold, got {other:?}"),
        }
    }

    /// #333: the protected floor is the newest assistant item — an injected meta turn (a folded
    /// report, or a #332 steering note) sits *after* it and must not move that floor.
    ///
    /// #337 keeps this floor where it is **on purpose** and names the second predicate instead: the
    /// ask is protected by re-insertion at the fold seam ([`fold_history`]), not by pulling this
    /// floor down to it. Pulling it down would put the whole opened turn after the cut, `older`
    /// would be empty on a long first turn, and the fold would stop engaging — starving exactly the
    /// workload it exists for. The two indices are asserted side by side so a later change cannot
    /// quietly conflate them.
    #[test]
    fn live_step_start_names_the_newest_request() {
        let h = [
            TItem::UserText("the ask"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
            TItem::MetaUserText("a folded report"),
        ];
        assert_eq!(live_step_start(&h), Some(1));
        assert_eq!(
            live_ask_index(&h),
            Some(0),
            "the live ask is named by its own predicate, not by the in-flight floor"
        );
        let only_tool_traffic = [TItem::ToolUse("t1"), TItem::ToolResult("t1", "t1")];
        assert_eq!(live_step_start(&only_tool_traffic), Some(0));
        assert_eq!(live_ask_index(&only_tool_traffic), None);
        let no_request_yet = [TItem::UserText("a"), TItem::UserText("b")];
        assert_eq!(live_step_start(&no_request_yet), None);
        assert_eq!(live_ask_index(&no_request_yet), Some(1), "the newest ask");
    }

    #[test]
    fn last_user_text_skips_textless_user_turns() {
        let h = [
            TItem::UserText("the intent"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
        ];
        assert_eq!(last_user_text(&h), "the intent");
        let no_text = [TItem::AssistantText("x"), TItem::ToolResult("t1", "t1")];
        assert_eq!(last_user_text(&no_text), "");
        let multiple = [TItem::UserText("old"), TItem::UserText("new")];
        assert_eq!(last_user_text(&multiple), "new", "the most recent wins");
    }

    #[test]
    fn split_tail_safe_moves_a_cut_landing_between_tool_use_and_result() {
        let h = [
            TItem::AssistantText("a0"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
            TItem::AssistantText("a3"),
            TItem::ToolUse("t2"),
            TItem::ToolResult("t2", "t2"),
        ];
        // The naive count cut (keep 4) lands at index 2: the tail would start on the `t1` result,
        // orphaned from its `t1` use in `older`.
        let (older, tail) = split_tail_safe(&h, 4);
        assert_eq!(
            tail[0],
            TItem::ToolUse("t1"),
            "the cut moved left so the tool_use joins its tool_result in the tail"
        );
        assert_eq!(older, vec![TItem::AssistantText("a0")]);
        // Every tool_result in the tail has its tool_use in the tail.
        let use_ids: Vec<&str> = tail.iter().flat_map(|m| m.tool_use_ids()).collect();
        for r in tail.iter().flat_map(|m| m.tool_result_ids()) {
            assert!(use_ids.contains(&r), "orphaned tool_result {r}");
        }
    }

    #[test]
    fn split_tail_safe_retains_the_final_user_turn() {
        let h = [
            TItem::AssistantText("old1"),
            TItem::AssistantText("old2"),
            TItem::AssistantText("old3"),
            TItem::UserText("the request"),
            TItem::AssistantText("working"),
            TItem::AssistantText("working2"),
        ];
        // keep 2 → the naive cut at index 4 would evict the final user turn ("the request" at
        // index 3).
        let (older, tail) = split_tail_safe(&h, 2);
        assert!(
            tail.contains(&TItem::UserText("the request")),
            "the final user turn must stay in the tail"
        );
        assert!(!older.contains(&TItem::UserText("the request")));
        assert_eq!(tail[0], TItem::UserText("the request"));
    }

    #[test]
    fn resolve_cue_prefers_fresh_user_text_then_the_cache() {
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let h1 = [
            TItem::UserText("hello"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
        ];
        assert_eq!(resolve_cue(&h1, &thread, &mut cache), "hello");
        assert_eq!(
            cache.cue(&thread),
            Some("hello"),
            "fresh cue refreshes the cache"
        );
        // After a fold the tail is pure tool traffic: no text-bearing user turn remains.
        let h2 = [
            TItem::AssistantText("attachment-prefix"),
            TItem::ToolUse("t9"),
            TItem::ToolResult("t9", "t9"),
        ];
        assert_eq!(last_user_text(&h2), "");
        assert_eq!(
            resolve_cue(&h2, &thread, &mut cache),
            "hello",
            "falls back to the per-thread cue cache"
        );
    }

    /// #337: on the live path the cue is the ask, so the cache fallback is a **restore** path, not
    /// the path that answers a turn. A stale cached cue from an earlier turn must never win over a
    /// text-bearing ask that is present in the history. (Fail-capable: making `resolve_cue` prefer
    /// the cache would return the "older" text here.)
    #[test]
    fn the_live_ask_wins_over_a_stale_cached_cue() {
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        assert!(cache.set_cue(&thread, "an older ask from the cache"));
        let h = [
            TItem::UserText("the live ask"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
        ];
        assert_eq!(resolve_cue(&h, &thread, &mut cache), "the live ask");
        assert_eq!(
            cache.cue(&thread),
            Some("the live ask"),
            "the fresh cue replaces the stale one"
        );
    }

    #[test]
    fn fold_twice_keeps_the_cue_alive_zero_failopen() {
        // The exact sequence from the issue: FOLD, then the tail has no text → the fold must NOT
        // fail open, because resolve_cue falls back to the cache. Before the fix: FOLD, FOLD, then
        // 10x FAILOPEN no-cue.
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let budget = DEFAULT_BUDGET;

        // One earlier turn gives the fold something to replace; the newest ROUND stays whole
        // (#333). The turn's ask is re-inserted by #337, but the second fold below is a synthetic
        // tool-only history on purpose — that is the restore/no-cue shape the cache must survive.
        let h1 = [
            TItem::UserText("an earlier ask"),
            TItem::AssistantText("an earlier answer"),
            TItem::UserText("build the thing"),
            TItem::AssistantText("ok"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
            TItem::AssistantText("more"),
            TItem::ToolUse("t2"),
            TItem::ToolResult("t2", "t2"),
        ];
        let prefix1 = TItem::AssistantText("attachment-1");
        let out1 = fold_history(
            &thread,
            &h1,
            budget + 1,
            limits(budget, 2),
            unit_estimate,
            Some(prefix1.clone()),
            &mut cache,
        );
        let (folded_prefix, _folded_tail) = match out1 {
            FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail),
            other => panic!("first fold should fold, got {other:?}"),
        };
        assert_eq!(folded_prefix, prefix1);
        assert_eq!(cache.folds(&thread), 1, "#225 numbers the FOLD line");

        // A synthetic tool-only history (a restored transcript whose turn text is gone) — the
        // no-cue shape the cache fallback must survive. It is deliberately NOT what
        // `fold_history` emits: since #337 a folded request always carries its ask, so the cache
        // arm is reachable only from this restore shape, never as the path that answers a turn.
        let mut h2 = vec![folded_prefix.clone()];
        h2.push(TItem::ToolUse("t9"));
        h2.push(TItem::ToolResult("t9", "t9"));
        assert_eq!(
            last_user_text(&h2),
            "",
            "reproduces the no-cue precondition"
        );

        let prefix2 = TItem::AssistantText("attachment-2");
        let out2 = fold_history(
            &thread,
            &h2,
            budget + 1,
            limits(budget, 2),
            unit_estimate,
            Some(prefix2),
            &mut cache,
        );
        match out2 {
            FoldOutcome::Folded { prefix, .. } => {
                assert_eq!(
                    prefix, prefix1,
                    "the stable prefix is reused VERBATIM between folds (cache-hot), ignoring the freshly built one"
                );
            }
            other => panic!("second fold must not fail open, got {other:?}"),
        }
    }

    /// #201 stable-prefix seam — the fail-capable witness that replaced the tautological
    /// `assert_eq!` in `jack-core`'s `shape_request`. A second fold must return the **cached**
    /// prefix byte-for-byte and ignore the freshly built attachment; `fold_history` sets the cache
    /// before returning on the build arm, so an equality check at the caller can never fire.
    ///
    /// **Perturbation that makes this red:** in `fold_history`, change the `Some(p) => p` arm to
    /// prefer the passed `prefix` (a plausible "a re-fold rebuilds the attachment" regression).
    /// `emitted2` then equals `ATTACHMENT-FRESH` and the first assert fails. No production code
    /// change is needed to make it red — that is the difference from the assert it replaces.
    #[test]
    fn stable_prefix_witness_reds_when_the_fresh_attachment_wins() {
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let budget = DEFAULT_BUDGET;
        // A prior turn supplies `older`; the live turn is never split (#333), so it stays verbatim
        // in the tail.
        let h1 = [
            TItem::UserText("an earlier ask"),
            TItem::AssistantText("an earlier answer"),
            TItem::UserText("build the thing"),
            TItem::AssistantText("ok"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
            TItem::AssistantText("more"),
            TItem::ToolUse("t2"),
            TItem::ToolResult("t2", "t2"),
        ];
        let cached = TItem::AssistantText("ATTACHMENT-CACHED");
        let out1 = fold_history(
            &thread,
            &h1,
            budget + 1,
            limits(budget, 2),
            unit_estimate,
            Some(cached.clone()),
            &mut cache,
        );
        let (emitted1, tail) = match out1 {
            FoldOutcome::Folded { prefix, tail, .. } => (prefix, tail),
            other => panic!("first fold should fold, got {other:?}"),
        };
        assert_eq!(emitted1, cached);

        // The next request sees [prefix, ...tail] plus new tool traffic (no text-bearing user
        // turn), and a freshly built attachment is passed in. It must not reach the wire.
        let mut h2 = vec![emitted1.clone()];
        h2.extend(tail.iter().cloned());
        h2.push(TItem::ToolUse("t9"));
        h2.push(TItem::ToolResult("t9", "t9"));
        let fresh = TItem::AssistantText("ATTACHMENT-FRESH");
        let out2 = fold_history(
            &thread,
            &h2,
            budget + 1,
            limits(budget, 2),
            unit_estimate,
            Some(fresh.clone()),
            &mut cache,
        );
        let emitted2 = match out2 {
            FoldOutcome::Folded { prefix, .. } => prefix,
            other => panic!("second fold must reuse the cached prefix, got {other:?}"),
        };
        assert_eq!(
            emitted2, cached,
            "the cached prefix must be emitted verbatim; a freshly built attachment must never win"
        );
        assert_eq!(
            cache.stable_prefix(&thread),
            Some(&cached),
            "the cache still holds its own bytes"
        );
        assert_ne!(emitted2, fresh, "sanity: the two attachments are distinct");
        eprintln!("WITNESS #201 stable-prefix cached-bytes=reused fresh-attachment=ignored");
    }

    #[test]
    fn tail_token_cap_trims_the_oldest_items_and_keeps_the_final_user_turn() {
        // Six one-token items, cap four: the two oldest move into `older` and the newest user turn
        // survives. (#220's CAP = 8000 — the count ceiling alone cannot enforce it.)
        let mut tail = vec![
            TItem::AssistantText("a"),
            TItem::AssistantText("b"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
            TItem::AssistantText("c"),
            TItem::UserText("the ask"),
        ];
        let trimmed = trim_tail_to_cap(&mut tail, 4, unit_estimate);
        assert_eq!(trimmed, 2, "two oldest items are evicted to `older`");
        assert_eq!(tail.last(), Some(&TItem::UserText("the ask")));
        assert_eq!(tail.len(), 4);
    }

    #[test]
    fn tail_token_cap_never_orphans_a_tool_result() {
        // A SETTLED pair — one a newer `tool_use` has followed — is evicted TOGETHER: the pair
        // leaves as one unit and no `tool_result` is ever left behind without the `tool_use`
        // that produced it. Rounds inside the read window stay (#339); the ones pushed out leave.
        let mut tail = vec![TItem::UserText("the ask")];
        for id in ["t0", "t1", "t2", "t3", "t4", "t5"] {
            tail.push(TItem::ToolUse(id));
            tail.push(TItem::ToolResult(id, id));
        }
        tail.push(TItem::UserText("a later ask"));
        let trimmed = trim_tail_to_cap(&mut tail, 2, unit_estimate);
        assert_eq!(
            trimmed, 3,
            "the oldest text item and the settled pair leave whole"
        );
        assert_eq!(tail.first(), Some(&TItem::ToolUse("t1")));
        assert!(
            tail.iter().any(|m| m.tool_result_ids().contains(&"t1")),
            "a surviving `tool_use` keeps its result"
        );
        assert!(!tail.iter().any(|m| m.tool_result_ids().contains(&"t0")));
        // #333: the newest pair is the step in flight — the result the model has not acted on yet.
        // The cap may not evict it even when it alone exceeds the cap: re-reading the file costs a
        // whole round, more than the overflow does.
        let mut in_flight = vec![
            TItem::ToolUse("t3"),
            TItem::ToolResult("t3", "t3"),
            TItem::UserText("the ask"),
        ];
        assert_eq!(
            trim_tail_to_cap(&mut in_flight, 1, unit_estimate),
            0,
            "the round in flight outranks the cap"
        );
        assert_eq!(in_flight.len(), 3, "and it is kept intact");
        // The floor wins over the cap: a pair that IS the whole tail is never consumed down to
        // nothing, so the final item always survives even when it is the result.
        let mut pair = vec![TItem::ToolUse("t2"), TItem::ToolResult("t2", "t2")];
        assert_eq!(
            trim_tail_to_cap(&mut pair, 1, unit_estimate),
            0,
            "dropping the pair would leave no tail at all"
        );
        // #337 — inverts the rationale this test used to carry ("keeping one large read verbatim is
        // always cheaper than dropping it"): the cap may keep a 40k-token read, but it must not
        // cost the two-line ask that says what to do with it. The fold now keeps BOTH — the ask at
        // the head of the tail, the in-flight read at the end — and the ask is outside the cap, not
        // overflow the cap is failing to trim.
        let history = vec![
            TItem::UserText("the two-line ask"),
            TItem::AssistantText("working"),
            TItem::ToolUse("big"),
            TItem::ToolResult("big", "big"),
        ];
        let big_estimate = |m: &TItem| match m {
            TItem::ToolResult(_, _) => 40_000,
            _ => 1,
        };
        let field_limits = FoldLimits {
            budget: 1,
            tail_count: 2,
            tail_token_cap: 8_000,
        };
        let mut cache = FoldCache::default();
        match fold_history(
            &main_thread(),
            &history,
            1_000_000,
            field_limits,
            big_estimate,
            Some(TItem::AssistantText("recall")),
            &mut cache,
        ) {
            FoldOutcome::Folded { tail, .. } => {
                assert_eq!(
                    tail.first(),
                    Some(&TItem::UserText("the two-line ask")),
                    "the ask survives the cap that keeps the read"
                );
                assert!(
                    tail.contains(&TItem::ToolResult("big", "big")),
                    "the in-flight read stays verbatim"
                );
            }
            other => panic!("expected a fold, got {other:?}"),
        }
        assert_eq!(pair.len(), 2);
        // A cap of zero disables the trim entirely.
        let mut all = vec![TItem::UserText("x"), TItem::UserText("y")];
        assert_eq!(trim_tail_to_cap(&mut all, 0, unit_estimate), 0);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn a_meta_turn_is_never_the_cue() {
        // Ledger #228 row a93727b: Jack's own meta feedback (a folded report or reminder) is not
        // the user's ask, so it must not become the recall cue.
        let h = [
            TItem::UserText("the real ask"),
            TItem::MetaUserText("A background teammate finished: the bug is on line 7."),
        ];
        assert_eq!(last_user_text(&h), "the real ask");
        // With no real user text left, the cue is empty — the meta turn is not a substitute.
        let only_meta = [TItem::MetaUserText("reminder: keep going")];
        assert_eq!(last_user_text(&only_meta), "");
    }

    #[test]
    fn fold_is_byte_identical_below_budget() {
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let h = [TItem::UserText("hi"), TItem::AssistantText("hello")];
        let out = fold_history(
            &thread,
            &h,
            DEFAULT_BUDGET,
            limits(DEFAULT_BUDGET, 2),
            unit_estimate,
            None,
            &mut cache,
        );
        assert_eq!(out, FoldOutcome::Unchanged(h.to_vec()));
    }

    #[test]
    fn fold_keeps_full_history_when_recall_is_empty_invariant_3() {
        let thread = main_thread();
        let mut cache: FoldCache<TItem> = FoldCache::new();
        // `older` is non-empty here (the assistant text is evictable); the cue resolves.
        let h = [TItem::AssistantText("a"), TItem::UserText("hi")];
        // Above budget and cue resolvable, but NO attachment to replace `older` with.
        let out = fold_history(
            &thread,
            &h,
            DEFAULT_BUDGET + 1,
            limits(DEFAULT_BUDGET, 1),
            unit_estimate,
            None,
            &mut cache,
        );
        assert_eq!(out, FoldOutcome::Unchanged(h.to_vec()));
    }

    #[test]
    fn fold_folds_a_non_main_thread_under_its_own_key() {
        let sub = ThreadKey::sub_agent("sess-1", "agent-7");
        assert!(!sub.is_main());
        let mut cache: FoldCache<TItem> = FoldCache::new();
        let h = [
            TItem::UserText("hi"),
            TItem::AssistantText("hello"),
            TItem::ToolUse("t1"),
            TItem::ToolResult("t1", "t1"),
        ];
        let out = fold_history(
            &sub,
            &h,
            DEFAULT_BUDGET + 1,
            limits(DEFAULT_BUDGET, 1),
            unit_estimate,
            Some(TItem::AssistantText("attach")),
            &mut cache,
        );
        // #346: the sub-agent thread folds, exactly as the lead would on the same history —
        // `older` replaced by the attachment, the in-flight step kept whole, the ask pinned.
        assert_eq!(
            out,
            FoldOutcome::Folded {
                prefix: TItem::AssistantText("attach"),
                tail: vec![
                    TItem::UserText("hi"),
                    TItem::ToolUse("t1"),
                    TItem::ToolResult("t1", "t1"),
                ],
                deduped: 0,
            }
        );
        // The caches were written — under the SUB key, and nowhere else.
        assert_eq!(
            cache.stable_prefix(&sub),
            Some(&TItem::AssistantText("attach"))
        );
        assert_eq!(cache.folds(&sub), 1);
        assert!(cache.stable_prefix(&main_thread()).is_none());
        assert_eq!(cache.folds(&main_thread()), 0);
    }

    #[test]
    fn fold_cache_namespaces_a_non_main_thread() {
        let main = main_thread();
        let sub = ThreadKey::sub_agent("sess-1", "agent-7");
        let mut cache: FoldCache<TItem> = FoldCache::new();
        assert!(cache.set_stable_prefix(&main, TItem::AssistantText("m")));
        assert!(cache.set_cue(&main, "m-cue"));
        assert!(
            cache.set_stable_prefix(&sub, TItem::AssistantText("s")),
            "a sub-agent write is accepted, namespaced under its own key"
        );
        assert!(cache.set_cue(&sub, "s-cue"));
        // Each thread reads its own entry, never the other's.
        assert_eq!(cache.stable_prefix(&sub), Some(&TItem::AssistantText("s")));
        assert_eq!(cache.cue(&sub), Some("s-cue"));
        assert_eq!(cache.stable_prefix(&main), Some(&TItem::AssistantText("m")));
        assert_eq!(cache.cue(&main), Some("m-cue"));
        // Clearing the sub-agent's entries leaves the main thread's untouched.
        cache.clear(&sub);
        assert!(cache.stable_prefix(&sub).is_none());
        assert_eq!(cache.stable_prefix(&main), Some(&TItem::AssistantText("m")));
    }

    #[test]
    fn thread_key_carries_the_agent_id_and_shares_the_session_id() {
        let main = main_thread();
        let a = ThreadKey::sub_agent("sess-1", "agent-a");
        let b = ThreadKey::sub_agent("sess-1", "agent-b");
        assert_ne!(main, a);
        assert_ne!(a, b, "two sub-agents of one session are distinct threads");
        assert_eq!(a.session_id(), "sess-1");
        assert_eq!(a.agent_id(), Some("agent-a"));
        assert_eq!(main.session_id(), "sess-1");
        assert_eq!(main.agent_id(), None);
    }

    #[cfg(feature = "provider-msg")]
    mod provider_msg {
        use super::*;
        use jack_provider::{ContentBlock, Message, Origin, Role};

        fn user_text(text: &str) -> Message {
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: text.into() }],
                is_meta: false,
                origin: Origin::Legacy,
            }
        }
        fn assistant_tool_use(id: &str) -> Message {
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "Bash".into(),
                    input: serde_json::json!({}),
                }],
                is_meta: false,
                origin: Origin::Legacy,
            }
        }
        fn user_tool_result(id: &str) -> Message {
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: serde_json::json!("ok"),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            }
        }

        #[test]
        fn real_message_adapts_to_history_item() {
            let u = user_text("hi there");
            assert!(u.is_user_turn());
            assert_eq!(u.user_text(), "hi there");
            assert!(!u.is_tool_use() && !u.is_tool_result());

            let t = assistant_tool_use("t1");
            assert!(!t.is_user_turn());
            assert_eq!(t.tool_use_ids(), vec!["t1"]);

            let r = user_tool_result("t1");
            assert!(r.is_user_turn());
            assert_eq!(r.user_text(), "");
            assert_eq!(r.tool_result_ids(), vec!["t1"]);
        }

        #[test]
        fn split_tail_safe_is_exact_on_real_messages() {
            let h = vec![
                user_text("intent"),
                assistant_tool_use("t1"),
                user_tool_result("t1"),
                assistant_tool_use("t2"),
                user_tool_result("t2"),
            ];
            // keep 3 → the naive cut at index 2 starts the tail on the `t1` result; the cut moves
            // left so the `t1` use joins it.
            let (older, tail) = split_tail_safe(&h, 3);
            assert_eq!(older, vec![user_text("intent")]);
            assert_eq!(tail[0], assistant_tool_use("t1"));
            let tail_uses: Vec<&str> = tail.iter().flat_map(|m| m.tool_use_ids()).collect();
            for r in tail.iter().flat_map(|m| m.tool_result_ids()) {
                assert!(tail_uses.contains(&r), "orphaned tool_result {r}");
            }
        }

        // ---- #962: the operator's own words are the ask, whatever the machinery around them ----

        fn row(text: &str, origin: Origin) -> Message {
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: text.into() }],
                is_meta: false,
                origin,
            }
        }
        fn lead_said(text: &str) -> Message {
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: text.into() }],
                is_meta: false,
                origin: Origin::Legacy,
            }
        }
        /// #962 M3: an assistant row carrying neither text nor a call — the lead had come to rest,
        /// yet there is nothing to read on the row itself.
        fn row_empty_assistant() -> Message {
            Message {
                role: Role::Assistant,
                content: vec![],
                is_meta: false,
                origin: Origin::Legacy,
            }
        }
        fn est(_: &Message) -> usize {
            1
        }
        /// One turn of the shape #962 measured: the brief, then a wall of machinery, then traffic —
        /// folded hard enough that the cut really moves. A prefix is supplied: without one
        /// `fold_history` hits INVARIANT 3 and hands back the history unchanged.
        fn fold_with(h: &[Message], budget: usize) -> FoldOutcome<Message> {
            let mut cache: FoldCache<Message> = FoldCache::default();
            fold_history(
                &main_thread(),
                h,
                budget * 100,
                limits(budget, 2),
                est,
                Some(row("[memory] recalled", Origin::Legacy)),
                &mut cache,
            )
        }
        fn tail_of(out: FoldOutcome<Message>) -> Vec<Message> {
            match out {
                FoldOutcome::Folded { tail, .. } => tail,
                other => panic!("expected a fold, got {other:?}"),
            }
        }
        /// How many `ASK_RESENT_FRAME` rows the tail carries: one per ask re-delivered, so a second
        /// frame is a second "not a new message" claim about a message the model may never have seen.
        fn frames_in(tail: &[Message]) -> usize {
            tail.iter()
                .filter(|m| m.user_text() == ASK_RESENT_FRAME)
                .count()
        }
        /// How many rows carry `text` — the multiset count a duplicate would break.
        fn copies_in(tail: &[Message], text: &str) -> usize {
            tail.iter().filter(|m| m.user_text() == text).count()
        }
        /// An operator brief riding the round's `tool_result` row — how a queued prompt arrives
        /// (#417): the text is appended to the last round's results, and the row is recorded as the
        /// operator's own (`is_operator_written`) so it can still be the ask.
        fn ask_riding_a_result(id: &str, text: &str) -> Message {
            let mut m = user_tool_result(id);
            m.content.push(ContentBlock::Text { text: text.into() });
            m.origin = Origin::Operator;
            m
        }

        // ---- #962 (this pass): delivery is ANY row behind showing a request went out ----

        /// The rule the brief fixes, at the seam: a brief, a round, a correction, a round — both
        /// asks were delivered, so both are put back framed.
        ///
        /// **RED on 12655d13a**, where `newest.1 = single && newest.1` made the newest ask of a run
        /// of two plain for ever. This is the shape nearly every brief of the supervisor's arrives
        /// in: the correction is typed mid-turn, so t1 stands behind it, and the trim then repeats a
        /// message the model has already read as if it were brand new.
        #[test]
        fn a_correction_a_round_answered_is_framed_too() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                assistant_tool_use("t0"),
                user_tool_result("t0"),
                row("THE CORRECTION", Origin::Operator),
                assistant_tool_use("t1"),
                user_tool_result("t1"),
            ];
            for i in 0..12 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&h),
                vec![(0, true), (3, true)],
                "both delivered: a round stands behind each"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert_eq!(frames_in(&tail), 2, "one frame each, never two");
            assert_eq!(
                copies_in(&tail, "THE BRIEF"),
                1,
                "the brief, once, under its frame"
            );
            assert_eq!(
                copies_in(&tail, "THE CORRECTION"),
                1,
                "the correction, once, under its frame"
            );
            for text in ["THE BRIEF", "THE CORRECTION"] {
                let at = tail
                    .iter()
                    .position(|m| m.user_text() == text)
                    .expect("the ask is back");
                assert_eq!(
                    tail[at - 1].user_text(),
                    ASK_RESENT_FRAME,
                    "a frame directly above {text}"
                );
            }
            let brief = tail
                .iter()
                .position(|m| m.user_text() == "THE BRIEF")
                .expect("brief back");
            let correction = tail
                .iter()
                .position(|m| m.user_text() == "THE CORRECTION")
                .expect("correction back");
            assert!(
                brief < correction,
                "order kept: the brief, then its correction"
            );
        }

        /// An ask answered with TEXT and nothing else behind it still went out: an assistant row is
        /// the lead answering, whatever it carries.
        ///
        /// **RED on 12655d13a**, where the band counted an assistant row only when it had a tool
        /// call — so an ask answered in prose came back plain and was asked again.
        #[test]
        fn an_ask_answered_with_text_is_framed() {
            let mut h = vec![row("THE ASK", Origin::Operator), lead_said("on it")];
            for i in 0..20 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&h),
                vec![(0, true)],
                "delivered: the lead answered it"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert_eq!(copies_in(&tail, "THE ASK"), 1, "the ask comes back once");
            assert_eq!(
                frames_in(&tail),
                1,
                "framed — it was delivered, not first seen"
            );
        }

        /// Two operator messages typed before the first request, nothing else ever behind them:
        /// NEITHER was carried, so both are first deliveries and both come back PLAIN.
        ///
        /// **RED on 12655d13a**, where an operator row behind counted as delivery and the band
        /// included the newer ask itself — the brief was framed although no request had left yet.
        #[test]
        fn two_messages_before_the_first_request_are_both_plain() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                row("THE CORRECTION", Origin::Operator),
            ];
            for i in 0..20 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&h),
                vec![(0, false), (1, false)],
                "nothing has answered either of them"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert_eq!(frames_in(&tail), 0, "no frame at all");
            assert_eq!(copies_in(&tail, "THE BRIEF"), 1, "the brief, once");
            assert_eq!(
                copies_in(&tail, "THE CORRECTION"),
                1,
                "the correction, once"
            );
        }

        /// A reassembled row is not its own witness: an ask riding a tool result, with nothing
        /// behind it, is plain — the scan starts at `ask + 1`, so the round it rides does not count.
        /// With a round behind it, it is framed.
        ///
        /// **A control, and green on 12655d13a too.** The old rule read a band between the ask and
        /// the row above it, which also excluded the riding round, so both halves agree with it.
        /// Kept to hold the seam that the change must not move: the row a queued brief rides is
        /// never evidence for its own delivery.
        #[test]
        fn an_ask_riding_a_result_is_judged_only_by_what_stands_behind_it() {
            let mut plain = vec![ask_riding_a_result("r0", "THE QUEUED ASK")];
            for i in 0..20 {
                plain.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&plain),
                vec![(0, false)],
                "its own row is not evidence — nothing stands behind it"
            );
            assert_eq!(
                frames_in(&tail_of(fold_with(&plain, 5))),
                0,
                "PLAIN: its own round says nothing"
            );

            let mut framed = vec![ask_riding_a_result("r0", "THE QUEUED ASK")];
            framed.push(assistant_tool_use("t1"));
            framed.push(user_tool_result("t1"));
            for i in 0..20 {
                framed.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&framed),
                vec![(0, true)],
                "a round behind it: it was delivered"
            );
            assert_eq!(frames_in(&tail_of(fold_with(&framed, 5))), 1, "FRAMED");
        }

        #[test]
        fn a_hook_frame_never_takes_the_operators_seat() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                assistant_tool_use("t0"),
                user_tool_result("t0"),
            ];
            for i in 0..20 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(
                live_ask_index(&h),
                Some(0),
                "the brief, not the newest hook row"
            );
            let tail = tail_of(fold_with(&h, 6));
            assert!(
                tail.iter().any(|m| m.user_text() == "THE BRIEF"),
                "the brief survives"
            );
            assert_eq!(
                tail[0].user_text(),
                ASK_RESENT_FRAME,
                "the frame is directly above the ask"
            );
            assert_eq!(
                tail[1].user_text(),
                "THE BRIEF",
                "and the brief is pinned under it, not evicted"
            );
            assert_eq!(frames_in(&tail), 1, "exactly one frame, never two");
            assert_eq!(
                copies_in(&tail, "THE BRIEF"),
                1,
                "and exactly one copy of the ask"
            );
        }

        #[test]
        fn peer_report_and_schedule_behind_the_brief_do_not_take_it_either() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                assistant_tool_use("t0"),
                user_tool_result("t0"),
            ];
            h.push(row(
                "<peer-message from=a>hello</peer-message>",
                Origin::Peer,
            ));
            h.push(row("[report] the graph subtask ended", Origin::Report));
            h.push(row("[schedule] due: weekly sweep", Origin::Schedule));
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(live_ask_index(&h), Some(0));
            let tail = tail_of(fold_with(&h, 4));
            assert_eq!(
                tail[0].user_text(),
                ASK_RESENT_FRAME,
                "the frame, directly above"
            );
            assert_eq!(
                tail[1].user_text(),
                "THE BRIEF",
                "the brief, and only under it"
            );
            assert_eq!(frames_in(&tail), 1, "one frame, never two");
            assert_eq!(copies_in(&tail, "THE BRIEF"), 1, "one copy of the ask");
        }

        #[test]
        fn a_correction_in_the_same_turn_keeps_the_brief_and_puts_the_correction_last() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                row("CORRECTION: do it on the other branch", Origin::Operator),
                assistant_tool_use("t0"),
                user_tool_result("t0"),
            ];
            for i in 0..12 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(
                live_ask_run(&h),
                vec![(0, true), (1, true)],
                "both operator rows, oldest first — and BOTH delivered: the round at t0 went out \
                 after the correction too, so the trim is repeating it, not first delivering it"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert_eq!(
                tail[0].user_text(),
                ASK_RESENT_FRAME,
                "the frame, directly above the brief"
            );
            assert_eq!(
                tail[1].user_text(),
                "THE BRIEF",
                "the brief travels with the turn, under its frame"
            );
            assert_eq!(
                tail[2].user_text(),
                ASK_RESENT_FRAME,
                "a frame of its own, directly above the correction"
            );
            assert_eq!(
                tail[3].user_text(),
                "CORRECTION: do it on the other branch",
                "newest last, and framed: t0 stands behind it, so it had already gone out"
            );
            assert_eq!(
                frames_in(&tail),
                2,
                "one frame each, directly above each ask, never two in a row"
            );
            assert_eq!(copies_in(&tail, "THE BRIEF"), 1, "one copy of the brief");
            assert_eq!(
                copies_in(&tail, "CORRECTION: do it on the other branch"),
                1,
                "one copy of the correction"
            );
        }

        #[test]
        fn a_finished_turn_is_not_pinned_again_by_a_new_message() {
            let mut h = vec![
                row("THE OLD TASK", Origin::Operator),
                lead_said("that is done"),
                row("THE NEW TASK", Origin::Operator),
            ];
            for i in 0..12 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(
                live_ask_run(&h),
                vec![(2, true)],
                "the rest ends the turn; the old ask stays out. The new ask is delivered — a tool \
                 round stands behind it"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert!(
                !tail.iter().any(|m| m.user_text() == "THE OLD TASK"),
                "not pinned again"
            );
            assert_eq!(
                tail[0].user_text(),
                ASK_RESENT_FRAME,
                "the frame, directly above"
            );
            assert_eq!(
                tail[1].user_text(),
                "THE NEW TASK",
                "the new task, under it"
            );
            assert_eq!(
                frames_in(&tail),
                1,
                "one frame only — none for THE OLD TASK, whose turn has ended"
            );
            assert_eq!(copies_in(&tail, "THE NEW TASK"), 1, "one copy");
        }

        /// #962 M3: an assistant row that carries NEITHER text NOR a call is the end of a turn.
        ///
        /// The turn-boundary test used to be "the lead wrote something and called nothing", so a
        /// thinking-only or empty assistant row read as mid-turn and the walk went straight past it
        /// into the previous turn — pinning that turn's operator rows as well. What actually ended
        /// the turn was the row itself, so any such row ends it now. Both halves are asserted: the
        /// run stops at the boundary, and the old task stays out of the folded tail.
        #[test]
        fn an_assistant_row_with_nothing_on_it_still_ends_the_turn() {
            let mut h = vec![
                row("THE OLD TASK", Origin::Operator),
                row_empty_assistant(),
                row("THE NEW TASK", Origin::Operator),
            ];
            for i in 0..12 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(
                live_ask_run(&h),
                vec![(2, true)],
                "the empty assistant row ends the turn; the old ask stays out, and the new ask is \
                 delivered because a tool round stands behind it"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert!(
                !tail.iter().any(|m| m.user_text() == "THE OLD TASK"),
                "an empty assistant row is a boundary, not mid-turn"
            );
            assert_eq!(
                tail[0].user_text(),
                ASK_RESENT_FRAME,
                "the frame, directly above"
            );
            assert_eq!(
                tail[1].user_text(),
                "THE NEW TASK",
                "the new task, under it"
            );
            assert_eq!(
                frames_in(&tail),
                1,
                "one frame only — none for THE OLD TASK"
            );
            assert_eq!(copies_in(&tail, "THE NEW TASK"), 1, "one copy");
        }

        /// #962 (this pass), the case the five rows above point at: an ask with NOTHING but
        /// machinery behind it — hook rows, no assistant row, no tool round — was never in a
        /// request, so framing it tells the model "the user has not repeated it" about a message it
        /// is seeing for the FIRST time.
        ///
        /// The fault is the one just repaired in the net, one layer down: the net's
        /// `reseat_live_ask` asks whether the ask has been delivered, the pin did not. The ask here
        /// must come back once, whole, and PLAIN.
        ///
        /// **A control of the rule pass, green on 12655d13a.** The old rule also found nothing
        /// behind the ask here — a hook row is meta and not operator-written — so the two agree.
        /// It is kept because it is the case the earlier `delivered` gate was written for, and a
        /// rule that ever moved to "any row behind counts" has to fail it.
        #[test]
        fn an_ask_with_only_machinery_behind_it_comes_back_plain() {
            let mut h = vec![row("THE NEW TASK", Origin::Operator)];
            for i in 0..20 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&h),
                vec![(0, false)],
                "delivered=false: only harness machinery stands behind the ask"
            );
            let tail = tail_of(fold_with(&h, 5));
            assert_eq!(
                copies_in(&tail, "THE NEW TASK"),
                1,
                "the ask comes back exactly once"
            );
            assert_eq!(
                frames_in(&tail),
                0,
                "PLAIN: no frame, because the model has never seen this message"
            );
            let at = tail
                .iter()
                .position(|m| m.user_text() == "THE NEW TASK")
                .expect("the ask is back");
            assert!(
                at == 0 || tail[at - 1].user_text() != ASK_RESENT_FRAME,
                "and no frame directly above it either"
            );
        }

        /// The same, for the correction half: a correction typed after a brief that WAS delivered,
        /// and which nothing has answered yet, comes back plain — while the brief above it keeps
        /// its frame. One frame in the tail, and it is the brief's.
        ///
        /// **This row is a CONTROL, not a RED row, and here is what the RED run showed.** The gate
        /// only changes what `pin_live_ask` does to an ask it has to *insert*, and it only inserts
        /// one the trim released. Reverting the gate to the old unconditional `ask.ask_frame()`
        /// leaves this row green, while `an_ask_with_only_machinery_behind_it_comes_back_plain`
        /// fails in the same run — so the brief's RED is carried by that row, not this one. The
        /// reason is measured, not assumed: printed tails at budget 5 and 2 show both operator rows
        /// inside the tail, so the correction is present, never re-seated, and never reaches the
        /// gate. 20 hook rows were not enough either; 200 are, which is why the wall is long. The
        /// row is kept because it pins the shape the gate must not disturb — brief framed,
        /// correction plain, order kept, one frame — and a future wider trim would make it bite.
        #[test]
        fn a_correction_nothing_has_answered_comes_back_plain_beside_a_framed_brief() {
            let mut h = vec![
                row("THE BRIEF", Origin::Operator),
                assistant_tool_use("t0"),
                user_tool_result("t0"),
                row("THE CORRECTION", Origin::Operator),
            ];
            for i in 0..200 {
                h.push(row(
                    &format!("<hook_context>reminder {i}</hook_context>"),
                    Origin::Harness,
                ));
            }
            assert_eq!(
                live_ask_run(&h),
                vec![(0, true), (3, false)],
                "the brief was delivered by its tool round; the correction has nothing behind it"
            );
            // The wall has to be longer than the trim's own tail, and the budget shorter, or both
            // operator rows stay in the tail: a row still present is never re-seated, so the gate
            // under test never runs on it. At 20 hooks or a budget of 5 the row proved nothing.
            let tail = tail_of(fold_with(&h, 2));
            assert_eq!(frames_in(&tail), 1, "exactly one frame: the brief's");
            let brief = tail
                .iter()
                .position(|m| m.user_text() == "THE BRIEF")
                .expect("brief back");
            assert_eq!(
                tail[brief - 1].user_text(),
                ASK_RESENT_FRAME,
                "the frame is the brief's"
            );
            let correction = tail
                .iter()
                .position(|m| m.user_text() == "THE CORRECTION")
                .expect("correction back");
            assert!(
                brief < correction,
                "order kept: the brief, then the correction"
            );
            assert_ne!(
                tail[correction - 1].user_text(),
                ASK_RESENT_FRAME,
                "the correction is PLAIN: nothing was answered behind it, so no frame"
            );
        }

        #[test]
        fn a_legacy_row_is_read_by_its_marker_and_an_operator_row_by_its_origin() {
            // No origin recorded (an old transcript): the marker still has to decide.
            let mut h = vec![
                row("THE BRIEF", Origin::Legacy),
                row("<hook_context>reminder</hook_context>", Origin::Legacy),
                row("<peer-message from=a>hi</peer-message>", Origin::Legacy),
                row("<agent-report>done</agent-report>", Origin::Legacy),
            ];
            h.push(assistant_tool_use("t1"));
            h.push(user_tool_result("t1"));
            assert_eq!(
                live_ask_index(&h),
                Some(0),
                "the marker keeps the old transcript honest"
            );
        }
    }
}
